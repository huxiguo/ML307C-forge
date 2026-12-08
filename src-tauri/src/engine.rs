//! aboot 烧录引擎接入层。
//!
//! 通过 Win32 `LoadLibraryW` + `GetProcAddress` 动态加载 ASR aboot 引擎
//! （x64 / cdecl / 裸 C 导出），不依赖导入库或额外 FFI crate。本模块集中所有
//! `unsafe` FFI 细节：
//! - 引擎函数指针的解析与调用串行化；
//! - 引擎 C 回调 → 事件分发（由 [`crate::map_event`] 映射后转发前端）；
//! - 固件包解析（等待 DOWNLOAD_INIT 事件）与下载生命周期管理。
//!
//! 线程模型（重要）：
//! - 引擎回调在 DLL 内部线程触发，**不能阻塞**，并且回调路径**不获取**
//!   [`CALL_LOCK`]，只做 JSON 解析与短暂的全局状态加锁，避免与「持锁调用 DLL」
//!   的主流程互相等待形成死锁；
//! - 所有 DLL 调用经 [`CALL_LOCK`] 串行化；
//! - 等待 DOWNLOAD_INIT 事件通过 `mpsc` 通道完成，等待期间不持任何 DLL 调用锁。

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// 引擎未加载时的统一错误文案。
const ENGINE_NOT_LOADED: &str = "烧录引擎未加载，请确认 aboot.dll 已正确安装";
/// 等待 DOWNLOAD_INIT 事件的最长时间。
const INIT_TIMEOUT: Duration = Duration::from_secs(15);
/// 停止下载后让引擎异步收尾的等待时间。
const STOP_SETTLE: Duration = Duration::from_millis(250);
/// 最近日志缓存条数（用于超时/失败错误信息上下文）。
const LOG_CAPACITY: usize = 200;
/// 本机参考工具内的 aboot.dll 兜底路径（仅开发机存在）。
const REFERENCE_DLL_PATH: &str = r"D:\hardware_dev_app\aboot-tools-2021.04.06-win-x64\aboot.dll";

// ---------------------------------------------------------------------------
// Win32 FFI
// ---------------------------------------------------------------------------

type HMODULE = *mut c_void;

#[link(name = "kernel32")]
unsafe extern "system" {
    #[link_name = "LoadLibraryW"]
    fn load_library_w(file_name: *const u16) -> HMODULE;
    #[link_name = "GetProcAddress"]
    fn get_proc_address(module: HMODULE, proc_name: *const c_char) -> *mut c_void;
    #[link_name = "GetLastError"]
    fn get_last_error() -> u32;
}

// aboot.dll 导出函数签名（x64 cdecl，全部为裸 C 符号）。
type EngineInit = unsafe extern "C" fn() -> c_int;
type EngineExit = unsafe extern "C" fn();
type EngineCallback = extern "C" fn(*const c_char, *mut c_void);
type RegisterCallback = unsafe extern "C" fn(EngineCallback, *mut c_void);
type UnregisterCallback = unsafe extern "C" fn();
type DownloadInit = unsafe extern "C" fn(*const c_char) -> c_int;
type DownloadStart = unsafe extern "C" fn(*const c_char) -> c_int;
type DownloadStop = unsafe extern "C" fn();
type EnableDevice = unsafe extern "C" fn(*const c_char) -> c_int;
type GetTrainings = unsafe extern "C" fn() -> c_int;

/// `load()` 必须校验成功的 6 个基础导出。
const REQUIRED_EXPORTS: [&str; 6] = [
    "aboot_engine_init",
    "aboot_engine_exit",
    "aboot_engine_register_cb",
    "aboot_engine_unregister_cb",
    "aboot_download_init",
    "aboot_download_start",
];

/// 已解析的引擎函数表。加载成功后不再变化，仅在进程退出时清空。
#[derive(Clone, Copy)]
struct EngineFns {
    /// 保持模块句柄（不 FreeLibrary，避免引擎内部线程尚在运行时卸载 DLL）。
    #[allow(dead_code)]
    module: HMODULE,
    engine_init: EngineInit,
    engine_exit: EngineExit,
    register_cb: RegisterCallback,
    unregister_cb: UnregisterCallback,
    download_init: DownloadInit,
    download_start: DownloadStart,
    download_stop: Option<DownloadStop>,
    enable_device: Option<EnableDevice>,
    get_trainings: Option<GetTrainings>,
}

// 函数指针与 HMODULE 指向进程内 DLL 代码，可跨线程传递（由互斥锁保护）。
unsafe impl Send for EngineFns {}
unsafe impl Sync for EngineFns {}

// ---------------------------------------------------------------------------
// 全局状态
// ---------------------------------------------------------------------------

type Listener = Arc<dyn Fn(Value) + Send + Sync>;

struct InitWaiter {
    token: u64,
    sender: Sender<Value>,
}

struct RuntimeState {
    dll_path: Option<String>,
    error: Option<String>,
    last_package_path: Option<String>,
    running: bool,
}

impl RuntimeState {
    const fn new() -> Self {
        Self {
            dll_path: None,
            error: None,
            last_package_path: None,
            running: false,
        }
    }
}

/// 已解析的引擎函数表；回调路径不获取该锁。
static ENGINE: Mutex<Option<EngineFns>> = Mutex::new(None);
/// DLL 调用串行化锁（回调路径绝不获取）。
static CALL_LOCK: Mutex<()> = Mutex::new(());
/// 高层的「打开固件包 / 启动烧录」操作串行化，避免双击等并发调用互相覆盖 waiter。
static OP_LOCK: Mutex<()> = Mutex::new(());
/// 前端事件监听器。
static LISTENER: Mutex<Option<Listener>> = Mutex::new(None);
/// DOWNLOAD_INIT 事件等待通道（同一时刻最多一个）。
static WAITER: Mutex<Option<InitWaiter>> = Mutex::new(None);
/// 运行时状态（DLL 路径、错误、当前包、是否在烧录）。
static STATE: Mutex<RuntimeState> = Mutex::new(RuntimeState::new());
/// 最近引擎日志（event 0），用于失败时给出可读上下文。
static LOGS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// shutdown 幂等标记。
static SHUTDOWN_DONE: AtomicBool = AtomicBool::new(false);
/// waiter token 生成器，防止旧调用误清空新 waiter。
static WAITER_TOKEN: AtomicU64 = AtomicU64::new(1);

/// 供前端 `engine_status` 命令使用的结构。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    pub loaded: bool,
    pub dll_path: Option<String>,
    pub error: Option<String>,
}

/// `open_package` 返回的固件包预览（字段为 camelCase，与前端契约一致）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageOpenResult {
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
    /// 从 `require` 命令提取；缺省为空字符串。
    pub product: String,
    /// 从 `require` 命令提取；缺省为空字符串。
    pub version: String,
    /// 从 `require` 命令 `version-bootrom` 提取；缺省为空字符串。
    pub bootrom_version: String,
    /// 原样透传 DOWNLOAD_INIT 的 commands 数组。
    pub commands: Value,
    /// 原样透传 DOWNLOAD_INIT 的 partitions 数组。
    pub partitions: Value,
}

/// `start_download` 的启动参数（字段为 camelCase，与前端契约一致）。
///
/// 注意：前端可能额外传入 `dumpEnable`，serde 默认忽略未知字段；引擎侧
/// 始终以 `dumpEnable: false` 启动。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartOptions {
    #[serde(default = "default_baud_rate")]
    pub baud_rate: u32,
    #[serde(default)]
    pub usb_only: bool,
    #[serde(default)]
    pub usb_auto_enable: bool,
    #[serde(default)]
    pub at_fallback: bool,
    #[serde(default)]
    pub reboot: bool,
    #[serde(default)]
    pub auto_boot: bool,
    #[serde(default)]
    pub production_mode: bool,
    #[serde(default)]
    pub enable_once: bool,
    #[serde(default)]
    pub disabled_groups: Vec<String>,
}

fn default_baud_rate() -> u32 {
    115200
}

// ---------------------------------------------------------------------------
// 锁与通用小工具
// ---------------------------------------------------------------------------

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn to_c_string(value: &str) -> Result<CString, String> {
    CString::new(value).map_err(|_| "参数包含非法 NUL 字符，无法传给引擎".to_string())
}

fn to_wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn has_export(module: HMODULE, name: &str) -> bool {
    let Ok(c_name) = CString::new(name) else {
        return false;
    };
    !unsafe { get_proc_address(module, c_name.as_ptr()) }.is_null()
}

/// 解析导出符号为指定函数指针类型。
///
/// # Safety
/// 调用者必须保证 `name` 对应的导出确实是 `T` 所描述的 C 函数签名。
unsafe fn resolve_symbol<T: Copy>(module: HMODULE, name: &str) -> Option<T> {
    let c_name = CString::new(name).ok()?;
    let address = unsafe { get_proc_address(module, c_name.as_ptr()) };
    if address.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&address) })
    }
}

// ---------------------------------------------------------------------------
// 加载 / DLL 路径解析
// ---------------------------------------------------------------------------

/// 按优先级解析 aboot.dll 路径：
/// 1. 环境变量 `GB05_ABOOT_DLL`
/// 2. 当前 exe 同目录 `aboot.dll`
/// 3. exe 同目录 `resources/aboot.dll`
/// 4. Tauri resource 目录下 `aboot.dll` / `resources/aboot.dll`
/// 5. `CARGO_MANIFEST_DIR/resources/aboot.dll`（开发兜底）
/// 6. 本机参考工具 `D:\hardware_dev_app\aboot-tools-2021.04.06-win-x64\aboot.dll`
pub fn resolve_dll_path(app_resource_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(env_path) = std::env::var("GB05_ABOOT_DLL") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.join("aboot.dll"));
            candidates.push(exe_dir.join("resources").join("aboot.dll"));
        }
    }

    if let Some(resource_dir) = app_resource_dir {
        candidates.push(resource_dir.join("aboot.dll"));
        candidates.push(resource_dir.join("resources").join("aboot.dll"));
    }

    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        candidates.push(Path::new(manifest_dir).join("resources").join("aboot.dll"));
    }

    candidates.push(PathBuf::from(REFERENCE_DLL_PATH));

    candidates.into_iter().find(|candidate| candidate.is_file())
}

/// 加载并初始化烧录引擎：`LoadLibraryW` → 校验导出 → 注册回调 → `engine_init`。
///
/// 失败返回中文可读错误，并记录到 [`EngineStatus::error`]（应用仍可正常启动）。
pub fn load(dll_path: &Path) -> Result<(), String> {
    if is_loaded() {
        return Ok(());
    }
    if !dll_path.is_file() {
        return Err(load_failure(format!(
            "未找到 aboot.dll：{}",
            dll_path.display()
        )));
    }

    let path_text = dll_path.display().to_string();
    let wide_path = to_wide_path(dll_path);
    let module = unsafe { load_library_w(wide_path.as_ptr()) };
    if module.is_null() {
        let code = unsafe { get_last_error() };
        return Err(load_failure(format!(
            "加载 aboot.dll 失败（Win32 错误码 {code}）：{path_text}。\
             请确认该文件为 x64 架构，且系统已安装 VC++ 运行库。"
        )));
    }

    let missing: Vec<&str> = REQUIRED_EXPORTS
        .iter()
        .copied()
        .filter(|name| !has_export(module, name))
        .collect();
    if !missing.is_empty() {
        return Err(load_failure(format!(
            "aboot.dll 导出不完整，缺少必需函数：{}。请确认使用配套的 x64 版 aboot.dll。",
            missing.join("、")
        )));
    }

    macro_rules! required_symbol {
        ($name:literal, $ty:ty) => {
            unsafe { resolve_symbol::<$ty>(module, $name) }
                .ok_or_else(|| load_failure(format!("aboot.dll 缺少必需导出：{}", $name)))?
        };
    }

    let fns = EngineFns {
        module,
        engine_init: required_symbol!("aboot_engine_init", EngineInit),
        engine_exit: required_symbol!("aboot_engine_exit", EngineExit),
        register_cb: required_symbol!("aboot_engine_register_cb", RegisterCallback),
        unregister_cb: required_symbol!("aboot_engine_unregister_cb", UnregisterCallback),
        download_init: required_symbol!("aboot_download_init", DownloadInit),
        download_start: required_symbol!("aboot_download_start", DownloadStart),
        download_stop: unsafe { resolve_symbol(module, "aboot_download_stop") },
        enable_device: unsafe { resolve_symbol(module, "aboot_download_enable_device") },
        get_trainings: unsafe { resolve_symbol(module, "aboot_download_get_trainings") },
    };
    if fns.download_stop.is_none() || fns.enable_device.is_none() || fns.get_trainings.is_none() {
        eprintln!(
            "[aboot-engine] 警告：aboot.dll 缺少部分可选导出（stop/enable_device/get_trainings），对应命令将不可用"
        );
    }

    // 注册回调 + 初始化在串行锁内完成（回调路径不获取 CALL_LOCK，不会死锁）。
    {
        let _call_guard = lock(&CALL_LOCK);
        *lock(&ENGINE) = Some(fns);
        let callback: EngineCallback = engine_callback;
        unsafe { (fns.register_cb)(callback, std::ptr::null_mut()) };
        let rc = unsafe { (fns.engine_init)() };
        if rc != 0 {
            unsafe { (fns.unregister_cb)() };
            *lock(&ENGINE) = None;
            return Err(load_failure(format!(
                "aboot 引擎初始化失败（aboot_engine_init 返回 {rc}）。{}",
                logs_hint()
            )));
        }
    }

    {
        let mut state = lock(&STATE);
        state.dll_path = Some(path_text.clone());
        state.error = None;
    }
    SHUTDOWN_DONE.store(false, Ordering::SeqCst);
    eprintln!("[aboot-engine] 引擎已加载：{path_text}");
    Ok(())
}

fn load_failure(message: String) -> String {
    eprintln!("[aboot-engine] {message}");
    if let Ok(mut state) = STATE.lock() {
        state.dll_path = None;
        state.error = Some(message.clone());
    }
    message
}

/// 记录一次 DLL 缺失/加载失败（不发起 LoadLibrary，供启动流程使用）。
pub fn record_load_error(message: impl Into<String>) {
    let message = message.into();
    eprintln!("[aboot-engine] {message}");
    if let Ok(mut state) = STATE.lock() {
        state.dll_path = None;
        state.error = Some(message);
    }
}

/// 当前引擎状态。
pub fn status() -> EngineStatus {
    let loaded = is_loaded();
    let state = lock(&STATE);
    EngineStatus {
        loaded,
        dll_path: state.dll_path.clone(),
        error: state.error.clone(),
    }
}

fn is_loaded() -> bool {
    lock(&ENGINE).is_some()
}

fn is_running() -> bool {
    lock(&STATE).running
}

fn set_running(running: bool) {
    lock(&STATE).running = running;
}

/// 串行执行一次 DLL 调用。闭包执行期间持有 [`CALL_LOCK`]。
fn with_engine<T>(f: impl FnOnce(&EngineFns) -> T) -> Result<T, String> {
    let _call_guard = lock(&CALL_LOCK);
    let fns = lock(&ENGINE).as_ref().copied();
    match fns {
        Some(fns) => Ok(f(&fns)),
        None => Err(ENGINE_NOT_LOADED.to_string()),
    }
}

// ---------------------------------------------------------------------------
// 事件监听 / 回调
// ---------------------------------------------------------------------------

/// 设置引擎事件监听器。回调内只做克隆与转发，务必保持轻量。
pub fn set_listener(listener: Arc<dyn Fn(Value) + Send + Sync>) {
    *lock(&LISTENER) = Some(listener);
}

fn push_log(message: &str) {
    if let Ok(mut logs) = LOGS.lock() {
        while logs.len() >= LOG_CAPACITY {
            logs.pop_front();
        }
        logs.push_back(message.to_string());
    }
}

fn logs_hint() -> String {
    let Ok(logs) = LOGS.lock() else {
        return String::new();
    };
    if logs.is_empty() {
        return String::new();
    }
    let tail: Vec<&str> = logs
        .iter()
        .rev()
        .take(10)
        .map(|line| line.as_str())
        .collect();
    let mut hint = String::from("\n最近引擎日志：\n");
    for line in tail.into_iter().rev() {
        hint.push_str(line.trim_end());
        hint.push('\n');
    }
    hint
}

fn register_init_waiter() -> (u64, Receiver<Value>) {
    let (sender, receiver) = mpsc::channel();
    let token = WAITER_TOKEN.fetch_add(1, Ordering::SeqCst);
    *lock(&WAITER) = Some(InitWaiter { token, sender });
    (token, receiver)
}

fn clear_init_waiter(token: u64) {
    let mut waiter = lock(&WAITER);
    if waiter.as_ref().map(|current| current.token) == Some(token) {
        *waiter = None;
    }
}

fn wait_init_event(
    receiver: Receiver<Value>,
    token: u64,
    timeout: Duration,
) -> Result<Value, String> {
    let deadline = Instant::now() + timeout;
    loop {
        let now = Instant::now();
        if now >= deadline {
            clear_init_waiter(token);
            return Err(format!(
                "等待引擎解析固件包超时（{} 秒）。{}",
                timeout.as_secs(),
                logs_hint()
            ));
        }
        match receiver.recv_timeout(deadline.saturating_duration_since(now)) {
            Ok(event) => {
                if event.get("event").and_then(Value::as_i64) == Some(1) {
                    clear_init_waiter(token);
                    return Ok(event);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                clear_init_waiter(token);
                return Err(format!(
                    "等待引擎解析固件包超时（{} 秒）。{}",
                    timeout.as_secs(),
                    logs_hint()
                ));
            }
            Err(RecvTimeoutError::Disconnected) => {
                clear_init_waiter(token);
                return Err("引擎事件通道已断开，无法获取固件包解析结果".to_string());
            }
        }
    }
}

/// 引擎 C 回调入口。任何 panic 都不得跨 FFI 边界传播。
extern "C" fn engine_callback(json_ptr: *const c_char, _ctx: *mut c_void) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dispatch_engine_event(json_ptr);
    }));
}

fn dispatch_engine_event(json_ptr: *const c_char) {
    if json_ptr.is_null() {
        return;
    }
    let text = unsafe { CStr::from_ptr(json_ptr) }.to_string_lossy();

    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        let preview: String = text.chars().take(200).collect();
        eprintln!("[aboot-engine] 无法解析引擎事件 JSON：{preview}");
        return;
    };

    let event = value.get("event").and_then(Value::as_i64).unwrap_or(-1);
    match event {
        0 => {
            if let Some(message) = value.get("message").and_then(Value::as_str) {
                push_log(message);
            }
        }
        1 => {
            // DOWNLOAD_INIT：唤醒等待者（发送 clone），然后继续分发事件。
            let sender = lock(&WAITER).as_ref().map(|waiter| waiter.sender.clone());
            if let Some(sender) = sender {
                let _ = sender.send(value.clone());
            }
        }
        _ => {}
    }

    let listener = lock(&LISTENER).clone();
    if let Some(listener) = listener {
        listener(value);
    }
}

// ---------------------------------------------------------------------------
// 固件包 / 下载
// ---------------------------------------------------------------------------

/// 让引擎解析指定固件包并等待 DOWNLOAD_INIT 事件。
fn request_package_init(package_path: &str) -> Result<Value, String> {
    let (token, receiver) = register_init_waiter();

    let payload = json!({ "path": package_path }).to_string();
    let c_payload = to_c_string(&payload)?;

    let rc = match with_engine(|fns| unsafe { (fns.download_init)(c_payload.as_ptr()) }) {
        Ok(rc) => rc,
        Err(err) => {
            clear_init_waiter(token);
            return Err(err);
        }
    };
    if rc != 0 {
        clear_init_waiter(token);
        return Err(format!(
            "引擎解析固件包失败（aboot_download_init 返回 {rc}）。{}",
            logs_hint()
        ));
    }

    wait_init_event(receiver, token, INIT_TIMEOUT)
}

fn extract_require_values(commands: &Value) -> (String, String, String) {
    let mut product = String::new();
    let mut version = String::new();
    let mut bootrom_version = String::new();
    let Some(items) = commands.as_array() else {
        return (product, version, bootrom_version);
    };
    for item in items {
        if item.get("command").and_then(Value::as_str) != Some("require") {
            continue;
        }
        let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
        let Some(value) = item.get("value") else {
            continue;
        };
        let value = match value {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            Value::Bool(flag) => flag.to_string(),
            _ => continue,
        };
        match name {
            "product" => product = value,
            "version" => version = value,
            "version-bootrom" => bootrom_version = value,
            _ => {}
        }
    }
    (product, version, bootrom_version)
}

/// 打开（解析）固件包，返回命令表/分区表与从 `require` 命令提取的产品信息。
///
/// 若当前正在烧录，会先停止烧录再重新解析。
pub fn open_package(path: &str) -> Result<PackageOpenResult, String> {
    let _op_guard = lock(&OP_LOCK);

    let package_path = path.trim();
    if package_path.is_empty() {
        return Err("请选择固件包后再打开".to_string());
    }
    if !is_loaded() {
        return Err(ENGINE_NOT_LOADED.to_string());
    }

    let file_path = PathBuf::from(package_path);
    if !file_path.is_file() {
        return Err(format!("固件包不存在：{package_path}"));
    }
    let is_zip = file_path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("zip"))
        .unwrap_or(false);
    if !is_zip {
        return Err("固件包格式不正确：仅支持 .zip 格式的 aboot 发布包".to_string());
    }
    let metadata =
        std::fs::metadata(&file_path).map_err(|err| format!("读取固件包信息失败：{err}"))?;
    let size_bytes = metadata.len();

    if is_running() {
        stop_download().map_err(|err| format!("停止当前烧录失败：{err}"))?;
    }

    let init_event = request_package_init(package_path)?;

    let commands = init_event
        .get("commands")
        .cloned()
        .filter(Value::is_array)
        .ok_or_else(|| {
            format!(
                "固件包解析失败：DOWNLOAD_INIT 事件缺少 commands 命令表。{}",
                logs_hint()
            )
        })?;
    let partitions = init_event
        .get("partitions")
        .cloned()
        .filter(Value::is_array)
        .ok_or_else(|| {
            format!(
                "固件包解析失败：DOWNLOAD_INIT 事件缺少 partitions 分区表。{}",
                logs_hint()
            )
        })?;
    let (product, version, bootrom_version) = extract_require_values(&commands);
    let name = file_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(package_path)
        .to_string();

    {
        let mut state = lock(&STATE);
        state.last_package_path = Some(package_path.to_string());
        state.running = false;
    }
    eprintln!(
        "[aboot-engine] 固件包已解析：{name}（product={product} version={version} bootrom={bootrom_version}）"
    );

    Ok(PackageOpenResult {
        path: package_path.to_string(),
        name,
        size_bytes,
        product,
        version,
        bootrom_version,
        commands,
        partitions,
    })
}

/// 启动烧录：先停止旧任务并用当前包重新初始化引擎，再下发启动参数。
pub fn start_download(options: StartOptions) -> Result<(), String> {
    let _op_guard = lock(&OP_LOCK);

    if !is_loaded() {
        return Err(ENGINE_NOT_LOADED.to_string());
    }
    let Some(package_path) = lock(&STATE).last_package_path.clone() else {
        return Err("请先选择固件包".to_string());
    };

    if is_running() {
        stop_download()?;
    }

    // 重新解析固件包，确保引擎处于最新包状态。
    request_package_init(&package_path)?;

    let payload = json!({
        "baudRate": options.baud_rate,
        "usbOnly": options.usb_only,
        "usbAutoEnable": options.usb_auto_enable,
        "atFallback": options.at_fallback,
        "reboot": options.reboot,
        "autoBoot": options.auto_boot,
        "productionMode": options.production_mode,
        "enableOnce": options.enable_once,
        "dumpEnable": false,
        "disabledGroups": options.disabled_groups,
    })
    .to_string();
    let c_payload = to_c_string(&payload)?;
    let rc = with_engine(|fns| unsafe { (fns.download_start)(c_payload.as_ptr()) })?;
    if rc != 0 {
        return Err(format!(
            "启动烧录失败（aboot_download_start 返回 {rc}）。{}",
            logs_hint()
        ));
    }
    set_running(true);
    eprintln!("[aboot-engine] 烧录已启动：{payload}");
    Ok(())
}

/// 停止烧录（幂等；引擎未加载时返回错误）。
pub fn stop_download() -> Result<(), String> {
    let was_running = is_running();
    let stop = with_engine(|fns| fns.download_stop)?
        .ok_or_else(|| "当前 aboot.dll 缺少 aboot_download_stop 导出".to_string())?;
    unsafe { stop() };
    set_running(false);
    if was_running {
        // 给引擎内部线程一点时间收尾（不阻塞 UI 过久）。
        std::thread::sleep(STOP_SETTLE);
    }
    Ok(())
}

/// 启用指定设备（端口）开始烧录。
pub fn enable_device(path: &str) -> Result<(), String> {
    let device_path = path.trim();
    if device_path.is_empty() {
        return Err("设备端口名为空".to_string());
    }
    let enable = with_engine(|fns| fns.enable_device)?
        .ok_or_else(|| "当前 aboot.dll 缺少 aboot_download_enable_device 导出".to_string())?;
    let payload = json!({ "path": device_path }).to_string();
    let c_payload = to_c_string(&payload)?;
    let rc = unsafe { enable(c_payload.as_ptr()) };
    if rc != 0 {
        return Err(format!(
            "启用设备失败（aboot_download_enable_device 返回 {rc}）。{}",
            logs_hint()
        ));
    }
    Ok(())
}

/// 请求引擎上报训练数据（结果通过 event 4 回调送达）。
pub fn get_trainings() -> Result<(), String> {
    let get_trainings = with_engine(|fns| fns.get_trainings)?
        .ok_or_else(|| "当前 aboot.dll 缺少 aboot_download_get_trainings 导出".to_string())?;
    let rc = unsafe { get_trainings() };
    if rc != 0 {
        return Err(format!(
            "获取训练数据失败（aboot_download_get_trainings 返回 {rc}）。{}",
            logs_hint()
        ));
    }
    Ok(())
}

/// 关闭引擎：停止烧录 → 注销回调 → engine_exit。幂等，进程退出时调用。
pub fn shutdown() {
    if SHUTDOWN_DONE.swap(true, Ordering::SeqCst) {
        return;
    }

    let fns = {
        let _call_guard = lock(&CALL_LOCK);
        lock(&ENGINE).take()
    };

    if let Some(fns) = fns {
        if is_running() {
            if let Some(stop) = fns.download_stop {
                unsafe { stop() };
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        unsafe {
            (fns.unregister_cb)();
            (fns.engine_exit)();
        }
        eprintln!("[aboot-engine] 引擎已退出");
    }

    set_running(false);
    *lock(&WAITER) = None;
    *lock(&LISTENER) = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_status_serializes_camel_case() {
        let status = EngineStatus {
            loaded: false,
            dll_path: None,
            error: Some("找不到 aboot.dll".to_string()),
        };
        let value = serde_json::to_value(&status).expect("序列化 EngineStatus 失败");
        assert_eq!(
            value,
            json!({ "loaded": false, "dllPath": null, "error": "找不到 aboot.dll" })
        );
    }

    #[test]
    fn package_open_result_serializes_camel_case() {
        let result = PackageOpenResult {
            path: r"D:\fw\pkg.zip".to_string(),
            name: "pkg.zip".to_string(),
            size_bytes: 1024,
            product: "arom|arom-tiny".to_string(),
            version: "0.5".to_string(),
            bootrom_version: "2019.01.15".to_string(),
            commands: json!([]),
            partitions: json!([]),
        };
        let value = serde_json::to_value(&result).expect("序列化 PackageOpenResult 失败");
        assert_eq!(value["path"], r"D:\fw\pkg.zip");
        assert_eq!(value["name"], "pkg.zip");
        assert_eq!(value["sizeBytes"], json!(1024));
        assert_eq!(value["product"], "arom|arom-tiny");
        assert_eq!(value["version"], "0.5");
        assert_eq!(value["bootromVersion"], "2019.01.15");
        assert_eq!(value["commands"], json!([]));
        assert_eq!(value["partitions"], json!([]));
        // 结构必须只包含前端约定的字段（不多不少）。
        assert_eq!(value.as_object().map(|object| object.len()), Some(8));
    }

    #[test]
    fn start_options_accepts_frontend_payload() {
        let options: StartOptions = serde_json::from_value(json!({
            "baudRate": 921600,
            "usbOnly": true,
            "usbAutoEnable": true,
            "atFallback": false,
            "reboot": false,
            "autoBoot": false,
            "productionMode": true,
            "enableOnce": true,
            "dumpEnable": true, // 前端额外字段：必须被忽略
            "disabledGroups": ["4", "5", "6", "7"]
        }))
        .expect("反序列化 StartOptions 失败");
        assert_eq!(options.baud_rate, 921600);
        assert!(options.usb_only);
        assert!(options.usb_auto_enable);
        assert!(!options.at_fallback);
        assert!(!options.reboot);
        assert!(!options.auto_boot);
        assert!(options.production_mode);
        assert!(options.enable_once);
        assert_eq!(
            options.disabled_groups,
            vec![
                "4".to_string(),
                "5".to_string(),
                "6".to_string(),
                "7".to_string()
            ]
        );

        // 省略的字段使用安全默认值。
        let minimal: StartOptions =
            serde_json::from_value(json!({ "usbOnly": true })).expect("反序列化失败");
        assert_eq!(minimal.baud_rate, 115200);
        assert!(minimal.usb_only);
        assert!(minimal.disabled_groups.is_empty());
    }

    #[test]
    fn load_missing_dll_reports_readable_error() {
        let missing = Path::new(r"Z:\gb05-forge-selftest\does-not-exist\aboot.dll");
        let error = load(missing).expect_err("加载不存在的 DLL 必须失败");
        assert!(
            error.contains("未找到 aboot.dll"),
            "错误文案不包含定位信息：{error}"
        );

        let status = status();
        assert!(!status.loaded, "加载失败后 loaded 必须为 false");
        assert!(status.error.is_some(), "加载失败后 error 必须可读");
    }

    #[test]
    fn resolve_dll_path_prioritizes_existing_file() {
        // 不依赖环境变量：不存在任何路径时返回 None 或一个真实存在的文件。
        let resolved = resolve_dll_path(None);
        if let Some(path) = resolved {
            assert!(path.is_file(), "resolve_dll_path 返回的路径必须存在");
        }
    }
}

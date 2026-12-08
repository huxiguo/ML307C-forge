//! 引擎宿主进程客户端。
//!
//! 主进程不直接加载 `aboot.dll`（见 [`crate::engine_host`] 的说明），而是启动
//! 一个 `gb05-forge.exe --engine-host` 子进程，通过 stdin/stdout 的 JSON Lines
//! 协议通信：
//! - 子进程把引擎回调事件以 `{"type":"event","data":...}` 推给本客户端；
//! - 本客户端把命令（open_package / start_download / ...）发给子进程并等待响应。
//!
//! 所有 Tauri 命令都通过这里访问引擎，UI 不需要感知进程边界。

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::engine::{EngineStatus, PackageOpenResult, StartOptions};

/// 等待宿主就绪的超时。
const READY_TIMEOUT: Duration = Duration::from_secs(20);
/// 固件包解析（含引擎事件等待）超时。
const OPEN_TIMEOUT: Duration = Duration::from_secs(25);
/// 启动烧录超时（宿主会先重新解析固件包再下发 start）。
const START_TIMEOUT: Duration = Duration::from_secs(35);
/// 普通命令超时。
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

type Listener = Arc<dyn Fn(Value) + Send + Sync>;
type ExitListener = Arc<dyn Fn() + Send + Sync>;

struct HostClient {
    stdin: ChildStdin,
    child: Child,
}

#[derive(Default)]
struct ClientState {
    dll_path: Option<String>,
    error: Option<String>,
    loaded: bool,
}

struct HostResponse {
    ok: bool,
    data: Value,
    error: Option<String>,
}

static CLIENT: Mutex<Option<HostClient>> = Mutex::new(None);
static PENDING: Mutex<Option<HashMap<u64, Sender<HostResponse>>>> = Mutex::new(None);
static LISTENER: Mutex<Option<Listener>> = Mutex::new(None);
static EXIT_LISTENER: Mutex<Option<ExitListener>> = Mutex::new(None);
static STATE: Mutex<ClientState> = Mutex::new(ClientState {
    dll_path: None,
    error: None,
    loaded: false,
});
static ALIVE: AtomicBool = AtomicBool::new(false);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn set_state(loaded: bool, dll_path: Option<String>, error: Option<String>) {
    let mut state = lock(&STATE);
    state.loaded = loaded;
    if dll_path.is_some() {
        state.dll_path = dll_path;
    }
    state.error = error;
}

/// 设置引擎事件监听器（收到宿主进程上报的原始回调 JSON 时调用）。
pub fn set_listener(listener: Listener) {
    *lock(&LISTENER) = Some(listener);
}

/// 设置宿主进程意外退出时的回调（正常 shutdown 不会触发）。
pub fn set_exit_listener(listener: ExitListener) {
    *lock(&EXIT_LISTENER) = Some(listener);
}

fn notify_host_exit() {
    let listener = lock(&EXIT_LISTENER).clone();
    if let Some(listener) = listener {
        listener();
    }
}

/// 当前引擎状态（供 `engine_status` 命令）。
pub fn status() -> EngineStatus {
    let state = lock(&STATE);
    EngineStatus {
        loaded: state.loaded,
        dll_path: state.dll_path.clone(),
        error: state.error.clone(),
    }
}

/// 宿主可执行文件路径：默认当前 exe（同一个 Tauri 应用以 `--engine-host` 模式启动），
/// 集成测试可显式传入构建出的应用 exe。
fn host_exe_path(override_path: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = override_path {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        return Err(format!("指定的引擎宿主不存在：{}", path.display()));
    }
    if let Ok(path) = std::env::var("GB05_ENGINE_HOST_EXE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "GB05_ENGINE_HOST_EXE 指向的文件不存在：{}",
            path.display()
        ));
    }
    std::env::current_exe().map_err(|err| format!("无法定位应用可执行文件：{err}"))
}

/// 启动引擎宿主进程并等待就绪。幂等（已就绪时直接返回 Ok）。
pub fn start(dll_path: &Path) -> Result<(), String> {
    start_with_host(dll_path, None)
}

/// 与 [`start`] 相同，但允许显式指定宿主 exe（集成测试用）。
pub fn start_with_host(dll_path: &Path, host_exe: Option<&Path>) -> Result<(), String> {
    if ALIVE.load(Ordering::SeqCst) {
        return Ok(());
    }
    {
        // 已有残留的宿主（例如上次启动失败）先清理。
        let mut client = lock(&CLIENT);
        if let Some(mut old) = client.take() {
            let _ = old.child.kill();
            let _ = old.child.wait();
        }
    }
    *lock(&PENDING) = Some(HashMap::new());
    SHUTTING_DOWN.store(false, Ordering::SeqCst);

    let host_exe = host_exe_path(host_exe)?;
    let mut command = Command::new(&host_exe);
    command
        .arg("--engine-host")
        .env("GB05_ABOOT_DLL", dll_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    eprintln!("[aboot-client] 启动引擎宿主：{}", host_exe.display());
    let mut child = command
        .spawn()
        .map_err(|err| format!("无法启动引擎宿主进程：{err}"))?;
    let stdin = child.stdin.take().ok_or("无法打开引擎宿主 stdin")?;
    let stdout = child.stdout.take().ok_or("无法打开引擎宿主 stdout")?;
    let stderr = child.stderr.take().ok_or("无法打开引擎宿主 stderr")?;
    *lock(&CLIENT) = Some(HostClient { stdin, child });

    let (ready_tx, ready_rx) = mpsc::channel::<Result<String, String>>();

    // stdout 读取线程：分发事件 / 响应 / ready。
    std::thread::Builder::new()
        .name("aboot-host-reader".to_string())
        .spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let Ok(value) = serde_json::from_str::<Value>(line) else {
                    eprintln!("[aboot-client] 宿主输出无法解析：{line}");
                    continue;
                };
                match value.get("type").and_then(Value::as_str) {
                    Some("ready") => {
                        let result = if value.get("ok").and_then(Value::as_bool) == Some(true) {
                            Ok(value
                                .get("dllPath")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string())
                        } else {
                            Err(value
                                .get("error")
                                .and_then(Value::as_str)
                                .unwrap_or("引擎宿主启动失败")
                                .to_string())
                        };
                        let _ = ready_tx.send(result);
                    }
                    Some("event") => {
                        let data = value.get("data").cloned().unwrap_or(Value::Null);
                        let listener = lock(&LISTENER).clone();
                        if let Some(listener) = listener {
                            listener(data);
                        }
                    }
                    Some("response") => {
                        let Ok(id) = value.get("id").and_then(Value::as_u64).ok_or(()) else {
                            continue;
                        };
                        let sender = lock(&PENDING)
                            .as_mut()
                            .and_then(|pending| pending.remove(&id));
                        if let Some(sender) = sender {
                            let _ = sender.send(HostResponse {
                                ok: value.get("ok").and_then(Value::as_bool).unwrap_or(false),
                                data: value.get("data").cloned().unwrap_or(Value::Null),
                                error: value
                                    .get("error")
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                            });
                        }
                    }
                    Some("protocol-error") => {
                        eprintln!(
                            "[aboot-client] 宿主协议错误：{}",
                            value
                                .get("error")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                        );
                    }
                    _ => {}
                }
            }
            // 宿主退出：唤醒所有等待者并更新状态。
            ALIVE.store(false, Ordering::SeqCst);
            if let Some(pending) = lock(&PENDING).as_mut() {
                pending.clear();
            }
            let was_shutting_down = SHUTTING_DOWN.swap(false, Ordering::SeqCst);
            let previous = lock(&STATE).error.clone();
            if previous.is_none() {
                set_state(false, None, Some("引擎宿主进程已退出".to_string()));
            } else {
                set_state(false, None, previous);
            }
            eprintln!("[aboot-client] 引擎宿主输出结束");
            if !was_shutting_down {
                notify_host_exit();
            }
        })
        .map_err(|err| format!("无法创建宿主读取线程：{err}"))?;

    // stderr 线程：透传宿主日志（便于排查）。
    std::thread::Builder::new()
        .name("aboot-host-stderr".to_string())
        .spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                eprintln!("[engine-host] {line}");
            }
        })
        .map_err(|err| format!("无法创建宿主日志线程：{err}"))?;

    match ready_rx.recv_timeout(READY_TIMEOUT) {
        Ok(Ok(dll_path)) => {
            ALIVE.store(true, Ordering::SeqCst);
            set_state(true, Some(dll_path.clone()), None);
            eprintln!("[aboot-client] 引擎宿主就绪：{dll_path}");
            Ok(())
        }
        Ok(Err(error)) => {
            set_state(false, None, Some(error.clone()));
            Err(error)
        }
        Err(err) => {
            let error = format!("等待引擎宿主就绪超时（{err}）");
            set_state(false, None, Some(error.clone()));
            let _ = stop_host();
            Err(error)
        }
    }
}

/// 发送一次命令并等待响应。
fn request(command: &str, payload: Value, timeout: Duration) -> Result<Value, String> {
    if !ALIVE.load(Ordering::SeqCst) {
        return Err(lock(&STATE)
            .error
            .clone()
            .unwrap_or_else(|| "烧录引擎未启动".to_string()));
    }
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = mpsc::channel();
    {
        let mut pending = lock(&PENDING);
        let Some(pending) = pending.as_mut() else {
            return Err("引擎通信通道未就绪".to_string());
        };
        pending.insert(id, tx);
    }

    let mut object = payload.as_object().cloned().unwrap_or_default();
    object.insert("id".to_string(), json!(id));
    object.insert("cmd".to_string(), json!(command));
    let line = serde_json::to_string(&Value::Object(object))
        .map_err(|err| format!("序列化引擎命令失败：{err}"))?;

    let write_result = {
        let mut client = lock(&CLIENT);
        match client.as_mut() {
            Some(client) => client
                .stdin
                .write_all(format!("{line}\n").as_bytes())
                .and_then(|()| client.stdin.flush()),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "引擎宿主未启动",
            )),
        }
    };
    if let Err(err) = write_result {
        if let Some(pending) = lock(&PENDING).as_mut() {
            pending.remove(&id);
        }
        return Err(format!("发送引擎命令失败：{err}"));
    }

    match rx.recv_timeout(timeout) {
        Ok(response) => {
            if response.ok {
                Ok(response.data)
            } else {
                Err(response
                    .error
                    .unwrap_or_else(|| "引擎命令执行失败".to_string()))
            }
        }
        Err(err) => {
            if let Some(pending) = lock(&PENDING).as_mut() {
                pending.remove(&id);
            }
            Err(match err {
                mpsc::RecvTimeoutError::Timeout => "等待引擎响应超时".to_string(),
                mpsc::RecvTimeoutError::Disconnected => "引擎宿主进程已断开".to_string(),
            })
        }
    }
}

/// 解析固件包，返回命令表 / 分区表 / 产品信息。
pub fn open_package(path: &str) -> Result<PackageOpenResult, String> {
    let data = request("open_package", json!({ "path": path }), OPEN_TIMEOUT)?;
    serde_json::from_value(data).map_err(|err| format!("解析引擎返回的固件包信息失败：{err}"))
}

/// 启动烧录。
pub fn start_download(options: &StartOptions) -> Result<(), String> {
    request(
        "start_download",
        json!({ "options": options }),
        START_TIMEOUT,
    )?;
    Ok(())
}

/// 停止烧录（幂等）。
pub fn stop_download() -> Result<(), String> {
    request("stop_download", json!({}), COMMAND_TIMEOUT)?;
    Ok(())
}

/// 手动启用设备。
pub fn enable_device(path: &str) -> Result<(), String> {
    request("enable_device", json!({ "path": path }), COMMAND_TIMEOUT)?;
    Ok(())
}

/// 请求引擎上报训练数据（结果通过事件送达）。
pub fn get_trainings() -> Result<(), String> {
    request("get_trainings", json!({}), COMMAND_TIMEOUT)?;
    Ok(())
}

fn stop_host() -> Result<(), String> {
    let Some(mut client) = lock(&CLIENT).take() else {
        return Ok(());
    };
    // 尽力发送退出命令（不保证宿主还正常）。
    if ALIVE.load(Ordering::SeqCst) {
        let line = json!({ "id": 0, "cmd": "exit" }).to_string();
        let _ = client.stdin.write_all(format!("{line}\n").as_bytes());
        let _ = client.stdin.flush();
        std::thread::sleep(Duration::from_millis(300));
    }
    let _ = client.child.kill();
    let _ = client.child.wait();
    Ok(())
}

/// 关闭引擎宿主（应用退出时调用，幂等）。
pub fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    let _ = stop_host();
    ALIVE.store(false, Ordering::SeqCst);
    *lock(&PENDING) = None;
    *lock(&LISTENER) = None;
    *lock(&EXIT_LISTENER) = None;
    set_state(false, None, None);
}

/// 供状态检查使用：记录一次外部错误（例如找不到 DLL）。
pub fn record_load_error(message: impl Into<String>) {
    let message = message.into();
    eprintln!("[aboot-client] {message}");
    set_state(false, None, Some(message));
}

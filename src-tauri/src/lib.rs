//! GB05 Forge Tauri 后端入口。
//!
//! 负责启动并管理「引擎宿主进程」、把引擎回调事件映射为前端约定的
//! `aboot-event` 结构，并向前端暴露烧录相关命令。
//!
//! 引擎（`aboot.dll`）不直接加载在主进程：厂商 DLL 在 WebView2 进程内初始化
//! 会触发 STATUS_ACCESS_VIOLATION（实测），因此由 `--engine-host` 模式的
//! 子进程加载，主进程通过管道与之通信（见 [`engine_client`] / [`engine_host`]）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Value, json};
use tauri::{Emitter, Manager, RunEvent};

pub mod engine;
pub mod engine_client;
pub mod engine_host;

/// 驱动信息（前端 `driver_info` 命令返回，camelCase）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverInfo {
    /// 驱动安装器 / 驱动目录是否可用。
    pub available: bool,
    pub installer_path: Option<String>,
    pub driver_dir: Option<String>,
    /// `"x64"` / `"x86"` / `"unknown"`。
    pub platform: String,
}

// ---------------------------------------------------------------------------
// 引擎事件映射
// ---------------------------------------------------------------------------

fn event_string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn map_device(value: &Value, progress: Value) -> Value {
    json!({
        "path": event_string(value, "path"),
        "order": value.get("order").and_then(Value::as_i64).unwrap_or(0),
        "status": event_string(value, "status"),
        "enabled": value.get("enabled").and_then(Value::as_bool).unwrap_or(false),
        "progress": progress,
        "locationInfo": event_string(value, "locationInfo"),
    })
}

/// 把引擎回调的原始事件 JSON 映射为前端约定的 `aboot-event` 结构。
fn map_event(value: Value) -> Value {
    let event = value.get("event").and_then(Value::as_i64).unwrap_or(-1);
    match event {
        0 => json!({
            "kind": "log",
            "message": event_string(&value, "message"),
            "locationInfo": event_string(&value, "locationInfo"),
        }),
        2 => json!({ "kind": "download-start" }),
        3 => json!({ "kind": "download-stop" }),
        4 => {
            let trainings = value
                .get("trainings")
                .cloned()
                .filter(Value::is_array)
                .unwrap_or_else(|| json!([]));
            json!({ "kind": "trainings", "trainings": trainings })
        }
        5 => json!({ "kind": "device-new", "device": map_device(&value, json!(0)) }),
        6 => {
            let progress = value.get("progress").cloned().unwrap_or_else(|| json!(0));
            json!({ "kind": "device-change", "device": map_device(&value, progress) })
        }
        other => json!({ "kind": "unknown", "event": other, "data": value }),
    }
}

// ---------------------------------------------------------------------------
// Tauri 命令
// ---------------------------------------------------------------------------

#[tauri::command]
fn engine_status() -> engine::EngineStatus {
    engine_client::status()
}

/// 打开固件包：会阻塞等待引擎解析（最长约 25s），放到阻塞线程池执行。
#[tauri::command]
async fn open_package(path: String) -> Result<engine::PackageOpenResult, String> {
    match tauri::async_runtime::spawn_blocking(move || engine_client::open_package(&path)).await {
        Ok(result) => result,
        Err(err) => Err(format!("后台任务执行失败：{err}")),
    }
}

/// 启动烧录：宿主进程会停止旧任务 → 重新解析固件包 → 下发启动参数。
#[tauri::command]
async fn start_download(options: engine::StartOptions) -> Result<(), String> {
    match tauri::async_runtime::spawn_blocking(move || engine_client::start_download(&options))
        .await
    {
        Ok(result) => result,
        Err(err) => Err(format!("后台任务执行失败：{err}")),
    }
}

#[tauri::command]
async fn stop_download() -> Result<(), String> {
    match tauri::async_runtime::spawn_blocking(engine_client::stop_download).await {
        Ok(result) => result,
        Err(err) => Err(format!("后台任务执行失败：{err}")),
    }
}

#[tauri::command]
async fn enable_device(path: String) -> Result<(), String> {
    match tauri::async_runtime::spawn_blocking(move || engine_client::enable_device(&path)).await {
        Ok(result) => result,
        Err(err) => Err(format!("后台任务执行失败：{err}")),
    }
}

#[tauri::command]
fn get_trainings() -> Result<(), String> {
    engine_client::get_trainings()
}

/// 把文本以 UTF-8 写入指定路径（自动创建父目录），用于导出日志。
#[tauri::command]
fn write_text_file(path: String, contents: String) -> Result<(), String> {
    let file_path = PathBuf::from(&path);
    if file_path.as_os_str().is_empty() {
        return Err("导出路径为空".to_string());
    }
    if let Some(parent) = file_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|err| format!("创建目录失败：{err}"))?;
        }
    }
    std::fs::write(&file_path, contents.as_bytes()).map_err(|err| format!("写入文件失败：{err}"))
}

/// 驱动信息：在资源目录查找 `drivers/DrvInstaller_x64.exe` 与 `drivers/Drv`。
#[tauri::command]
fn driver_info(app: tauri::AppHandle) -> DriverInfo {
    let mut installer_path: Option<PathBuf> = None;
    let mut driver_dir: Option<PathBuf> = None;

    for dir in driver_search_dirs(&app) {
        let installer_x64 = dir.join("DrvInstaller_x64.exe");
        let installer_x86 = dir.join("DrvInstaller.exe");
        let drv_dir = dir.join("Drv");

        if installer_x64.is_file() {
            installer_path = Some(installer_x64);
        } else if installer_x86.is_file() {
            installer_path = Some(installer_x86);
        }
        if drv_dir.is_dir() {
            driver_dir = Some(drv_dir);
        }
        if installer_path.is_some() || driver_dir.is_some() {
            break;
        }
    }

    let platform = match installer_path
        .as_ref()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
    {
        Some("DrvInstaller_x64.exe") => "x64",
        Some("DrvInstaller.exe") => "x86",
        _ => "unknown",
    }
    .to_string();

    DriverInfo {
        available: installer_path.is_some() || driver_dir.is_some(),
        installer_path: installer_path.map(|path| path.display().to_string()),
        driver_dir: driver_dir.map(|dir| dir.display().to_string()),
        platform,
    }
}

fn driver_search_dirs(app: &tauri::AppHandle) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(resource_dir) = app.path().resource_dir() {
        dirs.push(resource_dir.join("resources").join("drivers"));
        dirs.push(resource_dir.join("drivers"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            dirs.push(exe_dir.join("resources").join("drivers"));
            dirs.push(exe_dir.join("drivers"));
        }
    }
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        dirs.push(Path::new(manifest_dir).join("resources").join("drivers"));
    }
    dirs
}

// ---------------------------------------------------------------------------
// 启动 / 退出
// ---------------------------------------------------------------------------

/// 启动引擎宿主：设置事件监听器 → 解析 DLL 路径 → 启动 `--engine-host` 子进程。
/// DLL 缺失时只记录错误，不阻止应用启动（`engine_status.loaded = false`）。
///
/// 诊断开关：设置环境变量 `GB05_DISABLE_ENGINE=1` 可跳过引擎（排查 UI 问题）。
fn setup_engine(app: &tauri::AppHandle) {
    if std::env::var_os("GB05_DISABLE_ENGINE").is_some() {
        engine_client::record_load_error("已通过 GB05_DISABLE_ENGINE 跳过引擎加载（诊断模式）");
        return;
    }

    let emit_handle = app.clone();
    engine_client::set_listener(Arc::new(move |value: Value| {
        let payload = map_event(value);
        if let Err(err) = emit_handle.emit("aboot-event", payload) {
            eprintln!("[aboot] 事件转发失败：{err}");
        }
    }));

    // 宿主进程意外退出时通知前端（正常退出不会触发）。
    let exit_handle = app.clone();
    engine_client::set_exit_listener(Arc::new(move || {
        if let Err(err) = exit_handle.emit("aboot-event", json!({ "kind": "engine-down" })) {
            eprintln!("[aboot] 引擎退出事件转发失败：{err}");
        }
    }));

    let resource_dir = app.path().resource_dir().ok();
    match engine::resolve_dll_path(resource_dir.as_deref()) {
        Some(dll_path) => {
            eprintln!("[aboot] 使用引擎 DLL：{}", dll_path.display());
            if let Err(err) = engine_client::start(&dll_path) {
                eprintln!("[aboot] 引擎宿主启动失败：{err}");
                engine_client::record_load_error(err);
            }
        }
        None => {
            engine_client::record_load_error(
                "未找到 aboot.dll。请将 aboot.dll 放到应用目录 / resources 目录，\
                 或设置 GB05_ABOOT_DLL 环境变量。",
            );
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            engine_status,
            open_package,
            start_download,
            stop_download,
            enable_device,
            get_trainings,
            write_text_file,
            driver_info
        ])
        .setup(|app| {
            setup_engine(app.handle());
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_app_handle, event| {
            // 退出时通知引擎宿主收尾（幂等）。
            if matches!(event, RunEvent::Exit | RunEvent::ExitRequested { .. }) {
                engine_client::shutdown();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn map_event_follows_frontend_contract() {
        // event 0: SYSTEM_LOG
        let log = map_event(json!({
            "event": 0,
            "locationInfo": "L1",
            "message": "15:44:45.721 Starting lwIP ...\n"
        }));
        assert_eq!(log["kind"], "log");
        assert_eq!(log["message"], "15:44:45.721 Starting lwIP ...\n");
        assert_eq!(log["locationInfo"], "L1");

        // event 2 / 3
        assert_eq!(
            map_event(json!({ "event": 2 })),
            json!({ "kind": "download-start" })
        );
        assert_eq!(
            map_event(json!({ "event": 3 })),
            json!({ "kind": "download-stop" })
        );

        // event 4: GET_TRAININGS
        let trainings = map_event(json!({
            "event": 4,
            "trainings": [{ "locationInfo": "Port_#0003.Hub_#0006", "order": 1 }]
        }));
        assert_eq!(trainings["kind"], "trainings");
        assert_eq!(trainings["trainings"].as_array().map(Vec::len), Some(1));

        // event 5: DEVICE_NEW，progress 固定为 0
        let device_new = map_event(json!({
            "event": 5,
            "path": "COM3",
            "order": 1,
            "status": "ONLINE",
            "enabled": false,
            "locationInfo": "Port_#0003.Hub_#0006"
        }));
        assert_eq!(device_new["kind"], "device-new");
        assert_eq!(device_new["device"]["path"], "COM3");
        assert_eq!(device_new["device"]["order"], json!(1));
        assert_eq!(device_new["device"]["status"], "ONLINE");
        assert_eq!(device_new["device"]["enabled"], json!(false));
        assert_eq!(device_new["device"]["progress"], json!(0));
        assert_eq!(device_new["device"]["locationInfo"], "Port_#0003.Hub_#0006");

        // event 6: DEVICE_CHANGE，progress 原样透传
        let device_change = map_event(json!({
            "event": 6,
            "path": "COM3",
            "order": 1,
            "status": "RUNNING",
            "enabled": true,
            "progress": 123456,
            "locationInfo": "Port_#0003.Hub_#0006"
        }));
        assert_eq!(device_change["kind"], "device-change");
        assert_eq!(device_change["device"]["progress"], json!(123456));
        assert_eq!(device_change["device"]["enabled"], json!(true));

        // 字段缺省时使用安全默认值
        let minimal_change = map_event(json!({ "event": 6 }));
        assert_eq!(minimal_change["device"]["path"], "");
        assert_eq!(minimal_change["device"]["order"], json!(0));
        assert_eq!(minimal_change["device"]["status"], "");
        assert_eq!(minimal_change["device"]["enabled"], json!(false));
        assert_eq!(minimal_change["device"]["progress"], json!(0));

        // event 1（DOWNLOAD_INIT，预览走 open_package）与其它事件 → unknown
        let init = map_event(json!({
            "event": 1,
            "commands": [],
            "partitions": []
        }));
        assert_eq!(init["kind"], "unknown");
        assert_eq!(init["event"], json!(1));
        assert_eq!(init["data"]["commands"], json!([]));
    }
}

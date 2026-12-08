//! 独立引擎宿主进程。
//!
//! 用法：`gb05-forge.exe --engine-host`（由主程序通过 stdin/stdout 管道启动）。
//!
//! 为什么需要单独进程：ASR `aboot.dll` 在 WebView2/Tauri 进程内调用
//! `aboot_engine_init()` 后，其内部工作线程会触发 STATUS_ACCESS_VIOLATION
//! （实测；独立 GUI/控制台进程内则稳定）。把厂商引擎隔离到本宿主进程后，
//! 主窗口（WebView2）与引擎互不影响，引擎崩溃也不会带走 UI。
//!
//! 协议（JSON Lines）：
//! - 启动成功后输出：`{"type":"ready","ok":true,"dllPath":"..."}`，
//!   失败输出 `{"type":"ready","ok":false,"error":"..."}` 后退出。
//! - 事件：`{"type":"event","data":<引擎原始回调 JSON>}`
//! - 请求：stdin 每行 `{"id":<u64>,"cmd":"<name>",...}`
//! - 响应：`{"type":"response","id":<u64>,"ok":true,"data":...}`
//!   或 `{"type":"response","id":<u64>,"ok":false,"error":"..."}`

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::engine::{self, StartOptions};

/// stdout 写入互斥锁：引擎回调线程与命令线程都会写。
static OUT_LOCK: Mutex<()> = Mutex::new(());

fn send(value: Value) {
    let Ok(line) = serde_json::to_string(&value) else {
        return;
    };
    let _guard = OUT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn resolve_engine_dll() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("GB05_ABOOT_DLL") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    engine::resolve_dll_path(None)
}

/// 宿主进程主循环。返回进程退出码。
pub fn run() -> i32 {
    let Some(dll_path) = resolve_engine_dll() else {
        send(json!({
            "type": "ready",
            "ok": false,
            "error": "未找到 aboot.dll（宿主进程）"
        }));
        return 1;
    };

    if let Err(err) = engine::load(&dll_path) {
        send(json!({ "type": "ready", "ok": false, "error": err }));
        return 1;
    }
    let dll_path_text = dll_path.display().to_string();

    // 引擎事件 → stdout（回调线程触发，必须行缓冲写入）。
    engine::set_listener(Arc::new(move |value: Value| {
        send(json!({ "type": "event", "data": value }));
    }));

    send(json!({
        "type": "ready",
        "ok": true,
        "dllPath": dll_path_text
    }));
    eprintln!("[engine-host] 已启动，等待主进程命令");

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(command) = serde_json::from_str::<Value>(line) else {
            send(json!({ "type": "protocol-error", "error": "invalid json" }));
            continue;
        };
        let id = command.get("id").cloned().unwrap_or(Value::Null);
        let name = command.get("cmd").and_then(Value::as_str).unwrap_or("");

        let result: Result<Value, String> = match name {
            "status" => Ok(json!({ "loaded": true, "dllPath": dll_path_text })),
            "open_package" => {
                let path = command
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "open_package 缺少 path".to_string());
                path.and_then(engine::open_package).and_then(|preview| {
                    serde_json::to_value(preview)
                        .map_err(|err| format!("序列化固件包信息失败：{err}"))
                })
            }
            "start_download" => serde_json::from_value::<StartOptions>(
                command.get("options").cloned().unwrap_or(Value::Null),
            )
            .map_err(|err| format!("启动参数无效：{err}"))
            .and_then(engine::start_download)
            .map(|()| Value::Null),
            "stop_download" => engine::stop_download().map(|()| Value::Null),
            "enable_device" => {
                let path = command
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "enable_device 缺少 path".to_string());
                path.and_then(|path| engine::enable_device(path))
                    .map(|()| Value::Null)
            }
            "get_trainings" => engine::get_trainings().map(|()| Value::Null),
            "exit" => {
                send(json!({
                    "type": "response",
                    "id": id,
                    "ok": true,
                    "data": null
                }));
                engine::shutdown();
                return 0;
            }
            other => Err(format!("未知命令：{other}")),
        };

        match result {
            Ok(data) => send(json!({
                "type": "response",
                "id": id,
                "ok": true,
                "data": data
            })),
            Err(error) => send(json!({
                "type": "response",
                "id": id,
                "ok": false,
                "error": error
            })),
        }
    }

    // 父进程关闭 stdin 或退出 → 正常收尾。
    engine::shutdown();
    0
}

// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // 引擎宿主模式：由主进程以 `--engine-host` 启动，只做 aboot.dll 的
    // 进程内加载与 JSON Lines 协议通信，不创建任何窗口（见 engine_host）。
    if std::env::args().any(|arg| arg == "--engine-host") {
        std::process::exit(gb05_forge_lib::engine_host::run());
    }
    gb05_forge_lib::run()
}

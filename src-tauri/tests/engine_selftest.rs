//! aboot 引擎集成自测（需要真实 DLL 与固件包，默认 ignored）。
//!
//! 运行：
//! ```powershell
//! cd src-tauri
//! $env:ABOOT_DLL="D:\hardware_dev_app\gb05-forge\src-tauri\resources\aboot.dll"
//! $env:ABOOT_PKG="D:\hardware_dev_app\gb05-forge\.probe\test_pkg.zip"
//! cargo test --test engine_selftest -- --ignored --nocapture
//! ```
//!
//! 测试进程结束时必须 shutdown 引擎，否则 DLL 内部线程可能挂住进程。

use std::env;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gb05_forge_lib::engine::{self, StartOptions};
use serde_json::Value;

#[test]
#[ignore = "需要真实 aboot.dll 与固件包，按文件头注释设置 ABOOT_DLL / ABOOT_PKG 后手动运行"]
fn engine_selftest() {
    // 看门狗：DLL 线程异常挂住进程时强制失败退出，避免 cargo test 无限等待。
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(120));
        eprintln!("[selftest] 看门狗超时（120s），强制退出");
        std::process::exit(2);
    });

    let dll_path = env::var("ABOOT_DLL").expect("必须设置环境变量 ABOOT_DLL（aboot.dll 绝对路径）");
    let package_path =
        env::var("ABOOT_PKG").expect("必须设置环境变量 ABOOT_PKG（.zip 固件包绝对路径）");
    assert!(
        Path::new(&dll_path).is_file(),
        "ABOOT_DLL 指向的文件不存在：{dll_path}"
    );
    assert!(
        Path::new(&package_path).is_file(),
        "ABOOT_PKG 指向的文件不存在：{package_path}"
    );

    // 收集引擎原始事件。
    let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let events_for_listener = Arc::clone(&events);

    engine::load(Path::new(&dll_path)).expect("加载 aboot.dll 失败");
    assert!(engine::status().loaded, "engine_status.loaded 应为 true");

    engine::set_listener(Arc::new(move |value: Value| {
        events_for_listener
            .lock()
            .expect("事件收集锁被污染")
            .push(value);
    }));

    // ---- 1. 固件包解析 ----------------------------------------------------
    let preview = engine::open_package(&package_path).expect("解析固件包失败");
    let command_count = preview
        .commands
        .as_array()
        .map(|commands| commands.len())
        .unwrap_or(0);
    let partition_count = preview
        .partitions
        .as_array()
        .map(|partitions| partitions.len())
        .unwrap_or(0);

    println!(
        "[selftest] preview: name={} size={} product={} version={} bootrom={} commands={} partitions={}",
        preview.name,
        preview.size_bytes,
        preview.product,
        preview.version,
        preview.bootrom_version,
        command_count,
        partition_count
    );

    assert_eq!(preview.path, package_path, "preview.path 应等于传入路径");
    assert!(
        command_count >= 20,
        "commands 数量应 >= 20，实际 {command_count}"
    );
    assert!(
        partition_count >= 10,
        "partitions 数量应 >= 10，实际 {partition_count}"
    );
    assert!(
        !preview.product.is_empty(),
        "未能从 require 命令提取 product"
    );
    assert!(
        !preview.version.is_empty(),
        "未能从 require 命令提取 version"
    );
    assert!(
        preview.size_bytes > 0,
        "sizeBytes 应大于 0（实际 {}）",
        preview.size_bytes
    );

    // ---- 2. 启动烧录 ------------------------------------------------------
    let options = StartOptions {
        baud_rate: 115200,
        usb_only: true,
        usb_auto_enable: true,
        at_fallback: false,
        reboot: false,
        auto_boot: false,
        production_mode: false,
        enable_once: false,
        disabled_groups: vec![
            "4".to_string(),
            "5".to_string(),
            "6".to_string(),
            "7".to_string(),
        ],
    };
    engine::start_download(options).expect("启动烧录失败");

    // start 后 2 秒内应收到 event 2（DOWNLOAD_START）。
    let start_at = Instant::now();
    let mut got_download_start = false;
    while start_at.elapsed() < Duration::from_secs(2) {
        if events
            .lock()
            .expect("事件收集锁被污染")
            .iter()
            .any(|event| event.get("event").and_then(Value::as_i64) == Some(2))
        {
            got_download_start = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        got_download_start,
        "start 后 2 秒内未收到 DOWNLOAD_START（event 2）"
    );

    // ---- 3. 日志事件 ------------------------------------------------------
    let log_count = events
        .lock()
        .expect("事件收集锁被污染")
        .iter()
        .filter(|event| event.get("event").and_then(Value::as_i64) == Some(0))
        .count();
    assert!(log_count >= 1, "未收到任何 SYSTEM_LOG（event 0）");

    let total_events = events.lock().expect("事件收集锁被污染").len();
    println!(
        "[selftest] 事件统计：total={} logs={} download-start={}",
        total_events, log_count, got_download_start
    );

    // ---- 4. 停止 / 清理 ---------------------------------------------------
    engine::stop_download().expect("停止烧录失败");
    std::thread::sleep(Duration::from_millis(300));
    engine::shutdown();
    assert!(
        !engine::status().loaded,
        "shutdown 后 engine_status.loaded 应为 false"
    );

    println!("[selftest] 全部断言通过");
}

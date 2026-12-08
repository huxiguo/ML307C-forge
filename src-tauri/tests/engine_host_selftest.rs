//! 引擎宿主进程 + 客户端集成自测（需要真实 DLL 与固件包，默认 ignored）。
//!
//! 验证主进程使用的完整链路：`engine_client` → `--engine-host` 子进程 →
//! `aboot.dll`，包括状态、固件包解析、启动事件、停止与清理。
//!
//! 运行：
//! ```powershell
//! cd src-tauri
//! $env:ABOOT_DLL="D:\hardware_dev_app\gb05-forge\src-tauri\resources\aboot.dll"
//! $env:ABOOT_PKG="D:\hardware_dev_app\gb05-forge\.probe\test_pkg.zip"
//! cargo test --test engine_host_selftest -- --ignored --nocapture --test-threads=1
//! ```

use std::env;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gb05_forge_lib::engine::StartOptions;
use gb05_forge_lib::engine_client;
use serde_json::Value;

#[test]
#[ignore = "需要真实 aboot.dll、固件包与应用 exe，按文件头注释设置环境变量后手动运行"]
fn engine_host_client_selftest() {
    // 看门狗：宿主异常挂住时强制失败退出。
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(120));
        eprintln!("[host-selftest] 看门狗超时（120s），强制退出");
        std::process::exit(2);
    });

    let dll_path = env::var("ABOOT_DLL").expect("必须设置环境变量 ABOOT_DLL");
    let package_path = env::var("ABOOT_PKG").expect("必须设置环境变量 ABOOT_PKG");
    assert!(Path::new(&dll_path).is_file(), "ABOOT_DLL 文件不存在");
    assert!(Path::new(&package_path).is_file(), "ABOOT_PKG 文件不存在");

    // 集成测试进程本身不是 Tauri 应用；用构建出的应用 exe 作为宿主。
    let host_exe = option_env!("CARGO_BIN_EXE_gb05-forge")
        .expect("未找到 CARGO_BIN_EXE_gb05-forge（cargo test 应构建应用 bin）");

    let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let events_for_listener = Arc::clone(&events);
    engine_client::set_listener(Arc::new(move |value: Value| {
        events_for_listener
            .lock()
            .expect("事件收集锁被污染")
            .push(value);
    }));

    engine_client::start_with_host(Path::new(&dll_path), Some(Path::new(host_exe)))
        .expect("启动引擎宿主失败");
    let status = engine_client::status();
    assert!(status.loaded, "engine_client.loaded 应为 true");
    assert!(
        status
            .dll_path
            .as_deref()
            .is_some_and(|path| path.ends_with("aboot.dll")),
        "dllPath 应指向 aboot.dll，实际 {:?}",
        status.dll_path
    );

    // ---- 1. 固件包解析 ----------------------------------------------------
    let preview = engine_client::open_package(&package_path).expect("解析固件包失败");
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
        "[host-selftest] preview: name={} size={} product={} version={} bootrom={} commands={} partitions={}",
        preview.name,
        preview.size_bytes,
        preview.product,
        preview.version,
        preview.bootrom_version,
        command_count,
        partition_count
    );
    assert!(command_count >= 20, "commands 数量应 >= 20");
    assert!(partition_count >= 10, "partitions 数量应 >= 10");
    assert!(!preview.product.is_empty(), "product 不应为空");
    assert!(!preview.version.is_empty(), "version 不应为空");

    // ---- 2. 启动烧录：应通过宿主观测到 DOWNLOAD_START 事件 ---------------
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
    engine_client::start_download(&options).expect("启动烧录失败");

    let start_at = Instant::now();
    let mut got_download_start = false;
    while start_at.elapsed() < Duration::from_secs(3) {
        if events
            .lock()
            .expect("事件收集锁被污染")
            .iter()
            .any(|event| event.get("event").and_then(Value::as_i64) == Some(2))
        {
            got_download_start = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        got_download_start,
        "未通过宿主观测到 DOWNLOAD_START（event 2）"
    );
    let log_count = events
        .lock()
        .expect("事件收集锁被污染")
        .iter()
        .filter(|event| event.get("event").and_then(Value::as_i64) == Some(0))
        .count();
    assert!(log_count >= 1, "未通过宿主观测到 SYSTEM_LOG（event 0）");
    println!("[host-selftest] 事件统计：logs={log_count} download-start={got_download_start}");

    // ---- 3. 停止 / 清理 ---------------------------------------------------
    engine_client::stop_download().expect("停止烧录失败");
    engine_client::shutdown();
    let final_status = engine_client::status();
    assert!(!final_status.loaded, "shutdown 后 loaded 应为 false");
    assert!(
        final_status.error.is_none(),
        "正常 shutdown 不应产生错误：{:?}",
        final_status.error
    );

    println!("[host-selftest] 全部断言通过");
}

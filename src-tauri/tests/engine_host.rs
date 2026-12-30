//! Integration test for the engine host process + client JSON Lines plumbing.
//!
//! The native engine normally runs inside `gb05-forge.exe --engine-host`; this
//! test starts that real binary (no DLL, no hardware), exercises package
//! parsing, download start/stop and trainings events through
//! `engine_client`, and checks the ready/status handshake.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gb05_forge_lib::engine::StartOptions;
use gb05_forge_lib::engine_client;
use serde_json::{Value, json};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempZip {
    path: PathBuf,
}

impl Drop for TempZip {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn build_package() -> TempZip {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "gb05-engine-host-{}-{counter}.zip",
        std::process::id()
    ));
    let file = File::create(&path).expect("create temp zip");
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let commands = json!([
        { "command": "require", "group": "0", "name": "product", "value": "arom|arom-tiny" },
        { "command": "progress", "group": "0", "name": "weight", "value": 100 },
        { "command": "flash", "group": "1", "partition": "bootloader", "image": "bootloader.ubi", "weight": 100 }
    ]);
    let commands_text = commands.to_string();
    let entries: Vec<(&str, &[u8])> = vec![
        ("download.json", commands_text.as_bytes()),
        ("partition.bin", include_bytes!("fixtures/partition.bin")),
        ("bootloader.ubi", include_bytes!("fixtures/sparse/bootloader.ubi")),
    ];
    for (name, data) in entries {
        writer.start_file(name, options).expect("start zip entry");
        writer.write_all(data).expect("write zip entry");
    }
    writer.finish().expect("finish zip");
    TempZip { path }
}

fn host_exe() -> Option<PathBuf> {
    if let Some(path) = option_env!("CARGO_BIN_EXE_gb05-forge") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    // Fallback for environments where cargo did not build the bin target.
    let candidate = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("debug")
        .join("gb05-forge.exe");
    candidate.is_file().then_some(candidate)
}

fn wait_for_event(
    events: &Arc<Mutex<Vec<Value>>>,
    kind: i64,
    timeout: Duration,
) -> Option<Value> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(found) = events
            .lock()
            .unwrap()
            .iter()
            .find(|event| event.get("event").and_then(Value::as_i64) == Some(kind))
            .cloned()
        {
            return Some(found);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn engine_host_roundtrip_through_client() {
    let Some(exe) = host_exe() else {
        eprintln!("skipping: gb05-forge host executable not built");
        return;
    };
    let package = build_package();

    let collected: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let collected_for_listener = collected.clone();
    engine_client::set_listener(Arc::new(move |value: Value| {
        collected_for_listener.lock().unwrap().push(value);
    }));
    engine_client::set_exit_listener(Arc::new(|| {
        eprintln!("[engine-host-test] host process exited unexpectedly");
    }));

    let start_result = engine_client::start_with_host(Some(&exe));
    if let Err(err) = start_result {
        panic!("failed to start engine host {}: {err}", exe.display());
    }
    let status = engine_client::status();
    assert!(status.loaded, "engine_client status should be loaded: {status:?}");
    assert!(
        status
            .engine_path
            .as_deref()
            .is_some_and(|label| label.contains("Aboot")),
        "engine path label: {:?}",
        status.engine_path
    );
    assert!(status.error.is_none(), "engine error: {:?}", status.error);

    // ---- 1. package parse through the host -----------------------------
    let preview = engine_client::open_package(package.path.to_str().unwrap())
        .expect("open_package via host failed");
    assert_eq!(preview.product, "arom|arom-tiny");
    assert_eq!(preview.commands.as_array().map(Vec::len), Some(3));
    assert_eq!(preview.partitions.as_array().map(Vec::len), Some(27));
    {
        let events = collected.lock().unwrap();
        let logs: String = events
            .iter()
            .filter(|event| event.get("event").and_then(Value::as_i64) == Some(0))
            .filter_map(|event| event.get("message").and_then(Value::as_str))
            .collect();
        assert!(logs.contains("initializing aboot release package..."), "{logs}");
        assert!(logs.contains("initialized aboot release package successfully."), "{logs}");
    }

    // ---- 2. start / trainings / stop -----------------------------------
    let options = StartOptions {
        usb_auto_enable: false,
        ..StartOptions::default()
    };
    engine_client::start_download(&options).expect("start_download via host failed");
    assert!(
        wait_for_event(&collected, 2, Duration::from_secs(3)).is_some(),
        "missing DOWNLOAD_START event"
    );

    engine_client::get_trainings().expect("get_trainings via host failed");
    assert!(
        wait_for_event(&collected, 4, Duration::from_secs(3)).is_some(),
        "missing DOWNLOAD_GET_TRAININGS event"
    );

    engine_client::stop_download().expect("stop_download via host failed");
    assert!(
        wait_for_event(&collected, 3, Duration::from_secs(3)).is_some(),
        "missing DOWNLOAD_STOP event"
    );

    engine_client::shutdown();
    assert!(!engine_client::status().loaded);
    drop(package);
}

//! In-process tests for the native engine's public command surface:
//! `init` / `status` / `open_package` / `start_download` / `get_trainings` /
//! `enable_device` / `stop_download` / `shutdown` and its event stream.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gb05_forge_lib::engine::{self, StartOptions};
use gb05_forge_lib::events;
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
    build_package_with_crc(false)
}

fn build_bad_crc_package() -> TempZip {
    build_package_with_crc(true)
}

fn build_package_with_crc(corrupt_crc: bool) -> TempZip {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "gb05-native-engine-{}-{counter}.zip",
        std::process::id()
    ));
    let file = File::create(&path).expect("create temp zip");
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let commands = json!([
        { "command": "require", "group": "0", "name": "product", "value": "arom|arom-tiny" },
        { "command": "require", "group": "0", "name": "version", "value": "0.5" },
        { "command": "require", "group": "0", "name": "version-bootrom", "value": "2019.01.15" },
        { "command": "progress", "group": "0", "name": "weight", "value": 100 },
        { "command": "call", "group": "0", "image": "fwcerts.bin" },
        { "command": "partition", "group": "0", "image": "partition.bin" },
        { "command": "flash", "group": "1", "partition": "bootloader", "image": "bootloader.ubi", "weight": 100 }
    ]);
    let commands_text = commands.to_string();
    let mut ptable = include_bytes!("fixtures/partition.bin").to_vec();
    if corrupt_crc {
        let last = ptable.len() - 1;
        ptable[last] ^= 0xFF;
    }
    let entries: Vec<(&str, &[u8])> = vec![
        ("download.json", commands_text.as_bytes()),
        ("partition.bin", &ptable),
        ("fwcerts.bin", include_bytes!("fixtures/sparse/fwcerts.bin")),
        ("bootloader.ubi", include_bytes!("fixtures/sparse/bootloader.ubi")),
    ];
    for (name, data) in entries {
        writer.start_file(name, options).expect("start zip entry");
        writer.write_all(data).expect("write zip entry");
    }
    writer.finish().expect("finish zip");
    TempZip { path }
}

fn event_type(event: &Value) -> Option<i64> {
    event.get("event").and_then(Value::as_i64)
}

fn wait_for_event(events: &Arc<Mutex<Vec<Value>>>, kind: i64, timeout: Duration) -> Option<Value> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(found) = events
            .lock()
            .unwrap()
            .iter()
            .find(|event| event_type(event) == Some(kind))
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
fn native_engine_lifecycle_without_hardware() {
    let package = build_package();

    let collected: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let collected_for_listener = collected.clone();
    events::set_listener(Arc::new(move |value: Value| {
        collected_for_listener.lock().unwrap().push(value);
    }));

    // ---- init / status -------------------------------------------------
    engine::init().expect("engine init");
    let status = engine::status();
    assert!(status.loaded);
    assert!(
        status
            .engine_path
            .as_deref()
            .is_some_and(|label| label.contains("Aboot")),
        "engine path label: {:?}",
        status.engine_path
    );
    assert!(status.error.is_none());

    // ---- open_package --------------------------------------------------
    let preview = engine::open_package(package.path.to_str().unwrap()).expect("open package");
    assert_eq!(preview.product, "arom|arom-tiny");
    assert_eq!(preview.version, "0.5");
    assert_eq!(preview.bootrom_version, "2019.01.15");
    assert_eq!(preview.commands.as_array().map(Vec::len), Some(7));
    assert_eq!(preview.partitions.as_array().map(Vec::len), Some(27));
    assert!(preview.name.ends_with(".zip"));
    assert!(preview.size_bytes > 0);
    // Every image command got its imageSize from the ZIP.
    let commands = preview.commands.as_array().unwrap();
    for command in commands {
        let kind = command.get("command").and_then(Value::as_str).unwrap_or("");
        if matches!(kind, "call" | "partition" | "flash") {
            assert!(
                command.get("imageSize").and_then(Value::as_u64).is_some(),
                "missing imageSize: {command}"
            );
            assert!(command.get("version-bootrom").is_some());
        }
    }

    {
        let events = collected.lock().unwrap();
        let logs: String = events
            .iter()
            .filter(|event| event_type(event) == Some(0))
            .filter_map(|event| event.get("message").and_then(Value::as_str))
            .collect();
        assert!(logs.contains("initializing aboot release package..."), "{logs}");
        assert!(logs.contains("initialized aboot release package successfully."), "{logs}");
    }

    // ---- start_download -------------------------------------------------
    let options = StartOptions {
        usb_auto_enable: false,
        ..StartOptions::default()
    };
    engine::start_download(options).expect("start download");
    assert!(wait_for_event(&collected, 2, Duration::from_secs(1)).is_some());
    {
        let events = collected.lock().unwrap();
        let logs: String = events
            .iter()
            .filter(|event| event_type(event) == Some(0))
            .filter_map(|event| event.get("message").and_then(Value::as_str))
            .collect();
        assert!(logs.contains("starting aboot download engine..."), "{logs}");
        assert!(logs.contains("download engine running in upgrade mode!"), "{logs}");
        assert!(logs.contains("aboot download engine started successfully."), "{logs}");
        assert!(logs.contains("getting serial devices list..."), "{logs}");
    }

    // Arbitrary COM ports are candidates, not devices. Give the watcher enough
    // time to reject non-ASR ports (or admit a real BootROM if one is present).
    std::thread::sleep(Duration::from_millis(1500));
    let discovered: Vec<Value> = collected
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event_type(event) == Some(5))
        .cloned()
        .collect();
    let has_device = !discovered.is_empty();
    for device_new in &discovered {
        assert!(device_new.get("path").and_then(Value::as_str).is_some());
        assert!(device_new.get("locationInfo").and_then(Value::as_str).is_some());
        assert_eq!(device_new.get("order").and_then(Value::as_u64), Some(0));
        assert_eq!(device_new.get("status").and_then(Value::as_str), Some("ONLINE"));
        assert_eq!(device_new.get("enabled").and_then(Value::as_bool), Some(false));
        assert_eq!(device_new.get("progress").and_then(Value::as_u64), Some(0));
        assert_eq!(device_new.get("triggered").and_then(Value::as_bool), Some(false));
    }

    // get_trainings always answers with event 4.
    engine::get_trainings().expect("get trainings");
    let trainings = wait_for_event(&collected, 4, Duration::from_secs(1))
        .expect("missing DOWNLOAD_GET_TRAININGS event");
    assert!(trainings.get("trainings").and_then(Value::as_array).is_some());

    // Enabling a nonexistent device reports a readable error.
    let err = engine::enable_device("COM_DOES_NOT_EXIST").unwrap_err();
    assert!(err.contains("未找到设备端口"), "{err}");

    // ---- stop_download --------------------------------------------------
    engine::stop_download().expect("stop download");
    assert!(wait_for_event(&collected, 3, Duration::from_secs(1)).is_some());
    if has_device {
        // The discovered device gets an OFFLINE change event.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let offline = collected.lock().unwrap().iter().any(|event| {
                event_type(event) == Some(6)
                    && event.get("status").and_then(Value::as_str) == Some("OFFLINE")
            });
            if offline || Instant::now() >= deadline {
                assert!(offline, "missing OFFLINE device-change on stop");
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    {
        let events = collected.lock().unwrap();
        let logs: String = events
            .iter()
            .filter(|event| event_type(event) == Some(0))
            .filter_map(|event| event.get("message").and_then(Value::as_str))
            .collect();
        assert!(logs.contains("stopping aboot download engine..."), "{logs}");
        assert!(logs.contains("received all devices closed message."), "{logs}");
        assert!(logs.contains("aboot download engine stopped successfully."), "{logs}");
    }

    // Starting again after a stop works, and stopping is idempotent.
    engine::start_download(StartOptions::default()).expect("restart download");
    engine::stop_download().expect("second stop");
    engine::stop_download().expect("idempotent stop");

    // A bad partition.bin CRC is forgiven with a warning (vendor engine ignores
    // the CRC entirely); the package still opens with all 27 partitions.
    let bad_crc_package = build_bad_crc_package();
    let bad_preview = engine::open_package(bad_crc_package.path.to_str().unwrap())
        .expect("CRC mismatch should fall back to vendor-compatible parsing");
    assert_eq!(bad_preview.partitions.as_array().map(Vec::len), Some(27));
    {
        let events = collected.lock().unwrap();
        let logs: String = events
            .iter()
            .filter(|event| event_type(event) == Some(0))
            .filter_map(|event| event.get("message").and_then(Value::as_str))
            .collect();
        assert!(
            logs.contains("WARN: partition.bin CRC32 mismatch"),
            "expected CRC warning in logs:\n{logs}"
        );
    }
    drop(bad_crc_package);

    // ---- shutdown -------------------------------------------------------
    engine::shutdown();
    let status = engine::status();
    assert!(!status.loaded);
    events::clear_listener();
    drop(package);
}

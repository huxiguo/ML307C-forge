//! End-to-end native session test against an in-memory SMUX device.
//!
//! No real hardware is required: `MockSmuxDevice` performs the vendor preamble
//! + SMUX HELLO handshake and answers the fastboot-style command stream. The
//! test exercises the complete path used on a real device:
//!
//! package parse → plan filtering → preamble/SMUX handshake → `require` /
//! `progress` / `call` / `partition` / `flash` (sparse chunking + ubi erase) /
//! `erase` / `complete` / `reboot` → progress + SUCCEEDED event.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gb05_forge_lib::engine::StartOptions;
use gb05_forge_lib::events::{self, DeviceView};
use gb05_forge_lib::identity::{DeviceIdConfig, IdSegment, IdentityAllocator};
use gb05_forge_lib::package;
use gb05_forge_lib::serial::{memory_pair, TransportError, TransportIo};
use gb05_forge_lib::session::{run_session, SessionParams};
use gb05_forge_lib::smux::{Frame, MockDeviceConfig, MockSmuxDevice};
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

/// Test transport that models the device-side effect of a raw AT reset:
/// after the unframed command is written, the USB CDC port disappears.
struct AtResetTransport {
    inner: Box<dyn TransportIo>,
    raw_writes: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl TransportIo for AtResetTransport {
    fn read(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, TransportError> {
        self.inner.read(buf, timeout)
    }

    fn write_all(&self, data: &[u8]) -> Result<(), TransportError> {
        if data == b"AT+RESET\r\n" {
            self.raw_writes.lock().unwrap().push(data.to_vec());
            self.inner.shutdown();
            return Ok(());
        }
        self.inner.write_all(data)
    }

    fn flush(&self) -> Result<(), TransportError> {
        self.inner.flush()
    }

    fn shutdown(&self) {
        self.inner.shutdown();
    }

    fn clone_box(&self) -> Box<dyn TransportIo> {
        Box::new(Self {
            inner: self.inner.clone_box(),
            raw_writes: self.raw_writes.clone(),
        })
    }
}

fn temp_path() -> TempZip {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "gb05-flash-session-{}-{counter}.zip",
        std::process::id()
    ));
    TempZip { path }
}

/// Deterministic pseudo-random payload so most 4096-byte blocks are RAW; the
/// second half is zero so FILL blocks and DONT_CARE holes are exercised too.
fn cp_image() -> Vec<u8> {
    let mut data = vec![0u8; 200_000];
    for (index, byte) in data.iter_mut().take(100_000).enumerate() {
        *byte = ((index * 37 + (index >> 8) * 11 + 7) % 251) as u8;
    }
    data
}

fn build_package() -> (TempZip, package::PackagePreview) {
    let tmp = temp_path();
    let file = File::create(&tmp.path).expect("create temp zip");
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    let commands = json!([
        { "command": "require", "group": "0", "name": "product", "value": "arom|arom-tiny" },
        { "command": "require", "group": "0", "name": "version", "value": "0.5" },
        { "command": "require", "group": "0", "name": "version-bootrom", "value": "2019.01.15" },
        { "command": "progress", "group": "0", "name": "weight", "value": 3000 },
        { "command": "call", "group": "0", "image": "fwcerts.bin" },
        { "command": "partition", "group": "0", "image": "partition.bin" },
        { "command": "flash", "group": "1", "partition": "bootloader", "image": "bootloader.ubi", "weight": 1000 },
        { "command": "flash", "group": "2", "partition": "cp", "image": "cp.bin", "weight": 1900 },
        { "command": "erase", "group": "3", "partition": "nvm", "weight": 0 },
        { "command": "erase", "group": "4", "partition": "fota_param", "weight": 100 }
    ]);
    let commands_text = commands.to_string();
    let entries: Vec<(String, &[u8])> = vec![
        ("download.json".to_string(), commands_text.as_bytes()),
        ("partition.bin".to_string(), include_bytes!("fixtures/partition.bin")),
        ("fwcerts.bin".to_string(), include_bytes!("fixtures/sparse/fwcerts.bin")),
        ("bootloader.ubi".to_string(), include_bytes!("fixtures/sparse/bootloader.ubi")),
        ("cp.bin".to_string(), &[]),
    ];
    let cp = cp_image();
    for (name, data) in entries {
        writer.start_file(&name, options).expect("start zip entry");
        if name == "cp.bin" {
            writer.write_all(&cp).expect("write cp image");
        } else {
            writer.write_all(data).expect("write image");
        }
    }
    writer.finish().expect("finish zip");

    let preview = package::open_package(tmp.path.to_str().unwrap()).expect("parse package");
    (tmp, preview)
}

#[derive(Debug, Default)]
struct DownloadRecord {
    requested: usize,
    received: usize,
    frames: usize,
    max_frame: usize,
}

#[derive(Debug, Default)]
struct DeviceState {
    commands: Vec<String>,
    downloads: Vec<DownloadRecord>,
    pending_download: Option<usize>,
    flash_counts: HashMap<String, usize>,
    erase_seen: Vec<String>,
    progress_commands: Vec<String>,
    completes: usize,
    unknown: Vec<String>,
}

impl DeviceState {
    fn begin_download(&mut self, size: usize) {
        self.downloads.push(DownloadRecord {
            requested: size,
            ..DownloadRecord::default()
        });
        self.pending_download = Some(size);
    }

    fn push_data(&mut self, frame_len: usize) -> bool {
        let Some(record) = self.downloads.last_mut() else {
            return false;
        };
        record.received += frame_len;
        record.frames += 1;
        record.max_frame = record.max_frame.max(frame_len);
        let complete = record.received >= record.requested;
        if complete {
            self.pending_download = None;
        }
        complete
    }
}

fn ok(text: &str) -> Vec<Frame> {
    vec![Frame::aboot_cmd(text)]
}

fn handle_command(state: &mut DeviceState, command: &str) -> Vec<Frame> {
    state.commands.push(command.to_string());
    match command {
        "getvar:version-bootrom" => ok("OKAY2019.01.15"),
        "getvar:version-boot2" => ok("OKAYAROM-TINY-BOOT2"),
        "getvar:platform" => ok("OKAYCRANE"),
        "getvar:product" => ok("OKAYarom"),
        "getvar:version" => ok("OKAY0.5"),
        "getvar:max-download-size" => ok("OKAY0x00010000"),
        "getvar:partition-type:bootloader" => ok("OKAYubi"),
        "getvar:partition-type:cp" => ok("OKAYraw"),
        "getvar:partition-type:nvm" => ok("OKAYraw"),
        "getvar:partition-type:fota_param" => ok("OKAYraw"),
        "getvar:partition-type:devcfg" => ok("OKAYraw"),
        "verify" => ok("OKAY"),
        "call" => ok("OKAY"),
        "partition" => ok("OKAY"),
        "complete" => {
            state.completes += 1;
            vec![
                Frame::aboot_cmd("INFOwaiting for background operations"),
                Frame::stdio("[INFO: Complete] all done"),
                Frame::aboot_cmd("PROG100"),
                Frame::aboot_cmd("OKAY"),
            ]
        }
        "go" => ok("OKAY"),
        other => {
            if let Some(hex) = other.strip_prefix("download:") {
                let size = usize::from_str_radix(hex, 16).unwrap_or(0);
                state.begin_download(size);
                return vec![Frame::aboot_cmd(&format!("DATA{size:08x}"))];
            }
            if let Some(rest) = other.strip_prefix("progress:") {
                state.progress_commands.push(rest.to_string());
                return ok("OKAY");
            }
            if let Some(partition) = other.strip_prefix("erase:") {
                state.erase_seen.push(partition.to_string());
                return ok("OKAY");
            }
            if let Some(partition) = other.strip_prefix("flash:") {
                let count = state.flash_counts.entry(partition.to_string()).or_insert(0);
                *count += 1;
                return vec![
                    Frame::aboot_cmd("INFO(flasher) writing sparse chunk scheduled in background"),
                    Frame::aboot_cmd("PROG50"),
                    Frame::aboot_cmd("OKAY"),
                ];
            }
            if let Some(name) = other.strip_prefix("getvar:") {
                state.unknown.push(format!("getvar:{name}"));
                return ok("FAILunknown variable");
            }
            state.unknown.push(other.to_string());
            ok("FAILunknown command")
        }
    }
}

fn device_responder(state: Arc<Mutex<DeviceState>>) -> impl Fn(&Frame) -> Vec<Frame> + Send + Sync {
    move |frame| {
        let mut state = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match frame.frame_type {
            gb05_forge_lib::smux::FrameType::AbootCmd => {
                let command = String::from_utf8_lossy(&frame.payload).to_string();
                handle_command(&mut state, &command)
            }
            gb05_forge_lib::smux::FrameType::AbootData => {
                if state.pending_download.is_none() {
                    state.unknown.push("<unexpected data>".to_string());
                    return ok("FAILunexpected data");
                }
                if state.push_data(frame.payload.len()) {
                    ok("OKAY")
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }
}

#[test]
fn full_session_against_simulated_device() {
    let (tmp, preview) = build_package();
    assert_eq!(preview.product, "arom|arom-tiny");
    assert_eq!(preview.version, "0.5");
    assert_eq!(preview.bootrom_version, "2019.01.15");

    let (client_port, device_port) = memory_pair();
    let raw_at_writes: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let raw_at_writes_for_opener = raw_at_writes.clone();
    let state = Arc::new(Mutex::new(DeviceState::default()));
    let config = MockDeviceConfig::default()
        .with_device_mtu(1024)
        .with_responder(device_responder(state.clone()));
    let mock = MockSmuxDevice::spawn(device_port, config);

    // Capture the engine event stream (logs + device-change events).
    let events_log: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let events_for_listener = events_log.clone();
    events::set_listener(Arc::new(move |value: Value| {
        events_for_listener.lock().unwrap().push(value);
    }));

    let device_view = Arc::new(Mutex::new(DeviceView {
        path: "COM_TEST".to_string(),
        order: 1,
        status: "CONNECTING".to_string(),
        enabled: true,
        progress: 0,
        location_info: "TEST-LOC".to_string(),
        triggered: true,
        ..DeviceView::default()
    }));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Inject the in-memory client endpoint as the session's serial port.
    let client_slot = Arc::new(Mutex::new(Some(client_port)));
    let opener = Arc::new(move |_path: &str, _baud: u32| {
        let port = client_slot
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| "test transport already consumed".to_string())?;
        Ok(Box::new(AtResetTransport {
            inner: Box::new(port),
            raw_writes: raw_at_writes_for_opener.clone(),
        }) as Box<dyn TransportIo>)
    });

    let options = StartOptions {
        reboot: true,
        ..StartOptions::default()
    };
    let session_device = device_view.clone();
    let identity = Arc::new(
        IdentityAllocator::new(DeviceIdConfig {
            prefix: "261203".to_string(),
            segments: vec![IdSegment {
                port: "COM_TEST".to_string(),
                start: 10,
                end: 20,
            }],
        })
        .unwrap(),
    );
    let params = SessionParams {
        path: "COM_TEST".to_string(),
        baud_rate: 115_200,
        location_info: "TEST-LOC".to_string(),
        package_path: tmp.path.to_string_lossy().to_string(),
        preview,
        options,
        identity: Some(identity),
        device: session_device,
        stop,
        transport_opener: Some(opener),
    };

    let handle = std::thread::spawn(move || run_session(params));
    // Wait for the session to finish; it should complete in well under a second.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !handle.is_finished() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(handle.is_finished(), "session did not finish within 20s");
    handle.join().expect("session thread panicked");
    mock.shutdown();

    let events = events_log.lock().unwrap();
    let logs: String = events
        .iter()
        .filter(|event| event.get("event").and_then(Value::as_i64) == Some(0))
        .filter_map(|event| event.get("message").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("");
    let device_changes: Vec<&Value> = events
        .iter()
        .filter(|event| event.get("event").and_then(Value::as_i64) == Some(6))
        .collect();

    // ---- logs ---------------------------------------------------------
    assert!(logs.contains("processing command [get bootrom info]"), "{logs}");
    assert!(logs.contains("Checking product"), "{logs}");
    assert!(logs.contains("processing command [progress weight 3000]"), "{logs}");
    assert!(logs.contains("setting total progress"), "{logs}");
    assert!(logs.contains("processing command [call fwcerts.bin]"), "{logs}");
    assert!(logs.contains("target reported max download size of 65536 bytes"), "{logs}");
    assert!(logs.contains("Sending 'fwcerts.bin' (1 KB)"), "{logs}");
    assert!(logs.contains("verifying"), "{logs}");
    assert!(logs.contains("calling"), "{logs}");
    assert!(logs.contains("processing command [partition partition.bin]"), "{logs}");
    assert!(logs.contains("setting partition"), "{logs}");
    assert!(logs.contains("Erasing 'bootloader'..."), "{logs}");
    assert!(logs.contains("Sending sparse 'bootloader' 1/"), "{logs}");
    assert!(logs.contains("Writing 'bootloader' 1/"), "{logs}");
    assert!(logs.contains("Sending sparse 'cp' 1/"), "{logs}");
    assert!(logs.contains("Erasing 'nvm'..."), "{logs}");
    assert!(logs.contains("processing command [erase fota_param]"), "{logs}");
    assert!(logs.contains("设备编号 261203000010"), "{logs}");
    assert!(
        logs.contains("processing command [flash devcfg __gb05_devcfg.bin]"),
        "{logs}"
    );
    assert!(logs.contains("waiting for all operations to complete"), "{logs}");
    assert!(logs.contains("Rebooting..."), "{logs}");
    assert!(logs.contains("sending raw AT command: AT+RESET"), "{logs}");
    assert!(
        logs.contains("AT+RESET completed: device disconnected (reboot observed)"),
        "{logs}"
    );
    assert!(logs.contains("all finished. total time:"), "{logs}");
    assert!(logs.contains("device <COM_TEST> is ready to be enabled manually"), "{logs}");
    assert!(logs.contains("#=> [INFO: Complete] all done"), "{logs}");
    assert!(logs.contains("(flasher) waiting for background operations"), "{logs}");
    assert!(!logs.contains("FAILED"), "unexpected failure log:\n{logs}");

    // ---- device state / events ---------------------------------------
    let final_view = device_view.lock().unwrap().clone();
    assert_eq!(final_view.status, "SUCCEEDED");
    assert_eq!(final_view.progress, 3000);
    assert!(final_view.enabled);

    let statuses: Vec<String> = device_changes
        .iter()
        .filter_map(|event| event.get("status").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    assert!(statuses.contains(&"RUNNING".to_string()), "{statuses:?}");
    assert!(statuses.contains(&"SUCCEEDED".to_string()), "{statuses:?}");
    let final_event = device_changes
        .iter()
        .rev()
        .find(|event| event.get("status").and_then(Value::as_str) == Some("SUCCEEDED"))
        .expect("SUCCEEDED event");
    assert_eq!(final_event.get("progress").and_then(Value::as_u64), Some(3000));

    // ---- command stream ----------------------------------------------
    let state = state.lock().unwrap();
    assert!(state.unknown.is_empty(), "unknown commands: {:?}", state.unknown);
    assert_eq!(state.completes, 1);
    assert_eq!(state.progress_commands, vec!["00000bb8".to_string()]);
    assert!(state.erase_seen.contains(&"bootloader".to_string()));
    assert!(state.erase_seen.contains(&"nvm".to_string()));
    assert!(state.erase_seen.contains(&"fota_param".to_string()));
    // `cp` is a raw partition: no erase before flash.
    assert!(!state.erase_seen.contains(&"cp".to_string()));
    let bootloader_chunks = *state.flash_counts.get("bootloader").expect("flash bootloader");
    let cp_chunks = *state.flash_counts.get("cp").expect("flash cp");
    assert_eq!(state.flash_counts.get("devcfg"), Some(&1));
    assert!(bootloader_chunks >= 2, "bootloader should be split: {bootloader_chunks}");
    assert!(cp_chunks >= 2, "cp should be split into several chunks: {cp_chunks}");

    // Every download request received exactly the requested amount of data,
    // and no SMUX data frame exceeded the negotiated 1024-byte MTU.
    let mut total_downloads = 0usize;
    for record in &state.downloads {
        assert_eq!(record.received, record.requested, "{record:?}");
        assert!(record.max_frame <= 1024, "frame larger than MTU: {record:?}");
        total_downloads += 1;
    }
    // call + partition + bootloader chunks + cp chunks
    assert_eq!(total_downloads, 1 + 1 + bootloader_chunks + cp_chunks + 1);

    // The call image (2036 B) and partition.bin (2188 B) are sent raw.
    let raw_sizes: Vec<usize> = state
        .downloads
        .iter()
        .map(|record| record.requested)
        .filter(|size| *size == 2036 || *size == 2188)
        .collect();
    assert_eq!(raw_sizes.len(), 2, "raw call/partition downloads missing: {raw_sizes:?}");

    // Required fastboot command ordering around the completion step.
    let complete_index = state
        .commands
        .iter()
        .position(|command| command == "complete")
        .expect("complete command");
    // The plan entry named `reboot` is synthetic. After `complete`, the real
    // reset path writes raw unframed AT bytes; it must not send either an
    // ABOOT `disconnect` or a fake fastboot `reboot` command.
    assert_eq!(complete_index + 1, state.commands.len());
    assert_eq!(state.commands.last().map(String::as_str), Some("complete"));
    assert!(!state.commands.iter().any(|command| command == "reboot"));
    assert!(!state.commands.iter().any(|command| command == "disconnect"));
    assert!(!state.commands.iter().any(|command| command == "go"));
    assert_eq!(
        raw_at_writes.lock().unwrap().as_slice(),
        [b"AT+RESET\r\n".to_vec()]
    );

    drop(state);
    drop(events);
    events::clear_listener();
}

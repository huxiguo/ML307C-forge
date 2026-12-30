//! Native GB05 Forge burn engine.
//!
//! This module replaces the vendor `aboot.dll` engine with a pure-Rust
//! implementation. It exposes the same event stream (raw callback JSON) and
//! the same command surface (`open_package`, `start_download`, `stop_download`,
//! `enable_device`, `get_trainings`) that `engine_host` / `engine_client` /
//! `lib.rs` use, so the UI contract is unchanged.
//!
//! Architecture:
//! * [`start_download`] parses the package, emits the engine start events and
//!   spawns a device watcher thread (`gb05-device-watcher`).
//! * The watcher polls serial ports (`serial::list_ports`), emits
//!   `DEVICE_NEW` / `DEVICE_CHANGE` events, auto-enables USB boot ports, and
//!   reaps finished session threads.
//! * Each enabled device runs in its own thread (`session::run_session`):
//!   open serial → preamble/SMUX handshake → execute the command list.
//! * All protocol details live in `fastboot.rs` / `link.rs` / `session.rs`;
//!   see `docs/protocol.md`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::events::{self, DeviceView};
use crate::identity::{DeviceIdConfig, IdentityAllocator};
use crate::package::{self, PackageOptions, PackagePreview};
use crate::serial::{self, PortInfo, SerialTransport, TransportIo};
use crate::session::{self, SessionParams};
use crate::smux::{SmuxConfig, SmuxConnection};

/// Default UART baud rate.
const DEFAULT_BAUD_RATE: u32 = 115_200;
/// Device discovery polling interval.
const WATCH_INTERVAL: Duration = Duration::from_millis(300);
/// A non-ASR USB/UART candidate must complete SMUX handshake within this time.
const PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
/// Do not repeatedly open an unidentified port on every watcher tick.
const PROBE_RETRY_INTERVAL: Duration = Duration::from_secs(5);
/// How long `stop_download` waits for session threads before detaching them.
const STOP_JOIN_TIMEOUT: Duration = Duration::from_secs(2);
/// Human-readable engine label surfaced through `engine_status`.
const ENGINE_LABEL: &str = "内置 Aboot 协议引擎（原生）";

// ---------------------------------------------------------------------------
// Public data structures (frontend contract)
// ---------------------------------------------------------------------------

/// Engine status for the `engine_status` command.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    pub loaded: bool,
    /// Display label for the built-in engine (previously the DLL path).
    pub engine_path: Option<String>,
    pub error: Option<String>,
}

/// `open_package` result (camelCase, matching the frontend contract).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageOpenResult {
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
    pub product: String,
    pub version: String,
    pub bootrom_version: String,
    /// Enriched `download.json` commands (same shape as the vendor engine's
    /// DOWNLOAD_INIT `commands`).
    pub commands: Value,
    /// Partition table entries (same shape as DOWNLOAD_INIT `partitions`).
    pub partitions: Value,
}

impl From<&PackagePreview> for PackageOpenResult {
    fn from(preview: &PackagePreview) -> Self {
        Self {
            path: preview.path.clone(),
            name: preview.name.clone(),
            size_bytes: preview.size_bytes,
            product: preview.product.clone(),
            version: preview.version.clone(),
            bootrom_version: preview.bootrom_version.clone(),
            commands: Value::Array(preview.commands.clone()),
            partitions: serde_json::to_value(&preview.partitions).unwrap_or_else(|_| json!([])),
        }
    }
}

/// `start_download` options (camelCase, matching the frontend contract).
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
    /// 生产编号配置。缺省仅用于旧测试/无编号场景；正常界面每次都会传入。
    #[serde(default)]
    pub device_id: Option<DeviceIdConfig>,
}

fn default_baud_rate() -> u32 {
    DEFAULT_BAUD_RATE
}

impl Default for StartOptions {
    fn default() -> Self {
        Self {
            baud_rate: DEFAULT_BAUD_RATE,
            usb_only: false,
            usb_auto_enable: false,
            at_fallback: false,
            reboot: false,
            auto_boot: false,
            production_mode: false,
            enable_once: false,
            disabled_groups: Vec::new(),
            device_id: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Engine state
// ---------------------------------------------------------------------------

struct DeviceEntry {
    view: Arc<Mutex<DeviceView>>,
    location_info: String,
    is_at: bool,
    is_usb: bool,
    session_active: bool,
}

struct SessionSlot {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

struct EngineInner {
    loaded: bool,
    engine_path: Option<String>,
    error: Option<String>,
    package_path: Option<String>,
    preview: Option<PackagePreview>,
    options: Option<StartOptions>,
    identity: Option<Arc<IdentityAllocator>>,
    identity_config: Option<DeviceIdConfig>,
    running: bool,
    generation: u64,
    next_order: u32,
    devices: HashMap<String, DeviceEntry>,
    sessions: HashMap<String, SessionSlot>,
    /// Location ids already enabled in this run (for `enableOnce`).
    attempted: HashSet<String>,
    /// When an AT-fallback command was sent, auto-enable the next boot port
    /// that appears until this deadline even if `usbAutoEnable` is off.
    at_fallback_pending_until: Option<Instant>,
    watcher_stop: Option<Arc<AtomicBool>>,
    watcher_handle: Option<JoinHandle<()>>,
}

impl EngineInner {
    fn new() -> Self {
        Self {
            loaded: false,
            engine_path: None,
            error: None,
            package_path: None,
            preview: None,
            options: None,
            identity: None,
            identity_config: None,
            running: false,
            generation: 0,
            next_order: 1,
            devices: HashMap::new(),
            sessions: HashMap::new(),
            attempted: HashSet::new(),
            at_fallback_pending_until: None,
            watcher_stop: None,
            watcher_handle: None,
        }
    }
}

static STATE: OnceLock<Mutex<EngineInner>> = OnceLock::new();

fn state() -> &'static Mutex<EngineInner> {
    STATE.get_or_init(|| Mutex::new(EngineInner::new()))
}

fn lock_state() -> MutexGuard<'static, EngineInner> {
    state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_view(view: &Arc<Mutex<DeviceView>>) -> MutexGuard<'_, DeviceView> {
    view.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn global_log(message: impl Into<String>) {
    events::log("", message);
}

/// Parse a package the way the vendor engine does: the native parser verifies
/// the `partition.bin` CRC32 by default, but the vendor engine ignores it. On
/// a CRC mismatch we log a warning and retry leniently instead of rejecting a
/// package the reference tool would accept.
fn parse_package_for_engine(path: &str) -> Result<PackagePreview, String> {
    match package::open_package(path) {
        Ok(preview) => Ok(preview),
        Err(err) if err.contains("CRC32 校验失败") => {
            global_log(
                "WARN: partition.bin CRC32 mismatch; continuing in vendor-compatible mode",
            );
            package::open_package_with_options(
                path,
                PackageOptions {
                    verify_ptable_crc: false,
                },
            )
        }
        Err(err) => Err(err),
    }
}

fn device_log(location: &str, path: &str, message: impl AsRef<str>) {
    events::log(location, format!("<{path}> {}", message.as_ref()));
}

fn view_snapshot(view: &Arc<Mutex<DeviceView>>) -> DeviceView {
    lock_view(view).clone()
}

// ---------------------------------------------------------------------------
// Port classification
// ---------------------------------------------------------------------------

/// Stable identity for a physical port: USB location (e.g.
/// `Port_#0003.Hub_#0006`) > USB serial number > port name. This is what the
/// UI uses as its device id and what `get_trainings` reports.
fn device_location(port: &PortInfo) -> String {
    if let Some(location) = &port.location_info {
        let trimmed = location.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("Unknown location") {
            return trimmed.to_string();
        }
    }
    if let Some(serial) = &port.serial_number {
        let trimmed = serial.trim();
        if !trimmed.is_empty() {
            return format!("SN:{trimmed}");
        }
    }
    port.path.clone()
}

fn port_text(port: &PortInfo) -> String {
    format!(
        "{} {} {}",
        port.product.clone().unwrap_or_default(),
        port.manufacturer.clone().unwrap_or_default(),
        port.path
    )
    .to_ascii_lowercase()
}

/// Whether a port looks like an ASR download-mode (BootROM) USB port.
fn is_boot_port(port: &PortInfo) -> bool {
    if !port.is_usb {
        return false;
    }
    let text = port_text(port);
    if text.contains("arom") || text.contains("serial download") || text.contains("boot port") {
        return true;
    }
    let vendor = port.vendor_id.unwrap_or(0);
    let product = port.product_id.unwrap_or(0);
    vendor == 0x2ECC && matches!(product, 0x3004 | 0x3017)
}

/// Whether a port looks like an ASR device's normal (AT / running firmware)
/// USB serial port that can be asked to reboot into download mode.
fn is_at_port(port: &PortInfo) -> bool {
    if !port.is_usb || is_boot_port(port) {
        return false;
    }
    let vendor = port.vendor_id.unwrap_or(0);
    matches!(vendor, 0x2ECC | 0x2C7C | 0x1E0E)
}

/// The vendor hot-plug logic only triggers AT fallback automatically when the
/// port description contains `"AT"` (e.g. an `AT Port` interface). Manual
/// enable still works for any non-boot ASR serial port when `atFallback` is on.
fn has_at_description(port: &PortInfo) -> bool {
    port.product
        .as_deref()
        .map(|text| text.to_ascii_uppercase().contains("AT"))
        .unwrap_or(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PortAdmission {
    /// Identified as an ASR Download Mode (BootROM) endpoint.
    Boot,
    /// ASR running-mode endpoint, exposed only when AT fallback is enabled.
    AtFallback,
    /// No identifying metadata: must prove ASR protocol compatibility.
    Probe,
    /// Enumerated by the OS but not eligible as a flashing device.
    Ignore,
}

fn port_admission(port: &PortInfo, options: &StartOptions) -> PortAdmission {
    if is_boot_port(port) {
        return PortAdmission::Boot;
    }
    if is_at_port(port) {
        return if options.at_fallback {
            PortAdmission::AtFallback
        } else {
            PortAdmission::Ignore
        };
    }
    if options.usb_only {
        PortAdmission::Ignore
    } else {
        PortAdmission::Probe
    }
}

/// Probe an otherwise unidentified USB/UART bridge with the real ASR SMUX
/// handshake. Only a completed preamble + HELLO exchange admits it as a device.
fn probe_asr_protocol(path: &str, baud_rate: u32) -> bool {
    let Ok(connection) = SmuxConnection::open_serial(path, baud_rate, SmuxConfig::default()) else {
        return false;
    };
    let compatible = connection.wait_ready(PROBE_TIMEOUT).is_ok();
    connection.disconnect();
    compatible
}

fn make_view(port: &PortInfo) -> DeviceView {
    let display_name = port
        .product
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| format!("串口 {}", port.path));
    DeviceView {
        path: port.path.clone(),
        order: 0,
        status: "ONLINE".to_string(),
        enabled: false,
        progress: 0,
        location_info: device_location(port),
        triggered: false,
        vendor_id: port.vendor_id.unwrap_or(0),
        product_id: port.product_id.unwrap_or(0),
        display_name,
        description: port
            .product
            .clone()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| "No description".to_string()),
    }
}

// ---------------------------------------------------------------------------
// Public engine API (used by engine_host)
// ---------------------------------------------------------------------------

/// Initialize the built-in engine. Idempotent.
pub fn init() -> Result<(), String> {
    let mut inner = lock_state();
    inner.loaded = true;
    inner.engine_path = Some(ENGINE_LABEL.to_string());
    inner.error = None;
    Ok(())
}

/// Install the callback that receives raw event JSON (engine host stdout).
pub fn set_listener(listener: events::Listener) {
    events::set_listener(listener);
}

/// Record an initialization error for `engine_status`.
pub fn record_load_error(message: impl Into<String>) {
    let message = message.into();
    eprintln!("[gb05-engine] {message}");
    let mut inner = lock_state();
    inner.loaded = false;
    inner.error = Some(message);
}

/// Current engine status.
pub fn status() -> EngineStatus {
    let inner = lock_state();
    EngineStatus {
        loaded: inner.loaded,
        engine_path: inner.engine_path.clone(),
        error: inner.error.clone(),
    }
}

/// Parse a firmware package and remember it for the next `start_download`.
///
/// Logs the same initialize/extract lines the vendor engine emitted.
pub fn open_package(path: &str) -> Result<PackageOpenResult, String> {
    let package_path = path.trim().to_string();
    if package_path.is_empty() {
        return Err("请选择固件包后再打开".to_string());
    }
    if lock_state().running {
        stop_download().map_err(|err| format!("停止当前烧录失败：{err}"))?;
    }

    global_log("initializing aboot release package...");
    global_log("extracting download.json...");
    global_log("extracting partition.bin...");
    let preview = match parse_package_for_engine(&package_path) {
        Ok(preview) => preview,
        Err(err) => {
            global_log(format!(
                "Failed to parse download.json configuration: {err}"
            ));
            return Err(err);
        }
    };
    global_log("initialized aboot release package successfully.");

    let result = PackageOpenResult::from(&preview);
    {
        let mut inner = lock_state();
        inner.package_path = Some(package_path);
        inner.preview = Some(preview);
    }
    Ok(result)
}

/// Start listening for devices and flashing them as they are enabled.
pub fn start_download(options: StartOptions) -> Result<(), String> {
    if !lock_state().loaded {
        return Err("烧录引擎未初始化".to_string());
    }
    let package_path = lock_state()
        .package_path
        .clone()
        .ok_or_else(|| "请先选择固件包".to_string())?;
    if lock_state().running {
        stop_download()?;
    }

    let preview = match parse_package_for_engine(&package_path) {
        Ok(preview) => preview,
        Err(err) => {
            global_log(format!(
                "Failed to parse download.json configuration: {err}"
            ));
            return Err(err);
        }
    };

    // 编号计数属于“软件这次运行”，不属于单次烧录任务：配置不变时跨多次
    // 点击开始继续递增；操作员修改号段配置时重新从新号段起点开始。
    let identity = if let Some(config) = options.device_id.clone() {
        let current = {
            let inner = lock_state();
            if inner.identity_config.as_ref() == Some(&config) {
                inner.identity.clone()
            } else {
                None
            }
        };
        Some(match current {
            Some(existing) => existing,
            None => Arc::new(IdentityAllocator::new(config.clone())?),
        })
    } else {
        None
    };
    if identity.is_some() {
        let Some(devcfg) = preview
            .partitions
            .iter()
            .find(|partition| partition.name == crate::identity::PARTITION_NAME)
        else {
            return Err(
                "固件包分区表没有 devcfg，无法写入设备编号；请使用新版固件包".to_string(),
            );
        };
        if devcfg.r#type != "raw"
            || devcfg.size as usize != crate::identity::PARTITION_SIZE
            || devcfg.vstart != 0x8035_6000
        {
            return Err(format!(
                "固件包的 devcfg 分区不匹配：需要 raw / 4096 字节 / 0x80356000，实际 {}/{}/0x{:08X}",
                devcfg.r#type, devcfg.size, devcfg.vstart
            ));
        }
    }

    let generation = {
        let mut inner = lock_state();
        if inner.running {
            return Err("烧录引擎已在运行".to_string());
        }
        inner.generation = inner.generation.wrapping_add(1);
        inner.running = true;
        inner.next_order = 1;
        inner.devices.clear();
        inner.sessions.clear();
        inner.attempted.clear();
        inner.at_fallback_pending_until = None;
        inner.preview = Some(preview);
        inner.options = Some(options.clone());
        inner.identity = identity.clone();
        inner.identity_config = options.device_id.clone();
        inner.watcher_stop = None;
        inner.watcher_handle = None;
        inner.generation
    };

    global_log("starting aboot download engine...");
    global_log("extracting download.json...");
    global_log("extracting partition.bin...");
    if options.production_mode {
        global_log("download engine running in production mode!");
    } else {
        global_log("download engine running in upgrade mode!");
    }
    events::download_start();
    global_log("aboot download engine started successfully.");
    global_log("getting serial devices list...");

    let stop = Arc::new(AtomicBool::new(false));
    let watcher_stop = stop.clone();
    let handle = match thread::Builder::new()
        .name("gb05-device-watcher".to_string())
        .spawn(move || watcher_loop(watcher_stop, generation))
    {
        Ok(handle) => handle,
        Err(err) => {
            let mut inner = lock_state();
            inner.running = false;
            inner.options = None;
            inner.watcher_stop = None;
            inner.watcher_handle = None;
            return Err(format!("启动设备监听线程失败：{err}"));
        }
    };
    {
        let mut inner = lock_state();
        inner.watcher_stop = Some(stop);
        inner.watcher_handle = Some(handle);
    }
    Ok(())
}

/// Stop the watcher and every active device session (idempotent).
pub fn stop_download() -> Result<(), String> {
    let (watcher_stop, watcher_handle, sessions, devices) = {
        let mut inner = lock_state();
        let idle = !inner.running
            && inner.watcher_handle.is_none()
            && inner.sessions.is_empty()
            && inner.devices.is_empty();
        if idle {
            return Ok(());
        }
        inner.running = false;
        inner.generation = inner.generation.wrapping_add(1);
        inner.next_order = 1;
        inner.attempted.clear();
        inner.at_fallback_pending_until = None;
        let watcher_stop = inner.watcher_stop.take();
        let watcher_handle = inner.watcher_handle.take();
        let sessions = std::mem::take(&mut inner.sessions);
        let devices = std::mem::take(&mut inner.devices);
        (watcher_stop, watcher_handle, sessions, devices)
    };

    global_log("stopping aboot download engine...");

    if let Some(stop) = watcher_stop {
        stop.store(true, Ordering::SeqCst);
    }
    if let Some(handle) = watcher_handle {
        let _ = handle.join();
    }

    // Signal every session and wait briefly for clean exits.
    let deadline = Instant::now() + STOP_JOIN_TIMEOUT;
    let mut slots: Vec<(String, SessionSlot)> = sessions.into_iter().collect();
    slots.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, slot) in slots.iter() {
        slot.stop.store(true, Ordering::SeqCst);
    }
    for (_, mut slot) in slots {
        if let Some(handle) = slot.join.take() {
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }

    let mut views: Vec<DeviceView> = devices
        .values()
        .map(|entry| view_snapshot(&entry.view))
        .collect();
    views.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.path.cmp(&b.path)));
    for view in &views {
        device_log(&view.location_info, &view.path, "device offlined");
        device_log(
            &view.location_info,
            &view.path,
            format!("extinguishing device <{}>...", view.path),
        );
        device_log(
            &view.location_info,
            &view.path,
            format!("device <{}> extinguished successfully.", view.path),
        );
        device_log(
            &view.location_info,
            &view.path,
            format!("disconnecting from serial device <{}>...", view.path),
        );
    }

    events::download_stop();

    for view in &views {
        let view_arc = devices
            .get(&view.path)
            .map(|entry| entry.view.clone())
            .unwrap_or_else(|| Arc::new(Mutex::new(view.clone())));
        let snapshot = {
            let mut guard = lock_view(&view_arc);
            guard.status = "OFFLINE".to_string();
            guard.enabled = false;
            guard.clone()
        };
        events::device_change(&snapshot);
    }
    for view in &views {
        device_log(
            &view.location_info,
            &view.path,
            format!(
                "disconnected from serial device <{}> successfully!",
                view.path
            ),
        );
    }

    global_log("received all devices closed message.");
    global_log("aboot download engine stopped successfully.");
    Ok(())
}

/// Manually enable one device port (e.g. when auto-enable is off, or UART).
pub fn enable_device(path: &str) -> Result<(), String> {
    let device_path = path.trim().to_string();
    if device_path.is_empty() {
        return Err("设备端口名为空".to_string());
    }
    let generation = {
        let inner = lock_state();
        if !inner.running {
            return Err("烧录尚未启动，请先点击「开始烧录」".to_string());
        }
        if !inner.devices.contains_key(&device_path) {
            return Err(format!("未找到设备端口：{device_path}"));
        }
        inner.generation
    };
    enable_internal(&device_path, false, generation)
}

/// Request the current device order mapping (delivered as event 4).
pub fn get_trainings() -> Result<(), String> {
    let items = {
        let inner = lock_state();
        let mut items: Vec<(String, u32)> = inner
            .devices
            .values()
            .filter_map(|entry| {
                let view = view_snapshot(&entry.view);
                if view.order > 0 {
                    Some((view.location_info, view.order))
                } else {
                    None
                }
            })
            .collect();
        items.sort_by_key(|(_, order)| *order);
        items
    };
    events::trainings(&items);
    Ok(())
}

/// Shut the engine down (application exit). Idempotent.
pub fn shutdown() {
    let _ = stop_download();
    events::clear_listener();
    let mut inner = lock_state();
    inner.loaded = false;
    inner.engine_path = None;
    inner.error = None;
    inner.package_path = None;
    inner.preview = None;
    inner.options = None;
}

// ---------------------------------------------------------------------------
// Enabling devices
// ---------------------------------------------------------------------------

fn enable_internal(path: &str, _auto: bool, generation: u64) -> Result<(), String> {
    // Phase 1: validate, assign an order and mark the device CONNECTING.
    let (
        view_arc,
        location,
        is_at,
        options,
        package_path,
        preview,
        identity,
        session_stop,
        snapshot,
    ) = {
        let mut inner = lock_state();
        if !inner.running || inner.generation != generation {
            return Err("烧录已停止".to_string());
        }
        let options = inner
            .options
            .clone()
            .ok_or_else(|| "烧录参数缺失".to_string())?;
        let (view_arc, is_at, is_usb, location, enabled, session_active, order) = {
            let Some(entry) = inner.devices.get(path) else {
                return Err(format!("未找到设备端口：{path}"));
            };
            let view = lock_view(&entry.view);
            (
                entry.view.clone(),
                entry.is_at,
                entry.is_usb,
                entry.location_info.clone(),
                view.enabled,
                entry.session_active,
                view.order,
            )
        };
        if session_active || enabled {
            return Ok(());
        }
        if options.usb_only && !is_usb {
            return Err(format!(
                "端口 {path} 不是 USB 设备；当前已开启「仅 USB 设备」，请关闭该选项后重试"
            ));
        }
        if is_at && !options.at_fallback {
            return Err(format!(
                "端口 {path} 是设备运行模式的串口，不是下载模式；请开启「AT 回退」后重试，或让设备进入下载模式（按住下载键上电）"
            ));
        }
        if is_at {
            inner.at_fallback_pending_until = Some(Instant::now() + Duration::from_secs(20));
        } else {
            inner.at_fallback_pending_until = None;
        }
        let new_order = if order == 0 {
            let assigned = inner.next_order;
            inner.next_order = inner.next_order.saturating_add(1);
            assigned
        } else {
            order
        };
        let snapshot = {
            let mut view = lock_view(&view_arc);
            view.order = new_order;
            view.enabled = true;
            view.triggered = true;
            view.status = "CONNECTING".to_string();
            view.progress = 0;
            view.clone()
        };
        let package_path = inner.package_path.clone().unwrap_or_default();
        let identity = inner.identity.clone();
        let preview = match inner.preview.clone() {
            Some(preview) => preview,
            None => {
                if let Some(entry) = inner.devices.get_mut(path) {
                    entry.session_active = false;
                }
                return Err("固件包尚未解析".to_string());
            }
        };
        if let Some(entry) = inner.devices.get_mut(path) {
            entry.session_active = true;
        }
        inner.attempted.insert(location.clone());
        let stop = Arc::new(AtomicBool::new(false));
        (
            view_arc,
            location,
            is_at,
            options,
            package_path,
            preview,
            identity,
            stop,
            snapshot,
        )
    };

    // Phase 2: spawn the device thread outside the state lock.
    let stop_thread = session_stop.clone();
    let path_owned = path.to_string();
    let location_owned = location.clone();
    let baud = options.baud_rate;
    let spawn_result = if is_at && options.at_fallback {
        let device = view_arc.clone();
        thread::Builder::new()
            .name(format!("gb05-at-{path}"))
            .spawn(move || run_at_fallback(path_owned, baud, location_owned, device, stop_thread))
    } else {
        let params = SessionParams {
            path: path_owned,
            baud_rate: baud,
            location_info: location_owned,
            package_path,
            preview,
            options,
            identity,
            device: view_arc.clone(),
            stop: stop_thread,
            transport_opener: None,
        };
        thread::Builder::new()
            .name(format!("gb05-session-{path}"))
            .spawn(move || session::run_session(params))
    };

    match spawn_result {
        Ok(handle) => {
            {
                let mut inner = lock_state();
                inner.sessions.insert(
                    path.to_string(),
                    SessionSlot {
                        stop: session_stop,
                        join: Some(handle),
                    },
                );
            }
            events::device_change(&snapshot);
            Ok(())
        }
        Err(err) => {
            {
                let mut inner = lock_state();
                if let Some(entry) = inner.devices.get_mut(path) {
                    entry.session_active = false;
                }
            }
            let reverted = {
                let mut view = lock_view(&view_arc);
                view.enabled = false;
                view.triggered = false;
                view.status = "ONLINE".to_string();
                view.clone()
            };
            events::device_change(&reverted);
            Err(format!("启动设备线程失败：{err}"))
        }
    }
}

/// AT fallback: ask a running ASR device to reboot into download mode.
fn run_at_fallback(
    path: String,
    baud_rate: u32,
    location: String,
    device: Arc<Mutex<DeviceView>>,
    stop: Arc<AtomicBool>,
) {
    let log = |message: &str| device_log(&location, &path, message);
    log(&format!("enabling device <{path}> into downloading mode..."));
    if stop.load(Ordering::SeqCst) {
        return;
    }
    log(&format!("device <{path}> enabled successfully."));

    let transport_result = SerialTransport::open(&path, baud_rate);
    let transport: Box<dyn TransportIo> = match transport_result {
        Ok(transport) => Box::new(transport),
        Err(err) => {
            log(&format!("AT 回退打开串口失败：{err}"));
            let snapshot = {
                let mut view = lock_view(&device);
                view.status = "ONLINE".to_string();
                view.enabled = false;
                view.triggered = false;
                view.clone()
            };
            events::device_change(&snapshot);
            return;
        }
    };

    log(&format!(
        "sending \"AT$MYDOWNLOAD=1\" command to serial device <{path}>..."
    ));
    if let Err(err) = transport.write_all(b"AT$MYDOWNLOAD=1\r\n") {
        log(&format!("发送 AT$MYDOWNLOAD=1 失败：{err}"));
    }
    for _ in 0..3 {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    log(&format!(
        "sending \"AT+QDOWNLOAD=1\" command to serial device <{path}>..."
    ));
    if let Err(err) = transport.write_all(b"AT+QDOWNLOAD=1\r\n") {
        log(&format!("发送 AT+QDOWNLOAD=1 失败：{err}"));
    }
    thread::sleep(Duration::from_millis(200));
    transport.shutdown();
    log("AT 回退命令已发送，等待设备重新枚举为下载模式...");

    // If the same port is still present after a few seconds and is still our
    // device, revert to ONLINE so the user can retry instead of being stuck in
    // CONNECTING forever.
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        thread::sleep(Duration::from_millis(100));
        if !serial::list_ports().iter().any(|port| port.path == path) {
            return;
        }
    }
    if stop.load(Ordering::SeqCst) || !device_is_current(&path, &device) {
        return;
    }
    log(&format!("AT 回退后设备未进入下载模式（端口 <{path}> 仍存在）"));
    let snapshot = {
        let mut view = lock_view(&device);
        if view.status == "CONNECTING" {
            view.status = "ONLINE".to_string();
            view.enabled = false;
            view.triggered = false;
        }
        view.clone()
    };
    events::device_change(&snapshot);
}

fn device_is_current(path: &str, view: &Arc<Mutex<DeviceView>>) -> bool {
    let inner = lock_state();
    inner
        .devices
        .get(path)
        .map(|entry| Arc::ptr_eq(&entry.view, view))
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Device watcher
// ---------------------------------------------------------------------------

enum WatchAction {
    New {
        path: String,
        view: Arc<Mutex<DeviceView>>,
        location: String,
    },
    Offline {
        path: String,
        view: Arc<Mutex<DeviceView>>,
        location: String,
    },
    AutoEnable {
        path: String,
        location: String,
        view: Arc<Mutex<DeviceView>>,
    },
}

fn watcher_loop(stop: Arc<AtomicBool>, generation: u64) {
    let mut probe_cache: HashMap<String, (String, Instant, bool)> = HashMap::new();
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Some(actions) = poll_devices(generation, &mut probe_cache) else {
            break;
        };
        for action in actions {
            match action {
                WatchAction::New {
                    path,
                    view,
                    location,
                } => {
                    let snapshot = view_snapshot(&view);
                    events::device_new(&snapshot);
                    events::log(&location, format!("<{path}> new device arrived."));
                    events::log(&location, format!("<{path}> device onlined"));
                }
                WatchAction::Offline {
                    path,
                    view,
                    location,
                } => {
                    events::log(&location, format!("<{path}> device offlined"));
                    let snapshot = {
                        let mut guard = lock_view(&view);
                        guard.status = "OFFLINE".to_string();
                        guard.enabled = false;
                        guard.clone()
                    };
                    events::device_change(&snapshot);
                }
                WatchAction::AutoEnable {
                    path,
                    location,
                    view,
                } => {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Err(err) = enable_internal(&path, true, generation) {
                        let _ = view;
                        events::log(&location, format!("<{path}> auto enable failed: {err}"));
                    }
                }
            }
        }
        // Sleep in small slices so stop is responsive.
        let mut slept = Duration::ZERO;
        while slept < WATCH_INTERVAL {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
            slept += Duration::from_millis(50);
        }
    }
}

/// Poll serial ports once. Returns `None` when the watcher should exit.
fn poll_devices(
    generation: u64,
    probe_cache: &mut HashMap<String, (String, Instant, bool)>,
) -> Option<Vec<WatchAction>> {
    let ports = serial::list_ports();
    let present: HashSet<String> = ports.iter().map(|port| port.path.clone()).collect();
    probe_cache.retain(|path, _| present.contains(path));
    let ordered_paths: Vec<String> = ports.iter().map(|port| port.path.clone()).collect();
    let current: HashMap<String, PortInfo> = ports
        .into_iter()
        .map(|port| (port.path.clone(), port))
        .collect();

    // Protocol probing may block on serial I/O, so do it before taking the
    // global engine lock. Metadata-identified ASR boot ports need no probe.
    let preflight_options = {
        let inner = lock_state();
        if !inner.running || inner.generation != generation {
            return None;
        }
        inner.options.clone()
    };
    if let Some(options) = preflight_options {
        for port in current.values() {
            if port_admission(port, &options) != PortAdmission::Probe {
                continue;
            }
            let signature = port.stable_id.clone();
            let should_probe = probe_cache
                .get(&port.path)
                .map(|(cached_signature, checked_at, _)| {
                    cached_signature != &signature
                        || checked_at.elapsed() >= PROBE_RETRY_INTERVAL
                })
                .unwrap_or(true);
            if should_probe {
                let compatible = probe_asr_protocol(&port.path, options.baud_rate);
                probe_cache.insert(
                    port.path.clone(),
                    (signature, Instant::now(), compatible),
                );
            }
        }
    }
    let mut actions: Vec<WatchAction> = Vec::new();

    {
        let mut inner = lock_state();
        if !inner.running || inner.generation != generation {
            return None;
        }

        // Removed ports: signal sessions and emit OFFLINE.
        let known: Vec<String> = inner.devices.keys().cloned().collect();
        for path in known {
            if !current.contains_key(&path) {
                if let Some(entry) = inner.devices.remove(&path) {
                    if let Some(slot) = inner.sessions.get(&path) {
                        slot.stop.store(true, Ordering::SeqCst);
                    }
                    actions.push(WatchAction::Offline {
                        path,
                        view: entry.view,
                        location: entry.location_info,
                    });
                }
            }
        }

        // New ports.
        let options = inner.options.clone();
        let attempted = inner.attempted.clone();
        let at_fallback_pending = inner
            .at_fallback_pending_until
            .map(|deadline| Instant::now() < deadline)
            .unwrap_or(false);
        for path in &ordered_paths {
            let Some(port) = current.get(path) else {
                continue;
            };
            if inner.devices.contains_key(path) {
                continue;
            }
            let Some(opts) = options.as_ref() else {
                continue;
            };
            let admission = port_admission(port, opts);
            if admission == PortAdmission::Ignore {
                continue;
            }
            if admission == PortAdmission::Probe {
                let verified = probe_cache
                    .get(path)
                    .map(|(signature, checked_at, compatible)| {
                        signature == &port.stable_id
                            && *compatible
                            && checked_at.elapsed() < PROBE_RETRY_INTERVAL
                    })
                    .unwrap_or(false);
                if !verified {
                    continue;
                }
            }
            let view = Arc::new(Mutex::new(make_view(port)));
            let location = device_location(port);
            let boot = is_boot_port(port);
            let at = is_at_port(port);
            let at_auto = at && has_at_description(port);
            let channel_allowed = if opts.usb_only {
                boot || (opts.at_fallback && at_auto)
            } else {
                !at || (opts.at_fallback && at_auto)
            };
            let auto_enable = (opts.usb_auto_enable || (boot && at_fallback_pending))
                && channel_allowed
                && !(opts.enable_once && attempted.contains(&location));
            inner.devices.insert(
                path.clone(),
                DeviceEntry {
                    view: view.clone(),
                    location_info: location.clone(),
                    is_at: at,
                    is_usb: port.is_usb,
                    session_active: false,
                },
            );
            actions.push(WatchAction::New {
                path: path.clone(),
                view: view.clone(),
                location: location.clone(),
            });
            if auto_enable {
                actions.push(WatchAction::AutoEnable {
                    path: path.clone(),
                    location,
                    view,
                });
            }
        }

        // Reap finished sessions so the device can be re-enabled later.
        let finished: Vec<String> = inner
            .sessions
            .iter()
            .filter(|(_, slot)| slot.join.as_ref().map(|h| h.is_finished()).unwrap_or(true))
            .map(|(path, _)| path.clone())
            .collect();
        for path in finished {
            if let Some(mut slot) = inner.sessions.remove(&path) {
                if let Some(handle) = slot.join.take() {
                    let _ = handle.join();
                }
            }
            if let Some(entry) = inner.devices.get_mut(&path) {
                entry.session_active = false;
            }
        }
    }
    Some(actions)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_default_is_115200_and_upgrade_mode() {
        let options = StartOptions::default();
        assert_eq!(options.baud_rate, 115_200);
        assert!(!options.production_mode);
        assert!(!options.usb_auto_enable);
        assert!(options.disabled_groups.is_empty());
    }

    #[test]
    fn port_classification() {
        let boot = PortInfo {
            path: "COM7".to_string(),
            vendor_id: Some(0x2ECC),
            product_id: Some(0x3004),
            serial_number: Some("ABC".to_string()),
            product: Some("Arom Usb Boot Port".to_string()),
            manufacturer: Some("ASR".to_string()),
            is_usb: true,
            location_info: Some("Port_#0003.Hub_#0006".to_string()),
            stable_id: "Port_#0003.Hub_#0006".to_string(),
        };
        assert!(is_boot_port(&boot));
        assert!(!is_at_port(&boot));
        assert_eq!(device_location(&boot), "Port_#0003.Hub_#0006");
        assert_eq!(port_admission(&boot, &StartOptions::default()), PortAdmission::Boot);

        let at = PortInfo {
            path: "COM8".to_string(),
            vendor_id: Some(0x2ECC),
            product_id: Some(0x3001),
            serial_number: None,
            product: Some("ASR Modem".to_string()),
            manufacturer: Some("ASR".to_string()),
            is_usb: true,
            location_info: None,
            stable_id: "COM8".to_string(),
        };
        assert!(!is_boot_port(&at));
        assert!(is_at_port(&at));
        assert_eq!(device_location(&at), "COM8");
        assert_eq!(port_admission(&at, &StartOptions::default()), PortAdmission::Ignore);
        let at_options = StartOptions {
            at_fallback: true,
            ..StartOptions::default()
        };
        assert_eq!(port_admission(&at, &at_options), PortAdmission::AtFallback);

        let uart = PortInfo {
            path: "COM1".to_string(),
            vendor_id: None,
            product_id: None,
            serial_number: None,
            product: None,
            manufacturer: None,
            is_usb: false,
            location_info: Some("Unknown location".to_string()),
            stable_id: "COM1".to_string(),
        };
        assert!(!is_boot_port(&uart));
        assert!(!is_at_port(&uart));
        assert_eq!(device_location(&uart), "COM1");
        let usb_options = StartOptions {
            usb_only: true,
            ..StartOptions::default()
        };
        assert_eq!(port_admission(&uart, &usb_options), PortAdmission::Ignore);
        assert_eq!(port_admission(&uart, &StartOptions::default()), PortAdmission::Probe);

        let ch340 = PortInfo {
            path: "COM22".to_string(),
            vendor_id: Some(0x1A86),
            product_id: Some(0x7523),
            serial_number: None,
            product: Some("USB-SERIAL CH340".to_string()),
            manufacturer: Some("wch.cn".to_string()),
            is_usb: true,
            location_info: None,
            stable_id: "COM22".to_string(),
        };
        assert_eq!(port_admission(&ch340, &usb_options), PortAdmission::Ignore);
        assert_eq!(port_admission(&ch340, &StartOptions::default()), PortAdmission::Probe);
    }

    #[test]
    fn package_open_result_field_names_are_camel_case() {
        let value = serde_json::to_value(PackageOpenResult {
            path: "p".to_string(),
            name: "n".to_string(),
            size_bytes: 1,
            product: "arom".to_string(),
            version: "0.5".to_string(),
            bootrom_version: "2019.01.15".to_string(),
            commands: json!([]),
            partitions: json!([]),
        })
        .unwrap();
        assert!(value.get("sizeBytes").is_some());
        assert!(value.get("bootromVersion").is_some());
        assert!(value.get("size_bytes").is_none());
    }
}

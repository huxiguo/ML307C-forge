//! Download session execution: command filtering, command executor, and (in
//! the second half of this file) the per-device session lifecycle.
//!
//! The wire protocol and command sequence mirror the vendor `aboot.dll`
//! (reverse-engineered and documented in `docs/protocol.md`). Everything here
//! is native Rust; no vendor DLL is involved.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::engine::StartOptions;
use crate::events::{self, DeviceView};
use crate::fastboot::{CompletionOutcome, FastbootClient, LogSink, ProgressSink};
use crate::identity::{self, IdentityAllocator};
use crate::package;
use crate::package::PackagePreview;
use crate::serial::SerialTransport;
use crate::smux::{SmuxConfig, SmuxConnection, SmuxLink};

// ---------------------------------------------------------------------------
// Command field helpers
// ---------------------------------------------------------------------------

fn field_str(command: &Value, key: &str) -> String {
    match command.get(key) {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        _ => String::new(),
    }
}

fn group_of(command: &Value) -> String {
    let group = field_str(command, "group");
    if group.is_empty() {
        "0".to_string()
    } else {
        group
    }
}

fn weight_of(command: &Value) -> u64 {
    match command.get("weight") {
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

fn value_as_u64(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn value_as_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

fn production_only(command: &Value) -> bool {
    command
        .get("productionOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Plan (filtering + progress weight)
// ---------------------------------------------------------------------------

/// Execution plan after applying `disabledGroups` / `productionMode` and
/// appending the synthetic `reboot` / `go` commands requested by options.
#[derive(Debug, Clone)]
pub struct Plan {
    pub commands: Vec<Value>,
    /// Total progress weight sent to the device via `progress:<hex>`.
    pub total_weight: u64,
}

/// Build the execution plan from the package's command list.
///
/// Mirrors the vendor engine:
/// * In non-production mode every command that has `productionOnly: true`
///   causes its whole group to be skipped (in addition to `disabledGroups`).
/// * The `progress` command's weight is reduced by the weights of the skipped
///   `flash` / `erase` / `fuse` commands so the device reports progress
///   relative to what is actually executed.
/// * `reboot` / `go` commands are appended at the end when requested by
///   options (`completion = reboot | boot`).
pub fn build_plan(commands: &[Value], options: &StartOptions) -> Plan {
    let mut disabled: HashSet<String> = options
        .disabled_groups
        .iter()
        .map(|group| group.trim().to_string())
        .filter(|group| !group.is_empty())
        .collect();

    if !options.production_mode {
        for command in commands {
            if production_only(command) {
                disabled.insert(group_of(command));
            }
        }
    }

    let mut kept: Vec<Value> = Vec::with_capacity(commands.len());
    let mut disabled_weight: u64 = 0;
    for command in commands {
        if disabled.contains(&group_of(command)) {
            let kind = field_str(command, "command");
            if matches!(kind.as_str(), "flash" | "erase" | "fuse") {
                disabled_weight = disabled_weight.saturating_add(weight_of(command));
            }
            continue;
        }
        kept.push(command.clone());
    }

    let mut progress_total: Option<u64> = None;
    for command in kept.iter_mut() {
        if field_str(command, "command") != "progress" {
            continue;
        }
        let Some(original) = value_as_u64(command.get("value")) else {
            continue;
        };
        let adjusted = original.saturating_sub(disabled_weight);
        command["value"] = Value::from(adjusted);
        let name = field_str(command, "name");
        if name.is_empty() || name == "weight" || progress_total.is_none() {
            progress_total = Some(adjusted);
        }
    }

    let fallback_weight: u64 = kept
        .iter()
        .filter(|command| matches!(field_str(command, "command").as_str(), "flash" | "erase" | "fuse"))
        .map(weight_of)
        .sum();
    let total_weight = progress_total.unwrap_or(fallback_weight);

    if options.reboot {
        kept.push(json!({ "command": "reboot" }));
    }
    if options.auto_boot {
        kept.push(json!({ "command": "go" }));
    }

    Plan {
        commands: kept,
        total_weight,
    }
}

pub const RUNTIME_IDENTITY_IMAGE: &str = "__gb05_devcfg.bin";

/// 把本次会话生成的编号镜像作为最后一个写入步骤，排在固件之后、重启之前。
///
/// 该命令由工具强制加入，不依赖固件 ZIP 的组选择；权重为 0，因此不改变
/// 固件包原有进度总量。
pub fn with_identity_command(mut plan: Plan) -> Plan {
    plan.commands.retain(|command| {
        !(matches!(field_str(command, "command").as_str(), "flash" | "erase")
            && field_str(command, "partition") == identity::PARTITION_NAME)
    });
    let mut position = plan.commands.len();
    while position > 0 {
        let kind = field_str(&plan.commands[position - 1], "command");
        if !matches!(kind.as_str(), "reboot" | "go") {
            break;
        }
        position -= 1;
    }
    plan.commands.insert(
        position,
        json!({
            "command": "flash",
            "group": "0",
            "partition": identity::PARTITION_NAME,
            "image": RUNTIME_IDENTITY_IMAGE,
            "weight": 0
        }),
    );
    plan
}

/// Match a `require` / `reject` value against the device's reported value.
///
/// The value is a `|`-separated list of alternatives; an alternative ending
/// with `*` is a prefix match (vendor `FUN_00188270` semantics).
pub fn requirement_matches(actual: &str, value: &str) -> bool {
    let actual = actual.trim().trim_matches('\0');
    value
        .split('|')
        .map(str::trim)
        .filter(|alternative| !alternative.is_empty())
        .any(|alternative| match alternative.strip_suffix('*') {
            Some(prefix) => actual.starts_with(prefix),
            None => actual == alternative,
        })
}

// ---------------------------------------------------------------------------
// Partition image preparation (for `partition partition.bin`)
// ---------------------------------------------------------------------------

/// Apply the same in-memory patch the vendor engine applies before sending a
/// `partition.bin` to the device:
/// * entries with type `"cust"` are rewritten to `"raw"` (the flasher does not
///   understand `cust`),
/// * the trailing CRC32 is recomputed.
///
/// Non-ptable images are returned unchanged.
pub fn prepare_partition_image(image: &[u8]) -> Vec<u8> {
    const MAGIC: u32 = 0x4150_5442; // "BTPA"
    const HEADER: usize = 8;
    const ENTRY: usize = 68;
    const MAX_PARTS: usize = 32;
    const CRC_OFFSET: usize = HEADER + MAX_PARTS * ENTRY;
    if image.len() < HEADER {
        return image.to_vec();
    }
    let magic = u32::from_le_bytes([image[0], image[1], image[2], image[3]]);
    if magic != MAGIC {
        return image.to_vec();
    }
    let count = u32::from_le_bytes([image[4], image[5], image[6], image[7]]) as usize;
    if count == 0 || count > MAX_PARTS {
        return image.to_vec();
    }
    let mut out = image.to_vec();
    let mut changed = false;
    for index in 0..count {
        let offset = HEADER + index * ENTRY;
        let type_offset = offset + 32;
        if type_offset + 16 > out.len() {
            break;
        }
        let raw_type = &out[type_offset..type_offset + 16];
        let type_text = raw_type
            .iter()
            .take_while(|byte| **byte != 0)
            .map(|byte| *byte as char)
            .collect::<String>();
        if type_text == "cust" {
            out[type_offset..type_offset + 4].copy_from_slice(b"raw\0");
            for byte in &mut out[type_offset + 4..type_offset + 16] {
                *byte = 0;
            }
            changed = true;
        }
    }
    // The vendor engine always refreshes the CRC of a ptable it sends.
    if out.len() >= CRC_OFFSET + 4 {
        let crc = crc32fast::hash(&out[..CRC_OFFSET]);
        out[CRC_OFFSET..CRC_OFFSET + 4].copy_from_slice(&crc.to_le_bytes());
        changed = true;
    }
    if changed {
        out
    } else {
        image.to_vec()
    }
}

// ---------------------------------------------------------------------------
// Execution context and helpers
// ---------------------------------------------------------------------------

/// Context for one device's command execution.
pub struct ExecCtx {
    /// Device port name (e.g. `COM7`); used for log/error messages.
    pub path: String,
    /// Path of the firmware ZIP package on disk.
    pub package_path: String,
    /// Session log sink (already prefixes `<path>`).
    pub log: LogSink,
    /// Cumulative progress weight callback (0..=plan.total_weight).
    pub progress: Arc<dyn Fn(u64) + Send + Sync>,
    /// Stop flag.
    pub stop: Arc<AtomicBool>,
    /// 烧录工具在运行期生成、并不存在于固件 ZIP 的镜像。
    pub runtime_images: HashMap<String, Vec<u8>>,
}

impl ExecCtx {
    fn log(&self, message: impl Into<String>) {
        (self.log)(message.into());
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

fn ok_line(started: Instant) -> String {
    format!("OKAY [{:7.3}s]", started.elapsed().as_secs_f64())
}

fn log_extracting(ctx: &ExecCtx, image: &str, size: usize) {
    if size < 0x400 {
        ctx.log(format!("extracting {image} ({size} Bytes)..."));
    } else if size < 0x10_0000 {
        ctx.log(format!("extracting {image} ({} KB)...", size >> 10));
    } else {
        ctx.log(format!("extracting {image} ({} MB)...", size >> 20));
    }
}

fn is_crane_new_bootrom(bootrom: &str, boot2: &str) -> bool {
    boot2.trim() == "AROM-TINY-BOOT2" && bootrom.trim() >= "2021.01.17"
}

// ---------------------------------------------------------------------------
// Command executor
// ---------------------------------------------------------------------------

/// Execute the plan against a connected device.
///
/// On success this sends the final `complete` command, performs any requested
/// reboot/boot action, logs `all finished. total time: ...`, and returns.
/// On failure it returns a readable error; the caller marks the device failed.
pub fn execute_plan(
    client: &mut FastbootClient,
    plan: &Plan,
    ctx: &ExecCtx,
) -> Result<(), String> {
    let started = Instant::now();
    let mut completed_weight: u64 = 0;
    let mut want_reboot = false;
    let mut want_go = false;

    // Vendor engine issues three getvars before the command list and calls it
    // "get bootrom info" (no OKAY line is logged for it).
    ctx.log("processing command [get bootrom info]");
    let mut bootrom_version = String::new();
    let mut boot2_version = String::new();
    for (name, slot) in [
        ("version-bootrom", &mut bootrom_version),
        ("version-boot2", &mut boot2_version),
        ("platform", &mut String::new()),
    ] {
        match client.getvar(name) {
            Ok(value) => *slot = value,
            Err(err) => ctx.log(format!("getvar:{name} failed: {err}")),
        }
    }

    for command in &plan.commands {
        if ctx.stopped() {
            return Err("stopped".to_string());
        }
        let kind = field_str(command, "command");
        let weight = weight_of(command);
        let base_weight = completed_weight;
        let started_command = Instant::now();

        match kind.as_str() {
            "require" | "reject" => {
                let name = field_str(command, "name");
                let mut value = value_as_string(command.get("value"));
                if name == "product" && boot2_version.trim() == "AROM-TINY-BOOT2" {
                    value = "arom|arom-tiny".to_string();
                }
                ctx.log(format!("processing command [{kind} {name} {value}]"));
                let query_name = if name == "board" { "product" } else { name.as_str() };
                ctx.log(format!("Checking {name}"));
                let actual = match client.getvar(query_name) {
                    Ok(actual) => actual,
                    Err(err) => {
                        ctx.log("FAILED");
                        return Err(format!("{kind} {name} failed: {err}"));
                    }
                };
                let matched = requirement_matches(&actual, &value);
                let accepted = if kind == "reject" { !matched } else { matched };
                if !accepted {
                    ctx.log("FAILED");
                    ctx.log(format!(
                        "Device {} is '{}'.",
                        ctx.path,
                        actual.trim().trim_matches('\0')
                    ));
                    ctx.log(format!(
                        "Update {} '{}'",
                        if kind == "reject" { "rejects" } else { "requires" },
                        value
                    ));
                    return Err(format!(
                        "{kind} {name} check failed: device reports '{}'",
                        actual.trim().trim_matches('\0')
                    ));
                }
                ctx.log(ok_line(started_command));
            }
            "progress" => {
                let name = field_str(command, "name");
                let value = value_as_u64(command.get("value")).unwrap_or(0);
                ctx.log(format!("processing command [progress {name} {value}]"));
                // Vendor engine formats the weight as a 32-bit `%08x`.
                let wire = format!("progress:{:08x}", value as u32);
                ctx.log("setting total progress");
                client.command(&wire)?;
                ctx.log(ok_line(started_command));
            }
            "call" | "boot" => {
                let image = field_str(command, "image");
                ctx.log(format!("processing command [{kind} {image}]"));
                let max = client.get_max_download_size()?;
                ctx.log(format!("target reported max download size of {max} bytes"));
                let data = package::read_image_from_command(&ctx.package_path, command)?;
                log_extracting(ctx, &image, data.len());

                let started_send = Instant::now();
                ctx.log(format!("Sending '{image}' ({} KB)", data.len() >> 10));
                client.download(&data)?;
                ctx.log(ok_line(started_send));

                let started_verify = Instant::now();
                ctx.log("verifying");
                client.command("verify")?;
                ctx.log(ok_line(started_verify));

                if is_crane_new_bootrom(&bootrom_version, &boot2_version) {
                    let started_nop = Instant::now();
                    ctx.log("noping");
                    client.command("nop")?;
                    ctx.log(ok_line(started_nop));
                } else {
                    let started_call = Instant::now();
                    ctx.log("calling");
                    client.command(if kind == "boot" { "boot" } else { "call" })?;
                    ctx.log(ok_line(started_call));
                }
            }
            "partition" => {
                let image = field_str(command, "image");
                ctx.log(format!("processing command [partition {image}]"));
                let max = client.get_max_download_size()?;
                ctx.log(format!("target reported max download size of {max} bytes"));
                let data = package::read_image_from_command(&ctx.package_path, command)?;
                log_extracting(ctx, &image, data.len());
                let data = prepare_partition_image(&data);

                let started_send = Instant::now();
                ctx.log(format!("Sending '{image}' ({} KB)", data.len() >> 10));
                client.download(&data)?;
                ctx.log(ok_line(started_send));

                let started_partition = Instant::now();
                ctx.log("setting partition");
                client.command("partition")?;
                ctx.log(ok_line(started_partition));
            }
            "flash" => {
                let partition = field_str(command, "partition");
                let image = field_str(command, "image");
                if partition.is_empty() {
                    return Err("flash command has no partition".to_string());
                }
                ctx.log(format!("processing command [flash {partition} {image}]"));
                let max = client.get_max_download_size()?;
                ctx.log(format!("target reported max download size of {max} bytes"));
                let data = match ctx.runtime_images.get(&image) {
                    Some(data) => data.clone(),
                    None => package::read_image_from_command(&ctx.package_path, command)?,
                };
                log_extracting(ctx, &image, data.len());

                if max > u32::MAX as u64 {
                    return Err(format!("max download size too large: {max}"));
                }
                let chunks = crate::sparse::build_sparse_chunks(&data, max as u32)
                    .map_err(|err| format!("failed to build sparse image for '{partition}': {err}"))?;
                if chunks.is_empty() {
                    return Err(format!("sparse image for '{partition}' has no chunks"));
                }

                // ubi / ext4 partitions must be erased before writing.
                let partition_type = client
                    .getvar(&format!("partition-type:{partition}"))
                    .unwrap_or_default();
                let partition_type = partition_type.trim().to_ascii_lowercase();
                if partition_type == "ubi" || partition_type == "ext4" {
                    let started_erase = Instant::now();
                    ctx.log(format!("Erasing '{partition}'..."));
                    client.command(&format!("erase:{partition}"))?;
                    ctx.log(ok_line(started_erase));
                }

                let total = chunks.len();
                for (index, chunk) in chunks.iter().enumerate() {
                    if ctx.stopped() {
                        return Err("stopped".to_string());
                    }
                    let number = index + 1;
                    let started_send = Instant::now();
                    ctx.log(format!(
                        "Sending sparse '{partition}' {number}/{total} ({} KB)...",
                        chunk.len() >> 10
                    ));
                    client.download(chunk)?;
                    ctx.log(ok_line(started_send));

                    let started_write = Instant::now();
                    ctx.log(format!("Writing '{partition}' {number}/{total}..."));
                    client.command(&format!("flash:{partition}"))?;
                    ctx.log(ok_line(started_write));

                    if weight > 0 {
                        let fraction = weight.saturating_mul(number as u64) / total as u64;
                        (ctx.progress)(base_weight.saturating_add(fraction));
                    }
                }
                if weight > 0 {
                    completed_weight = base_weight.saturating_add(weight);
                    (ctx.progress)(completed_weight);
                }
            }
            "erase" => {
                let partition = field_str(command, "partition");
                ctx.log(format!("processing command [erase {partition}]"));
                let started_erase = Instant::now();
                ctx.log(format!("Erasing '{partition}'..."));
                client.command(&format!("erase:{partition}"))?;
                ctx.log(ok_line(started_erase));
                if weight > 0 {
                    completed_weight = base_weight.saturating_add(weight);
                    (ctx.progress)(completed_weight);
                }
            }
            "fuse" => {
                let image = field_str(command, "image");
                ctx.log(format!("processing command [fuse {image}]"));
                let max = client.get_max_download_size()?;
                ctx.log(format!("target reported max download size of {max} bytes"));
                let data = package::read_image_from_command(&ctx.package_path, command)?;
                log_extracting(ctx, &image, data.len());
                let started_download = Instant::now();
                ctx.log(format!("Downloading '{image}'"));
                client.download(&data)?;
                ctx.log(ok_line(started_download));
                let started_fuse = Instant::now();
                ctx.log("programming fuse blocks");
                client.command("fuse")?;
                ctx.log(ok_line(started_fuse));
                if weight > 0 {
                    completed_weight = base_weight.saturating_add(weight);
                    (ctx.progress)(completed_weight);
                }
            }
            "reboot" => {
                ctx.log("processing command [reboot]");
                ctx.log("scheduled reboot command to be run after all finished");
                want_reboot = true;
            }
            "go" => {
                ctx.log("processing command [go]");
                want_go = true;
            }
            "complete" => {
                // Always issued once at the end; ignore duplicates in the list.
            }
            "upload" => {
                return Err("upload command is not supported by this engine".to_string());
            }
            other => {
                ctx.log(format!(
                    "processing command [{other}] failed (unkown command)"
                ));
                return Err(format!("unknown command: {other}"));
            }
        }
    }

    // Wait for background erase/write operations on the device, then finalize.
    let started_complete = Instant::now();
    ctx.log("waiting for all operations to complete");
    client.complete()?;
    ctx.log(ok_line(started_complete));

    if want_reboot {
        let started_reboot = Instant::now();
        ctx.log("Rebooting...");
        // Experimental post-flash reset: bypass ABOOT framing and send the
        // firmware's AT reset command directly on the already-open COM port.
        // Success is reported only after the port really goes away, which is
        // the observable evidence that the chip reset/re-enumerated.
        ctx.log("sending raw AT command: AT+RESET");
        client.reset_via_at()?;
        ctx.log("AT+RESET completed: device disconnected (reboot observed)");
        ctx.log(ok_line(started_reboot));
    }
    if want_go {
        let started_go = Instant::now();
        ctx.log("Booting...");
        match client.go()? {
            CompletionOutcome::Acknowledged => {}
            CompletionOutcome::Disconnected => {
                ctx.log("device disconnected while booting (boot/re-enumeration observed)");
            }
        }
        ctx.log(ok_line(started_go));
    }

    ctx.log(format!(
        "all finished. total time: {:.3}s",
        started.elapsed().as_secs_f64()
    ));
    // Make sure the UI always sees 100% even if the device did not emit PROG.
    if plan.total_weight > 0 {
        (ctx.progress)(plan.total_weight);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Per-device session lifecycle
// ---------------------------------------------------------------------------

/// Inputs for one device session thread.
pub struct SessionParams {
    /// COM port / device path (e.g. `COM7`).
    pub path: String,
    /// Serial baud rate (used for UART; USB CDC ignores it).
    pub baud_rate: u32,
    /// Stable location id used for logs and the UI's device identity.
    pub location_info: String,
    /// Firmware ZIP path.
    pub package_path: String,
    /// Parsed package (commands + partitions).
    pub preview: PackagePreview,
    /// Start options (filtering, AT fallback, completion actions, ...).
    pub options: StartOptions,
    /// 进程内编号分配器；每次新的握手尝试调用一次。
    pub identity: Option<Arc<IdentityAllocator>>,
    /// Shared device view (updated and emitted as the session progresses).
    pub device: Arc<Mutex<DeviceView>>,
    /// Stop flag (engine stop, unplug, or user action).
    pub stop: Arc<AtomicBool>,
    /// Optional transport opener override (used by tests/simulators to inject
    /// an in-memory port instead of a real serial port). `None` = open a real
    /// serial port via [`SerialTransport::open`].
    pub transport_opener: Option<TransportOpener>,
}

/// Opens the byte stream for a session. Defaults to a real serial port; tests
/// can inject an in-memory endpoint.
pub type TransportOpener =
    Arc<dyn Fn(&str, u32) -> Result<Box<dyn crate::serial::TransportIo>, String> + Send + Sync>;

fn lock_device(device: &Arc<Mutex<DeviceView>>) -> std::sync::MutexGuard<'_, DeviceView> {
    device
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn update_device(
    device: &Arc<Mutex<DeviceView>>,
    mutate: impl FnOnce(&mut DeviceView),
) {
    let snapshot = {
        let mut guard = lock_device(device);
        mutate(&mut guard);
        guard.clone()
    };
    events::device_change(&snapshot);
}

/// Sleep up to `duration`, returning `true` immediately if `stop` is set.
fn wait_or_stop(stop: &AtomicBool, duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if stop.load(Ordering::SeqCst) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    stop.load(Ordering::SeqCst)
}

/// Run the complete lifecycle of one enabled device:
/// enable → open serial → fire/handshake → execute commands → SUCCEEDED/FAILED.
///
/// Logs are emitted as `<path> ...` lines with the device's location info,
/// matching the vendor engine's callback stream.
pub fn run_session(params: SessionParams) {
    let SessionParams {
        path,
        baud_rate,
        location_info,
        package_path,
        preview,
        options,
        identity,
        device,
        stop,
        transport_opener,
    } = params;

    let log: LogSink = {
        let location = location_info.clone();
        let port = path.clone();
        Arc::new(move |message: String| {
            events::log(&location, format!("<{port}> {message}"));
        })
    };

    // The engine has already emitted CONNECTING and assigned an order; make
    // sure the shared view is consistent even if the session is started
    // directly (tests).
    update_device(&device, |view| {
        view.status = "CONNECTING".to_string();
        view.enabled = true;
        view.triggered = true;
        view.progress = 0;
    });

    let mode = if options.production_mode {
        "production"
    } else {
        "downloading"
    };
    log(format!("enabling device <{path}> into {mode} mode..."));
    if stop.load(Ordering::SeqCst) {
        return;
    }
    log(format!("device <{path}> enabled successfully."));
    log(format!("connecting to serial device <{path}>..."));

    // Open the serial port, then run the raw preamble + SMUX HELLO handshake.
    // The vendor engine retries the handshake when the link times out, so we
    // keep retrying until the device answers or the session is stopped.
    let handshake_timeout = Duration::from_secs(7);
    let mut first_attempt = true;
    let mut attempt: u32 = 0;
    let (link, current_number) = loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let current_number = match &identity {
            Some(allocator) => match allocator.allocate(&path, &location_info) {
                Ok(allocation) => {
                    let next = allocation
                        .next
                        .map(|value| format!("{:06}", value))
                        .unwrap_or_else(|| "号段已到终点".to_string());
                    log(format!(
                        "设备编号 {}（烧录口 {}，下次 {}）",
                        allocation.number, allocation.port, next
                    ));
                    Some(allocation.number)
                }
                Err(err) => {
                    log(format!("FAILED{err}"));
                    update_device(&device, |view| {
                        view.status = "FAILED".to_string();
                        view.enabled = true;
                    });
                    return;
                }
            },
            None => None,
        };
        let transport_result: Result<Box<dyn crate::serial::TransportIo>, String> =
            match &transport_opener {
                Some(opener) => opener(&path, baud_rate),
                None => SerialTransport::open(&path, baud_rate)
                    .map(|transport| Box::new(transport) as Box<dyn crate::serial::TransportIo>)
                    .map_err(|err| err.to_string()),
            };
        let transport = match transport_result {
            Ok(transport) => transport,
            Err(err) => {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                if first_attempt {
                    log(format!("connected to serial device <{path}> failed!"));
                    log(format!("FAILEDopen serial device failed: {err}"));
                    update_device(&device, |view| {
                        view.status = "FAILED".to_string();
                        view.enabled = true;
                    });
                    return;
                }
                attempt += 1;
                log(format!(
                    "重新打开串口 <{path}> 失败：{err}（第 {attempt} 次重试）"
                ));
                if wait_or_stop(&stop, Duration::from_millis(500)) {
                    return;
                }
                continue;
            }
        };
        if first_attempt {
            log(format!("connected to serial device <{path}> successfully!"));
            log(format!("starting to fire device <{path}>..."));
            log(format!("device <{path}> fired successfully."));
            first_attempt = false;
        }
        let connection = match SmuxConnection::open(transport, SmuxConfig::default()) {
            Ok(connection) => connection,
            Err(err) => {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                attempt += 1;
                log(format!("device <{path}> fired failed: {err}"));
                if wait_or_stop(&stop, Duration::from_millis(500)) {
                    return;
                }
                continue;
            }
        };
        match connection.wait_ready_interruptible(handshake_timeout, &stop) {
            Ok(_info) => {
                break (
                    SmuxLink::from_connection(connection, stop.clone()),
                    current_number,
                )
            }
            Err(err) => {
                connection.disconnect();
                if stop.load(Ordering::SeqCst) || err == "stopped" {
                    return;
                }
                attempt += 1;
                log(format!(
                    "device <{path}> fired failed: {err}（第 {attempt} 次重试握手）"
                ));
                log("link lost! timeout = 6000ms".to_string());
                if wait_or_stop(&stop, Duration::from_millis(500)) {
                    return;
                }
            }
        }
    };
    let _ = attempt;

    // Vendor log emitted once the link handshake (HELLO/HELLO_REPLY) is done.
    log(format!(
        "device <{path}> is ready to be enabled manually"
    ));

    let mut plan = build_plan(&preview.commands, &options);
    let mut runtime_images = HashMap::new();
    if let Some(number) = current_number {
        let image = match identity::make_record_image(&number) {
            Ok(image) => image,
            Err(err) => {
                log(format!("FAILED生成设备编号记录失败：{err}"));
                update_device(&device, |view| {
                    view.status = "FAILED".to_string();
                    view.enabled = true;
                });
                return;
            }
        };
        runtime_images.insert(RUNTIME_IDENTITY_IMAGE.to_string(), image);
        plan = with_identity_command(plan);
    }
    let total_weight = plan.total_weight;

    update_device(&device, |view| {
        view.status = "RUNNING".to_string();
        view.enabled = true;
        view.triggered = true;
        view.progress = 0;
    });

    let progress_device = device.clone();
    let progress: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |weight: u64| {
        let snapshot = {
            let mut guard = lock_device(&progress_device);
            if weight <= guard.progress {
                return;
            }
            guard.progress = weight;
            guard.clone()
        };
        events::device_change(&snapshot);
    });

    // Device `PROG<n>` reports a percentage (0..=100); convert to the
    // cumulative weight scale the UI expects.
    let progress_for_percent = progress.clone();
    let progress_sink: ProgressSink = Arc::new(move |percent: u32| {
        if total_weight == 0 {
            return;
        }
        let weight = total_weight.saturating_mul(percent as u64) / 100;
        progress_for_percent(weight);
    });

    let mut client = FastbootClient::new(Box::new(link), log.clone(), progress_sink, stop.clone());
    let ctx = ExecCtx {
        path: path.clone(),
        package_path,
        log: log.clone(),
        progress: progress.clone(),
        stop: stop.clone(),
        runtime_images,
    };

    match execute_plan(&mut client, &plan, &ctx) {
        Ok(()) => {
            client.close();
            let snapshot = {
                let mut guard = lock_device(&device);
                guard.status = "SUCCEEDED".to_string();
                guard.enabled = true;
                guard.triggered = true;
                if total_weight > 0 && guard.progress < total_weight {
                    guard.progress = total_weight;
                }
                guard.clone()
            };
            events::device_change(&snapshot);
        }
        Err(err) => {
            client.close();
            if stop.load(Ordering::SeqCst) || err == "stopped" {
                return;
            }
            log(format!("failed: {err}"));
            update_device(&device, |view| {
                view.status = "FAILED".to_string();
                view.enabled = true;
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn command(json: &str) -> Value {
        serde_json::from_str(json).unwrap()
    }

    fn options() -> StartOptions {
        StartOptions::default()
    }

    #[test]
    fn requirement_matching_supports_alternatives_and_prefix() {
        assert!(requirement_matches("arom", "arom|arom-tiny"));
        assert!(requirement_matches("arom-tiny", "arom|arom-tiny"));
        assert!(!requirement_matches("sc2", "arom|arom-tiny"));
        assert!(requirement_matches("2019.01.15", "2019.01.15"));
        assert!(!requirement_matches("2019.01.16", "2019.01.15"));
        assert!(requirement_matches("arom-tiny-v2", "arom*"));
        assert!(requirement_matches("0.5", "0.4|0.5"));
    }

    #[test]
    fn plan_skips_production_only_groups_and_adjusts_weight() {
        let commands = vec![
            command(r#"{"command":"require","group":"0","name":"product","value":"arom|arom-tiny"}"#),
            command(r#"{"command":"progress","group":"0","name":"weight","value":1000}"#),
            command(r#"{"command":"flash","group":"1","partition":"bootloader","image":"b.ubi","weight":400}"#),
            command(r#"{"command":"erase","group":"2","partition":"nvm","productionOnly":true,"weight":300}"#),
            command(r#"{"command":"erase","group":"3","partition":"fota_param","weight":100}"#),
            command(r#"{"command":"erase","group":"4","partition":"factory","productionOnly":true,"weight":200}"#),
        ];
        let plan = build_plan(&commands, &options());
        let kinds: Vec<String> = plan
            .commands
            .iter()
            .map(|c| format!("{}:{}", field_str(c, "command"), field_str(c, "group")))
            .collect();
        assert_eq!(
            kinds,
            vec![
                "require:0",
                "progress:0",
                "flash:1",
                "erase:3",
            ]
        );
        // 1000 - (300 + 200) = 500
        let progress = plan
            .commands
            .iter()
            .find(|c| field_str(c, "command") == "progress")
            .unwrap();
        assert_eq!(progress["value"], json!(500));
        assert_eq!(plan.total_weight, 500);
    }

    #[test]
    fn plan_production_mode_keeps_production_only_commands() {
        let commands = vec![
            command(r#"{"command":"progress","group":"0","name":"weight","value":1000}"#),
            command(r#"{"command":"erase","group":"2","partition":"nvm","productionOnly":true,"weight":300}"#),
            command(r#"{"command":"erase","group":"3","partition":"fota_param","weight":100}"#),
        ];
        let mut opts = options();
        opts.production_mode = true;
        let plan = build_plan(&commands, &opts);
        assert_eq!(plan.commands.len(), 3);
        let progress = plan
            .commands
            .iter()
            .find(|c| field_str(c, "command") == "progress")
            .unwrap();
        assert_eq!(progress["value"], json!(1000));
        assert_eq!(plan.total_weight, 1000);
    }

    #[test]
    fn plan_honours_disabled_groups_and_appends_completion_commands() {
        let commands = vec![
            command(r#"{"command":"progress","group":"0","name":"weight","value":1000}"#),
            command(r#"{"command":"flash","group":"2","partition":"cp","image":"cp.bin","weight":600}"#),
            command(r#"{"command":"erase","group":"3","partition":"fota_param","weight":100}"#),
            command(r#"{"command":"erase","group":"9","partition":"usr_fs","productionOnly":true,"weight":200}"#),
        ];
        let mut opts = options();
        opts.disabled_groups = vec!["2".to_string()];
        opts.reboot = true;
        opts.auto_boot = true;
        let plan = build_plan(&commands, &opts);
        let kinds: Vec<String> = plan
            .commands
            .iter()
            .map(|c| field_str(c, "command"))
            .collect();
        assert_eq!(kinds, vec!["progress", "erase", "reboot", "go"]);
        // disabled: group 2 (600) and group 9 (productionOnly, 200) => 1000 - 800
        let progress = plan
            .commands
            .iter()
            .find(|c| field_str(c, "command") == "progress")
            .unwrap();
        assert_eq!(progress["value"], json!(200));
        assert_eq!(plan.total_weight, 200);
    }

    #[test]
    fn identity_flash_is_forced_after_firmware_and_before_reboot() {
        let commands = vec![
            command(r#"{"command":"flash","group":"1","partition":"bootloader","image":"a.bin","weight":10}"#),
            command(r#"{"command":"flash","group":"2","partition":"user_app","image":"b.bin","weight":20}"#),
        ];
        let options = StartOptions {
            reboot: true,
            ..StartOptions::default()
        };
        let before = build_plan(&commands, &options);
        let original_weight = before.total_weight;
        let plan = with_identity_command(before);
        let kinds: Vec<(String, String)> = plan
            .commands
            .iter()
            .map(|item| (field_str(item, "command"), field_str(item, "partition")))
            .collect();
        assert_eq!(plan.total_weight, original_weight);
        assert_eq!(plan.commands.len(), 4);
        assert_eq!(field_str(&plan.commands[2], "partition"), "devcfg");
        assert_eq!(field_str(&plan.commands[2], "image"), RUNTIME_IDENTITY_IMAGE);
        assert_eq!(field_str(&plan.commands[3], "command"), "reboot");
        assert!(kinds.iter().any(|(kind, _)| kind == "flash"));
    }

    #[test]
    fn plan_falls_back_to_weight_sum_without_progress_command() {
        let commands = vec![
            command(r#"{"command":"flash","group":"2","partition":"cp","image":"cp.bin","weight":600}"#),
            command(r#"{"command":"erase","group":"3","partition":"fota_param","weight":100}"#),
        ];
        let plan = build_plan(&commands, &options());
        assert_eq!(plan.total_weight, 700);
    }

    #[test]
    fn prepare_partition_image_converts_cust_and_refreshes_crc() {
        let mut image = vec![0u8; 8 + 32 * 68 + 4];
        image[0..4].copy_from_slice(b"BTPA");
        image[4..8].copy_from_slice(&1u32.to_le_bytes());
        // entry 0: name "all", type "cust"
        image[8..11].copy_from_slice(b"all");
        image[8 + 32..8 + 36].copy_from_slice(b"cust");
        let prepared = prepare_partition_image(&image);
        assert_eq!(&prepared[8 + 32..8 + 36], b"raw\0");
        let crc_off = 8 + 32 * 68;
        let expected = crc32fast::hash(&prepared[..crc_off]);
        assert_eq!(
            u32::from_le_bytes(prepared[crc_off..crc_off + 4].try_into().unwrap()),
            expected
        );
        // Non-ptable data is returned unchanged.
        assert_eq!(prepare_partition_image(b"hello"), b"hello".to_vec());
    }

    #[test]
    fn real_package_plan_matches_reference_weights() {
        // `tests/fixtures/download.json` is the real 2021.04.06 CRANE package
        // command table (30 commands). Reference engine measurements:
        //   total weight              = 21,054,862
        //   dev mode disabled weight  =  1,572,864 (groups 4..7, productionOnly)
        //   dev mode adjusted weight  = 19,481,998
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("download.json");
        let raw = std::fs::read_to_string(&path).expect("read fixture download.json");
        let commands: Vec<Value> = serde_json::from_str(&raw).expect("parse fixture");
        assert_eq!(commands.len(), 30);

        let dev = build_plan(&commands, &options());
        assert_eq!(dev.total_weight, 19_481_998);
        assert!(dev.commands.len() < commands.len());
        for disabled_group in ["4", "5", "6", "7"] {
            assert!(
                dev.commands
                    .iter()
                    .all(|command| field_str(command, "group") != disabled_group),
                "group {disabled_group} should be disabled in upgrade mode"
            );
        }

        let mut production_options = options();
        production_options.production_mode = true;
        let production = build_plan(&commands, &production_options);
        assert_eq!(production.total_weight, 21_054_862);
        assert_eq!(production.commands.len(), 30);
        let progress = production
            .commands
            .iter()
            .find(|command| field_str(command, "command") == "progress")
            .expect("progress command");
        assert_eq!(progress["value"], json!(21_054_862));
    }
}

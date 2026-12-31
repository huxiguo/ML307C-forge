//! Fastboot-style command protocol spoken over the ASR SMUX transport.
//!
//! Reverse-engineered from the vendor engine (`aboot.dll`):
//!
//! * Commands are ASCII text sent as SMUX `ABOOT_CMD` (type 3) frames, e.g.
//!   `getvar:max-download-size`, `progress:01413a8e`, `download:00004648`,
//!   `verify`, `call`, `partition`, `erase:bootloader`, `flash:cp`,
//!   `complete`, `reboot`.
//! * Image data is sent as SMUX `ABOOT_DATA` (type 4) frames right after the
//!   device acknowledged `download:<8 hex size>` with `DATA<hex size>`.
//! * Device responses are text lines with a 4-byte status prefix:
//!   `OKAY<payload>`, `FAIL<reason>`, `DATA<hex size>`, `INFO<text>` (printed
//!   as `(flasher) <text>`) and `PROG<number>` (progress 0..=100).
//! * Asynchronous device log frames are surfaced separately by the transport
//!   link (`LinkEvent::Log`).
//!
//! This module is transport-agnostic: [`FastbootClient`] talks to a [`Link`]
//! implementation (the SMUX connection in `smux.rs`, or a mock in tests).

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// One event delivered by the frame transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    /// Asynchronous device log text (SMUX type 0 frame). The text usually
    /// contains one or more lines such as `[INFO: Preboot   ] ...`.
    Log(String),
    /// A fastboot response line (SMUX type 3 frame), e.g. `OKAY`, `FAIL...`,
    /// `DATA00004648`, `INFO...` or `PROG42`.
    Response(String),
    /// Raw data uploaded by the device (SMUX type 4 frame); unused while
    /// flashing, kept for completeness.
    Upload(Vec<u8>),
    /// The link was closed (device unplugged, I/O error, peer shutdown).
    Closed(String),
}

/// Transport link used by [`FastbootClient`].
///
/// Implementations must be safe to use from the session thread while a
/// background reader feeds events into the `recv` queue.
pub trait Link: Send {
    /// Send one command line as an `ABOOT_CMD` frame.
    fn send_command(&mut self, command: &str) -> Result<(), String>;
    /// Write unframed bytes to the underlying transport.
    ///
    /// Used only by the post-flash `AT+RESET` experiment. Links which cannot
    /// carry raw bytes reject the write instead of wrapping it as a command.
    fn send_raw(&mut self, _data: &[u8]) -> Result<(), String> {
        Err("raw transport writes are not supported by this link".to_string())
    }
    /// Send image data as `ABOOT_DATA` frames (splitting according to MTU).
    fn send_data(&mut self, data: &[u8]) -> Result<(), String>;
    /// Submit image data without forcing the transport to drain at the end.
    ///
    /// The default keeps simple/mock links immediate. Transports that can
    /// overlap queued writes override this and pair it with [`Link::flush_data`].
    fn send_data_deferred(&mut self, data: &[u8]) -> Result<(), String> {
        self.send_data(data)
    }
    /// Wait for all data submitted by [`Link::send_data_deferred`] to drain.
    /// Links without deferred buffering use this no-op default.
    fn flush_data(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// Wait up to `timeout` for the next link event.
    ///
    /// `Ok(None)` means the timeout elapsed without an event. `Err` means the
    /// link is broken.
    fn recv(&mut self, timeout: Duration) -> Result<Option<LinkEvent>, String>;
    /// Tear the link down (idempotent). Wakes any blocked `recv`.
    fn close(&mut self);
}

/// Log sink used by the client (the session prefixes device path/location).
pub type LogSink = Arc<dyn Fn(String) + Send + Sync>;
/// Progress sink: receives the device-reported progress percentage (0..=100).
pub type ProgressSink = Arc<dyn Fn(u32) + Send + Sync>;

/// Default timeout for one fastboot command round-trip (vendor default: 20s).
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
/// Timeout for the final `complete` command (device waits for background
/// erase/write operations). The vendor trace took ~8s; allow more headroom.
pub const COMPLETE_TIMEOUT: Duration = Duration::from_secs(180);
/// Amount of image data submitted to the transport in one call.
///
/// The SMUX link still splits each submission into `ABOOT_DATA` frames at the
/// negotiated MTU (1024 bytes on the vendor flasher). Submitting several
/// frames together is what lets the transport coalesce them into larger OS/USB
/// writes. Submitting one 1 KiB block at a time defeated that batching and
/// issued one serial write per block, which made real flashing much slower
/// than the vendor tool despite producing the same wire frames.
pub const DATA_SUBMIT_BYTES: usize = 64 * 1024;

/// Maximum time to wait for a final reset/boot acknowledgement or disconnect.
/// Normal devices either ACK or disconnect almost immediately; a longer wait
/// only delays this diagnostic and the compatibility fallback.
pub const POWER_ACTION_ACK_TIMEOUT: Duration = Duration::from_secs(3);

/// Raw AT command tried for the experimental post-flash reset path.
///
/// It deliberately has no SMUX/SLIP wrapper: after `complete`, the bytes are
/// written straight to the open serial port and must be consumed by the
/// firmware's AT interpreter.
pub const AT_RESET_COMMAND: &[u8] = b"AT+RESET\r\n";

/// How long to keep the port open after writing `AT+RESET`.
///
/// A real chip reset tears down USB CDC, so link closure is the positive
/// indication that the command took effect. Staying connected is reported as
/// failure instead of being counted as a successful reboot.
pub const AT_RESET_OBSERVE_TIMEOUT: Duration = Duration::from_secs(3);

const RESPONSE_TIMEOUT_PREFIX: &str = "等待设备响应超时";
const DEVICE_DISCONNECTED_PREFIX: &str = "设备连接已断开";
/// Polling granularity while waiting for a response.
const WAIT_SLICE: Duration = Duration::from_millis(50);

/// Response status parsed from a fastboot line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// `OKAY` with the payload that followed it (possibly empty).
    Okay(String),
    /// `DATA<hex size>`.
    Data(u64),
}

/// How a final power action was observed to take effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionOutcome {
    /// The device positively acknowledged the command.
    Acknowledged,
    /// The transport closed, which is expected when the device resets or
    /// re-enumerates before it can send the acknowledgement.
    Disconnected,
}

/// Fastboot protocol client over a [`Link`].
pub struct FastbootClient {
    link: Box<dyn Link>,
    log: LogSink,
    progress: ProgressSink,
    stop: Arc<AtomicBool>,
    timeout: Duration,
    complete_timeout: Duration,
    /// Terminal events observed while polling asynchronous progress during a
    /// data send. `wait_status` consumes these before reading the link again.
    pending_events: VecDeque<LinkEvent>,
}

impl FastbootClient {
    pub fn new(
        link: Box<dyn Link>,
        log: LogSink,
        progress: ProgressSink,
        stop: Arc<AtomicBool>,
    ) -> Self {
        Self {
            link,
            log,
            progress,
            stop,
            timeout: DEFAULT_COMMAND_TIMEOUT,
            complete_timeout: COMPLETE_TIMEOUT,
            pending_events: VecDeque::new(),
        }
    }

    /// Override the per-command round-trip timeout.
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    /// Override the timeout used for the final `complete` command.
    pub fn set_complete_timeout(&mut self, timeout: Duration) {
        self.complete_timeout = timeout;
    }

    fn log(&self, message: impl Into<String>) {
        (self.log)(message.into());
    }

    fn cancelled(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Send a command and wait for `OKAY`; returns the `OKAY` payload.
    pub fn command(&mut self, command: &str) -> Result<String, String> {
        self.command_with_timeout(command, self.timeout)
    }

    /// Send a command and wait for `OKAY` with an explicit timeout.
    pub fn command_with_timeout(
        &mut self,
        command: &str,
        timeout: Duration,
    ) -> Result<String, String> {
        self.link.send_command(command)?;
        match self.wait_status(None, timeout)? {
            Status::Okay(payload) => Ok(payload),
            Status::Data(_) => Err(format!("unexpected DATA response to command '{command}'")),
        }
    }

    /// `getvar:<name>` → payload after `OKAY` (trimmed of surrounding
    /// whitespace, as the vendor engine does for numeric variables).
    pub fn getvar(&mut self, name: &str) -> Result<String, String> {
        let command = format!("getvar:{name}");
        let payload = self.command(&command)?;
        Ok(payload.trim().to_string())
    }

    /// Query and parse `max-download-size`.
    pub fn get_max_download_size(&mut self) -> Result<u64, String> {
        let raw = self.getvar("max-download-size")?;
        parse_max_download_size(&raw).ok_or_else(|| format!("couldn't parse max-download-size '{raw}'"))
    }

    /// Download `data` as one `download:<size>` transaction.
    ///
    /// Sends `download:<8 hex size>`, waits for `DATA<hex size>` (or `OKAY`),
    /// submits the bytes in vendor-sized 1024-byte deferred blocks, and waits
    /// for the final `OKAY`.
    pub fn download(&mut self, data: &[u8]) -> Result<(), String> {
        let size = data.len();
        if size > u32::MAX as usize {
            return Err(format!("data size too large ({size})"));
        }
        let command = format!("download:{size:08x}");
        self.link.send_command(&command)?;
        // DATA is acknowledged with a size; OKAY is tolerated as well (some
        // bootloaders immediately accept the payload).
        match self.wait_status(Some(size as u64), self.timeout)? {
            Status::Data(accepted) => {
                if accepted > size as u64 {
                    return Err(format!("data size too large ({accepted})"));
                }
            }
            Status::Okay(_) => {}
        }
        // Submit large groups, not individual 1024-byte frames. SmuxLink still
        // puts the exact same MTU-sized ABOOT_DATA frames on the wire, but can
        // now encode several frames into each coalesced OS/USB write. Keep
        // checking for progress and cancellation between groups.
        let mut offset = 0usize;
        while offset < data.len() {
            if self.cancelled() {
                return Err("stopped".to_string());
            }
            let end = (offset + DATA_SUBMIT_BYTES).min(data.len());
            self.link.send_data_deferred(&data[offset..end])?;
            offset = end;
            self.drain_async_events()?;
        }
        // One physical drain boundary per download:<size> transaction.
        self.link.flush_data()?;
        match self.wait_status(None, self.timeout)? {
            Status::Okay(_) => Ok(()),
            Status::Data(_) => Err("unexpected DATA response after payload".to_string()),
        }
    }

    /// Send the final `complete` command (waits for background operations).
    pub fn complete(&mut self) -> Result<(), String> {
        self.link.send_command("complete")?;
        match self.wait_status(None, self.complete_timeout)? {
            Status::Okay(_) => Ok(()),
            Status::Data(_) => Err("unexpected DATA response to complete".to_string()),
        }
    }

    /// Send one final power action and classify its result.
    ///
    /// Only a positive acknowledgement or an observed transport disconnect is
    /// success. A device which stays connected and silent is not considered
    /// rebooted; the old implementation incorrectly turned that timeout into
    /// `OKAY`.
    fn power_action(
        &mut self,
        command: &str,
        label: &str,
    ) -> Result<CompletionOutcome, String> {
        self.link.send_command(command)?;
        let timeout = self.timeout.min(POWER_ACTION_ACK_TIMEOUT);
        match self.wait_status(None, timeout) {
            Ok(Status::Okay(_)) => Ok(CompletionOutcome::Acknowledged),
            Ok(Status::Data(_)) => {
                Err(format!("unexpected DATA response to {command}"))
            }
            Err(err) => {
                if self.cancelled() || err == "stopped" {
                    Err("stopped".to_string())
                } else if err.starts_with(RESPONSE_TIMEOUT_PREFIX) {
                    Err(format!("设备仍在运行但未确认{label}：{err}"))
                } else if err.starts_with(DEVICE_DISCONNECTED_PREFIX) {
                    // The reset path often wins the race against the command's
                    // OKAY frame. Losing the link here is positive evidence
                    // that the device reset/re-enumerated.
                    Ok(CompletionOutcome::Disconnected)
                } else {
                    Err(err)
                }
            }
        }
    }

    /// Ask the device to boot the newly flashed system.
    pub fn go(&mut self) -> Result<CompletionOutcome, String> {
        self.power_action("go", "启动")
    }

    /// Send `AT+RESET` directly over the serial transport and wait until the
    /// device disconnects.
    ///
    /// This intentionally bypasses the flasher command protocol. Keep the port
    /// open while waiting so the OS can deliver the complete line; a chip reset
    /// normally removes the USB CDC device and turns the reader into a
    /// [`LinkEvent::Closed`]. No disconnect within the timeout means the
    /// command was not confirmed, even if the driver accepted the bytes.
    pub fn reset_via_at(&mut self) -> Result<(), String> {
        if self.cancelled() {
            return Err("stopped".to_string());
        }
        self.link.send_raw(AT_RESET_COMMAND)?;

        let observe_for = self.timeout.min(AT_RESET_OBSERVE_TIMEOUT);
        let deadline = Instant::now() + observe_for;
        while Instant::now() < deadline {
            if self.cancelled() {
                return Err("stopped".to_string());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let slice = remaining.min(Duration::from_millis(50));
            match self.link.recv(slice) {
                Ok(Some(LinkEvent::Closed(_))) => return Ok(()),
                Ok(Some(event)) => {
                    // Drain any flasher logs/responses already in flight. A
                    // normal AT "OK" is raw text and is intentionally not
                    // parsed as an ABOOT status line.
                    let _ = self.handle_link_event(event, None)?;
                }
                Ok(None) => {}
                Err(err) if self.cancelled() || err.contains("stopped") => {
                    return Err("stopped".to_string())
                }
                Err(err) => return Err(format!("AT+RESET 后串口异常断开：{err}")),
            }
        }
        Err(format!(
            "已发送 AT+RESET，但 {:.1}s 内未观察到设备断开，无法确认已重启",
            observe_for.as_secs_f64()
        ))
    }

    /// Close the underlying link.
    pub fn close(&mut self) {
        self.link.close();
    }

    /// Consume already-queued log/progress events without blocking.
    ///
    /// A final `OKAY`/`FAIL` (or any malformed/unknown response) is retained and
    /// handled in order by `wait_status`; only asynchronous `INFO`/`PROG`
    /// responses are acted on here.
    fn drain_async_events(&mut self) -> Result<(), String> {
        loop {
            if self.cancelled() {
                return Err("stopped".to_string());
            }
            let event = match self.link.recv(Duration::ZERO) {
                Ok(event) => event,
                Err(err) => {
                    if self.cancelled() || err.contains("stopped") {
                        return Err("stopped".to_string());
                    }
                    return Err(format!("设备连接已断开：{err}"));
                }
            };
            let Some(event) = event else {
                return Ok(());
            };
            if let LinkEvent::Response(raw) = &event {
                let line = raw.trim_end_matches(['\r', '\n', '\0']);
                if !line.is_empty() && !line.starts_with("INFO") && !line.starts_with("PROG") {
                    self.pending_events.push_back(event);
                    return Ok(());
                }
            }
            // Logs/INFO/PROG are asynchronous and safe to apply immediately.
            // Closed/Upload are handled by the same common event path.
            let _ = self.handle_link_event(event, None)?;
        }
    }

    /// Apply one link event. Returns a terminal fastboot status when one is
    /// reached; asynchronous logs/progress return `None`.
    fn handle_link_event(
        &mut self,
        event: LinkEvent,
        max_data: Option<u64>,
    ) -> Result<Option<Status>, String> {
        match event {
            LinkEvent::Log(text) => {
                for line in text.lines() {
                    let line = line.trim_end_matches('\r');
                    if !line.is_empty() {
                        self.log(format!("#=> {line}"));
                    }
                }
                Ok(None)
            }
            LinkEvent::Upload(_) => {
                // Only used by `upload`/read-back, which the flasher does not use.
                Ok(None)
            }
            LinkEvent::Closed(reason) => Err(format!("设备连接已断开：{reason}")),
            LinkEvent::Response(raw) => {
                let line = raw.trim_end_matches(['\r', '\n', '\0']);
                if line.is_empty() {
                    return Ok(None);
                }
                if line.len() < 4 {
                    return Err(format!("status malformed ({} bytes)", line.len()));
                }
                let (status, rest) = line.split_at(4);
                match status {
                    "INFO" => {
                        self.log(format!("(flasher) {rest}"));
                        Ok(None)
                    }
                    "PROG" => {
                        if let Some(percent) = parse_progress(rest) {
                            (self.progress)(percent);
                        }
                        Ok(None)
                    }
                    "OKAY" => Ok(Some(Status::Okay(rest.to_string()))),
                    "FAIL" => {
                        if rest.is_empty() {
                            Err("remote failure".to_string())
                        } else {
                            Err(format!("remote: {rest}"))
                        }
                    }
                    "DATA" => {
                        let Some(limit) = max_data else {
                            return Err("unknown status code: DATA".to_string());
                        };
                        let Some(size) = parse_data_size(rest) else {
                            return Err(format!("status malformed: DATA{rest}"));
                        };
                        if size > limit {
                            return Err(format!("data size too large ({size})"));
                        }
                        Ok(Some(Status::Data(size)))
                    }
                    other => Err(format!("unknown status code: {other}")),
                }
            }
        }
    }

    /// Read events until a terminal status (`OKAY`/`FAIL`/`DATA`) arrives.
    fn wait_status(
        &mut self,
        max_data: Option<u64>,
        timeout: Duration,
    ) -> Result<Status, String> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.cancelled() {
                return Err("stopped".to_string());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(format!("等待设备响应超时（{} ms）", timeout.as_millis()));
            }
            let slice = (deadline - now).min(WAIT_SLICE);
            let event = if let Some(event) = self.pending_events.pop_front() {
                Some(event)
            } else {
                match self.link.recv(slice) {
                    Ok(event) => event,
                    Err(err) => {
                        if self.cancelled() || err.contains("stopped") {
                            return Err("stopped".to_string());
                        }
                        return Err(format!("设备连接已断开：{err}"));
                    }
                }
            };
            let Some(event) = event else { continue };
            if let Some(status) = self.handle_link_event(event, max_data)? {
                return Ok(status);
            }
        }
    }
}

/// Parse the `max-download-size` value. Accepts decimal (`64768`) and
/// hexadecimal (`0x0000fd00` / `0000FD00`).
pub fn parse_max_download_size(raw: &str) -> Option<u64> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    parse_unsigned(text)
}

/// Parse an unsigned integer that may be decimal or `0x`-prefixed hex.
///
/// Unlike the vendor code we also accept bare hex strings containing A-F
/// (some bootloaders answer `max-download-size` in implicit hex) and decimal
/// strings with leading zeros.
pub fn parse_unsigned(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if let Some(hex) = lower.strip_prefix("0x") {
        return u64::from_str_radix(hex, 16).ok();
    }
    if let Ok(value) = text.parse::<u64>() {
        return Some(value);
    }
    // Implicit hex (e.g. "0000FD00") — only when the digits are valid hex.
    u64::from_str_radix(&lower, 16).ok()
}

/// Parse the payload of a `DATA` response (`<hex size>`).
pub fn parse_data_size(rest: &str) -> Option<u64> {
    let text = rest.trim();
    let lower = text.to_ascii_lowercase();
    let hex = lower.strip_prefix("0x").unwrap_or(&lower);
    if hex.is_empty() {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

/// Parse the payload of a `PROG` response (decimal or hex, 0..=100).
pub fn parse_progress(rest: &str) -> Option<u32> {
    let value = parse_unsigned(rest.trim())?;
    if value <= 100 {
        Some(value as u32)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Tests (mock link)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Scripted link for unit tests. Each `send_command` pops the next
    /// response script; `download:<size>` scripts may include a `DATA` ack
    /// followed by the final `OKAY`.
    struct MockLink {
        sent_commands: Vec<String>,
        sent_data: Vec<Vec<u8>>,
        events: VecDeque<LinkEvent>,
        commands_seen: usize,
        script: Vec<Vec<LinkEvent>>,
        close_called: bool,
    }

    impl MockLink {
        fn new(script: Vec<Vec<LinkEvent>>) -> Self {
            Self {
                sent_commands: Vec::new(),
                sent_data: Vec::new(),
                events: VecDeque::new(),
                commands_seen: 0,
                script,
                close_called: false,
            }
        }
    }

    impl Link for MockLink {
        fn send_command(&mut self, command: &str) -> Result<(), String> {
            self.sent_commands.push(command.to_string());
            if let Some(events) = self.script.get(self.commands_seen) {
                self.events.extend(events.iter().cloned());
            }
            self.commands_seen += 1;
            Ok(())
        }

        fn send_data(&mut self, data: &[u8]) -> Result<(), String> {
            self.sent_data.push(data.to_vec());
            Ok(())
        }

        fn recv(&mut self, _timeout: Duration) -> Result<Option<LinkEvent>, String> {
            Ok(self.events.pop_front())
        }

        fn close(&mut self) {
            self.close_called = true;
        }
    }

    fn response(text: &str) -> LinkEvent {
        LinkEvent::Response(text.to_string())
    }

    fn client(script: Vec<Vec<LinkEvent>>) -> (FastbootClient, Arc<std::sync::Mutex<Vec<String>>>) {
        let mut link = MockLink::new(script);
        // Move scripted events into the link before boxing.
        let events: VecDeque<LinkEvent> = std::mem::take(&mut link.events);
        link.events = events;
        let logs: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let logs2 = logs.clone();
        let log: LogSink = Arc::new(move |message| logs2.lock().unwrap().push(message));
        let progress: Arc<std::sync::Mutex<Vec<u32>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let progress2 = progress.clone();
        let progress_sink: ProgressSink = Arc::new(move |value| progress2.lock().unwrap().push(value));
        let client = FastbootClient::new(
            Box::new(link),
            log,
            progress_sink,
            Arc::new(AtomicBool::new(false)),
        );
        (client, logs)
    }

    #[test]
    fn getvar_returns_okay_payload() {
        let (mut c, _logs) = client(vec![vec![response("OKAY  arom  ")]]);
        assert_eq!(c.getvar("product").unwrap(), "arom");
    }

    #[test]
    fn getvar_max_download_size_decimal() {
        let (mut c, _) = client(vec![vec![response("OKAY64768")]]);
        assert_eq!(c.get_max_download_size().unwrap(), 64768);
    }

    #[test]
    fn getvar_max_download_size_hex_and_bare_hex() {
        assert_eq!(parse_max_download_size("0x0000fd00"), Some(64768));
        assert_eq!(parse_max_download_size("0000FD00"), Some(64768));
        assert_eq!(parse_max_download_size(" 64768 "), Some(64768));
        assert_eq!(parse_max_download_size("0"), Some(0));
        assert_eq!(parse_max_download_size("nope"), None);
    }

    #[test]
    fn fail_maps_to_remote_error() {
        let (mut c, _) = client(vec![vec![response("FAILbad thing")]]);
        let err = c.command("verify").unwrap_err();
        assert!(err.contains("remote: bad thing"), "{err}");
    }

    #[test]
    fn fail_without_reason_maps_to_remote_failure() {
        let (mut c, _) = client(vec![vec![response("FAIL")]]);
        assert_eq!(c.command("verify").unwrap_err(), "remote failure");
    }

    #[test]
    fn info_and_prog_are_handled_before_okay() {
        let (mut c, logs) = client(vec![vec![
            response("INFO(flasher) writing 'cp' scheduled in background"),
            response("PROG42"),
            response("OKAY"),
        ]]);
        assert_eq!(c.command("flash:cp").unwrap(), "");
        // PROG callback: re-run via a custom progress capture.
        let mut link_events = vec![
            response("INFOhello"),
            response("PROG7"),
            response("OKAY"),
        ];
        let progress: Arc<std::sync::Mutex<Vec<u32>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let progress2 = progress.clone();
        let log: LogSink = Arc::new(|_| {});
        let mut c2 = FastbootClient::new(
            Box::new(ScriptLink::new(std::mem::take(&mut link_events))),
            log,
            Arc::new(move |v| progress2.lock().unwrap().push(v)),
            Arc::new(AtomicBool::new(false)),
        );
        c2.command("flash:cp").unwrap();
        assert_eq!(&*progress.lock().unwrap(), &[7]);
        let logs = logs.lock().unwrap();
        assert!(logs.iter().any(|l| l.contains("(flasher)")), "{logs:?}");
    }

    struct ScriptLink {
        events: VecDeque<LinkEvent>,
    }

    impl ScriptLink {
        fn new(events: Vec<LinkEvent>) -> Self {
            Self {
                events: events.into(),
            }
        }
    }

    impl Link for ScriptLink {
        fn send_command(&mut self, _command: &str) -> Result<(), String> {
            Ok(())
        }
        fn send_data(&mut self, _data: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn recv(&mut self, _timeout: Duration) -> Result<Option<LinkEvent>, String> {
            Ok(self.events.pop_front())
        }
        fn close(&mut self) {}
    }

    #[test]
    fn download_sends_command_data_and_waits_okay() {
        let (mut c, _) = client(vec![vec![response("DATA00000003"), response("OKAY")]]);
        c.download(&[1, 2, 3]).unwrap();
        // The mock doesn't expose internals, so verify via a recording link.
        let link = RecordingLink::new(vec![vec![response("DATA00000a00"), response("OKAY")]]);
        let state = link.state.clone();
        let log: LogSink = Arc::new(|_| {});
        let mut c = FastbootClient::new(
            Box::new(link),
            log,
            Arc::new(|_| {}),
            Arc::new(AtomicBool::new(false)),
        );
        let payload: Vec<u8> = (0..2560u32).map(|i| (i % 251) as u8).collect();
        c.download(&payload).unwrap();
        let state = state.lock().unwrap();
        assert_eq!(state.commands, vec!["download:00000a00".to_string()]);
        let reassembled: Vec<u8> = state.data.iter().flatten().copied().collect();
        assert_eq!(reassembled, payload);
        // A small transaction is submitted once; SmuxLink performs the
        // negotiated-MTU framing before writing it to the transport.
        assert_eq!(state.data.iter().map(Vec::len).collect::<Vec<_>>(), vec![2560]);
        assert_eq!(state.flushes, 1);
    }

    struct RecordingState {
        commands: Vec<String>,
        raw_writes: Vec<Vec<u8>>,
        data: Vec<Vec<u8>>,
        flushes: usize,
        timeline: Vec<String>,
    }

    struct RecordingLink {
        state: Arc<std::sync::Mutex<RecordingState>>,
        script: VecDeque<Vec<LinkEvent>>,
        events: VecDeque<LinkEvent>,
    }

    impl RecordingLink {
        fn new(script: Vec<Vec<LinkEvent>>) -> Self {
            Self {
                state: Arc::new(std::sync::Mutex::new(RecordingState {
                    commands: Vec::new(),
                    raw_writes: Vec::new(),
                    data: Vec::new(),
                    flushes: 0,
                    timeline: Vec::new(),
                })),
                script: script.into(),
                events: VecDeque::new(),
            }
        }
    }

    impl Link for RecordingLink {
        fn send_command(&mut self, command: &str) -> Result<(), String> {
            self.state.lock().unwrap().commands.push(command.to_string());
            if let Some(evts) = self.script.pop_front() {
                self.events.extend(evts);
            }
            Ok(())
        }
        fn send_raw(&mut self, data: &[u8]) -> Result<(), String> {
            self.state.lock().unwrap().raw_writes.push(data.to_vec());
            if let Some(evts) = self.script.pop_front() {
                self.events.extend(evts);
            }
            Ok(())
        }
        fn send_data(&mut self, data: &[u8]) -> Result<(), String> {
            let mut state = self.state.lock().unwrap();
            state.timeline.push(format!("send:{}", data.len()));
            state.data.push(data.to_vec());
            Ok(())
        }
        fn flush_data(&mut self) -> Result<(), String> {
            let mut state = self.state.lock().unwrap();
            state.flushes += 1;
            state.timeline.push("flush".to_string());
            Ok(())
        }
        fn recv(&mut self, _timeout: Duration) -> Result<Option<LinkEvent>, String> {
            Ok(self.events.pop_front())
        }
        fn close(&mut self) {}
    }

    #[test]
    fn download_submits_large_groups_reports_progress_and_flushes_once() {
        let payload_len = DATA_SUBMIT_BYTES + 123;
        let link = RecordingLink::new(vec![vec![
            response(&format!("DATA{payload_len:08x}")),
            response("PROG11"),
            response("PROG22"),
            response("OKAY"),
        ]]);
        let state = link.state.clone();
        let progress_state = state.clone();
        let mut client = FastbootClient::new(
            Box::new(link),
            Arc::new(|_| {}),
            Arc::new(move |value| {
                progress_state
                    .lock()
                    .unwrap()
                    .timeline
                    .push(format!("progress:{value}"));
            }),
            Arc::new(AtomicBool::new(false)),
        );

        let payload = vec![0x5a; payload_len];
        client.download(&payload).unwrap();

        let state = state.lock().unwrap();
        assert_eq!(
            state.data.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![DATA_SUBMIT_BYTES, 123]
        );
        assert_eq!(state.data.iter().flatten().copied().collect::<Vec<_>>(), payload);
        assert_eq!(state.flushes, 1);
        assert_eq!(
            state.timeline,
            vec![
                format!("send:{DATA_SUBMIT_BYTES}"),
                "progress:11".to_string(),
                "progress:22".to_string(),
                "send:123".to_string(),
                "flush".to_string(),
            ]
        );
    }

    #[test]
    fn at_reset_writes_raw_command_and_requires_port_disconnect() {
        let link = RecordingLink::new(vec![vec![LinkEvent::Closed(
            "USB reset / re-enumeration".to_string(),
        )]]);
        let state = link.state.clone();
        let logs: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let logs2 = logs.clone();
        let mut client = FastbootClient::new(
            Box::new(link),
            Arc::new(move |line| logs2.lock().unwrap().push(line)),
            Arc::new(|_| {}),
            Arc::new(AtomicBool::new(false)),
        );
        client.set_timeout(Duration::from_millis(100));

        client.reset_via_at().unwrap();
        let state = state.lock().unwrap();
        assert!(state.commands.is_empty(), "AT must not be SMUX/ABOOT framed");
        assert_eq!(state.raw_writes, vec![b"AT+RESET\r\n".to_vec()]);
        drop(state);
        assert!(logs.lock().unwrap().is_empty());
    }

    #[test]
    fn at_reset_without_disconnect_is_not_false_success() {
        let link = RecordingLink::new(vec![vec![]]);
        let state = link.state.clone();
        let mut client = FastbootClient::new(
            Box::new(link),
            Arc::new(|_| {}),
            Arc::new(|_| {}),
            Arc::new(AtomicBool::new(false)),
        );
        client.set_timeout(Duration::from_millis(25));

        let err = client.reset_via_at().unwrap_err();
        assert!(err.contains("未观察到设备断开"), "{err}");
        assert_eq!(
            state.lock().unwrap().raw_writes,
            vec![b"AT+RESET\r\n".to_vec()]
        );
    }

    #[test]
    fn silent_go_is_an_error_not_false_success() {
        let (mut client, _) = client(vec![vec![]]);
        client.set_timeout(Duration::from_millis(20));
        let err = client.go().unwrap_err();
        assert!(err.contains("未确认启动"), "{err}");
    }

    #[test]
    fn data_response_larger_than_requested_is_rejected() {
        let (mut c, _) = client(vec![vec![response("DATA00001000")]]);
        let err = c.download(&[0u8; 16]).unwrap_err();
        assert!(err.contains("data size too large"), "{err}");
    }

    #[test]
    fn malformed_and_unknown_statuses_are_reported() {
        let (mut c, _) = client(vec![vec![response("OK")]]);
        assert!(c.command("x").unwrap_err().contains("malformed"));

        let (mut c, _) = client(vec![vec![response("WHAT")]]);
        assert!(c.command("x").unwrap_err().contains("unknown status code"));

        let (mut c, _) = client(vec![vec![response("DATA00000010")]]);
        assert!(c.command("x").unwrap_err().contains("unknown status code: DATA"));
    }

    #[test]
    fn timeout_is_reported() {
        let (mut c, _) = client(vec![vec![]]);
        c.set_timeout(Duration::from_millis(20));
        let err = c.command("verify").unwrap_err();
        assert!(err.contains("超时"), "{err}");
    }

    #[test]
    fn progress_out_of_range_is_ignored() {
        assert_eq!(parse_progress("100"), Some(100));
        assert_eq!(parse_progress("101"), None);
        assert_eq!(parse_progress("0x2a"), Some(42));
        assert_eq!(parse_progress("abc"), None);
    }

    #[test]
    fn device_log_frames_are_prefixed() {
        let logs: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let logs2 = logs.clone();
        let log: LogSink = Arc::new(move |s| logs2.lock().unwrap().push(s));
        let mut c = FastbootClient::new(
            Box::new(ScriptLink::new(vec![
                LinkEvent::Log("[INFO: Preboot   ] hello".to_string()),
                response("OKAY"),
            ])),
            log,
            Arc::new(|_| {}),
            Arc::new(AtomicBool::new(false)),
        );
        c.command("call").unwrap();
        assert_eq!(&*logs.lock().unwrap(), &["#=> [INFO: Preboot   ] hello".to_string()]);
    }
}

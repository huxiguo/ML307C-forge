//! SMUX frame codec, preamble/HELLO handshake and threaded session connection.
//!
//! Wire protocol (reverse-engineered from the vendor `libaboot` / main engine):
//!
//! * **Preamble** (raw bytes, *not* SMUX framed):
//!   * Host sends `UUUU` + `0x7E` (5 bytes, **no leading `0x7E`**) every ~100 ms.
//!   * Device answers with a `UABT` token delimited by `0x7E` on both sides
//!     (e.g. `7E 55 41 42 54 7E`, or repeated `UABT~` streams).
//!   * Host switches to SMUX mode, sends raw `UABT` + `0x7E` (again no leading
//!     `0x7E`), and waits for `UABT` again.
//!   * Host sends the SMUX `HELLO` frame (type 1, payload = 2-byte big-endian
//!     host MTU, 2000 by default); the device answers with `HELLO_REPLY`
//!     (type 2, payload = 2-byte big-endian device MTU). Session is RUNNING.
//! * **Frames**: `0x7E` delimiter, `0x7D` escape. A non-zero frame type is
//!   encoded as `0x7D` + `0x20 | type`; type 0 (raw/STDIO) has no marker.
//!   Payload escaping: `0x7E` → `0x7D 0x5E`, `0x7D` → `0x7D 0x5D`.
//!   Frame layout: `7E [7D 2n] <escaped payload> 7E`.
//!   Frame types: 0 raw/STDIO, 1 HELLO, 2 HELLO_REPLY, 3 ABOOT_CMD,
//!   4 ABOOT_DATA, 5 HEART_BEAT.
//! * **Running**: host commands are type 3 ASCII frames (`getvar:...`,
//!   `download:...`, `flash:...`); image bytes are type 4 frames with payload
//!   ≤ negotiated MTU. Device responses are type 3 text lines (`OKAY...`,
//!   `FAIL...`, `DATA...`, `INFO...`, `PROG...`); async device logs are raw
//!   type 0 text frames; type 5 heartbeats are ignored.
//!
//! The module is layered so it can be used in different ways:
//!
//! 1. [`FrameType`] / [`Frame`] / [`encode_frame`] / [`FrameDecoder`] — pure
//!    codec, no I/O. [`PreambleParser`] parses the raw delimiter-bounded
//!    4-byte preamble tokens.
//! 2. [`Handshake`] — pure, deterministic preamble + HELLO state machine
//!    (`Instant` is passed in, no threads/sleeps). Feed it tokens and decoded
//!    frames, call [`Handshake::on_tick`], perform the returned
//!    [`HandshakeAction`]s.
//! 3. [`SmuxConnection`] — owns an internal reader thread over a
//!    [`TransportIo`] (see [`crate::serial`]), runs the handshake, pushes
//!    typed [`ConnectionEvent`]s into a queue (`recv_event` / `recv_frame`),
//!    and exposes `send_command` / `send_data` / `disconnect`.
//! 4. [`SmuxLink`] — adapter implementing [`crate::fastboot::Link`] (the
//!    interface consumed by the fastboot/session layer), built from a
//!    [`SmuxConnection`] or directly from a serial port.
//! 5. [`MockSmuxDevice`] + [`crate::serial::memory_pair`] — an in-memory fake
//!    device that speaks the same preamble/HELLO handshake and SMUX frames,
//!    for tests and simulators.
//!
//! ## Vendor quirks honoured by the decoder
//!
//! The vendor receiver state machine ignores a delimiter that arrives while
//! the current frame payload is empty (`WAIT` stays in `IN_FRAME` instead of
//! resetting), so consecutive `0x7E` bytes are harmless and a trailing-only
//! preamble token (`UABT~`) followed by a normal framed message
//! (`7E 7D 22 ... 7E`) still decodes correctly. An empty frame (e.g. `7E 7E`)
//! is never dispatched; only frames with a non-empty payload are emitted.
//! Escape sequences that are not `0x20..=0x25`, `0x5D` or `0x5E` are ignored.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serialport::SerialPort;

use crate::fastboot::{Link, LinkEvent};
use crate::serial::{SerialTransport, TransportError, TransportIo};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Frame delimiter / start / end marker.
pub const FRAME_DELIMITER: u8 = 0x7E;
/// Escape byte.
pub const FRAME_ESCAPE: u8 = 0x7D;
/// Escaped `0x7E`.
pub const ESCAPE_DELIMITER: u8 = 0x5E;
/// Escaped `0x7D`.
pub const ESCAPE_ESCAPE: u8 = 0x5D;
/// Base value of the frame-type marker (`0x7D`, `0x20 | type`).
pub const TYPE_MARKER_MASK: u8 = 0x20;

/// Host MTU advertised in the HELLO frame (vendor default, `0x07D0`).
pub const DEFAULT_HOST_MTU: u16 = 2000;
/// Safety cap for a single received frame payload (configurable per decoder).
pub const DEFAULT_MAX_FRAME_PAYLOAD: usize = 1 << 20;
/// Raw preamble token the host sends repeatedly to wake/probe the device.
pub const DEFAULT_PROBE_TOKEN: [u8; 4] = *b"UUUU";
/// Raw preamble token the device answers with.
pub const DEFAULT_DEVICE_TOKEN: [u8; 4] = *b"UABT";
/// Raw preamble token the host sends back to acknowledge the device banner.
pub const DEFAULT_ACK_TOKEN: [u8; 4] = *b"UABT";

/// Default interval for preamble probe/ack retries and HELLO retries (vendor: 100 ms).
pub const DEFAULT_PROBE_INTERVAL: Duration = Duration::from_millis(100);
/// Default interval between HELLO retries.
pub const DEFAULT_HELLO_INTERVAL: Duration = Duration::from_millis(100);
/// Default handshake timeout (vendor link-loss timer: 6000 ms).
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(6000);
/// Default inactivity timeout while RUNNING (vendor: 6000 ms; `None` disables).
pub const DEFAULT_LINK_TIMEOUT: Duration = Duration::from_millis(6000);
/// Default read polling granularity of the reader thread.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Default target size of one coalesced serial write (multiple frames per write).
///
/// 64 KiB lets a full-speed USB bulk write run for several milliseconds per
/// syscall while remaining well inside the serial driver's 200 ms write
/// timeout. The SMUX wire format is unchanged; only the number of OS writes
/// used to carry the same frames is reduced.
pub const DEFAULT_TX_BATCH_BYTES: usize = 64 * 1024;

const MIN_INTERVAL: Duration = Duration::from_millis(1);

// ---------------------------------------------------------------------------
// Frame types / frame
// ---------------------------------------------------------------------------

/// SMUX frame type (`smux_frame_type_t` in the vendor headers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FrameType {
    /// Type 0: raw / STDIO. Used for the preamble and asynchronous device logs.
    Stdio = 0,
    /// Type 1: HELLO (2-byte big-endian MTU).
    Hello = 1,
    /// Type 2: HELLO_REPLY (2-byte big-endian MTU).
    HelloReply = 2,
    /// Type 3: ABOOT command text / response line.
    AbootCmd = 3,
    /// Type 4: ABOOT image data / upload data.
    AbootData = 4,
    /// Type 5: HEART_BEAT (ignored by the vendor engine on receive).
    HeartBeat = 5,
}

impl FrameType {
    /// All defined frame types in numeric order.
    pub const ALL: [FrameType; 6] = [
        FrameType::Stdio,
        FrameType::Hello,
        FrameType::HelloReply,
        FrameType::AbootCmd,
        FrameType::AbootData,
        FrameType::HeartBeat,
    ];

    /// Numeric wire value (0..=5).
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Parse a numeric frame type; returns `None` for unknown values.
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(FrameType::Stdio),
            1 => Some(FrameType::Hello),
            2 => Some(FrameType::HelloReply),
            3 => Some(FrameType::AbootCmd),
            4 => Some(FrameType::AbootData),
            5 => Some(FrameType::HeartBeat),
            _ => None,
        }
    }

    /// The `0x7D`, `0x20 | type` marker bytes, or `None` for type 0 (raw).
    pub const fn wire_marker(self) -> Option<u8> {
        match self {
            FrameType::Stdio => None,
            other => Some(TYPE_MARKER_MASK | other as u8),
        }
    }
}

impl TryFrom<u8> for FrameType {
    type Error = u8;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::from_u8(value).ok_or(value)
    }
}

impl fmt::Display for FrameType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            FrameType::Stdio => "Stdio",
            FrameType::Hello => "Hello",
            FrameType::HelloReply => "HelloReply",
            FrameType::AbootCmd => "AbootCmd",
            FrameType::AbootData => "AbootData",
            FrameType::HeartBeat => "HeartBeat",
        };
        write!(f, "{name}({})", self.as_u8())
    }
}

/// One decoded or to-be-encoded SMUX frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub frame_type: FrameType,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(frame_type: FrameType, payload: impl Into<Vec<u8>>) -> Self {
        Self {
            frame_type,
            payload: payload.into(),
        }
    }

    /// Raw/STDIO frame (type 0).
    pub fn stdio(payload: impl Into<Vec<u8>>) -> Self {
        Self::new(FrameType::Stdio, payload)
    }

    /// HELLO frame carrying a 2-byte big-endian MTU.
    pub fn hello(mtu: u16) -> Self {
        Self::new(FrameType::Hello, mtu.to_be_bytes().to_vec())
    }

    /// HELLO_REPLY frame carrying a 2-byte big-endian MTU.
    pub fn hello_reply(mtu: u16) -> Self {
        Self::new(FrameType::HelloReply, mtu.to_be_bytes().to_vec())
    }

    /// ABOOT_CMD frame (type 3) with ASCII command text.
    pub fn aboot_cmd(command: impl AsRef<str>) -> Self {
        Self::new(FrameType::AbootCmd, command.as_ref().as_bytes().to_vec())
    }

    /// ABOOT_DATA frame (type 4) with raw image bytes.
    pub fn aboot_data(data: impl Into<Vec<u8>>) -> Self {
        Self::new(FrameType::AbootData, data)
    }

    /// HEART_BEAT frame (type 5).
    pub fn heart_beat(payload: impl Into<Vec<u8>>) -> Self {
        Self::new(FrameType::HeartBeat, payload)
    }

    /// Lossy text view of the payload (for command/response/log frames).
    pub fn payload_text(&self) -> String {
        String::from_utf8_lossy(&self.payload).into_owned()
    }

    /// Interpret a 1/2-byte MTU payload (`HELLO` / `HELLO_REPLY`).
    pub fn mtu(&self) -> Option<u16> {
        parse_mtu_payload(&self.payload)
    }
}

/// Extract the big-endian MTU from a `HELLO` / `HELLO_REPLY` payload.
///
/// Requires at least two bytes; extra trailing bytes are ignored (the device
/// sends exactly two).
pub fn parse_mtu_payload(payload: &[u8]) -> Option<u16> {
    if payload.len() < 2 {
        return None;
    }
    Some(u16::from_be_bytes([payload[0], payload[1]]))
}

// ---------------------------------------------------------------------------
// Encoder
// ---------------------------------------------------------------------------

/// Encode one SMUX frame into wire bytes.
///
/// `encode_frame(FrameType::Stdio, b"UUUU")` → `[7E, 55, 55, 55, 55, 7E]`;
/// `encode_frame(FrameType::Hello, &[0x07, 0xD0])` → `[7E, 7D, 21, 07, D0, 7E]`.
pub fn encode_frame(frame_type: FrameType, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 8);
    encode_frame_into(frame_type, payload, &mut out);
    out
}

/// Append one encoded SMUX frame to `out` (avoids an intermediate allocation
/// when coalescing several frames into one serial write).
pub fn encode_frame_into(frame_type: FrameType, payload: &[u8], out: &mut Vec<u8>) {
    out.push(FRAME_DELIMITER);
    if let Some(marker) = frame_type.wire_marker() {
        out.push(FRAME_ESCAPE);
        out.push(marker);
    }
    for &byte in payload {
        match byte {
            FRAME_DELIMITER => {
                out.push(FRAME_ESCAPE);
                out.push(ESCAPE_DELIMITER);
            }
            FRAME_ESCAPE => {
                out.push(FRAME_ESCAPE);
                out.push(ESCAPE_ESCAPE);
            }
            other => out.push(other),
        }
    }
    out.push(FRAME_DELIMITER);
}

/// Encode several frames back-to-back into one buffer.
pub fn encode_frames(frames: &[Frame]) -> Vec<u8> {
    let capacity = frames.iter().map(|frame| frame.payload.len() + 8).sum();
    let mut out = Vec::with_capacity(capacity);
    for frame in frames {
        encode_frame_into(frame.frame_type, &frame.payload, &mut out);
    }
    out
}

/// Encode a raw preamble token: payload bytes followed by a trailing `0x7E`
/// and **no leading delimiter** (vendor preamble wire format, e.g. `UUUU~`).
pub fn encode_preamble_token(token: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(token.len() + 1);
    out.extend_from_slice(token);
    out.push(FRAME_DELIMITER);
    out
}

// ---------------------------------------------------------------------------
// Preamble token parser
// ---------------------------------------------------------------------------

/// Streaming parser for the raw preamble tokens (vendor `preamble_callback`).
///
/// The preamble is not SMUX framed: it is a sequence of up to 4 raw bytes
/// between two `0x7E` delimiters. A token is emitted when exactly 4 bytes
/// were collected and the next byte is `0x7E`; overlong runs, empty tokens
/// and garbage are discarded. After a `0x7E` the parser always starts
/// collecting the next token (so repeated `UABT~` streams and
/// `7E UABT 7E 7E UABT 7E` both yield `UABT` tokens).
#[derive(Debug, Clone)]
pub struct PreambleParser {
    collecting: bool,
    buffer: [u8; 4],
    len: usize,
    invalid: bool,
    tokens_decoded: u64,
}

impl Default for PreambleParser {
    fn default() -> Self {
        Self::new()
    }
}

impl PreambleParser {
    pub fn new() -> Self {
        Self {
            collecting: false,
            buffer: [0; 4],
            len: 0,
            invalid: false,
            tokens_decoded: 0,
        }
    }

    /// Number of tokens emitted since construction.
    pub fn tokens_decoded(&self) -> u64 {
        self.tokens_decoded
    }

    /// Reset the in-progress parser state (keeps the statistic).
    pub fn reset(&mut self) {
        self.collecting = false;
        self.buffer = [0; 4];
        self.len = 0;
        self.invalid = false;
    }

    /// Feed bytes and return all tokens completed by them.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<[u8; 4]> {
        let mut out = Vec::new();
        self.feed_into(bytes, &mut out);
        out
    }

    /// Feed bytes, appending completed tokens to `out`.
    pub fn feed_into(&mut self, bytes: &[u8], out: &mut Vec<[u8; 4]>) {
        for &byte in bytes {
            self.feed_byte(byte, out);
        }
    }

    fn feed_byte(&mut self, byte: u8, out: &mut Vec<[u8; 4]>) {
        if !self.collecting {
            // Waiting for the first delimiter: anything before it is noise.
            if byte == FRAME_DELIMITER {
                self.collecting = true;
                self.len = 0;
                self.invalid = false;
            }
            return;
        }
        if byte == FRAME_DELIMITER {
            if !self.invalid && self.len == 4 {
                out.push(self.buffer);
                self.tokens_decoded += 1;
            }
            // This delimiter also opens the next token (vendor behaviour).
            self.len = 0;
            self.invalid = false;
            return;
        }
        if self.invalid {
            return;
        }
        if self.len < 4 {
            self.buffer[self.len] = byte;
            self.len += 1;
        } else {
            // More than 4 bytes between delimiters: invalid token, ignore
            // until the next delimiter.
            self.invalid = true;
        }
    }
}

// ---------------------------------------------------------------------------
// Frame decoder
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecodeState {
    WaitStart,
    InFrame,
    InEscape,
}

/// Counters for [`FrameDecoder`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DecoderStats {
    /// Bytes fed into the decoder.
    pub bytes_fed: u64,
    /// Frames emitted (non-empty payloads).
    pub frames_decoded: u64,
    /// Frames dropped because their payload exceeded the configured cap.
    pub frames_dropped_overflow: u64,
    /// Empty delimiters seen inside a frame (ignored, vendor behaviour).
    pub empty_delimiters_seen: u64,
    /// Unrecognised escape sequences (ignored).
    pub invalid_escapes: u64,
}

/// Incremental SMUX frame decoder.
///
/// Supports arbitrary chunking (including one byte at a time), noise before
/// the first delimiter, back-to-back frames, and the vendor's preamble/frame
/// stream interleaving. See the module docs for the exact state machine.
#[derive(Debug, Clone)]
pub struct FrameDecoder {
    state: DecodeState,
    frame_type: FrameType,
    payload: Vec<u8>,
    overflow: bool,
    max_payload: usize,
    stats: DecoderStats,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDecoder {
    /// Create a decoder with [`DEFAULT_MAX_FRAME_PAYLOAD`].
    pub fn new() -> Self {
        Self::with_max_payload(DEFAULT_MAX_FRAME_PAYLOAD)
    }

    /// Create a decoder that drops frames whose unescaped payload would exceed
    /// `max_payload` bytes (minimum 1).
    pub fn with_max_payload(max_payload: usize) -> Self {
        Self {
            state: DecodeState::WaitStart,
            frame_type: FrameType::Stdio,
            payload: Vec::new(),
            overflow: false,
            max_payload: max_payload.max(1),
            stats: DecoderStats::default(),
        }
    }

    pub fn max_payload(&self) -> usize {
        self.max_payload
    }

    pub fn stats(&self) -> DecoderStats {
        self.stats
    }

    /// Drop any partially received frame and wait for the next delimiter.
    /// Statistics are preserved.
    pub fn reset(&mut self) {
        self.state = DecodeState::WaitStart;
        self.reset_frame();
    }

    /// Feed a chunk of bytes and return the frames completed by it.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Frame> {
        let mut out = Vec::new();
        self.feed_into(bytes, &mut out);
        out
    }

    /// Feed a chunk of bytes, appending completed frames to `out`.
    pub fn feed_into(&mut self, bytes: &[u8], out: &mut Vec<Frame>) {
        for &byte in bytes {
            self.feed_byte(byte, out);
        }
    }

    fn reset_frame(&mut self) {
        self.frame_type = FrameType::Stdio;
        self.payload.clear();
        self.overflow = false;
    }

    fn append_payload(&mut self, byte: u8) {
        if self.overflow {
            return;
        }
        if self.payload.len() >= self.max_payload {
            self.overflow = true;
            // Release the buffer; the rest of the frame is discarded.
            self.payload.clear();
            self.payload.shrink_to_fit();
            return;
        }
        self.payload.push(byte);
    }

    fn feed_byte(&mut self, byte: u8, out: &mut Vec<Frame>) {
        self.stats.bytes_fed += 1;
        match self.state {
            DecodeState::WaitStart => {
                if byte == FRAME_DELIMITER {
                    self.reset_frame();
                    self.state = DecodeState::InFrame;
                }
            }
            DecodeState::InFrame => {
                if byte == FRAME_ESCAPE {
                    self.state = DecodeState::InEscape;
                } else if byte == FRAME_DELIMITER {
                    if self.overflow {
                        self.stats.frames_dropped_overflow += 1;
                        self.reset_frame();
                        self.state = DecodeState::WaitStart;
                    } else if self.payload.is_empty() {
                        // Vendor-exact: an empty frame is ignored and does NOT
                        // reset the in-progress state.
                        self.stats.empty_delimiters_seen += 1;
                    } else {
                        let payload = std::mem::take(&mut self.payload);
                        let frame = Frame {
                            frame_type: self.frame_type,
                            payload,
                        };
                        self.stats.frames_decoded += 1;
                        self.frame_type = FrameType::Stdio;
                        self.overflow = false;
                        self.state = DecodeState::WaitStart;
                        out.push(frame);
                    }
                } else {
                    self.append_payload(byte);
                }
            }
            DecodeState::InEscape => {
                self.state = DecodeState::InFrame;
                if byte == ESCAPE_ESCAPE {
                    self.append_payload(FRAME_ESCAPE);
                } else if byte == ESCAPE_DELIMITER {
                    self.append_payload(FRAME_DELIMITER);
                } else if (TYPE_MARKER_MASK..=TYPE_MARKER_MASK + 5).contains(&byte) {
                    // Type marker (`0x20..=0x25`), not payload. The vendor only
                    // sets the frame type; existing payload bytes (if any) are
                    // kept.
                    self.frame_type =
                        FrameType::from_u8(byte & 0x1F).unwrap_or(FrameType::Stdio);
                } else {
                    self.stats.invalid_escapes += 1;
                    // Unknown escape: ignore the byte and continue collecting.
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Handshake state machine (pure / deterministic)
// ---------------------------------------------------------------------------

/// Stage of the preamble + HELLO handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HandshakeStage {
    /// Sending raw `UUUU~` probes and waiting for the device `UABT` banner.
    Probe,
    /// Sent raw `UABT~` acknowledgement and waiting for the device to answer
    /// with `UABT` again.
    Ack,
    /// Sent SMUX `HELLO` (type 1) and waiting for `HELLO_REPLY` (type 2).
    Hello,
    /// Handshake complete; session is RUNNING.
    Running,
    /// Handshake failed (timeout or transport closed); terminal.
    Failed,
}

impl HandshakeStage {
    pub fn is_running(self) -> bool {
        matches!(self, HandshakeStage::Running)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, HandshakeStage::Running | HandshakeStage::Failed)
    }
}

impl fmt::Display for HandshakeStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            HandshakeStage::Probe => "probe",
            HandshakeStage::Ack => "ack",
            HandshakeStage::Hello => "hello",
            HandshakeStage::Running => "running",
            HandshakeStage::Failed => "failed",
        };
        f.write_str(name)
    }
}

/// Configuration of the preamble + HELLO handshake.
///
/// Defaults follow the vendor engine: probe/HELLO retried every 100 ms,
/// 6000 ms handshake timeout, host MTU 2000, preamble tokens `UUUU` / `UABT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeConfig {
    /// MTU advertised in our HELLO frame (2-byte big-endian on the wire).
    pub host_mtu: u16,
    /// Raw preamble token sent while probing (`UUUU`).
    pub probe_token: [u8; 4],
    /// Raw preamble token we wait for from the device (`UABT`).
    pub device_token: [u8; 4],
    /// Raw preamble token sent to acknowledge the device banner (`UABT`).
    pub ack_token: [u8; 4],
    /// Retry interval for preamble probes and the `UABT` acknowledgement.
    pub probe_interval: Duration,
    /// Retry interval for the SMUX HELLO frame.
    pub hello_interval: Duration,
    /// Total handshake deadline measured from [`Handshake::new`].
    pub handshake_timeout: Duration,
    /// Answer an incoming device HELLO (type 1) with HELLO_REPLY (type 2).
    /// Also makes the handshake work with a peer that initiates HELLO.
    pub reply_to_hello: bool,
    /// Treat an incoming device HELLO (type 1) as completion after replying
    /// with HELLO_REPLY (symmetric peer). When `false`, only `HELLO_REPLY`
    /// (type 2) completes the handshake.
    pub accept_hello_as_ready: bool,
}

impl Default for HandshakeConfig {
    fn default() -> Self {
        Self {
            host_mtu: DEFAULT_HOST_MTU,
            probe_token: DEFAULT_PROBE_TOKEN,
            device_token: DEFAULT_DEVICE_TOKEN,
            ack_token: DEFAULT_ACK_TOKEN,
            probe_interval: DEFAULT_PROBE_INTERVAL,
            hello_interval: DEFAULT_HELLO_INTERVAL,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            reply_to_hello: true,
            accept_hello_as_ready: true,
        }
    }
}

impl HandshakeConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_host_mtu(mut self, mtu: u16) -> Self {
        self.host_mtu = mtu;
        self
    }

    pub fn with_probe_token(mut self, token: [u8; 4]) -> Self {
        self.probe_token = token;
        self
    }

    pub fn with_device_token(mut self, token: [u8; 4]) -> Self {
        self.device_token = token;
        self
    }

    pub fn with_ack_token(mut self, token: [u8; 4]) -> Self {
        self.ack_token = token;
        self
    }

    pub fn with_probe_interval(mut self, interval: Duration) -> Self {
        self.probe_interval = interval;
        self
    }

    pub fn with_hello_interval(mut self, interval: Duration) -> Self {
        self.hello_interval = interval;
        self
    }

    pub fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake_timeout = timeout;
        self
    }

    fn sanitized(mut self) -> Self {
        if self.host_mtu == 0 {
            self.host_mtu = DEFAULT_HOST_MTU;
        }
        self.probe_interval = self.probe_interval.max(MIN_INTERVAL);
        self.hello_interval = self.hello_interval.max(MIN_INTERVAL);
        self
    }
}

/// Details of a completed handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeInfo {
    /// MTU we advertised in HELLO.
    pub host_mtu: u16,
    /// Negotiated TX MTU: the device's HELLO_REPLY value (or `host_mtu` when
    /// the device reported 0 / omitted the MTU).
    pub device_mtu: u16,
    /// Preamble token that started the handshake (`UABT`), if a token (rather
    /// than an unsolicited typed HELLO) triggered it.
    pub banner: Option<[u8; 4]>,
    /// Time from handshake start to RUNNING.
    pub elapsed: Duration,
}

/// Why the handshake failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandshakeFailure {
    /// No successful handshake within [`HandshakeConfig::handshake_timeout`].
    Timeout {
        waited: Duration,
        /// Last preamble token observed (e.g. `UUUU` from a BootROM device,
        /// which needs a different handshake), useful for diagnostics.
        last_token: Option<[u8; 4]>,
    },
    /// The transport closed or failed during the handshake.
    TransportClosed { detail: Option<String> },
}

impl fmt::Display for HandshakeFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HandshakeFailure::Timeout { waited, last_token } => {
                write!(f, "handshake timed out after {} ms", waited.as_millis())?;
                if let Some(token) = last_token {
                    write!(f, " (last preamble token: {:?})", String::from_utf8_lossy(token))?;
                }
                Ok(())
            }
            HandshakeFailure::TransportClosed { detail } => match detail {
                Some(detail) if !detail.is_empty() => write!(f, "transport closed: {detail}"),
                _ => write!(f, "transport closed"),
            },
        }
    }
}

/// Outgoing wire action produced by [`Handshake`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandshakeAction {
    /// Write these raw bytes (preamble token + trailing `0x7E`); no framing.
    SendRaw(Vec<u8>),
    /// Encode and write this SMUX frame.
    SendFrame(Frame),
    /// Handshake completed; the session is RUNNING.
    Ready(HandshakeInfo),
    /// Handshake failed; terminal.
    Failed(HandshakeFailure),
}

/// Deterministic preamble + HELLO handshake state machine.
///
/// Feed it with:
/// * [`Handshake::on_token`] for every raw preamble token parsed by
///   [`PreambleParser`] (the reader feeds the same byte stream to both the
///   token parser and [`FrameDecoder`] during the handshake),
/// * [`Handshake::on_frame`] for every decoded SMUX frame,
/// * [`Handshake::on_tick`] periodically (every `probe_interval` or sooner).
///
/// The exact vendor sequence is:
/// `Probe` --(device UABT)--> `Ack` --(device UABT)--> `Hello`
/// --(device HELLO_REPLY)--> `Running`.
///
/// Robustness additions (configurable): an unsolicited device `HELLO` (type 1)
/// or `HELLO_REPLY` (type 2) during `Probe`/`Ack` advances the handshake, so a
/// peer that is already in its HELLO stage (or a symmetric peer that expects
/// our `HELLO_REPLY`) still completes.
#[derive(Debug, Clone)]
pub struct Handshake {
    config: HandshakeConfig,
    started_at: Instant,
    stage: HandshakeStage,
    last_probe_at: Option<Instant>,
    last_ack_at: Option<Instant>,
    last_hello_at: Option<Instant>,
    matched_token: Option<[u8; 4]>,
    last_token: Option<[u8; 4]>,
    device_mtu: Option<u16>,
    info: Option<HandshakeInfo>,
    failure: Option<HandshakeFailure>,
}

impl Handshake {
    /// Create a handshake starting at `started_at` (typically `Instant::now()`).
    pub fn new(config: HandshakeConfig, started_at: Instant) -> Self {
        let config = config.sanitized();
        Self {
            config,
            started_at,
            stage: HandshakeStage::Probe,
            last_probe_at: None,
            last_ack_at: None,
            last_hello_at: None,
            matched_token: None,
            last_token: None,
            device_mtu: None,
            info: None,
            failure: None,
        }
    }

    pub fn config(&self) -> &HandshakeConfig {
        &self.config
    }

    pub fn stage(&self) -> HandshakeStage {
        self.stage
    }

    pub fn host_mtu(&self) -> u16 {
        self.config.host_mtu
    }

    pub fn device_mtu(&self) -> Option<u16> {
        self.device_mtu
    }

    pub fn info(&self) -> Option<&HandshakeInfo> {
        self.info.as_ref()
    }

    pub fn failure(&self) -> Option<&HandshakeFailure> {
        self.failure.as_ref()
    }

    pub fn matched_token(&self) -> Option<[u8; 4]> {
        self.matched_token
    }

    pub fn last_token(&self) -> Option<[u8; 4]> {
        self.last_token
    }

    pub fn started_at(&self) -> Instant {
        self.started_at
    }

    /// How long the caller should wait before its next [`Handshake::on_tick`],
    /// or `None` once the handshake is running/failed.
    pub fn poll_timeout(&self, now: Instant) -> Option<Duration> {
        let due = match self.stage {
            HandshakeStage::Probe => {
                self.next_due(self.last_probe_at, self.config.probe_interval, now)
            }
            HandshakeStage::Ack => {
                self.next_due(self.last_ack_at, self.config.probe_interval, now)
            }
            HandshakeStage::Hello => {
                self.next_due(self.last_hello_at, self.config.hello_interval, now)
            }
            HandshakeStage::Running | HandshakeStage::Failed => return None,
        };
        Some(due)
    }

    fn next_due(
        &self,
        last: Option<Instant>,
        interval: Duration,
        now: Instant,
    ) -> Duration {
        let deadline = self
            .started_at
            .checked_add(self.config.handshake_timeout)
            .unwrap_or(now);
        let due = match last {
            Some(t) => t.checked_add(interval).unwrap_or(now),
            None => now,
        };
        deadline.min(due).saturating_duration_since(now)
    }

    /// Periodic tick: sends probes / acknowledgements / HELLO retries and
    /// enforces the handshake timeout.
    pub fn on_tick(&mut self, now: Instant) -> Vec<HandshakeAction> {
        if self.stage.is_terminal() {
            return Vec::new();
        }
        if self.timed_out(now) {
            return self.fail_timeout(now);
        }
        let mut actions = Vec::new();
        match self.stage {
            HandshakeStage::Probe => {
                if Self::is_due(self.last_probe_at, self.config.probe_interval, now) {
                    actions.push(HandshakeAction::SendRaw(encode_preamble_token(
                        &self.config.probe_token,
                    )));
                    self.last_probe_at = Some(now);
                }
            }
            HandshakeStage::Ack => {
                if Self::is_due(self.last_ack_at, self.config.probe_interval, now) {
                    actions.push(HandshakeAction::SendRaw(encode_preamble_token(
                        &self.config.ack_token,
                    )));
                    self.last_ack_at = Some(now);
                }
            }
            HandshakeStage::Hello => {
                if Self::is_due(self.last_hello_at, self.config.hello_interval, now) {
                    actions.push(HandshakeAction::SendFrame(Frame::hello(
                        self.config.host_mtu,
                    )));
                    self.last_hello_at = Some(now);
                }
            }
            HandshakeStage::Running | HandshakeStage::Failed => {}
        }
        actions
    }

    /// Feed one raw preamble token (4 bytes between `0x7E` delimiters).
    pub fn on_token(&mut self, token: [u8; 4], now: Instant) -> Vec<HandshakeAction> {
        if self.stage.is_terminal() {
            return Vec::new();
        }
        if self.timed_out(now) {
            return self.fail_timeout(now);
        }
        self.last_token = Some(token);
        match self.stage {
            HandshakeStage::Probe => {
                if token == self.config.device_token {
                    self.matched_token = Some(token);
                    self.stage = HandshakeStage::Ack;
                    self.last_ack_at = Some(now);
                    // Switch to SMUX mode: raw `UABT~`, no leading delimiter.
                    vec![HandshakeAction::SendRaw(encode_preamble_token(
                        &self.config.ack_token,
                    ))]
                } else {
                    Vec::new()
                }
            }
            HandshakeStage::Ack => {
                if token == self.config.device_token {
                    self.enter_hello(now)
                } else {
                    Vec::new()
                }
            }
            HandshakeStage::Hello | HandshakeStage::Running | HandshakeStage::Failed => Vec::new(),
        }
    }

    /// Feed one decoded SMUX frame (typed frames only; raw `Stdio` frames are
    /// ignored because preamble tokens are handled by [`Handshake::on_token`]).
    pub fn on_frame(&mut self, frame: Frame, now: Instant) -> Vec<HandshakeAction> {
        if self.stage.is_terminal() {
            return Vec::new();
        }
        if self.timed_out(now) {
            return self.fail_timeout(now);
        }
        match frame.frame_type {
            FrameType::Hello => match parse_mtu_payload(&frame.payload) {
                Some(mtu) => self.handle_hello(mtu, now),
                None => Vec::new(),
            },
            FrameType::HelloReply => match parse_mtu_payload(&frame.payload) {
                Some(mtu) => self.finish_running(mtu, now),
                None => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// Report a transport error/EOF during the handshake.
    pub fn on_transport_failure(&mut self, detail: Option<String>) -> Vec<HandshakeAction> {
        if self.stage.is_terminal() {
            return Vec::new();
        }
        let failure = HandshakeFailure::TransportClosed { detail };
        self.stage = HandshakeStage::Failed;
        self.failure = Some(failure.clone());
        vec![HandshakeAction::Failed(failure)]
    }

    fn timed_out(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= self.config.handshake_timeout
    }

    fn is_due(last: Option<Instant>, interval: Duration, now: Instant) -> bool {
        match last {
            None => true,
            Some(t) => now.saturating_duration_since(t) >= interval,
        }
    }

    fn enter_hello(&mut self, now: Instant) -> Vec<HandshakeAction> {
        self.stage = HandshakeStage::Hello;
        self.last_hello_at = Some(now);
        vec![HandshakeAction::SendFrame(Frame::hello(self.config.host_mtu))]
    }

    fn handle_hello(&mut self, device_mtu: u16, now: Instant) -> Vec<HandshakeAction> {
        let mut actions = Vec::new();
        let was_hello = self.stage == HandshakeStage::Hello;
        self.stage = HandshakeStage::Hello;
        if self.config.reply_to_hello {
            actions.push(HandshakeAction::SendFrame(Frame::hello_reply(
                self.config.host_mtu,
            )));
        }
        if self.config.accept_hello_as_ready {
            actions.extend(self.finish_running(device_mtu, now));
        } else if !was_hello {
            // We entered Hello implicitly from an unsolicited device HELLO;
            // still send our own HELLO and keep waiting for HELLO_REPLY.
            actions.push(HandshakeAction::SendFrame(Frame::hello(
                self.config.host_mtu,
            )));
            self.last_hello_at = Some(now);
        }
        actions
    }

    fn finish_running(&mut self, raw_mtu: u16, now: Instant) -> Vec<HandshakeAction> {
        let effective_mtu = if raw_mtu == 0 {
            self.config.host_mtu
        } else {
            raw_mtu
        };
        self.device_mtu = Some(effective_mtu);
        self.stage = HandshakeStage::Running;
        let info = HandshakeInfo {
            host_mtu: self.config.host_mtu,
            device_mtu: effective_mtu,
            banner: self.matched_token,
            elapsed: now.saturating_duration_since(self.started_at),
        };
        self.info = Some(info.clone());
        vec![HandshakeAction::Ready(info)]
    }

    fn fail_timeout(&mut self, now: Instant) -> Vec<HandshakeAction> {
        let failure = HandshakeFailure::Timeout {
            waited: now.saturating_duration_since(self.started_at),
            last_token: self.last_token,
        };
        self.stage = HandshakeStage::Failed;
        self.failure = Some(failure.clone());
        vec![HandshakeAction::Failed(failure)]
    }
}

// ---------------------------------------------------------------------------
// Connection config / events / errors / stats
// ---------------------------------------------------------------------------

/// Configuration of a [`SmuxConnection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmuxConfig {
    /// Preamble + HELLO handshake settings.
    pub handshake: HandshakeConfig,
    /// Inactivity timeout while RUNNING; `None` disables runtime link-loss
    /// detection. Default: 6000 ms (vendor). Any received frame resets it.
    pub link_timeout: Option<Duration>,
    /// Read polling granularity of the reader thread. Default: 20 ms.
    pub poll_interval: Duration,
    /// Maximum accepted payload size of a received frame. Default: 1 MiB.
    pub max_payload: usize,
    /// Target size of one coalesced serial write (multiple small frames are
    /// packed into one `write_all` until this many encoded bytes accumulate).
    /// Default: 65536.
    pub tx_batch_bytes: usize,
}

impl Default for SmuxConfig {
    fn default() -> Self {
        Self {
            handshake: HandshakeConfig::default(),
            link_timeout: Some(DEFAULT_LINK_TIMEOUT),
            poll_interval: DEFAULT_POLL_INTERVAL,
            max_payload: DEFAULT_MAX_FRAME_PAYLOAD,
            tx_batch_bytes: DEFAULT_TX_BATCH_BYTES,
        }
    }
}

impl SmuxConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_host_mtu(mut self, mtu: u16) -> Self {
        self.handshake.host_mtu = mtu;
        self
    }

    pub fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake.handshake_timeout = timeout;
        self
    }

    pub fn with_probe_interval(mut self, interval: Duration) -> Self {
        self.handshake.probe_interval = interval;
        self
    }

    pub fn with_hello_interval(mut self, interval: Duration) -> Self {
        self.handshake.hello_interval = interval;
        self
    }

    pub fn with_link_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.link_timeout = timeout;
        self
    }

    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    pub fn with_max_payload(mut self, max_payload: usize) -> Self {
        self.max_payload = max_payload;
        self
    }

    pub fn with_tx_batch_bytes(mut self, bytes: usize) -> Self {
        self.tx_batch_bytes = bytes;
        self
    }

    pub fn with_probe_token(mut self, token: [u8; 4]) -> Self {
        self.handshake.probe_token = token;
        self
    }

    pub fn with_device_token(mut self, token: [u8; 4]) -> Self {
        self.handshake.device_token = token;
        self
    }

    pub fn with_ack_token(mut self, token: [u8; 4]) -> Self {
        self.handshake.ack_token = token;
        self
    }

    /// Clamp zero values so the reader thread cannot busy-spin or allocate a
    /// zero-sized decoder cap.
    pub fn sanitized(mut self) -> Self {
        self.handshake = self.handshake.sanitized();
        self.poll_interval = self.poll_interval.max(MIN_INTERVAL);
        self.max_payload = self.max_payload.max(1);
        self.tx_batch_bytes = self.tx_batch_bytes.max(1);
        self
    }
}

/// Event delivered by a running [`SmuxConnection`].
///
/// Type dispatch (matching the vendor receive handler / fastboot layer):
/// raw `Stdio` (type 0) → [`ConnectionEvent::Log`], `AbootCmd` (type 3) →
/// [`ConnectionEvent::Response`], `AbootData` (type 4) →
/// [`ConnectionEvent::UploadData`]; `HeartBeat` (type 5) is ignored; other
/// typed frames are surfaced as [`ConnectionEvent::Frame`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionEvent {
    /// Asynchronous device log text (SMUX type 0 frame, lossy UTF-8).
    Log(String),
    /// A response line / command text from the device (SMUX type 3 frame,
    /// lossy UTF-8), e.g. `OKAY`, `FAIL...`, `DATA00004648`, `INFO...`,
    /// `PROG42`.
    Response(String),
    /// Upload / data block from the device (SMUX type 4 frame).
    UploadData(Vec<u8>),
    /// Any other SMUX frame received while running (e.g. an unexpected
    /// `HELLO` / `HELLO_REPLY`). Heartbeats are ignored and never appear here.
    Frame(Frame),
    /// Preamble + HELLO handshake completed; commands may now be sent.
    SessionReady { info: HandshakeInfo },
    /// Handshake failed (timeout or transport closed); terminal.
    HandshakeFailed { reason: HandshakeFailure },
    /// No frame was received for the configured link timeout; terminal.
    LinkLost { idle: Duration },
    /// The transport closed (device unplugged, shutdown, hard I/O error).
    Closed { detail: Option<String> },
}

/// Lifecycle state of a [`SmuxConnection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionStatus {
    Handshaking(HandshakeStage),
    Running { device_mtu: u16 },
    LinkLost { idle: Duration },
    HandshakeFailed(HandshakeFailure),
    Closed { detail: Option<String> },
}

impl ConnectionStatus {
    pub fn is_running(&self) -> bool {
        matches!(self, ConnectionStatus::Running { .. })
    }

    pub fn is_terminal(&self) -> bool {
        !matches!(self, ConnectionStatus::Handshaking(_) | ConnectionStatus::Running { .. })
    }
}

/// Errors from the connection layer. Public `SmuxConnection` methods convert
/// these to human-readable `String`s; internal/unit tests can inspect the
/// variants directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmuxError {
    /// A command/data send was attempted before the handshake completed.
    NotReady { stage: HandshakeStage },
    HandshakeFailed(HandshakeFailure),
    LinkLost { idle: Duration },
    Closed,
    Timeout { waited: Duration },
    Transport(String),
    InvalidInput(String),
    CommandTooLong { len: usize, mtu: u16 },
}

impl fmt::Display for SmuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SmuxError::NotReady { stage } => {
                write!(f, "not ready: handshake is in stage {stage}")
            }
            SmuxError::HandshakeFailed(reason) => write!(f, "handshake failed: {reason}"),
            SmuxError::LinkLost { idle } => {
                write!(f, "link lost after {} ms without data", idle.as_millis())
            }
            SmuxError::Closed => write!(f, "connection closed"),
            SmuxError::Timeout { waited } => {
                write!(f, "timed out after {} ms", waited.as_millis())
            }
            SmuxError::Transport(message) => write!(f, "transport error: {message}"),
            SmuxError::InvalidInput(message) => write!(f, "invalid input: {message}"),
            SmuxError::CommandTooLong { len, mtu } => {
                write!(f, "command is {len} bytes, exceeds negotiated MTU {mtu}")
            }
        }
    }
}

impl std::error::Error for SmuxError {}

/// Transport counters, useful for diagnostics and tests (e.g. verifying write
/// coalescing without inspecting the wire).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConnectionStats {
    /// Bytes read from the transport.
    pub bytes_read: u64,
    /// Encoded bytes written to the transport.
    pub bytes_written: u64,
    /// Frames decoded from the transport (all phases).
    pub frames_read: u64,
    /// Frames encoded and written (all phases, including handshake HELLO).
    pub frames_written: u64,
    /// Number of `TransportIo::write_all` calls (1 per coalesced batch).
    pub transport_writes: u64,
    /// Raw preamble tokens written (`UUUU~` probes + `UABT~` acknowledgements).
    pub preamble_tokens_sent: u64,
}

#[derive(Default)]
struct StatsCounters {
    bytes_read: AtomicU64,
    bytes_written: AtomicU64,
    frames_read: AtomicU64,
    frames_written: AtomicU64,
    transport_writes: AtomicU64,
    preamble_tokens_sent: AtomicU64,
}

impl StatsCounters {
    fn snapshot(&self) -> ConnectionStats {
        ConnectionStats {
            bytes_read: self.bytes_read.load(Ordering::Relaxed),
            bytes_written: self.bytes_written.load(Ordering::Relaxed),
            frames_read: self.frames_read.load(Ordering::Relaxed),
            frames_written: self.frames_written.load(Ordering::Relaxed),
            transport_writes: self.transport_writes.load(Ordering::Relaxed),
            preamble_tokens_sent: self.preamble_tokens_sent.load(Ordering::Relaxed),
        }
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn closed_reason(detail: Option<String>) -> String {
    match detail {
        Some(detail) if !detail.is_empty() => format!("connection closed: {detail}"),
        _ => "connection closed".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Event queue shared by reader thread and consumer
// ---------------------------------------------------------------------------

struct EventQueueState {
    queue: VecDeque<ConnectionEvent>,
    done: bool,
}

struct EventQueue {
    state: Mutex<EventQueueState>,
    condvar: Condvar,
}

impl EventQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(EventQueueState {
                queue: VecDeque::new(),
                done: false,
            }),
            condvar: Condvar::new(),
        }
    }

    fn push(&self, event: ConnectionEvent) {
        let mut state = lock_unpoisoned(&self.state);
        state.queue.push_back(event);
        self.condvar.notify_all();
    }

    fn finish(&self) {
        let mut state = lock_unpoisoned(&self.state);
        state.done = true;
        self.condvar.notify_all();
    }

    /// Pop the next event, waiting up to `timeout`. Returns `None` on timeout
    /// or when the reader has finished and the queue is drained.
    fn pop_timeout(&self, timeout: Duration) -> Option<ConnectionEvent> {
        let deadline = Instant::now() + timeout;
        let mut state = lock_unpoisoned(&self.state);
        loop {
            if let Some(event) = state.queue.pop_front() {
                return Some(event);
            }
            if state.done {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let remaining = deadline.saturating_duration_since(now);
            let (guard, _) = self
                .condvar
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
        }
    }
}

// ---------------------------------------------------------------------------
// Shared connection internals
// ---------------------------------------------------------------------------

struct ClientInner {
    io: Arc<dyn TransportIo>,
    config: SmuxConfig,
    events: EventQueue,
    status: Mutex<ConnectionStatus>,
    handshake_info: Mutex<Option<HandshakeInfo>>,
    write_lock: Mutex<()>,
    stats: StatsCounters,
    closed: AtomicBool,
}

impl ClientInner {
    fn status_snapshot(&self) -> ConnectionStatus {
        lock_unpoisoned(&self.status).clone()
    }

    fn set_status_and_emit(&self, status: ConnectionStatus, event: Option<ConnectionEvent>) {
        *lock_unpoisoned(&self.status) = status;
        if let Some(event) = event {
            self.events.push(event);
        }
    }

    fn effective_mtu(&self, device_mtu: u16) -> u16 {
        let host_mtu = self.config.handshake.host_mtu.max(1);
        if device_mtu == 0 { host_mtu } else { device_mtu }
    }

    fn require_running_mtu(&self) -> Result<u16, SmuxError> {
        match self.status_snapshot() {
            ConnectionStatus::Running { device_mtu } => Ok(self.effective_mtu(device_mtu)),
            ConnectionStatus::Handshaking(stage) => Err(SmuxError::NotReady { stage }),
            ConnectionStatus::LinkLost { idle } => Err(SmuxError::LinkLost { idle }),
            ConnectionStatus::HandshakeFailed(reason) => Err(SmuxError::HandshakeFailed(reason)),
            ConnectionStatus::Closed { .. } => Err(SmuxError::Closed),
        }
    }

    fn lock_write(&self) -> MutexGuard<'_, ()> {
        lock_unpoisoned(&self.write_lock)
    }

    // ---- outgoing ---------------------------------------------------------

    fn send_command(&self, command: &str) -> Result<(), SmuxError> {
        if command.is_empty() {
            return Err(SmuxError::InvalidInput(
                "command must not be empty".to_string(),
            ));
        }
        let mtu = self.require_running_mtu()?;
        if command.len() > mtu as usize {
            return Err(SmuxError::CommandTooLong {
                len: command.len(),
                mtu,
            });
        }
        let frame = Frame::new(FrameType::AbootCmd, command.as_bytes().to_vec());
        self.send_frames(std::slice::from_ref(&frame))
    }

    fn send_data(&self, data: &[u8]) -> Result<(), SmuxError> {
        self.send_data_with_flush(data, true)
    }

    fn send_data_deferred(&self, data: &[u8]) -> Result<(), SmuxError> {
        self.send_data_with_flush(data, false)
    }

    fn send_data_with_flush(&self, data: &[u8], flush_at_end: bool) -> Result<(), SmuxError> {
        if data.is_empty() {
            return Ok(());
        }
        let mtu = self.require_running_mtu()? as usize;
        let mtu = mtu.max(1);
        let frames: Vec<Frame> = data
            .chunks(mtu)
            .map(|chunk| Frame::new(FrameType::AbootData, chunk.to_vec()))
            .collect();
        self.send_frames_with_flush(&frames, flush_at_end)
    }

    fn send_frame(&self, frame: Frame) -> Result<(), SmuxError> {
        self.send_frames(std::slice::from_ref(&frame))
    }

    fn send_frames(&self, frames: &[Frame]) -> Result<(), SmuxError> {
        self.send_frames_with_flush(frames, true)
    }

    fn send_frames_with_flush(
        &self,
        frames: &[Frame],
        flush_at_end: bool,
    ) -> Result<(), SmuxError> {
        if frames.is_empty() {
            return Ok(());
        }
        let _guard = self.lock_write();
        // Re-check under the write lock so a concurrent link-loss/close cannot
        // slip between the check and the write.
        self.require_running_mtu()?;
        self.write_frames_raw(frames, flush_at_end)
            .map_err(|err| self.map_transport_error(err))
    }

    /// Encode and write frames in coalesced batches, optionally flushing at the
    /// end. The caller must hold `write_lock`. Used by both the handshake
    /// (single HELLO / HELLO_REPLY frames) and the running session.
    fn write_frames_raw(
        &self,
        frames: &[Frame],
        flush_at_end: bool,
    ) -> Result<(), TransportError> {
        if frames.is_empty() {
            return Ok(());
        }
        let batch_limit = self.config.tx_batch_bytes.max(1);
        let mut batch: Vec<u8> = Vec::with_capacity(batch_limit.min(64 * 1024));
        for frame in frames {
            let before = batch.len();
            encode_frame_into(frame.frame_type, &frame.payload, &mut batch);
            let added = batch.len() - before;
            // Flush when the batch reaches the target, or when this single
            // frame alone exceeded it (it is already in the batch).
            if batch.len() >= batch_limit || added >= batch_limit {
                self.write_batch(&mut batch)?;
            }
        }
        if !batch.is_empty() {
            self.write_batch(&mut batch)?;
        }
        if flush_at_end {
            self.io.flush()?;
        }
        self.stats
            .frames_written
            .fetch_add(frames.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    /// Flush bytes left queued by prior deferred data sends.
    ///
    /// Commands and ordinary [`ClientInner::send_data`] calls already flush;
    /// this is used at the end of a multi-call image transfer so intermediate
    /// calls can keep the USB/serial driver busy without waiting for the wire
    /// after every frame batch.
    fn flush_transport(&self) -> Result<(), SmuxError> {
        let _guard = self.lock_write();
        self.require_running_mtu()?;
        self.io.flush().map_err(|err| self.map_transport_error(err))
    }

    fn write_batch(&self, batch: &mut Vec<u8>) -> Result<(), TransportError> {
        if batch.is_empty() {
            return Ok(());
        }
        let bytes = std::mem::take(batch);
        self.io.write_all(&bytes)?;
        self.stats
            .bytes_written
            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        self.stats
            .transport_writes
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Write raw preamble bytes (token + trailing `0x7E`), no framing.
    fn write_handshake_raw(&self, bytes: &[u8]) -> Result<(), TransportError> {
        let _guard = self.lock_write();
        self.io.write_all(bytes)?;
        self.stats
            .bytes_written
            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        self.stats
            .transport_writes
            .fetch_add(1, Ordering::Relaxed);
        self.io.flush()?;
        self.stats
            .preamble_tokens_sent
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Write handshake SMUX frames (HELLO / HELLO_REPLY) atomically.
    fn write_handshake_frames(&self, frames: &[Frame]) -> Result<(), TransportError> {
        let _guard = self.lock_write();
        self.write_frames_raw(frames, true)
    }

    fn map_transport_error(&self, err: TransportError) -> SmuxError {
        match err {
            TransportError::Closed => SmuxError::Closed,
            TransportError::Io(detail) => {
                // A hard write failure means the link is dead; stop the reader
                // as well so it does not linger.
                self.io.shutdown();
                SmuxError::Transport(detail)
            }
        }
    }

    // ---- incoming / event dispatch ---------------------------------------

    fn emit_frame(&self, frame: Frame) {
        let event = match frame.frame_type {
            FrameType::Stdio => {
                ConnectionEvent::Log(String::from_utf8_lossy(&frame.payload).into_owned())
            }
            FrameType::AbootCmd => {
                ConnectionEvent::Response(String::from_utf8_lossy(&frame.payload).into_owned())
            }
            FrameType::AbootData => ConnectionEvent::UploadData(frame.payload),
            // Heartbeats are defined by the protocol but ignored on receive
            // (vendor behaviour / fastboot layer expects no event).
            FrameType::HeartBeat => return,
            FrameType::Hello | FrameType::HelloReply => ConnectionEvent::Frame(frame),
        };
        self.events.push(event);
    }

    /// Execute handshake actions in order. Returns `false` if the reader loop
    /// must stop (handshake failed / write error).
    fn apply_handshake_actions(
        &self,
        actions: Vec<HandshakeAction>,
        running: &mut bool,
        last_rx: &mut Instant,
    ) -> bool {
        for action in actions {
            match action {
                HandshakeAction::SendRaw(bytes) => {
                    if let Err(err) = self.write_handshake_raw(&bytes) {
                        if !self.closed.load(Ordering::SeqCst) {
                            let reason = HandshakeFailure::TransportClosed {
                                detail: transport_detail(&err),
                            };
                            self.set_status_and_emit(
                                ConnectionStatus::HandshakeFailed(reason.clone()),
                                Some(ConnectionEvent::HandshakeFailed { reason }),
                            );
                        }
                        return false;
                    }
                }
                HandshakeAction::SendFrame(frame) => {
                    if let Err(err) = self.write_handshake_frames(std::slice::from_ref(&frame)) {
                        if !self.closed.load(Ordering::SeqCst) {
                            let reason = HandshakeFailure::TransportClosed {
                                detail: transport_detail(&err),
                            };
                            self.set_status_and_emit(
                                ConnectionStatus::HandshakeFailed(reason.clone()),
                                Some(ConnectionEvent::HandshakeFailed { reason }),
                            );
                        }
                        return false;
                    }
                }
                HandshakeAction::Ready(info) => {
                    *running = true;
                    *last_rx = Instant::now();
                    *lock_unpoisoned(&self.handshake_info) = Some(info.clone());
                    let device_mtu = info.device_mtu;
                    self.set_status_and_emit(
                        ConnectionStatus::Running { device_mtu },
                        Some(ConnectionEvent::SessionReady { info }),
                    );
                }
                HandshakeAction::Failed(reason) => {
                    self.set_status_and_emit(
                        ConnectionStatus::HandshakeFailed(reason.clone()),
                        Some(ConnectionEvent::HandshakeFailed { reason }),
                    );
                    return false;
                }
            }
        }
        true
    }
}

fn transport_detail(err: &TransportError) -> Option<String> {
    match err {
        TransportError::Closed => None,
        TransportError::Io(message) => Some(message.clone()),
    }
}

// ---------------------------------------------------------------------------
// Reader thread
// ---------------------------------------------------------------------------

fn reader_loop(inner: Arc<ClientInner>, mut handshake: Handshake) {
    let mut decoder = FrameDecoder::with_max_payload(inner.config.max_payload);
    let mut preamble = PreambleParser::new();
    let mut running = false;
    let mut last_rx = Instant::now();
    let mut buf = vec![0u8; 4096];
    let poll = inner.config.poll_interval;

    loop {
        if inner.closed.load(Ordering::SeqCst) {
            break;
        }
        let now = Instant::now();
        if !running {
            let actions = handshake.on_tick(now);
            if !inner.apply_handshake_actions(actions, &mut running, &mut last_rx) {
                break;
            }
        } else if let Some(link_timeout) = inner.config.link_timeout {
            let idle = now.saturating_duration_since(last_rx);
            if idle >= link_timeout {
                inner.set_status_and_emit(
                    ConnectionStatus::LinkLost { idle },
                    Some(ConnectionEvent::LinkLost { idle }),
                );
                break;
            }
        }
        if inner.closed.load(Ordering::SeqCst) {
            break;
        }

        let wait = if running {
            poll
        } else {
            handshake
                .poll_timeout(now)
                .map(|due| due.min(poll))
                .unwrap_or(poll)
        }
        .max(MIN_INTERVAL);

        match inner.io.read(&mut buf, wait) {
            Ok(0) => continue,
            Ok(n) => {
                inner.stats.bytes_read.fetch_add(n as u64, Ordering::Relaxed);
                let chunk = &buf[..n];
                // Both parsers see every byte during the handshake: the
                // preamble token parser handles raw `UABT` tokens, the frame
                // decoder handles typed HELLO / HELLO_REPLY frames (and any
                // trailing-delimiter tokens followed by a full frame).
                let frames = decoder.feed(chunk);
                inner
                    .stats
                    .frames_read
                    .fetch_add(frames.len() as u64, Ordering::Relaxed);
                let now = Instant::now();
                let mut stopped = false;

                if !running {
                    let tokens = preamble.feed(chunk);
                    for token in tokens {
                        let actions = handshake.on_token(token, now);
                        if !inner.apply_handshake_actions(actions, &mut running, &mut last_rx) {
                            stopped = true;
                            break;
                        }
                    }
                }
                if !stopped {
                    for frame in frames {
                        if running {
                            last_rx = now;
                            inner.emit_frame(frame);
                        } else {
                            let actions = handshake.on_frame(frame, now);
                            if !inner.apply_handshake_actions(actions, &mut running, &mut last_rx) {
                                stopped = true;
                                break;
                            }
                        }
                    }
                }
                if stopped {
                    break;
                }
                if inner.closed.load(Ordering::SeqCst) {
                    break;
                }
            }
            Err(err) => {
                if !inner.closed.load(Ordering::SeqCst) {
                    if !running {
                        let actions = handshake.on_transport_failure(transport_detail(&err));
                        let _ = inner.apply_handshake_actions(actions, &mut running, &mut last_rx);
                    } else {
                        let detail = transport_detail(&err);
                        inner.set_status_and_emit(
                            ConnectionStatus::Closed {
                                detail: detail.clone(),
                            },
                            Some(ConnectionEvent::Closed { detail }),
                        );
                    }
                }
                break;
            }
        }
    }
    inner.events.finish();
}

// ---------------------------------------------------------------------------
// SmuxConnection
// ---------------------------------------------------------------------------

/// Threaded SMUX session: owns the transport, runs the preamble + HELLO
/// handshake, and delivers typed events to the caller.
///
/// All methods take `&self`, so the connection can be shared behind an
/// `Arc<SmuxConnection>` and torn down with [`SmuxConnection::disconnect`]
/// from another thread while a send/recv is blocked.
///
/// Typical use:
///
/// ```no_run
/// use gb05_forge_lib::smux::{SmuxConfig, SmuxConnection};
/// # fn demo(port: Box<dyn gb05_forge_lib::serial::TransportIo>) -> Result<(), String> {
/// let conn = SmuxConnection::connect(port, SmuxConfig::default())?;
/// conn.send_command("getvar:max-download-size")?;
/// let event = conn.recv_event(std::time::Duration::from_secs(5));
/// conn.disconnect();
/// # Ok(())
/// # }
/// ```
pub struct SmuxConnection {
    inner: Arc<ClientInner>,
    reader: Mutex<Option<JoinHandle<()>>>,
}

impl SmuxConnection {
    /// Start the reader thread and the handshake; returns immediately. Watch
    /// [`ConnectionEvent::SessionReady`] / [`ConnectionEvent::HandshakeFailed`]
    /// via [`SmuxConnection::recv_event`] (or call [`SmuxConnection::wait_ready`]).
    pub fn open(io: Box<dyn TransportIo>, config: SmuxConfig) -> Result<Self, String> {
        let config = config.sanitized();
        let io: Arc<dyn TransportIo> = Arc::from(io);
        let inner = Arc::new(ClientInner {
            io,
            config: config.clone(),
            events: EventQueue::new(),
            status: Mutex::new(ConnectionStatus::Handshaking(HandshakeStage::Probe)),
            handshake_info: Mutex::new(None),
            write_lock: Mutex::new(()),
            stats: StatsCounters::default(),
            closed: AtomicBool::new(false),
        });
        let handshake = Handshake::new(config.handshake.clone(), Instant::now());
        let reader_inner = Arc::clone(&inner);
        let handle = thread::Builder::new()
            .name("smux-reader".to_string())
            .spawn(move || reader_loop(reader_inner, handshake))
            .map_err(|err| format!("failed to spawn smux reader thread: {err}"))?;
        Ok(Self {
            inner,
            reader: Mutex::new(Some(handle)),
        })
    }

    /// Blocking handshake: starts the reader thread and waits until the session
    /// is RUNNING. On failure the transport is shut down and a readable error
    /// is returned.
    pub fn connect(io: Box<dyn TransportIo>, config: SmuxConfig) -> Result<Self, String> {
        let config = config.sanitized();
        let wait = config.handshake.handshake_timeout + Duration::from_millis(500);
        let conn = Self::open(io, config)?;
        match conn.wait_ready(wait) {
            Ok(_) => Ok(conn),
            Err(err) => {
                conn.disconnect();
                Err(err)
            }
        }
    }

    /// Open the serial port, start the reader thread and wait for the
    /// handshake. Convenience for `SmuxConnection::open_serial(...).connect`.
    pub fn connect_serial(
        path: &str,
        baud_rate: u32,
        config: SmuxConfig,
    ) -> Result<Self, String> {
        let transport = SerialTransport::open(path, baud_rate)
            .map_err(|err| format!("failed to open serial port {path}: {err}"))?;
        Self::connect(Box::new(transport), config)
    }

    /// Open the serial port and start the handshake without waiting for it.
    pub fn open_serial(
        path: &str,
        baud_rate: u32,
        config: SmuxConfig,
    ) -> Result<Self, String> {
        let transport = SerialTransport::open(path, baud_rate)
            .map_err(|err| format!("failed to open serial port {path}: {err}"))?;
        Self::open(Box::new(transport), config)
    }

    /// Wrap an already-open serial port and run the blocking handshake.
    pub fn connect_port(port: Box<dyn SerialPort>, config: SmuxConfig) -> Result<Self, String> {
        let transport = SerialTransport::from_port(port)
            .map_err(|err| format!("failed to wrap serial port: {err}"))?;
        Self::connect(Box::new(transport), config)
    }

    /// Wrap an already-open serial port and start the handshake without waiting.
    pub fn open_port(port: Box<dyn SerialPort>, config: SmuxConfig) -> Result<Self, String> {
        let transport = SerialTransport::from_port(port)
            .map_err(|err| format!("failed to wrap serial port: {err}"))?;
        Self::open(Box::new(transport), config)
    }

    /// Wait for the handshake to finish, up to `timeout`.
    pub fn wait_ready(&self, timeout: Duration) -> Result<HandshakeInfo, String> {
        self.wait_ready_loop(timeout, None)
    }

    /// Like [`SmuxConnection::wait_ready`], but returns `Err("stopped")`
    /// promptly when `stop` is set (handshake is interruptible).
    pub fn wait_ready_interruptible(
        &self,
        timeout: Duration,
        stop: &AtomicBool,
    ) -> Result<HandshakeInfo, String> {
        self.wait_ready_loop(timeout, Some(stop))
    }

    fn wait_ready_loop(
        &self,
        timeout: Duration,
        stop: Option<&AtomicBool>,
    ) -> Result<HandshakeInfo, String> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(stop) = stop {
                if stop.load(Ordering::SeqCst) {
                    return Err("stopped".to_string());
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(self.failure_message(timeout));
            }
            let remaining = deadline.saturating_duration_since(now);
            // Small slices keep the stop flag responsive without busy-spinning.
            let slice = remaining.min(Duration::from_millis(25));
            match self.recv_event(slice) {
                Some(ConnectionEvent::SessionReady { info }) => return Ok(info),
                Some(ConnectionEvent::HandshakeFailed { reason }) => {
                    return Err(format!("handshake failed: {reason}"))
                }
                Some(ConnectionEvent::Closed { detail }) => {
                    return Err(closed_reason(detail))
                }
                Some(ConnectionEvent::LinkLost { idle }) => {
                    return Err(format!("link lost after {} ms", idle.as_millis()))
                }
                Some(_) => continue,
                None => {
                    if stop.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                        return Err("stopped".to_string());
                    }
                    match self.status() {
                        ConnectionStatus::Running { .. } => {
                            if let Some(info) = self.handshake_info() {
                                return Ok(info);
                            }
                        }
                        ConnectionStatus::HandshakeFailed(reason) => {
                            return Err(format!("handshake failed: {reason}"))
                        }
                        ConnectionStatus::LinkLost { idle } => {
                            return Err(format!("link lost after {} ms", idle.as_millis()))
                        }
                        ConnectionStatus::Closed { detail } => {
                            return Err(closed_reason(detail))
                        }
                        ConnectionStatus::Handshaking(_) => {
                            // recv_event timed out; loop checks the deadline.
                            continue;
                        }
                    }
                }
            }
        }
    }

    fn failure_message(&self, waited: Duration) -> String {
        match self.status() {
            ConnectionStatus::Running { .. } => self
                .handshake_info()
                .map(|_| "handshake completed".to_string())
                .unwrap_or_else(|| "handshake completed without info".to_string()),
            ConnectionStatus::Handshaking(stage) => {
                format!("handshake timed out in stage {stage} after {} ms", waited.as_millis())
            }
            ConnectionStatus::HandshakeFailed(reason) => format!("handshake failed: {reason}"),
            ConnectionStatus::LinkLost { idle } => {
                format!("link lost after {} ms", idle.as_millis())
            }
            ConnectionStatus::Closed { detail } => closed_reason(detail),
        }
    }

    /// Send one command as a SMUX `ABOOT_CMD` (type 3) frame.
    pub fn send_command(&self, command: &str) -> Result<(), String> {
        self.inner.send_command(command).map_err(|err| err.to_string())
    }

    /// Write bytes directly to the serial transport, without SMUX framing.
    ///
    /// This is intentionally an escape hatch for the post-flash AT reset
    /// experiment. The ABOOT session is already complete when it is called;
    /// the bytes therefore go to the firmware's AT command interpreter rather
    /// than to the flasher's `ABOOT_CMD` decoder.
    pub fn send_raw(&self, data: &[u8]) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        let _guard = self.inner.lock_write();
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err("connection closed".to_string());
        }
        self.inner.require_running_mtu().map_err(|err| err.to_string())?;
        self.inner
            .io
            .write_all(data)
            .map_err(|err| format!("raw transport write failed: {err}"))?;
        self.inner
            .stats
            .bytes_written
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        self.inner
            .stats
            .transport_writes
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Send image data as SMUX `ABOOT_DATA` (type 4) frames, split to the
    /// negotiated MTU (each frame payload ≤ MTU; empty data sends nothing).
    pub fn send_data(&self, data: &[u8]) -> Result<(), String> {
        self.inner.send_data(data).map_err(|err| err.to_string())
    }

    /// Send image data without waiting for the transport to drain at the end.
    ///
    /// Frames are still written to the serial driver in coalesced batches, but
    /// the physical transport is allowed to overlap those writes with later
    /// batches. Call [`SmuxConnection::flush_transport`] once when the complete
    /// fastboot data transaction has been submitted.
    pub fn send_data_deferred(&self, data: &[u8]) -> Result<(), String> {
        self.inner
            .send_data_deferred(data)
            .map_err(|err| err.to_string())
    }

    /// Wait until bytes previously submitted by a deferred data send have
    /// drained from the transport. Safe to call when nothing is buffered.
    pub fn flush_transport(&self) -> Result<(), String> {
        self.inner
            .flush_transport()
            .map_err(|err| err.to_string())
    }

    /// Send an arbitrary SMUX frame (e.g. a heartbeat or a custom control
    /// frame) while RUNNING.
    pub fn send_frame(&self, frame: Frame) -> Result<(), String> {
        self.inner.send_frame(frame).map_err(|err| err.to_string())
    }

    /// Blocking pop of the next event (up to `timeout`).
    ///
    /// `None` means the timeout elapsed, or the connection finished and all
    /// queued events were consumed (check [`SmuxConnection::status`]).
    pub fn recv_event(&self, timeout: Duration) -> Option<ConnectionEvent> {
        self.inner.events.pop_timeout(timeout)
    }

    /// Convenience raw-frame receiver on top of the typed event queue.
    ///
    /// `Ok(None)` on timeout; `Err` when the link closed/failed. Lifecycle
    /// events are consumed: `SessionReady` is skipped, terminal events become
    /// `Err`. Type 0/3 payloads are converted back to bytes lossily (they are
    /// text in the protocol); type 4/other frames are returned exactly.
    ///
    /// Prefer [`SmuxConnection::recv_event`] when you need logs/responses
    /// separately; `recv_frame` is for callers that just want frames.
    pub fn recv_frame(&self, timeout: Duration) -> Result<Option<Frame>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.recv_event(remaining) {
                Some(ConnectionEvent::Log(text)) => {
                    return Ok(Some(Frame::new(FrameType::Stdio, text.into_bytes())))
                }
                Some(ConnectionEvent::Response(text)) => {
                    return Ok(Some(Frame::new(FrameType::AbootCmd, text.into_bytes())))
                }
                Some(ConnectionEvent::UploadData(data)) => {
                    return Ok(Some(Frame::new(FrameType::AbootData, data)))
                }
                Some(ConnectionEvent::Frame(frame)) => return Ok(Some(frame)),
                Some(ConnectionEvent::SessionReady { .. }) => {
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                    continue;
                }
                Some(ConnectionEvent::HandshakeFailed { reason }) => {
                    return Err(format!("handshake failed: {reason}"))
                }
                Some(ConnectionEvent::LinkLost { idle }) => {
                    return Err(format!("link lost after {} ms", idle.as_millis()))
                }
                Some(ConnectionEvent::Closed { detail }) => return Err(closed_reason(detail)),
                None => return Ok(None),
            }
        }
    }

    /// Tear the link down: cancels the reader thread, closes the transport and
    /// joins the reader. Idempotent and safe to call from any thread. Queued
    /// events remain readable until drained.
    pub fn disconnect(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        {
            let mut status = lock_unpoisoned(&self.inner.status);
            if matches!(
                *status,
                ConnectionStatus::Handshaking(_) | ConnectionStatus::Running { .. }
            ) {
                *status = ConnectionStatus::Closed { detail: None };
            }
        }
        self.inner.io.shutdown();
        if let Some(handle) = lock_unpoisoned(&self.reader).take() {
            let _ = handle.join();
        }
        self.inner.events.finish();
    }

    pub fn status(&self) -> ConnectionStatus {
        self.inner.status_snapshot()
    }

    pub fn is_running(&self) -> bool {
        self.inner.status_snapshot().is_running()
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    pub fn handshake_info(&self) -> Option<HandshakeInfo> {
        lock_unpoisoned(&self.inner.handshake_info).clone()
    }

    pub fn host_mtu(&self) -> u16 {
        self.inner.config.handshake.host_mtu
    }

    /// Negotiated TX MTU (device-reported), once RUNNING.
    pub fn negotiated_mtu(&self) -> Option<u16> {
        match self.inner.status_snapshot() {
            ConnectionStatus::Running { device_mtu } => {
                Some(self.inner.effective_mtu(device_mtu))
            }
            _ => None,
        }
    }

    pub fn stats(&self) -> ConnectionStats {
        self.inner.stats.snapshot()
    }

    /// Wrap this already-running connection as a [`fastboot::Link`].
    pub fn into_link(self, stop: Arc<AtomicBool>) -> SmuxLink {
        SmuxLink::from_connection(self, stop)
    }
}

impl Drop for SmuxConnection {
    fn drop(&mut self) {
        self.disconnect();
    }
}

/// Alias kept for callers that prefer the "session" vocabulary.
pub type SmuxSession = SmuxConnection;
/// Alias kept for callers that prefer the "client" vocabulary.
pub type SmuxClient = SmuxConnection;

// ---------------------------------------------------------------------------
// fastboot::Link adapter
// ---------------------------------------------------------------------------

/// [`fastboot::Link`] implementation backed by a [`SmuxConnection`].
///
/// `SmuxLink` performs the preamble + HELLO handshake on construction and then
/// maps SMUX frames to [`LinkEvent`]:
/// type 0 → `Log`, type 3 → `Response`, type 4 → `Upload`; type 2/5 (and other
/// unexpected typed frames) are ignored; transport close / EOF / link loss →
/// `Closed(reason)`. The external `stop` flag interrupts both the handshake and
/// blocking `recv` calls with `Err("stopped")`.
pub struct SmuxLink {
    conn: SmuxConnection,
    stop: Arc<AtomicBool>,
    closed_reported: bool,
}

impl SmuxLink {
    /// Start the reader thread and run the blocking handshake, interruptible
    /// by `stop`.
    pub fn open(
        io: Box<dyn TransportIo>,
        config: SmuxConfig,
        stop: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let config = config.sanitized();
        let wait = config.handshake.handshake_timeout + Duration::from_millis(500);
        let conn = SmuxConnection::open(io, config)?;
        match conn.wait_ready_interruptible(wait, &stop) {
            Ok(_) => Ok(Self {
                conn,
                stop,
                closed_reported: false,
            }),
            Err(err) => {
                conn.disconnect();
                Err(err)
            }
        }
    }

    /// Open the serial port and run the blocking handshake.
    pub fn open_serial(
        path: &str,
        baud_rate: u32,
        config: SmuxConfig,
        stop: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let transport = SerialTransport::open(path, baud_rate)
            .map_err(|err| format!("failed to open serial port {path}: {err}"))?;
        Self::open(Box::new(transport), config, stop)
    }

    /// Wrap an already-open serial port and run the blocking handshake.
    pub fn from_port(
        port: Box<dyn SerialPort>,
        config: SmuxConfig,
        stop: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let transport = SerialTransport::from_port(port)
            .map_err(|err| format!("failed to wrap serial port: {err}"))?;
        Self::open(Box::new(transport), config, stop)
    }

    /// Wrap an existing connection (already started/running).
    pub fn from_connection(conn: SmuxConnection, stop: Arc<AtomicBool>) -> Self {
        Self {
            conn,
            stop,
            closed_reported: false,
        }
    }

    /// Access the underlying connection (stats, raw events, handshake info).
    pub fn connection(&self) -> &SmuxConnection {
        &self.conn
    }

    pub fn handshake_info(&self) -> Option<HandshakeInfo> {
        self.conn.handshake_info()
    }

    fn terminal_closed(&mut self, reason: String) -> Result<Option<LinkEvent>, String> {
        if self.closed_reported {
            Err("link closed".to_string())
        } else {
            self.closed_reported = true;
            Ok(Some(LinkEvent::Closed(reason)))
        }
    }
}

impl Link for SmuxLink {
    fn send_command(&mut self, command: &str) -> Result<(), String> {
        if self.stop.load(Ordering::SeqCst) {
            return Err("stopped".to_string());
        }
        if self.closed_reported {
            return Err("link closed".to_string());
        }
        self.conn.send_command(command)
    }

    fn send_raw(&mut self, data: &[u8]) -> Result<(), String> {
        if self.stop.load(Ordering::SeqCst) {
            return Err("stopped".to_string());
        }
        if self.closed_reported {
            return Err("link closed".to_string());
        }
        self.conn.send_raw(data)
    }

    fn send_data(&mut self, data: &[u8]) -> Result<(), String> {
        if self.stop.load(Ordering::SeqCst) {
            return Err("stopped".to_string());
        }
        if self.closed_reported {
            return Err("link closed".to_string());
        }
        self.conn.send_data(data)
    }

    fn send_data_deferred(&mut self, data: &[u8]) -> Result<(), String> {
        if self.stop.load(Ordering::SeqCst) {
            return Err("stopped".to_string());
        }
        if self.closed_reported {
            return Err("link closed".to_string());
        }
        self.conn.send_data_deferred(data)
    }

    fn flush_data(&mut self) -> Result<(), String> {
        if self.stop.load(Ordering::SeqCst) {
            return Err("stopped".to_string());
        }
        if self.closed_reported {
            return Err("link closed".to_string());
        }
        self.conn.flush_transport()
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<LinkEvent>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return Err("stopped".to_string());
            }
            if self.closed_reported {
                return Err("link closed".to_string());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            // Small slices keep `stop` responsive even if the caller passes a
            // large timeout.
            let slice = remaining.min(Duration::from_millis(50));
            match self.conn.recv_event(slice) {
                Some(ConnectionEvent::Log(text)) => return Ok(Some(LinkEvent::Log(text))),
                Some(ConnectionEvent::Response(text)) => {
                    return Ok(Some(LinkEvent::Response(text)))
                }
                Some(ConnectionEvent::UploadData(data)) => {
                    return Ok(Some(LinkEvent::Upload(data)))
                }
                // Type 1/2 (and any other typed frame) are ignored by the
                // fastboot link; heartbeats never reach this queue.
                Some(ConnectionEvent::Frame(_)) => continue,
                Some(ConnectionEvent::SessionReady { .. }) => continue,
                Some(ConnectionEvent::HandshakeFailed { reason }) => {
                    return Err(format!("handshake failed: {reason}"))
                }
                Some(ConnectionEvent::LinkLost { idle }) => {
                    return self.terminal_closed(format!("link lost after {} ms", idle.as_millis()))
                }
                Some(ConnectionEvent::Closed { detail }) => {
                    return self.terminal_closed(closed_reason(detail))
                }
                None => {
                    match self.conn.status() {
                        ConnectionStatus::Running { .. } => {
                            if Instant::now() >= deadline {
                                return Ok(None);
                            }
                            continue;
                        }
                        ConnectionStatus::Handshaking(stage) => {
                            return self.terminal_closed(format!(
                                "handshake not complete (stage {stage})"
                            ));
                        }
                        ConnectionStatus::LinkLost { idle } => {
                            return self.terminal_closed(format!(
                                "link lost after {} ms",
                                idle.as_millis()
                            ));
                        }
                        ConnectionStatus::HandshakeFailed(reason) => {
                            return Err(format!("handshake failed: {reason}"));
                        }
                        ConnectionStatus::Closed { detail } => {
                            return self.terminal_closed(closed_reason(detail));
                        }
                    }
                }
            }
        }
    }

    fn close(&mut self) {
        self.closed_reported = true;
        self.conn.disconnect();
    }
}

// ---------------------------------------------------------------------------
// In-memory mock device (tests / simulator)
// ---------------------------------------------------------------------------

/// Configuration for [`MockSmuxDevice`].
#[derive(Clone)]
pub struct MockDeviceConfig {
    /// MTU reported in the HELLO_REPLY frame (default 1024, like the tiny
    /// vendor library).
    pub device_mtu: u16,
    /// How often the preamble `UABT` banner is sent until the handshake
    /// completes. Default: 5 ms.
    pub banner_interval: Duration,
    /// When `true`, the mock waits until it sees the host's `UUUU` probe bytes
    /// before sending the first `UABT` banner (strictly honours the vendor
    /// sequence). Default: `false` (proactive banner, like the tiny device).
    pub require_probe: bool,
    /// Optional responder invoked for every frame received after the
    /// handshake; returned frames are sent back to the host.
    pub responder: Option<Arc<dyn Fn(&Frame) -> Vec<Frame> + Send + Sync>>,
}

impl Default for MockDeviceConfig {
    fn default() -> Self {
        Self {
            device_mtu: 1024,
            banner_interval: Duration::from_millis(5),
            require_probe: false,
            responder: None,
        }
    }
}

impl fmt::Debug for MockDeviceConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MockDeviceConfig")
            .field("device_mtu", &self.device_mtu)
            .field("banner_interval", &self.banner_interval)
            .field("require_probe", &self.require_probe)
            .field("responder", &self.responder.is_some())
            .finish()
    }
}

impl MockDeviceConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_device_mtu(mut self, mtu: u16) -> Self {
        self.device_mtu = mtu;
        self
    }

    pub fn with_banner_interval(mut self, interval: Duration) -> Self {
        self.banner_interval = interval;
        self
    }

    pub fn with_require_probe(mut self, require_probe: bool) -> Self {
        self.require_probe = require_probe;
        self
    }

    /// Install a responder: for each post-handshake frame received from the
    /// host, the closure returns frames to send back.
    pub fn with_responder<F>(mut self, responder: F) -> Self
    where
        F: Fn(&Frame) -> Vec<Frame> + Send + Sync + 'static,
    {
        self.responder = Some(Arc::new(responder));
        self
    }
}

/// Event emitted by [`MockSmuxDevice`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockEvent {
    /// The fake device completed the preamble + HELLO handshake.
    Running,
    /// A SMUX frame received from the host after the handshake.
    Frame(Frame),
}

struct MockDeviceInner {
    port: crate::serial::MemoryPort,
    events: Mutex<mpsc::Receiver<MockEvent>>,
    running: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl MockDeviceInner {
    fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.port.shutdown();
        if let Some(handle) = lock_unpoisoned(&self.handle).take() {
            let _ = handle.join();
        }
    }
}

impl Drop for MockDeviceInner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.port.shutdown();
        if let Some(handle) = lock_unpoisoned(&self.handle).take() {
            let _ = handle.join();
        }
    }
}

/// In-memory fake ASR SMUX device.
///
/// Connect it to a [`SmuxConnection`] through [`crate::serial::memory_pair`]:
///
/// ```no_run
/// use gb05_forge_lib::serial::memory_pair;
/// use gb05_forge_lib::smux::{MockDeviceConfig, MockSmuxDevice, SmuxConfig, SmuxConnection};
/// # fn demo() -> Result<(), String> {
/// let (client_port, device_port) = memory_pair();
/// let device = MockSmuxDevice::spawn(device_port, MockDeviceConfig::default());
/// let conn = SmuxConnection::connect(Box::new(client_port), SmuxConfig::default())?;
/// conn.send_command("getvar:version")?;
/// let frame = device.recv_frame(std::time::Duration::from_secs(1)).unwrap();
/// assert_eq!(frame.frame_type, gb05_forge_lib::smux::FrameType::AbootCmd);
/// # Ok(())
/// # }
/// ```
///
/// The device speaks the vendor preamble sequence (`UABT` banner, second
/// `UABT` after the host acknowledges, `HELLO_REPLY` after `HELLO`), records
/// post-handshake frames on its [`MockEvent`] channel, optionally answers them
/// through a configured responder, and lets tests inject frames/logs with
/// [`MockSmuxDevice::send_frame`] / [`MockSmuxDevice::send_raw`].
#[derive(Clone)]
pub struct MockSmuxDevice {
    inner: Arc<MockDeviceInner>,
}

impl MockSmuxDevice {
    /// Spawn the fake device on the device end of a [`crate::serial::memory_pair`].
    pub fn spawn(port: crate::serial::MemoryPort, config: MockDeviceConfig) -> Self {
        let (tx, rx) = mpsc::channel();
        let running = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_port = port.clone();
        let thread_running = Arc::clone(&running);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("smux-mock-device".to_string())
            .spawn(move || mock_device_loop(thread_port, config, tx, thread_running, thread_stop))
            .expect("failed to spawn mock SMUX device thread");
        Self {
            inner: Arc::new(MockDeviceInner {
                port,
                events: Mutex::new(rx),
                running,
                stop,
                handle: Mutex::new(Some(handle)),
            }),
        }
    }

    /// Wait for the next event (up to `timeout`).
    pub fn recv_event(&self, timeout: Duration) -> Option<MockEvent> {
        let receiver = lock_unpoisoned(&self.inner.events);
        receiver.recv_timeout(timeout).ok()
    }

    /// Wait for the next post-handshake frame from the host, skipping
    /// [`MockEvent::Running`] notifications. `None` on timeout.
    pub fn recv_frame(&self, timeout: Duration) -> Option<Frame> {
        let deadline = Instant::now() + timeout;
        let receiver = lock_unpoisoned(&self.inner.events);
        loop {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            match receiver.recv_timeout(deadline.saturating_duration_since(now)) {
                Ok(MockEvent::Frame(frame)) => return Some(frame),
                Ok(MockEvent::Running) => continue,
                Err(_) => return None,
            }
        }
    }

    /// Send a SMUX frame to the host (e.g. a log, response or upload block).
    pub fn send_frame(&self, frame: Frame) -> Result<(), TransportError> {
        let bytes = encode_frame(frame.frame_type, &frame.payload);
        self.inner.port.write_all(&bytes)
    }

    /// Send raw bytes to the host (e.g. to simulate preamble noise or a
    /// trailing-delimiter token).
    pub fn send_raw(&self, bytes: &[u8]) -> Result<(), TransportError> {
        self.inner.port.write_all(bytes)
    }

    /// Whether the fake device has completed its handshake and is RUNNING.
    pub fn is_running(&self) -> bool {
        self.inner.running.load(Ordering::SeqCst)
    }

    /// Stop the mock thread and close the in-memory link (idempotent).
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MockState {
    Preamble,
    WaitHello,
    Running,
}

fn mock_device_loop(
    port: crate::serial::MemoryPort,
    config: MockDeviceConfig,
    tx: mpsc::Sender<MockEvent>,
    running: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    let banner_interval = config.banner_interval.max(MIN_INTERVAL);
    let mut state = MockState::Preamble;
    let mut probe_seen = !config.require_probe;
    let mut next_banner = Instant::now();
    let mut preamble = PreambleParser::new();
    let mut decoder = FrameDecoder::new();
    let mut buf = vec![0u8; 8192];

    'outer: loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let now = Instant::now();
        // Preamble banner: a full raw SMUX frame carrying the 4-byte token.
        if matches!(state, MockState::Preamble | MockState::WaitHello)
            && probe_seen
            && now >= next_banner
        {
            if port
                .write_all(&encode_frame(FrameType::Stdio, &DEFAULT_DEVICE_TOKEN))
                .is_err()
            {
                break;
            }
            next_banner = now + banner_interval;
        }

        let wait = if matches!(state, MockState::Preamble | MockState::WaitHello) && probe_seen {
            next_banner
                .saturating_duration_since(Instant::now())
                .clamp(MIN_INTERVAL, Duration::from_millis(10))
        } else {
            Duration::from_millis(10)
        };

        match port.read(&mut buf, wait) {
            Ok(0) => continue,
            Ok(n) => {
                let chunk = &buf[..n];
                if state == MockState::Preamble
                    && !probe_seen
                    && chunk.windows(DEFAULT_PROBE_TOKEN.len()).any(|w| w == DEFAULT_PROBE_TOKEN)
                {
                    // Think of this as the device's UART seeing the host's
                    // `UUUU` wake-up bytes: from now on we may send `UABT`.
                    probe_seen = true;
                    next_banner = Instant::now();
                }
                let tokens = preamble.feed(chunk);
                let frames = decoder.feed(chunk);

                for token in tokens {
                    if state != MockState::Preamble {
                        continue;
                    }
                    if token == DEFAULT_DEVICE_TOKEN && probe_seen {
                        // Host acknowledged our banner with `UABT~`: answer
                        // with a second `UABT` banner and switch to waiting
                        // for the SMUX HELLO frame.
                        if port
                            .write_all(&encode_frame(FrameType::Stdio, &DEFAULT_DEVICE_TOKEN))
                            .is_err()
                        {
                            break 'outer;
                        }
                        next_banner = Instant::now() + banner_interval;
                        state = MockState::WaitHello;
                    }
                }

                for frame in frames {
                    match state {
                        MockState::Preamble | MockState::WaitHello => match frame.frame_type {
                            FrameType::Hello if frame.payload.len() >= 2 => {
                                let reply = Frame::hello_reply(config.device_mtu);
                                if port
                                    .write_all(&encode_frame(reply.frame_type, &reply.payload))
                                    .is_err()
                                {
                                    break 'outer;
                                }
                                state = MockState::Running;
                                running.store(true, Ordering::SeqCst);
                                let _ = tx.send(MockEvent::Running);
                            }
                            FrameType::HelloReply if frame.payload.len() >= 2 => {
                                state = MockState::Running;
                                running.store(true, Ordering::SeqCst);
                                let _ = tx.send(MockEvent::Running);
                            }
                            _ => {}
                        },
                        MockState::Running => {
                            let _ = tx.send(MockEvent::Frame(frame.clone()));
                            if let Some(responder) = &config.responder {
                                for reply in responder(&frame) {
                                    let bytes = encode_frame(reply.frame_type, &reply.payload);
                                    if port.write_all(&bytes).is_err() {
                                        break 'outer;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Err(_) => break,
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests (codec, preamble parser, pure handshake state machine)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Instant {
        Instant::now()
    }

    fn ms(base: Instant, millis: u64) -> Instant {
        base + Duration::from_millis(millis)
    }

    fn test_handshake_config() -> HandshakeConfig {
        HandshakeConfig {
            host_mtu: 2000,
            probe_interval: Duration::from_millis(10),
            hello_interval: Duration::from_millis(10),
            handshake_timeout: Duration::from_millis(1000),
            ..HandshakeConfig::default()
        }
    }

    // ---- frame type / codec ------------------------------------------------

    #[test]
    fn frame_type_numeric_mapping() {
        assert_eq!(FrameType::Stdio as u8, 0);
        assert_eq!(FrameType::Hello as u8, 1);
        assert_eq!(FrameType::HelloReply as u8, 2);
        assert_eq!(FrameType::AbootCmd as u8, 3);
        assert_eq!(FrameType::AbootData as u8, 4);
        assert_eq!(FrameType::HeartBeat as u8, 5);
        assert_eq!(FrameType::from_u8(3), Some(FrameType::AbootCmd));
        assert_eq!(FrameType::from_u8(6), None);
        assert_eq!(FrameType::try_from(5), Ok(FrameType::HeartBeat));
        assert_eq!(FrameType::try_from(9), Err(9));
        assert_eq!(FrameType::Stdio.wire_marker(), None);
        for (index, frame_type) in FrameType::ALL.iter().enumerate().skip(1) {
            assert_eq!(frame_type.wire_marker(), Some(0x20 | index as u8));
        }
    }

    #[test]
    fn encode_known_wire_vectors() {
        // Raw "UUUU" preamble-style frame: 7E 55 55 55 55 7E.
        assert_eq!(
            encode_frame(FrameType::Stdio, b"UUUU"),
            vec![0x7E, 0x55, 0x55, 0x55, 0x55, 0x7E]
        );
        // Raw "UABT" banner.
        assert_eq!(
            encode_frame(FrameType::Stdio, b"UABT"),
            vec![0x7E, 0x55, 0x41, 0x42, 0x54, 0x7E]
        );
        // HELLO with 2000 (0x07D0) MTU.
        assert_eq!(
            encode_frame(FrameType::Hello, &[0x07, 0xD0]),
            vec![0x7E, 0x7D, 0x21, 0x07, 0xD0, 0x7E]
        );
        // HELLO_REPLY with 1024 (0x0400) MTU.
        assert_eq!(
            encode_frame(FrameType::HelloReply, &[0x04, 0x00]),
            vec![0x7E, 0x7D, 0x22, 0x04, 0x00, 0x7E]
        );
        // ABOOT_CMD text, not escaped.
        assert_eq!(
            encode_frame(FrameType::AbootCmd, b"flash:cp"),
            vec![0x7E, 0x7D, 0x23, b'f', b'l', b'a', b's', b'h', b':', b'c', b'p', 0x7E]
        );
        // ABOOT_DATA escaping both special bytes.
        assert_eq!(
            encode_frame(FrameType::AbootData, &[0x7E, 0x7D, 0x41]),
            vec![0x7E, 0x7D, 0x24, 0x7D, 0x5E, 0x7D, 0x5D, 0x41, 0x7E]
        );
        // HEART_BEAT.
        assert_eq!(
            encode_frame(FrameType::HeartBeat, &[0x01]),
            vec![0x7E, 0x7D, 0x25, 0x01, 0x7E]
        );
        // Empty frame: delimiters only.
        assert_eq!(encode_frame(FrameType::Stdio, &[]), vec![0x7E, 0x7E]);
        assert_eq!(
            encode_frame(FrameType::Hello, &[]),
            vec![0x7E, 0x7D, 0x21, 0x7E]
        );
    }

    #[test]
    fn encode_matches_frame_constructors() {
        assert_eq!(Frame::hello(2000), Frame::new(FrameType::Hello, vec![0x07, 0xD0]));
        assert_eq!(
            Frame::hello_reply(1024),
            Frame::new(FrameType::HelloReply, vec![0x04, 0x00])
        );
        assert_eq!(Frame::hello(2000).mtu(), Some(2000));
        assert_eq!(Frame::hello_reply(1024).mtu(), Some(1024));
        assert_eq!(Frame::new(FrameType::Hello, vec![0x07]).mtu(), None);
        assert_eq!(Frame::aboot_cmd("erase:nv").payload_text(), "erase:nv");
        let mut out = Vec::new();
        encode_frame_into(FrameType::Stdio, b"AB", &mut out);
        encode_frame_into(FrameType::HeartBeat, &[1], &mut out);
        assert_eq!(
            out,
            encode_frames(&[Frame::stdio(b"AB"), Frame::heart_beat(vec![1])])
        );
    }

    // ---- decoder -----------------------------------------------------------

    fn decode_all(bytes: &[u8]) -> Vec<Frame> {
        FrameDecoder::new().feed(bytes)
    }

    #[test]
    fn decoder_round_trips_all_types_and_payloads() {
        let payloads: &[&[u8]] = &[
            b"UABT",
            &[0x7E],
            &[0x7D],
            &[0x7D, 0x7E, 0x7D, 0x7E],
            &[0x00, 0x01, 0x7E, 0x7D, 0xFF],
        ];
        for frame_type in FrameType::ALL {
            for payload in payloads {
                let encoded = encode_frame(frame_type, payload);
                for chunk_size in [1usize, 2, 3, 5, encoded.len()] {
                    let mut decoder = FrameDecoder::new();
                    let mut got = Vec::new();
                    for chunk in encoded.chunks(chunk_size) {
                        got.extend(decoder.feed(chunk));
                    }
                    assert_eq!(
                        got,
                        vec![Frame::new(frame_type, payload.to_vec())],
                        "type={frame_type} payload={payload:?} chunk={chunk_size}"
                    );
                }
            }
        }
    }

    #[test]
    fn decoder_handles_all_256_byte_values() {
        let payload: Vec<u8> = (0..=255u8).collect();
        let encoded = encode_frame(FrameType::AbootData, &payload);
        assert_eq!(decode_all(&encoded), vec![Frame::aboot_data(payload)]);
        // Every non-special byte appears literally; only 0x7E/0x7D are escaped.
        let mut escaped = 0usize;
        for &byte in &encoded[3..encoded.len() - 1] {
            if byte == 0x7E || byte == 0x7D {
                escaped += 1;
            }
        }
        // 2 special bytes in 0..=255, each escaped once as 0x7D 0xNN (so 2 x 0x7D
        // appear in the payload area).
        assert_eq!(escaped, 2);
    }

    #[test]
    fn decoder_ignores_noise_before_start_delimiter() {
        // Noise before the first delimiter is ignored; after a non-empty frame
        // closes, the vendor decoder waits for a new opening delimiter (so the
        // second frame needs its own leading 0x7E).
        let stream = [
            b'U', b'A', b'B', b'T', 0x7E, b'g', b'a', b'r', b'b', b'a', b'g', b'e', 0x7E, 0x7E,
            0x55, 0x41, 0x42, 0x54, 0x7E,
        ];
        assert_eq!(
            decode_all(&stream),
            vec![Frame::stdio(b"garbage"), Frame::stdio(b"UABT")]
        );
    }

    #[test]
    fn decoder_back_to_back_frames() {
        let frames = vec![
            Frame::stdio(b"hello"),
            Frame::aboot_cmd("getvar:version"),
            Frame::aboot_data(vec![0x7E, 0x7D, 0x00, 0xFF]),
        ];
        let bytes = encode_frames(&frames);
        assert_eq!(decode_all(&bytes), frames);
        // Split so a delimiter pair is split across feeds.
        let mut decoder = FrameDecoder::new();
        let mut got = Vec::new();
        for chunk in bytes.chunks(4) {
            got.extend(decoder.feed(chunk));
        }
        assert_eq!(got, frames);
    }

    #[test]
    fn decoder_empty_frames_are_ignored_but_do_not_reset_state() {
        // 7E 7E: empty frame → nothing.
        let mut decoder = FrameDecoder::new();
        assert!(decoder.feed(&[0x7E, 0x7E]).is_empty());
        // Vendor quirk: the empty 0x7E does not reset the in-progress frame,
        // so the next payload still decodes.
        let mut decoder = FrameDecoder::new();
        let frames = decoder.feed(&[0x7E, 0x7E, 0x7E, b'A', b'B', 0x7E]);
        assert_eq!(frames, vec![Frame::stdio(b"AB")]);
        // A typed frame with an empty payload is also ignored.
        let mut decoder = FrameDecoder::new();
        assert!(decoder.feed(&[0x7E, 0x7D, 0x21, 0x7E]).is_empty());
        // ... and the type marker stays armed for the following payload
        // (vendor `_handle_char` does not reset on an empty frame).
        let mut decoder = FrameDecoder::new();
        let frames = decoder.feed(&[0x7E, 0x7D, 0x21, 0x7E, 0x55, 0x7E]);
        assert_eq!(frames, vec![Frame::new(FrameType::Hello, vec![0x55])]);
    }

    #[test]
    fn decoder_escape_edge_cases() {
        // Escaped 0x7D and 0x7E.
        assert_eq!(
            decode_all(&[0x7E, 0x7D, 0x23, 0x7D, 0x5D, 0x7D, 0x5E, 0x7E]),
            vec![Frame::aboot_cmd("\x7d\x7e")]
        );
        // Unknown escape value is ignored (not appended, no reset).
        assert_eq!(
            decode_all(&[0x7E, 0x7D, 0x23, 0x41, 0x7D, 0x99, 0x42, 0x7E]),
            vec![Frame::aboot_cmd("AB")]
        );
        // 0x7E inside an escape is an invalid escape: it is consumed and does
        // NOT terminate the frame (vendor table: outside 0x20..=0x25, 0x5D,
        // 0x5E → ignored, back to IN_FRAME).
        let frames = decode_all(&[0x7E, 0x7D, 0x23, 0x41, 0x7D, 0x7E, 0x42, 0x7E]);
        assert_eq!(frames, vec![Frame::aboot_cmd("AB")]);
        // Type marker may appear after payload bytes; existing payload bytes
        // are kept and the type is still applied (vendor behaviour).
        let frames = decode_all(&[0x7E, 0x41, 0x7D, 0x21, 0x42, 0x7E]);
        assert_eq!(frames, vec![Frame::new(FrameType::Hello, vec![0x41, 0x42])]);
        // 0x7D 0x20 is an explicit "type 0" marker: accepted as raw frame.
        let frames = decode_all(&[0x7E, 0x7D, 0x20, 0x41, 0x7E]);
        assert_eq!(frames, vec![Frame::stdio(b"A")]);
    }

    #[test]
    fn decoder_handles_trailing_only_preamble_token_before_full_frame() {
        // UABT~ followed by 7E 7D 22 04 00 7E (trailing-only token, then a full
        // HELLO_REPLY frame). The vendor decoder tolerates the doubled 0x7E.
        let stream = [
            b'U', b'A', b'B', b'T', 0x7E, // UABT~
            0x7E, 0x7D, 0x22, 0x04, 0x00, 0x7E, // 7E 7D 22 04 00 7E
        ];
        assert_eq!(decode_all(&stream), vec![Frame::hello_reply(1024)]);
        // Two trailing-only UABT~ tokens followed by a full frame.
        let stream = [
            b'U', b'A', b'B', b'T', 0x7E, b'U', b'A', b'B', b'T', 0x7E, 0x7E, 0x7D, 0x21, 0x07,
            0xD0, 0x7E,
        ];
        let frames = decode_all(&stream);
        assert_eq!(frames[0], Frame::stdio(b"UABT"));
        assert_eq!(frames[1], Frame::hello(2000));
    }

    #[test]
    fn decoder_drops_oversized_frame_and_resyncs() {
        let mut decoder = FrameDecoder::with_max_payload(4);
        // 5-byte payload + then a valid 3-byte frame.
        let mut stream = encode_frame(FrameType::AbootCmd, b"12345");
        stream.extend_from_slice(&encode_frame(FrameType::AbootCmd, b"ok!"));
        let frames = decoder.feed(&stream);
        assert_eq!(frames, vec![Frame::aboot_cmd("ok!")]);
        let stats = decoder.stats();
        assert_eq!(stats.frames_dropped_overflow, 1);
        assert_eq!(stats.frames_decoded, 1);
        // Escapes count against the unescaped payload limit: 4 raw bytes but
        // 6 encoded bytes for [7E 7E 7E 7E] → still fits; 5 escaped ones drop.
        let mut decoder = FrameDecoder::with_max_payload(4);
        assert_eq!(
            decoder.feed(&encode_frame(FrameType::AbootData, &[0x7E; 4])),
            vec![Frame::aboot_data(vec![0x7E; 4])]
        );
        assert!(decoder
            .feed(&encode_frame(FrameType::AbootData, &[0x7E; 5]))
            .is_empty());
        assert_eq!(decoder.stats().frames_dropped_overflow, 1);
    }

    #[test]
    fn decoder_fuzzish_random_streams_round_trip() {
        // Deterministic LCG so failures are reproducible.
        let mut seed = 0x1234_5678_9ABC_DEF0u64;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as u32
        };
        let mut frames = Vec::new();
        for index in 0..200 {
            let frame_type = FrameType::ALL[(next() as usize + index) % FrameType::ALL.len()];
            let len = 1 + (next() as usize % 120);
            let mut payload = Vec::with_capacity(len);
            for _ in 0..len {
                payload.push(next() as u8);
            }
            // Inject escape bytes regularly.
            if len >= 3 {
                payload[1] = 0x7E;
                payload[2] = 0x7D;
            }
            frames.push(Frame::new(frame_type, payload));
        }
        let mut stream = Vec::new();
        for (index, frame) in frames.iter().enumerate() {
            if index % 5 == 0 {
                // Noise between frames (no 0x7E / 0x7D so it is pure garbage).
                for _ in 0..(next() % 7) {
                    let mut byte = next() as u8;
                    if byte == 0x7E || byte == 0x7D {
                        byte = b'.';
                    }
                    stream.push(byte);
                }
            }
            encode_frame_into(frame.frame_type, &frame.payload, &mut stream);
        }
        // Decode with random chunk sizes.
        let mut decoder = FrameDecoder::new();
        let mut got = Vec::new();
        let mut offset = 0;
        while offset < stream.len() {
            let chunk = 1 + (next() as usize % 17);
            let end = (offset + chunk).min(stream.len());
            got.extend(decoder.feed(&stream[offset..end]));
            offset = end;
        }
        assert_eq!(got, frames);
    }

    // ---- preamble parser ---------------------------------------------------

    #[test]
    fn preamble_parser_extracts_delimited_four_byte_tokens() {
        let tokens = PreambleParser::new().feed(&[0x7E, b'U', b'A', b'B', b'T', 0x7E]);
        assert_eq!(tokens, vec![*b"UABT"]);

        // Noise before the first delimiter is ignored.
        let tokens = PreambleParser::new().feed(&[b'X', b'Y', 0x7E, b'U', b'A', b'B', b'T', 0x7E]);
        assert_eq!(tokens, vec![*b"UABT"]);

        // Repeated trailing-delimiter tokens: first delimiter opens, then each
        // UABT~ yields a token.
        let tokens = PreambleParser::new().feed(b"UABT~UABT~UABT~");
        assert_eq!(tokens, vec![*b"UABT", *b"UABT"]);

        // Host probe stream `UUUU~UUUU~`.
        let tokens = PreambleParser::new().feed(b"UUUU~UUUU~UUUU~");
        assert_eq!(tokens, vec![*b"UUUU", *b"UUUU"]);

        // Full frame followed by another full frame.
        let tokens = PreambleParser::new().feed(&[
            0x7E, b'U', b'A', b'B', b'T', 0x7E, 0x7E, b'U', b'A', b'B', b'T', 0x7E,
        ]);
        assert_eq!(tokens, vec![*b"UABT", *b"UABT"]);
    }

    #[test]
    fn preamble_parser_rejects_malformed_tokens() {
        // Too short / empty / too long runs are ignored.
        let tokens = PreambleParser::new().feed(&[
            0x7E, 0x7E, // empty
            0x7E, b'U', b'A', 0x7E, // 2 bytes
            0x7E, b'U', b'A', b'B', b'T', b'X', 0x7E, // 5 bytes
            0x7E, b'U', b'A', b'B', b'T', 0x7E, // valid
        ]);
        assert_eq!(tokens, vec![*b"UABT"]);
    }

    #[test]
    fn preamble_parser_is_incremental() {
        let mut parser = PreambleParser::new();
        let mut tokens = Vec::new();
        for byte in [0x7E, b'U', b'A', b'B', b'T', 0x7E] {
            tokens.extend(parser.feed(&[byte]));
        }
        assert_eq!(tokens, vec![*b"UABT"]);
        assert_eq!(parser.tokens_decoded(), 1);
    }

    // ---- pure handshake state machine -------------------------------------

    #[test]
    fn handshake_follows_vendor_preamble_then_hello_sequence() {
        let start = base();
        let mut handshake = Handshake::new(test_handshake_config(), start);

        // t=0: first tick sends raw UUUU~ (5 bytes, NO leading 0x7E).
        let actions = handshake.on_tick(start);
        assert_eq!(
            actions,
            vec![HandshakeAction::SendRaw(vec![b'U', b'U', b'U', b'U', 0x7E])]
        );
        assert_eq!(handshake.stage(), HandshakeStage::Probe);

        // Before the probe interval: no resend.
        assert!(handshake.on_tick(ms(start, 5)).is_empty());
        // At the probe interval: resend.
        let actions = handshake.on_tick(ms(start, 10));
        assert_eq!(
            actions,
            vec![HandshakeAction::SendRaw(vec![b'U', b'U', b'U', b'U', 0x7E])]
        );

        // Device banner token UABT: send raw UABT~ (no leading 0x7E), enter Ack.
        let actions = handshake.on_token(*b"UABT", ms(start, 12));
        assert_eq!(
            actions,
            vec![HandshakeAction::SendRaw(vec![b'U', b'A', b'B', b'T', 0x7E])]
        );
        assert_eq!(handshake.stage(), HandshakeStage::Ack);
        assert_eq!(handshake.matched_token(), Some(*b"UABT"));

        // Raw Stdio frames are not used for token transitions; ignored.
        let actions = handshake.on_frame(Frame::stdio(b"UABT"), ms(start, 13));
        assert!(actions.is_empty());
        assert_eq!(handshake.stage(), HandshakeStage::Ack);

        // Ack is retried every probe interval while waiting.
        assert!(handshake.on_tick(ms(start, 15)).is_empty());
        let actions = handshake.on_tick(ms(start, 22));
        assert_eq!(
            actions,
            vec![HandshakeAction::SendRaw(vec![b'U', b'A', b'B', b'T', 0x7E])]
        );

        // Second UABT token: send HELLO (type 1, BE16 2000), enter Hello.
        let actions = handshake.on_token(*b"UABT", ms(start, 25));
        assert_eq!(
            actions,
            vec![HandshakeAction::SendFrame(Frame::hello(2000))]
        );
        assert_eq!(handshake.stage(), HandshakeStage::Hello);

        // HELLO retried every hello interval.
        assert!(handshake.on_tick(ms(start, 30)).is_empty());
        assert_eq!(
            handshake.on_tick(ms(start, 35)),
            vec![HandshakeAction::SendFrame(Frame::hello(2000))]
        );

        // Device HELLO_REPLY (type 2, BE16 1024) completes the handshake.
        let actions = handshake.on_frame(Frame::hello_reply(1024), ms(start, 40));
        match &actions[..] {
            [HandshakeAction::Ready(info)] => {
                assert_eq!(info.host_mtu, 2000);
                assert_eq!(info.device_mtu, 1024);
                assert_eq!(info.banner, Some(*b"UABT"));
                assert_eq!(info.elapsed, Duration::from_millis(40));
            }
            other => panic!("expected Ready, got {other:?}"),
        }
        assert_eq!(handshake.stage(), HandshakeStage::Running);
        assert_eq!(handshake.device_mtu(), Some(1024));
        assert!(handshake.on_tick(ms(start, 50)).is_empty());
        assert!(handshake.poll_timeout(ms(start, 50)).is_none());
        // Later frames/tokens are ignored once running.
        assert!(handshake.on_frame(Frame::hello_reply(2048), ms(start, 60)).is_empty());
        assert_eq!(handshake.device_mtu(), Some(1024));
    }

    #[test]
    fn handshake_symmetric_peer_hello_replies_and_becomes_ready() {
        let start = base();
        let mut handshake = Handshake::new(test_handshake_config(), start);
        handshake.on_tick(start);
        // Simulate a peer that already moved to HELLO: it sends type 1(1024)
        // without the two UABT tokens.
        let actions = handshake.on_frame(Frame::hello(1024), ms(start, 5));
        assert_eq!(
            actions,
            vec![
                HandshakeAction::SendFrame(Frame::hello_reply(2000)),
                HandshakeAction::Ready(HandshakeInfo {
                    host_mtu: 2000,
                    device_mtu: 1024,
                    banner: None,
                    elapsed: Duration::from_millis(5),
                }),
            ]
        );
        assert_eq!(handshake.stage(), HandshakeStage::Running);
    }

    #[test]
    fn handshake_accept_hello_as_ready_false_waits_for_hello_reply() {
        let start = base();
        let config = HandshakeConfig {
            accept_hello_as_ready: false,
            ..test_handshake_config()
        };
        let mut handshake = Handshake::new(config, start);
        handshake.on_tick(start);
        // Device HELLO in Probe: reply HELLO_REPLY, also send our HELLO, stay Hello.
        let actions = handshake.on_frame(Frame::hello(1024), ms(start, 5));
        assert_eq!(
            actions,
            vec![
                HandshakeAction::SendFrame(Frame::hello_reply(2000)),
                HandshakeAction::SendFrame(Frame::hello(2000)),
            ]
        );
        assert_eq!(handshake.stage(), HandshakeStage::Hello);
        let actions = handshake.on_frame(Frame::hello_reply(1024), ms(start, 10));
        assert!(matches!(
            actions.as_slice(),
            [HandshakeAction::Ready(info)] if info.device_mtu == 1024
        ));
    }

    #[test]
    fn handshake_accepts_unsolicited_hello_reply_in_probe() {
        let start = base();
        let mut handshake = Handshake::new(test_handshake_config(), start);
        handshake.on_tick(start);
        let actions = handshake.on_frame(Frame::hello_reply(2000), ms(start, 5));
        assert!(matches!(
            actions.as_slice(),
            [HandshakeAction::Ready(info)] if info.device_mtu == 2000
        ));
    }

    #[test]
    fn handshake_times_out_with_last_token_diagnostics() {
        let start = base();
        let config = HandshakeConfig {
            handshake_timeout: Duration::from_millis(30),
            ..test_handshake_config()
        };
        let mut handshake = Handshake::new(config, start);
        handshake.on_tick(start);
        // A BootROM-style UUUU token is observed but not the expected UABT.
        assert!(handshake.on_token(*b"UUUU", ms(start, 10)).is_empty());
        // Probing continues while waiting.
        assert_eq!(
            handshake.on_tick(ms(start, 20)),
            vec![HandshakeAction::SendRaw(b"UUUU~".to_vec())]
        );
        let actions = handshake.on_tick(ms(start, 30));
        match &actions[..] {
            [HandshakeAction::Failed(HandshakeFailure::Timeout { waited, last_token })] => {
                assert_eq!(*waited, Duration::from_millis(30));
                assert_eq!(*last_token, Some(*b"UUUU"));
            }
            other => panic!("expected timeout failure, got {other:?}"),
        }
        assert_eq!(handshake.stage(), HandshakeStage::Failed);
        // Terminal: no more actions, no more retries.
        assert!(handshake.on_tick(ms(start, 40)).is_empty());
        assert!(handshake.on_token(*b"UABT", ms(start, 40)).is_empty());
        assert!(handshake.poll_timeout(ms(start, 40)).is_none());
    }

    #[test]
    fn handshake_transport_failure_is_terminal() {
        let start = base();
        let mut handshake = Handshake::new(test_handshake_config(), start);
        let actions = handshake.on_transport_failure(Some("unplugged".to_string()));
        assert_eq!(
            actions,
            vec![HandshakeAction::Failed(HandshakeFailure::TransportClosed {
                detail: Some("unplugged".to_string())
            })]
        );
        assert_eq!(handshake.stage(), HandshakeStage::Failed);
        assert!(handshake.on_tick(ms(start, 100)).is_empty());
    }

    #[test]
    fn handshake_poll_timeout_tracks_next_due_time() {
        let start = base();
        let mut handshake = Handshake::new(test_handshake_config(), start);
        // Before first tick the probe is due immediately.
        assert_eq!(handshake.poll_timeout(start), Some(Duration::ZERO));
        handshake.on_tick(start);
        assert_eq!(
            handshake.poll_timeout(ms(start, 0)),
            Some(Duration::from_millis(10))
        );
        assert_eq!(
            handshake.poll_timeout(ms(start, 4)),
            Some(Duration::from_millis(6))
        );
        // After timeout the stage is terminal.
        let mut handshake = Handshake::new(
            HandshakeConfig {
                handshake_timeout: Duration::from_millis(5),
                ..test_handshake_config()
            },
            start,
        );
        handshake.on_tick(start);
        assert_eq!(handshake.poll_timeout(ms(start, 5)), Some(Duration::ZERO));
        assert!(matches!(
            handshake.on_tick(ms(start, 5)).as_slice(),
            [HandshakeAction::Failed(HandshakeFailure::Timeout { .. })]
        ));
        assert_eq!(handshake.poll_timeout(ms(start, 6)), None);
    }

    #[test]
    fn handshake_mtu_zero_falls_back_to_host_mtu() {
        let start = base();
        let mut handshake = Handshake::new(test_handshake_config(), start);
        handshake.on_tick(start);
        handshake.on_token(*b"UABT", ms(start, 1));
        handshake.on_token(*b"UABT", ms(start, 2));
        let actions = handshake.on_frame(Frame::hello_reply(0), ms(start, 3));
        assert!(matches!(
            actions.as_slice(),
            [HandshakeAction::Ready(info)] if info.device_mtu == 2000
        ));
    }

    #[test]
    fn handshake_ignores_malformed_hello_payloads() {
        let start = base();
        let mut handshake = Handshake::new(test_handshake_config(), start);
        handshake.on_tick(start);
        assert!(handshake.on_frame(Frame::new(FrameType::HelloReply, vec![0x04]), ms(start, 1)).is_empty());
        assert_eq!(handshake.stage(), HandshakeStage::Probe);
        assert!(handshake
            .on_frame(Frame::new(FrameType::Hello, vec![]), ms(start, 2))
            .is_empty());
        assert_eq!(handshake.stage(), HandshakeStage::Probe);
    }

    #[test]
    fn encode_preamble_token_has_no_leading_delimiter() {
        assert_eq!(encode_preamble_token(b"UUUU"), b"UUUU\x7e".to_vec());
        assert_eq!(encode_preamble_token(b"UABT"), b"UABT\x7e".to_vec());
        assert_eq!(encode_preamble_token(b""), vec![0x7E]);
    }
}

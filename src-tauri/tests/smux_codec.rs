//! Integration tests for the native SMUX frame codec, preamble/HELLO
//! handshake, threaded session connection, `fastboot::Link` adapter, and the
//! in-memory serial transport.
//!
//! Run with:
//! `cargo test --manifest-path src-tauri/Cargo.toml --test smux_codec`

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use gb05_forge_lib::fastboot::{FastbootClient, Link, LinkEvent, LogSink};
use gb05_forge_lib::serial::{self, memory_pair, MemoryPort, TransportError, TransportIo};
use gb05_forge_lib::smux::{
    encode_frame, encode_frame_into, encode_preamble_token, Frame, FrameDecoder, FrameType,
    Handshake, HandshakeAction, HandshakeConfig, HandshakeFailure, HandshakeStage,
    MockDeviceConfig, MockSmuxDevice, PreambleParser, SmuxConfig, SmuxConnection, SmuxLink,
    ConnectionEvent, ConnectionStatus, DEFAULT_HOST_MTU,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Fast handshake / poll timings for tests (defaults are vendor-like: 100 ms
/// retry, 6000 ms timeout). Tests stay well under a second.
fn fast_config() -> SmuxConfig {
    SmuxConfig::default()
        .with_probe_interval(Duration::from_millis(5))
        .with_hello_interval(Duration::from_millis(5))
        .with_poll_interval(Duration::from_millis(2))
        .with_handshake_timeout(Duration::from_millis(2000))
}

fn mock_device(port: MemoryPort) -> MockSmuxDevice {
    MockSmuxDevice::spawn(
        port,
        MockDeviceConfig::default()
            .with_device_mtu(1024)
            .with_banner_interval(Duration::from_millis(3)),
    )
}

#[derive(Clone)]
struct CountingIo {
    inner: MemoryPort,
    writes: Arc<AtomicUsize>,
    flushes: Arc<AtomicUsize>,
}

impl TransportIo for CountingIo {
    fn read(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, TransportError> {
        self.inner.read(buf, timeout)
    }

    fn write_all(&self, data: &[u8]) -> Result<(), TransportError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.inner.write_all(data)
    }

    fn flush(&self) -> Result<(), TransportError> {
        self.flushes.fetch_add(1, Ordering::SeqCst);
        self.inner.flush()
    }

    fn shutdown(&self) {
        self.inner.shutdown();
    }

    fn clone_box(&self) -> Box<dyn TransportIo> {
        Box::new(self.clone())
    }
}

/// Read from `port` into `acc` until `predicate(acc)` is true or `timeout`.
fn read_until(
    port: &MemoryPort,
    acc: &mut Vec<u8>,
    timeout: Duration,
    predicate: impl Fn(&[u8]) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate(acc) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let wait = (deadline - now).min(Duration::from_millis(20));
        let mut buf = [0u8; 4096];
        match port.read(&mut buf, wait) {
            Ok(0) => continue,
            Ok(n) => acc.extend_from_slice(&buf[..n]),
            Err(_) => return false,
        }
    }
}

/// Wait for an event matching `predicate`, skipping unrelated events.
fn recv_until(
    conn: &SmuxConnection,
    timeout: Duration,
    mut predicate: impl FnMut(&ConnectionEvent) -> bool,
) -> ConnectionEvent {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for matching connection event; status={:?}",
            conn.status()
        );
        match conn.recv_event(remaining.min(Duration::from_millis(100))) {
            Some(event) if predicate(&event) => return event,
            Some(_) => continue,
            None => continue,
        }
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn data_pattern(len: usize) -> Vec<u8> {
    // Bytes 0..100 avoid the 0x7E / 0x7D escape bytes so encoded frame sizes
    // are deterministic (useful for coalescing assertions).
    (0..len).map(|i| (i % 100) as u8).collect()
}

// ---------------------------------------------------------------------------
// 1. Codec wire vectors and escaping
// ---------------------------------------------------------------------------

#[test]
fn codec_wire_vectors() {
    // Raw (type 0) "UUUU": no type marker.
    assert_eq!(
        encode_frame(FrameType::Stdio, b"UUUU"),
        vec![0x7E, 0x55, 0x55, 0x55, 0x55, 0x7E]
    );
    // Raw "UABT".
    assert_eq!(
        encode_frame(FrameType::Stdio, b"UABT"),
        vec![0x7E, 0x55, 0x41, 0x42, 0x54, 0x7E]
    );
    // Typed frames: 0x7D, 0x20 | type.
    assert_eq!(
        encode_frame(FrameType::Hello, &[0x07, 0xD0]),
        vec![0x7E, 0x7D, 0x21, 0x07, 0xD0, 0x7E]
    );
    assert_eq!(
        encode_frame(FrameType::HelloReply, &[0x04, 0x00]),
        vec![0x7E, 0x7D, 0x22, 0x04, 0x00, 0x7E]
    );
    assert_eq!(
        encode_frame(FrameType::AbootCmd, b"flash:cp"),
        vec![0x7E, 0x7D, 0x23, b'f', b'l', b'a', b's', b'h', b':', b'c', b'p', 0x7E]
    );
    assert_eq!(
        encode_frame(FrameType::AbootData, &[0x7E, 0x7D, 0x41]),
        vec![0x7E, 0x7D, 0x24, 0x7D, 0x5E, 0x7D, 0x5D, 0x41, 0x7E]
    );
    assert_eq!(
        encode_frame(FrameType::HeartBeat, &[0x01]),
        vec![0x7E, 0x7D, 0x25, 0x01, 0x7E]
    );
    // Escape mapping: 0x7E -> 7D 5E, 0x7D -> 7D 5D.
    let escaped = encode_frame(FrameType::AbootCmd, &[0x7E, 0x7D]);
    assert_eq!(escaped, vec![0x7E, 0x7D, 0x23, 0x7D, 0x5E, 0x7D, 0x5D, 0x7E]);
    // Preamble tokens are raw payload + trailing 0x7E, NO leading 0x7E.
    assert_eq!(encode_preamble_token(b"UUUU"), b"UUUU~".to_vec());
    assert_eq!(encode_preamble_token(b"UABT"), b"UABT~".to_vec());
    // Frame type numeric values / markers.
    for (index, frame_type) in FrameType::ALL.iter().enumerate() {
        assert_eq!(frame_type.as_u8() as usize, index);
        assert_eq!(FrameType::from_u8(index as u8), Some(*frame_type));
        assert_eq!(
            frame_type.wire_marker(),
            if index == 0 { None } else { Some(0x20 | index as u8) }
        );
    }
    assert_eq!(FrameType::from_u8(6), None);
    assert_eq!(FrameType::from_u8(0xFF), None);
}

#[test]
fn codec_decoder_handles_escaping_splits_noise_and_back_to_back_frames() {
    let payload = b"a~b}c\x00\xff\x7e\x7d";
    let frames = vec![
        Frame::stdio(payload.as_slice()),
        Frame::aboot_cmd("getvar:max-download-size"),
        Frame::aboot_data(vec![0x7E, 0x7D, 0x00, 0xFF, 0x55]),
        Frame::hello(2000),
        Frame::hello_reply(1024),
        Frame::heart_beat(vec![0x01]),
    ];
    let mut stream: Vec<u8> = Vec::new();
    for frame in &frames {
        encode_frame_into(frame.frame_type, &frame.payload, &mut stream);
    }

    // Byte-at-a-time feeding.
    let mut decoder = FrameDecoder::new();
    let mut got = Vec::new();
    for byte in &stream {
        got.extend(decoder.feed(std::slice::from_ref(byte)));
    }
    assert_eq!(got, frames);
    assert_eq!(decoder.stats().frames_decoded, frames.len() as u64);

    // Random-ish chunk sizes.
    let mut decoder = FrameDecoder::new();
    let mut got = Vec::new();
    let mut offset = 0;
    for size in [3usize, 1, 7, 2, 11, 5] {
        let end = (offset + size).min(stream.len());
        got.extend(decoder.feed(&stream[offset..end]));
        offset = end;
    }
    got.extend(decoder.feed(&stream[offset..]));
    assert_eq!(got, frames);

    // Leading/trailing garbage without delimiters is ignored.
    let mut noisy = b"garbage-before".to_vec();
    noisy.extend_from_slice(&stream);
    noisy.extend_from_slice(b"garbage-after");
    assert_eq!(FrameDecoder::new().feed(&noisy), frames);

    // All 256 byte values round-trip.
    let all: Vec<u8> = (0..=255u8).collect();
    let encoded = encode_frame(FrameType::AbootData, &all);
    assert_eq!(
        FrameDecoder::new().feed(&encoded),
        vec![Frame::aboot_data(all)]
    );

    // Empty frames are ignored; the empty delimiter does not reset the
    // in-progress frame (vendor-exact), so a payload after `7E 7E` still
    // decodes into the already-open raw frame.
    let mut decoder = FrameDecoder::new();
    assert!(decoder.feed(&[0x7E, 0x7E]).is_empty());
    let frames = decoder.feed(&[0x7E, b'A', b'B', 0x7E]);
    assert_eq!(frames, vec![Frame::stdio(b"AB")]);
    // A typed frame with an empty payload is ignored too (its type marker
    // stays armed in the vendor state machine; see the unit tests).
    let mut decoder = FrameDecoder::new();
    assert!(decoder.feed(&[0x7E, 0x7D, 0x21, 0x7E]).is_empty());
}

#[test]
fn codec_decoder_escape_edge_cases_and_resync() {
    // Unknown escape value is ignored.
    let frames = FrameDecoder::new().feed(&[0x7E, 0x7D, 0x23, 0x41, 0x7D, 0x99, 0x42, 0x7E]);
    assert_eq!(frames, vec![Frame::aboot_cmd("AB")]);

    // 0x7E in escape state is an invalid escape (consumed); it does not close
    // the frame. The following 0x7E does.
    let frames = FrameDecoder::new().feed(&[0x7E, 0x7D, 0x23, 0x41, 0x7D, 0x7E, 0x42, 0x7E]);
    assert_eq!(frames, vec![Frame::aboot_cmd("AB")]);

    // Trailing-only preamble token directly followed by a full SMUX frame
    // (UABT~ + 7E 7D 22 04 00 7E) must still decode (vendor decoder tolerates
    // the doubled 0x7E).
    let stream = b"UABT~\x7e\x7d\x22\x04\x00\x7e";
    let frames = FrameDecoder::new().feed(stream);
    assert_eq!(frames, vec![Frame::hello_reply(1024)]);

    // Oversized frame is dropped and the decoder resynchronises on the next
    // frame. With a 4-byte cap, 5 raw bytes overflow; 4 pass.
    let mut decoder = FrameDecoder::with_max_payload(4);
    let mut bytes = encode_frame(FrameType::AbootCmd, b"12345");
    bytes.extend_from_slice(&encode_frame(FrameType::AbootCmd, b"ok!"));
    assert_eq!(decoder.feed(&bytes), vec![Frame::aboot_cmd("ok!")]);
    let stats = decoder.stats();
    assert_eq!(stats.frames_dropped_overflow, 1);
    assert_eq!(stats.frames_decoded, 1);
}

#[test]
fn codec_decoder_fuzzish_round_trip() {
    // Deterministic LCG, 150 random frames with injected escapes and random
    // inter-frame garbage (excluding delimiters) split at random boundaries.
    let mut seed = 0x0BAD_5EED_1234_5678u64;
    let mut next = move || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as u32
    };
    let mut frames = Vec::new();
    for index in 0..150 {
        let frame_type = FrameType::ALL[(next() as usize + index) % FrameType::ALL.len()];
        let len = 1 + (next() as usize % 200);
        let mut payload: Vec<u8> = (0..len).map(|_| next() as u8).collect();
        if len >= 4 {
            payload[0] = 0x7E;
            payload[1] = 0x7D;
            payload[len - 1] = 0x7E;
        }
        frames.push(Frame::new(frame_type, payload));
    }
    let mut stream: Vec<u8> = Vec::new();
    for (index, frame) in frames.iter().enumerate() {
        if index % 4 == 0 {
            for _ in 0..(next() % 9) {
                let mut garbage = next() as u8;
                if garbage == 0x7E || garbage == 0x7D {
                    garbage = b'.';
                }
                stream.push(garbage);
            }
        }
        encode_frame_into(frame.frame_type, &frame.payload, &mut stream);
    }
    let mut decoder = FrameDecoder::new();
    let mut got = Vec::new();
    let mut offset = 0;
    while offset < stream.len() {
        let end = (offset + 1 + next() as usize % 23).min(stream.len());
        got.extend(decoder.feed(&stream[offset..end]));
        offset = end;
    }
    assert_eq!(got, frames);
    assert_eq!(decoder.stats().frames_decoded, frames.len() as u64);
}

// ---------------------------------------------------------------------------
// 2. Preamble tokens + pure handshake state machine
// ---------------------------------------------------------------------------

#[test]
fn preamble_tokens_and_pure_handshake_sequence() {
    // Token parser: `7E UABT 7E`, repeated `UABT~`, repeated `UUUU~`.
    assert_eq!(
        PreambleParser::new().feed(&[0x7E, b'U', b'A', b'B', b'T', 0x7E]),
        vec![*b"UABT"]
    );
    assert_eq!(
        PreambleParser::new().feed(b"UABT~UABT~UABT~"),
        vec![*b"UABT", *b"UABT"]
    );
    assert_eq!(
        PreambleParser::new().feed(b"UUUU~UUUU~UUUU~"),
        vec![*b"UUUU", *b"UUUU"]
    );
    // Empty / short / overlong runs are rejected.
    assert!(PreambleParser::new()
        .feed(&[0x7E, 0x7E, 0x7E, b'U', b'A', 0x7E, 0x7E, b'U', b'A', b'B', b'T', b'X', 0x7E])
        .is_empty());

    // Pure handshake: exact vendor sequence with deterministic timestamps.
    let start = Instant::now();
    let at = |millis: u64| start + Duration::from_millis(millis);
    let config = HandshakeConfig {
        host_mtu: DEFAULT_HOST_MTU,
        probe_interval: Duration::from_millis(10),
        hello_interval: Duration::from_millis(10),
        handshake_timeout: Duration::from_millis(1000),
        ..HandshakeConfig::default()
    };
    let mut handshake = Handshake::new(config, start);

    // Probe: raw `UUUU~`, NOT framed with a leading 0x7E.
    assert_eq!(
        handshake.on_tick(start),
        vec![HandshakeAction::SendRaw(b"UUUU~".to_vec())]
    );
    assert_eq!(handshake.stage(), HandshakeStage::Probe);
    assert!(handshake.on_tick(at(5)).is_empty());
    assert_eq!(
        handshake.on_tick(at(10)),
        vec![HandshakeAction::SendRaw(b"UUUU~".to_vec())]
    );

    // Device banner UABT -> host sends raw `UABT~`, enters Ack.
    assert_eq!(
        handshake.on_token(*b"UABT", at(12)),
        vec![HandshakeAction::SendRaw(b"UABT~".to_vec())]
    );
    assert_eq!(handshake.stage(), HandshakeStage::Ack);

    // Second UABT -> host sends HELLO (type 1, BE16 2000), enters Hello.
    assert_eq!(
        handshake.on_token(*b"UABT", at(25)),
        vec![HandshakeAction::SendFrame(Frame::hello(2000))]
    );
    assert_eq!(handshake.stage(), HandshakeStage::Hello);

    // Device HELLO_REPLY (type 2, BE16 1024) -> RUNNING.
    let actions = handshake.on_frame(Frame::hello_reply(1024), at(40));
    match actions.as_slice() {
        [HandshakeAction::Ready(info)] => {
            assert_eq!(info.host_mtu, 2000);
            assert_eq!(info.device_mtu, 1024);
            assert_eq!(info.banner, Some(*b"UABT"));
            assert_eq!(info.elapsed, Duration::from_millis(40));
        }
        other => panic!("expected Ready, got {other:?}"),
    }
    assert_eq!(handshake.stage(), HandshakeStage::Running);
    assert!(handshake.on_tick(at(100)).is_empty());
    assert!(handshake.on_frame(Frame::hello_reply(2048), at(100)).is_empty());
    assert_eq!(handshake.device_mtu(), Some(1024));

    // Timeout diagnostics: a BootROM-style UUUU token is reported.
    let mut handshake = Handshake::new(
        HandshakeConfig {
            probe_interval: Duration::from_millis(10),
            handshake_timeout: Duration::from_millis(30),
            ..HandshakeConfig::default()
        },
        start,
    );
    handshake.on_tick(start);
    assert!(handshake.on_token(*b"UUUU", at(10)).is_empty());
    let actions = handshake.on_tick(at(30));
    match actions.as_slice() {
        [HandshakeAction::Failed(HandshakeFailure::Timeout { waited, last_token })] => {
            assert_eq!(*waited, Duration::from_millis(30));
            assert_eq!(*last_token, Some(*b"UUUU"));
        }
        other => panic!("expected timeout, got {other:?}"),
    }
    assert_eq!(handshake.stage(), HandshakeStage::Failed);

    // Symmetric peer: device HELLO (type 1) in Probe -> reply HELLO_REPLY(2000) + Ready.
    let mut handshake = Handshake::new(
        HandshakeConfig {
            probe_interval: Duration::from_millis(10),
            ..HandshakeConfig::default()
        },
        start,
    );
    handshake.on_tick(start);
    let actions = handshake.on_frame(Frame::hello(1024), at(5));
    assert_eq!(
        actions,
        vec![
            HandshakeAction::SendFrame(Frame::hello_reply(2000)),
            HandshakeAction::Ready(gb05_forge_lib::smux::HandshakeInfo {
                host_mtu: 2000,
                device_mtu: 1024,
                banner: None,
                elapsed: Duration::from_millis(5),
            }),
        ]
    );
}

// ---------------------------------------------------------------------------
// 3. Exact wire-level handshake (scripted device, no mock helper)
// ---------------------------------------------------------------------------

#[test]
fn wire_handshake_follows_exact_vendor_byte_sequence() {
    let (client_port, device_port) = memory_pair();
    let conn = SmuxConnection::open(Box::new(client_port), fast_config()).unwrap();

    // 1. Host must begin with raw `UUUU~` (5 bytes, no leading 0x7E).
    let mut host_bytes: Vec<u8> = Vec::new();
    assert!(
        read_until(&device_port, &mut host_bytes, Duration::from_secs(2), |acc| {
            contains(acc, b"UUUU~")
        }),
        "host never sent a preamble probe: {host_bytes:?}"
    );
    assert_eq!(
        &host_bytes[..5],
        b"UUUU~",
        "first wire bytes must be raw UUUU~ with NO leading 0x7E"
    );

    // 2. Device answers raw `7E UABT 7E`; host switches to SMUX mode and sends
    //    raw `UABT~` (again no leading 0x7E).
    device_port
        .write_all(&encode_frame(FrameType::Stdio, b"UABT"))
        .unwrap();
    assert!(
        read_until(&device_port, &mut host_bytes, Duration::from_secs(2), |acc| {
            contains(acc, b"UABT~")
        }),
        "host never acknowledged with raw UABT~: {host_bytes:?}"
    );

    // 3. Device answers `UABT` again; host sends SMUX HELLO (type 1, BE16 2000).
    device_port
        .write_all(&encode_frame(FrameType::Stdio, b"UABT"))
        .unwrap();
    let mut decoder = FrameDecoder::new();
    let mut pending: Vec<Frame> = decoder.feed(&host_bytes);
    let saw_hello = |frames: &[Frame]| {
        frames
            .iter()
            .any(|f| *f == Frame::hello(DEFAULT_HOST_MTU))
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while !saw_hello(&pending) {
        assert!(
            Instant::now() < deadline,
            "host never sent HELLO(2000) after the second UABT; frames={pending:?}"
        );
        let mut buf = [0u8; 2048];
        match device_port.read(&mut buf, Duration::from_millis(20)) {
            Ok(0) => continue,
            Ok(n) => {
                host_bytes.extend_from_slice(&buf[..n]);
                pending.extend(decoder.feed(&buf[..n]));
                for frame in &pending {
                    assert_ne!(
                        frame.frame_type,
                        FrameType::HelloReply,
                        "host must not send HELLO_REPLY to a HELLO_REPLY-style device"
                    );
                }
            }
            Err(err) => panic!("device read failed: {err}"),
        }
    }

    // 4. Device replies HELLO_REPLY (type 2, BE16 1024); host becomes RUNNING.
    device_port
        .write_all(&encode_frame(FrameType::HelloReply, &1024u16.to_be_bytes()))
        .unwrap();
    let event = recv_until(&conn, Duration::from_secs(2), |event| {
        matches!(event, ConnectionEvent::SessionReady { .. })
    });
    match event {
        ConnectionEvent::SessionReady { info } => {
            assert_eq!(info.host_mtu, 2000);
            assert_eq!(info.device_mtu, 1024);
            assert_eq!(info.banner, Some(*b"UABT"));
        }
        other => panic!("expected SessionReady, got {other:?}"),
    }
    assert_eq!(
        conn.status(),
        ConnectionStatus::Running { device_mtu: 1024 }
    );
    assert_eq!(conn.handshake_info().unwrap().device_mtu, 1024);

    // 5. Commands after RUNNING are SMUX type 3 frames.
    conn.send_command("getvar:max-download-size").unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_cmd = false;
    while !saw_cmd {
        assert!(Instant::now() < deadline, "command frame never arrived");
        let mut buf = [0u8; 2048];
        match device_port.read(&mut buf, Duration::from_millis(20)) {
            Ok(0) => continue,
            Ok(n) => {
                for frame in decoder.feed(&buf[..n]) {
                    if frame == Frame::aboot_cmd("getvar:max-download-size") {
                        saw_cmd = true;
                    }
                }
            }
            Err(err) => panic!("device read failed: {err}"),
        }
    }

    conn.disconnect();
    assert!(matches!(conn.status(), ConnectionStatus::Closed { .. }));
}

// ---------------------------------------------------------------------------
// 4. Session through the mock device: handshake, commands, MTU chunking
// ---------------------------------------------------------------------------

#[test]
fn mock_device_handshake_commands_and_mtu_chunking() {
    let (client_port, device_port) = memory_pair();
    let device = mock_device(device_port);
    let conn = SmuxConnection::connect(Box::new(client_port), fast_config()).unwrap();

    let info = conn.handshake_info().expect("handshake info");
    assert_eq!(info.host_mtu, 2000);
    assert_eq!(info.device_mtu, 1024);
    assert_eq!(info.banner, Some(*b"UABT"));
    assert!(conn.is_running());
    assert_eq!(conn.negotiated_mtu(), Some(1024));
    assert!(device.is_running());

    // send_command -> type 3 frame with exact text.
    let before = conn.stats();
    conn.send_command("getvar:version").unwrap();
    let frame = device.recv_frame(Duration::from_secs(2)).expect("command frame");
    assert_eq!(frame, Frame::aboot_cmd("getvar:version"));

    // send_data -> type 4 frames split to the negotiated MTU (1024).
    let data = data_pattern(5000);
    conn.send_data(&data).unwrap();
    let mut frames = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut collected = 0usize;
    while collected < data.len() {
        let frame = device
            .recv_frame(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|| panic!("timed out; collected {collected} of {}", data.len()));
        assert_eq!(frame.frame_type, FrameType::AbootData);
        assert!(
            frame.payload.len() <= 1024,
            "frame payload {} exceeds negotiated MTU 1024",
            frame.payload.len()
        );
        collected += frame.payload.len();
        frames.push(frame);
    }
    assert_eq!(
        frames.iter().map(|f| f.payload.len()).collect::<Vec<_>>(),
        vec![1024, 1024, 1024, 1024, 904]
    );
    let joined: Vec<u8> = frames.iter().flat_map(|f| f.payload.iter().copied()).collect();
    assert_eq!(joined, data);

    // Coalescing: 1 command frame = 1 write; 5 data frames (1032 encoded bytes
    // each, batch limit 4096) are packed into 4 + 1 = 2 writes.
    let after = conn.stats();
    assert_eq!(
        after.frames_written - before.frames_written,
        1 + 5,
        "expected 1 command frame + 5 data frames"
    );
    assert_eq!(
        after.transport_writes - before.transport_writes,
        3,
        "expected 1 write for the command and 2 coalesced writes for the data"
    );
    // Command: 1 + 2 + 14 + 1 = 18 bytes. Data: 4 * (1024 + 4) + (904 + 4) = 5020.
    assert_eq!(
        after.bytes_written - before.bytes_written,
        18 + 4 * 1028 + 908
    );

    conn.disconnect();
}

#[test]
fn deferred_data_sends_share_one_final_transport_flush() {
    let (client_port, device_port) = memory_pair();
    let device = mock_device(device_port);
    let writes = Arc::new(AtomicUsize::new(0));
    let flushes = Arc::new(AtomicUsize::new(0));
    let io = CountingIo {
        inner: client_port,
        writes: writes.clone(),
        flushes: flushes.clone(),
    };
    let conn = SmuxConnection::connect(Box::new(io), fast_config()).unwrap();

    // The handshake has already flushed its preamble and HELLO frames.
    let flushes_before = flushes.load(Ordering::SeqCst);
    let writes_before = writes.load(Ordering::SeqCst);
    let data = data_pattern(12_500);

    conn.send_data_deferred(&data[..3000]).unwrap();
    conn.send_data_deferred(&data[3000..]).unwrap();

    // Multiple deferred calls may issue ordinary driver writes, but none of
    // them waits for the physical wire to drain.
    assert_eq!(flushes.load(Ordering::SeqCst), flushes_before);
    assert!(writes.load(Ordering::SeqCst) > writes_before);

    let mut received = Vec::new();
    while received.len() < data.len() {
        let frame = device.recv_frame(Duration::from_secs(2)).expect("data frame");
        assert_eq!(frame.frame_type, FrameType::AbootData);
        received.extend_from_slice(&frame.payload);
    }
    assert_eq!(received, data);

    conn.flush_transport().unwrap();
    assert_eq!(flushes.load(Ordering::SeqCst), flushes_before + 1);
    conn.disconnect();
}

#[test]
fn mock_device_data_with_escape_bytes_and_2000_mtu() {
    // Device reports MTU 2000; send 4500 bytes in frames [2000, 2000, 500].
    let (client_port, device_port) = memory_pair();
    let device = MockSmuxDevice::spawn(
        device_port,
        MockDeviceConfig::default()
            .with_device_mtu(2000)
            .with_banner_interval(Duration::from_millis(3)),
    );
    let conn = SmuxConnection::connect(Box::new(client_port), fast_config()).unwrap();
    assert_eq!(conn.negotiated_mtu(), Some(2000));

    let data = data_pattern(4500);
    conn.send_data(&data).unwrap();
    let mut sizes = Vec::new();
    let mut joined = Vec::new();
    while joined.len() < data.len() {
        let frame = device.recv_frame(Duration::from_secs(2)).unwrap();
        assert_eq!(frame.frame_type, FrameType::AbootData);
        sizes.push(frame.payload.len());
        joined.extend_from_slice(&frame.payload);
    }
    assert_eq!(sizes, vec![2000, 2000, 500]);
    assert_eq!(joined, data);

    // Data full of escape bytes must survive chunking (each chunk split by
    // MTU then escaped): use a 1000-byte MTU and 2500 bytes of 0x7E/0x7D.
    conn.disconnect();
    let (client_port, device_port) = memory_pair();
    let device = MockSmuxDevice::spawn(
        device_port,
        MockDeviceConfig::default()
            .with_device_mtu(1000)
            .with_banner_interval(Duration::from_millis(3)),
    );
    let conn = SmuxConnection::connect(Box::new(client_port), fast_config()).unwrap();
    assert_eq!(conn.negotiated_mtu(), Some(1000));
    let nasty: Vec<u8> = (0..2500)
        .map(|i| match i % 4 {
            0 => 0x7E,
            1 => 0x7D,
            2 => 0x00,
            _ => 0xFF,
        })
        .collect();
    conn.send_data(&nasty).unwrap();
    let mut sizes = Vec::new();
    let mut joined = Vec::new();
    while joined.len() < nasty.len() {
        let frame = device.recv_frame(Duration::from_secs(2)).unwrap();
        assert_eq!(frame.frame_type, FrameType::AbootData);
        sizes.push(frame.payload.len());
        joined.extend_from_slice(&frame.payload);
    }
    assert_eq!(sizes, vec![1000, 1000, 500]);
    assert_eq!(joined, nasty);
    conn.disconnect();
}

#[test]
fn mock_device_strict_preamble_requires_probe_characters() {
    // `require_probe` makes the mock wait for the host's `UUUU` bytes before
    // sending any `UABT` banner, validating the vendor probe-first sequence.
    let (client_port, device_port) = memory_pair();
    let device = MockSmuxDevice::spawn(
        device_port,
        MockDeviceConfig::default()
            .with_device_mtu(1024)
            .with_require_probe(true)
            .with_banner_interval(Duration::from_millis(3)),
    );
    let conn = SmuxConnection::connect(Box::new(client_port), fast_config()).unwrap();
    assert!(conn.is_running());
    assert!(device.is_running());
    assert_eq!(conn.handshake_info().unwrap().banner, Some(*b"UABT"));
    conn.disconnect();
}

// ---------------------------------------------------------------------------
// 5. Typed event dispatch and recv_frame
// ---------------------------------------------------------------------------

#[test]
fn running_event_dispatch_matches_vendor_types() {
    let (client_port, device_port) = memory_pair();
    let device = mock_device(device_port);
    let conn = SmuxConnection::connect(Box::new(client_port), fast_config()).unwrap();

    // Type 0 -> Log (lossy text), type 3 -> Response, type 4 -> UploadData.
    device.send_frame(Frame::stdio("booting...\n")).unwrap();
    assert_eq!(
        conn.recv_event(Duration::from_secs(2)),
        Some(ConnectionEvent::Log("booting...\n".to_string()))
    );

    device.send_frame(Frame::aboot_cmd("OKAY0.5")).unwrap();
    assert_eq!(
        conn.recv_event(Duration::from_secs(2)),
        Some(ConnectionEvent::Response("OKAY0.5".to_string()))
    );

    device.send_frame(Frame::aboot_data(vec![1, 2, 3, 4])).unwrap();
    assert_eq!(
        conn.recv_event(Duration::from_secs(2)),
        Some(ConnectionEvent::UploadData(vec![1, 2, 3, 4]))
    );

    // Type 5 heartbeat is ignored; the next real event is delivered.
    device.send_frame(Frame::heart_beat(vec![0x01])).unwrap();
    device.send_frame(Frame::aboot_cmd("INFOflasher")).unwrap();
    assert_eq!(
        conn.recv_event(Duration::from_secs(2)),
        Some(ConnectionEvent::Response("INFOflasher".to_string()))
    );

    // Unexpected typed frames during RUNNING are surfaced as Frame.
    device.send_frame(Frame::hello_reply(2048)).unwrap();
    assert_eq!(
        conn.recv_event(Duration::from_secs(2)),
        Some(ConnectionEvent::Frame(Frame::hello_reply(2048)))
    );

    // recv_frame reconstructs raw frames from typed events.
    device.send_frame(Frame::stdio("log two")).unwrap();
    assert_eq!(
        conn.recv_frame(Duration::from_secs(2)).unwrap(),
        Some(Frame::stdio("log two"))
    );
    device.send_frame(Frame::aboot_cmd("OKAY")).unwrap();
    assert_eq!(
        conn.recv_frame(Duration::from_secs(2)).unwrap(),
        Some(Frame::aboot_cmd("OKAY"))
    );
    device.send_frame(Frame::aboot_data(vec![9, 8, 7])).unwrap();
    assert_eq!(
        conn.recv_frame(Duration::from_secs(2)).unwrap(),
        Some(Frame::aboot_data(vec![9, 8, 7]))
    );

    // Timeout yields Ok(None).
    let started = Instant::now();
    assert_eq!(conn.recv_frame(Duration::from_millis(30)).unwrap(), None);
    assert!(started.elapsed() >= Duration::from_millis(20));

    conn.disconnect();
}

#[test]
fn responder_replies_to_commands() {
    let responder = |frame: &Frame| -> Vec<Frame> {
        match frame.frame_type {
            FrameType::AbootCmd if frame.payload == b"getvar:version" => {
                vec![Frame::aboot_cmd("OKAY0.5")]
            }
            FrameType::AbootCmd if frame.payload == b"getvar:max-download-size" => {
                vec![Frame::aboot_cmd("OKAY0x0000fd00")]
            }
            _ => Vec::new(),
        }
    };
    let (client_port, device_port) = memory_pair();
    let device = MockSmuxDevice::spawn(
        device_port,
        MockDeviceConfig::default()
            .with_device_mtu(1024)
            .with_banner_interval(Duration::from_millis(3))
            .with_responder(responder),
    );
    let conn = SmuxConnection::connect(Box::new(client_port), fast_config()).unwrap();
    conn.send_command("getvar:version").unwrap();
    assert_eq!(
        conn.recv_event(Duration::from_secs(2)),
        Some(ConnectionEvent::Response("OKAY0.5".to_string()))
    );
    conn.send_command("getvar:max-download-size").unwrap();
    assert_eq!(
        conn.recv_event(Duration::from_secs(2)),
        Some(ConnectionEvent::Response("OKAY0x0000fd00".to_string()))
    );
    conn.disconnect();
    let _ = device;
}

// ---------------------------------------------------------------------------
// 6. Timeouts, link loss, transport closure, cancellation
// ---------------------------------------------------------------------------

#[test]
fn handshake_timeout_sends_raw_probes_without_leading_delimiter() {
    let (client_port, device_port) = memory_pair();
    // Keep the device end open but silent.
    let config = SmuxConfig::default()
        .with_probe_interval(Duration::from_millis(10))
        .with_poll_interval(Duration::from_millis(2))
        .with_handshake_timeout(Duration::from_millis(90));
    let started = Instant::now();
    let err = match SmuxConnection::connect(Box::new(client_port), config) {
        Ok(_) => panic!("handshake must fail when the device stays silent"),
        Err(err) => err,
    };
    let elapsed = started.elapsed();
    assert!(err.contains("timed out"), "unexpected error: {err}");
    assert!(
        elapsed >= Duration::from_millis(70) && elapsed < Duration::from_secs(3),
        "handshake timeout took {elapsed:?}"
    );

    let raw = device_port.take_incoming();
    assert!(
        raw.starts_with(b"UUUU~"),
        "must start with raw UUUU~ (no leading 0x7E): {raw:?}"
    );
    assert_ne!(raw.first(), Some(&0x7E), "no leading delimiter on probes");
    let tokens = PreambleParser::new().feed(&raw);
    assert!(
        tokens.len() >= 2,
        "expected repeated UUUU~ probes, got {tokens:?}"
    );
    assert!(tokens.iter().all(|token| token == b"UUUU"));
}

#[test]
fn handshake_reports_bootrom_banner_diagnostics() {
    // A BootROM-style device answers the probes with raw `UUUU` banners and
    // never with `UABT`. The handshake must time out and tell us the last
    // token seen (so the caller can distinguish it from a dead link).
    let (client_port, device_port) = memory_pair();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_dev = Arc::clone(&stop);
    let banner_device = thread::spawn(move || {
        let banner = encode_frame(FrameType::Stdio, b"UUUU");
        let mut last_sent: Option<Instant> = None;
        let mut buf = [0u8; 512];
        loop {
            if stop_dev.load(Ordering::SeqCst) {
                break;
            }
            if last_sent.map_or(true, |at| at.elapsed() >= Duration::from_millis(10)) {
                if device_port.write_all(&banner).is_err() {
                    break;
                }
                last_sent = Some(Instant::now());
            }
            match device_port.read(&mut buf, Duration::from_millis(5)) {
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });
    let config = SmuxConfig::default()
        .with_probe_interval(Duration::from_millis(10))
        .with_poll_interval(Duration::from_millis(2))
        .with_handshake_timeout(Duration::from_millis(100));
    let err = SmuxConnection::connect(Box::new(client_port), config)
        .err()
        .expect("handshake must fail on a BootROM banner");
    assert!(
        err.contains("timed out") && err.contains("UUUU"),
        "error should mention timeout and last token UUUU, got: {err}"
    );
    stop.store(true, Ordering::SeqCst);
    banner_device.join().unwrap();
}

#[test]
fn handshake_fails_fast_when_transport_is_closed() {
    let (client_port, device_port) = memory_pair();
    device_port.shutdown();
    let started = Instant::now();
    let err = SmuxConnection::connect(Box::new(client_port), fast_config())
        .err()
        .expect("handshake must fail on a closed transport");
    assert!(
        err.contains("closed") || err.contains("disconnected"),
        "unexpected error: {err}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "closed transport should fail immediately"
    );
}

#[test]
fn runtime_link_loss_emits_event_and_stops_session() {
    let (client_port, device_port) = memory_pair();
    let device = mock_device(device_port);
    let config = fast_config().with_link_timeout(Some(Duration::from_millis(80)));
    let conn = SmuxConnection::connect(Box::new(client_port), config).unwrap();
    let ready_at = Instant::now();
    assert!(device.is_running());

    // Device stays silent after RUNNING: after ~80 ms idle the link is lost.
    let event = recv_until(&conn, Duration::from_secs(2), |event| {
        matches!(event, ConnectionEvent::LinkLost { .. })
    });
    match event {
        ConnectionEvent::LinkLost { idle } => {
            assert!(
                idle >= Duration::from_millis(80),
                "idle {idle:?} should be at least the configured 80 ms"
            );
            assert!(
                ready_at.elapsed() < Duration::from_secs(2),
                "link loss took too long"
            );
        }
        other => panic!("expected LinkLost, got {other:?}"),
    }
    assert!(matches!(conn.status(), ConnectionStatus::LinkLost { .. }));
    let err = conn.send_command("getvar:version").unwrap_err();
    assert!(err.contains("link lost"), "unexpected send error: {err}");
    // Reader is finished; queue is drained.
    assert_eq!(conn.recv_event(Duration::from_millis(30)), None);
    conn.disconnect();
}

#[test]
fn transport_close_while_running_emits_closed_event() {
    let (client_port, device_port) = memory_pair();
    let device = mock_device(device_port);
    // Disable the idle link-loss timer so only the transport closure fires.
    let config = fast_config().with_link_timeout(None);
    let conn = SmuxConnection::connect(Box::new(client_port), config).unwrap();
    device.shutdown();

    let event = recv_until(&conn, Duration::from_secs(2), |event| {
        matches!(event, ConnectionEvent::Closed { .. })
    });
    assert_eq!(event, ConnectionEvent::Closed { detail: None });
    assert!(matches!(conn.status(), ConnectionStatus::Closed { .. }));
    assert!(conn.recv_event(Duration::from_millis(30)).is_none());
    assert!(conn.send_command("getvar:version").is_err());
    conn.disconnect();
}

#[test]
fn send_before_ready_is_rejected() {
    // Silent device: the connection stays in handshake.
    let (client_port, device_port) = memory_pair();
    let config = SmuxConfig::default()
        .with_probe_interval(Duration::from_millis(20))
        .with_handshake_timeout(Duration::from_secs(5));
    let conn = SmuxConnection::open(Box::new(client_port), config).unwrap();
    let err = conn.send_command("getvar:version").unwrap_err();
    assert!(err.contains("not ready"), "unexpected error: {err}");
    assert!(matches!(
        conn.status(),
        ConnectionStatus::Handshaking(HandshakeStage::Probe)
    ));
    conn.disconnect();
    drop(device_port);
}

#[test]
fn disconnect_is_idempotent_and_closes_transport() {
    let (client_port, device_port) = memory_pair();
    let device = mock_device(device_port);
    let conn = SmuxConnection::connect(Box::new(client_port), fast_config()).unwrap();
    assert!(conn.is_running());

    conn.disconnect();
    assert!(conn.is_closed());
    assert!(matches!(conn.status(), ConnectionStatus::Closed { .. }));
    // Idempotent.
    conn.disconnect();
    // Late sends fail cleanly.
    assert!(conn.send_command("getvar:version").is_err());
    assert!(conn.send_data(&[1, 2, 3]).is_err());
    // The in-memory link is dead for both endpoints.
    assert!(device.send_frame(Frame::stdio("late")).is_err());
    assert_eq!(conn.recv_event(Duration::from_millis(20)), None);
}

// ---------------------------------------------------------------------------
// 7. fastboot::Link adapter + FastbootClient integration
// ---------------------------------------------------------------------------

#[test]
fn smux_link_maps_frames_to_link_events() {
    let (client_port, device_port) = memory_pair();
    let device = mock_device(device_port);
    let stop = Arc::new(AtomicBool::new(false));
    let mut link = SmuxLink::open(Box::new(client_port), fast_config(), stop.clone()).unwrap();
    assert!(link.handshake_info().is_some());

    link.send_command("getvar:version").unwrap();
    assert_eq!(
        device.recv_frame(Duration::from_secs(2)).unwrap(),
        Frame::aboot_cmd("getvar:version")
    );

    device.send_frame(Frame::stdio("log line\n")).unwrap();
    assert_eq!(
        link.recv(Duration::from_secs(2)).unwrap(),
        Some(LinkEvent::Log("log line\n".to_string()))
    );

    device.send_frame(Frame::aboot_cmd("OKAY0.5")).unwrap();
    assert_eq!(
        link.recv(Duration::from_secs(2)).unwrap(),
        Some(LinkEvent::Response("OKAY0.5".to_string()))
    );

    device.send_frame(Frame::aboot_data(vec![1, 2, 3])).unwrap();
    assert_eq!(
        link.recv(Duration::from_secs(2)).unwrap(),
        Some(LinkEvent::Upload(vec![1, 2, 3]))
    );

    // Type 5 heartbeat and unexpected typed frames are ignored.
    device.send_frame(Frame::heart_beat(vec![1])).unwrap();
    device.send_frame(Frame::hello_reply(1234)).unwrap();
    device.send_frame(Frame::aboot_cmd("OKAY")).unwrap();
    assert_eq!(
        link.recv(Duration::from_secs(2)).unwrap(),
        Some(LinkEvent::Response("OKAY".to_string()))
    );

    // Timeout -> Ok(None).
    assert_eq!(link.recv(Duration::from_millis(30)).unwrap(), None);

    // stop interrupts recv with a readable error.
    stop.store(true, Ordering::SeqCst);
    let err = link.recv(Duration::from_millis(500)).unwrap_err();
    assert!(err.contains("stopped"), "unexpected error: {err}");
    link.close();
}

#[test]
fn smux_link_closed_event_then_error() {
    let (client_port, device_port) = memory_pair();
    let device = mock_device(device_port);
    let stop = Arc::new(AtomicBool::new(false));
    let mut link = SmuxLink::open(
        Box::new(client_port),
        fast_config().with_link_timeout(None),
        stop,
    )
    .unwrap();
    device.shutdown();

    let event = link.recv(Duration::from_secs(2)).unwrap();
    match event {
        Some(LinkEvent::Closed(reason)) => {
            assert!(reason.contains("closed"), "unexpected reason: {reason}")
        }
        other => panic!("expected Closed event, got {other:?}"),
    }
    // Subsequent recv reports the closed link as an error.
    assert!(link.recv(Duration::from_millis(50)).is_err());
    link.close();
}

#[test]
fn smux_link_handshake_is_interruptible_by_stop() {
    let (client_port, _device_port) = memory_pair();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let started = Instant::now();
    let handle = thread::spawn(move || {
        SmuxLink::open(Box::new(client_port), fast_config(), stop_thread).map(|_| ())
    });
    thread::sleep(Duration::from_millis(60));
    stop.store(true, Ordering::SeqCst);
    let result = handle.join().unwrap();
    let err = result.err().expect("stop must abort the handshake");
    assert!(err.contains("stopped"), "unexpected error: {err}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "handshake stop took too long"
    );
}

#[test]
fn smux_link_drives_fastboot_client_end_to_end() {
    let responder = |frame: &Frame| -> Vec<Frame> {
        match frame.frame_type {
            FrameType::AbootCmd if frame.payload == b"getvar:version" => {
                vec![Frame::aboot_cmd("OKAY0.5")]
            }
            FrameType::AbootCmd if frame.payload == b"getvar:max-download-size" => {
                vec![Frame::aboot_cmd("OKAY0x0000fd00")]
            }
            _ => Vec::new(),
        }
    };
    let (client_port, device_port) = memory_pair();
    let device = MockSmuxDevice::spawn(
        device_port,
        MockDeviceConfig::default()
            .with_device_mtu(1024)
            .with_banner_interval(Duration::from_millis(3))
            .with_responder(responder),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let link = SmuxLink::open(Box::new(client_port), fast_config(), Arc::clone(&stop)).unwrap();
    let log: LogSink = Arc::new(|_| {});
    let progress: Arc<dyn Fn(u32) + Send + Sync> = Arc::new(|_| {});
    let mut client = FastbootClient::new(Box::new(link), log, progress, stop);
    assert_eq!(client.getvar("version").unwrap(), "0.5");
    assert_eq!(client.get_max_download_size().unwrap(), 64768);
    client.close();
    drop(device);
}

// ---------------------------------------------------------------------------
// 8. Serial port enumeration / open helper smoke tests
// ---------------------------------------------------------------------------

#[test]
fn serial_ports_and_open_errors_are_reasonable() {
    let ports = serial::list_ports();
    println!("serial ports: {ports:#?}");
    for port in &ports {
        assert!(!port.path.is_empty());
        assert!(!port.stable_id.is_empty());
        if port.location_info.is_some() {
            assert_eq!(port.stable_id, port.location_info.clone().unwrap());
        }
    }
    // Serialisation uses camelCase (matches the frontend / engine vocabulary).
    if let Some(first) = ports.first() {
        let json = serde_json::to_value(first).unwrap();
        for key in [
            "path",
            "vendorId",
            "productId",
            "serialNumber",
            "product",
            "manufacturer",
            "isUsb",
            "locationInfo",
            "stableId",
        ] {
            assert!(json.get(key).is_some(), "missing key {key} in {json}");
        }
    }
    // Nonexistent port returns a readable error string (not a panic).
    let err = serial::open_serial("COM_NOT_A_REAL_PORT_999", 115_200)
        .err()
        .expect("opening a nonexistent port must fail");
    assert!(
        err.contains("COM_NOT_A_REAL_PORT_999"),
        "error should mention the port: {err}"
    );
    // Best-effort location helper never panics.
    let _ = serial::location_info_for_port("COM1");
}

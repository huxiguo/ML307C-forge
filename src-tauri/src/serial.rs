//! Serial / byte-stream transport layer for the native ASR Aboot engine.
//!
//! The vendor `aboot.dll` talks to the device's USB CDC-ACM virtual COM port
//! (or a real UART) through a fastboot-like protocol wrapped in SMUX frames.
//! This module only provides the byte pipe; framing and handshake live in
//! [`crate::smux`].
//!
//! What is in here:
//!
//! * [`SerialConfig`] / [`open`] / [`open_with_config`]: 8N1, no flow control,
//!   DTR asserted on open (CDC-ACM devices commonly need it), sensible
//!   read/write timeouts.
//! * [`list_ports`] / [`try_list_ports`]: cross-platform port enumeration with
//!   the USB metadata the vendor UI exposes (`vendor_id`, `product_id`,
//!   `serial_number`, `product`, `manufacturer`, `is_usb`). On Windows a
//!   best-effort `location_info` (the vendor's `Port_#0003.Hub_#0006` style
//!   physical-port path) is derived with SetupAPI / cfgmgr32, plus a
//!   documented [`PortInfo::stable_id`] fallback.
//! * [`TransportIo`]: a small, object-safe, thread-safe byte-stream trait
//!   (`read` with timeout / `write_all` / `flush` / `shutdown` / `clone_box`)
//!   used by the SMUX client and by tests.
//! * [`SerialTransport`]: the real serial-port implementation of
//!   [`TransportIo`] (separate reader/writer handles so a blocking read never
//!   stalls a write).
//! * [`MemoryPort`] / [`memory_pair`]: an in-memory full-duplex pipe for tests
//!   and simulators.
//!
//! Nothing in this module owns a background thread: the caller (normally
//! [`crate::smux::SmuxClient`]) decides how reads are scheduled and can stop
//! the session through [`TransportIo::shutdown`] at any time.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde::Serialize;
use serialport::{DataBits, FlowControl, Parity, SerialPort, StopBits};

/// Default baud rate used when the caller does not care (UART mode default).
pub const DEFAULT_BAUD_RATE: u32 = 115_200;

/// Timeout applied by [`open`] / [`open_with_config`] to the raw
/// [`SerialPort`] handle. [`SerialTransport`] overrides the read timeout per
/// call, so this mostly matters for direct users of `open()`; writes are
/// retried by [`SerialTransport`] even if a single `WriteFile` times out.
pub const DEFAULT_OPEN_TIMEOUT: Duration = Duration::from_millis(200);

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Failure of a byte-stream operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// The transport was shut down, or the peer/device went away.
    Closed,
    /// Any other I/O failure (`message` is human-readable and includes the
    /// port path when available).
    Io(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransportError::Closed => write!(f, "transport is closed"),
            TransportError::Io(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<serialport::Error> for TransportError {
    fn from(err: serialport::Error) -> Self {
        TransportError::Io(err.to_string())
    }
}

// ---------------------------------------------------------------------------
// Configuration / port opening
// ---------------------------------------------------------------------------

/// Serial line settings. The protocol always uses 8 data bits, no parity, one
/// stop bit and no flow control; only the baud rate is configurable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SerialConfig {
    pub baud_rate: u32,
}

impl Default for SerialConfig {
    fn default() -> Self {
        Self {
            baud_rate: DEFAULT_BAUD_RATE,
        }
    }
}

impl SerialConfig {
    pub const fn new(baud_rate: u32) -> Self {
        Self { baud_rate }
    }
}

/// Open a serial port with the default settings ([`DEFAULT_BAUD_RATE`]).
///
/// The returned port already has 8N1, no flow control, DTR asserted and
/// [`DEFAULT_OPEN_TIMEOUT`] read/write timeouts configured.
pub fn open(path: &str) -> serialport::Result<Box<dyn SerialPort>> {
    open_with_config(path, &SerialConfig::default())
}

/// Open a serial port using `config` (8N1, no flow control, DTR asserted).
pub fn open_with_config(
    path: &str,
    config: &SerialConfig,
) -> serialport::Result<Box<dyn SerialPort>> {
    serialport::new(path, config.baud_rate)
        .data_bits(DataBits::Eight)
        .parity(Parity::None)
        .stop_bits(StopBits::One)
        .flow_control(FlowControl::None)
        .timeout(DEFAULT_OPEN_TIMEOUT)
        // USB CDC-ACM firmware frequently gates its UART/USB bridge on DTR.
        // The vendor tool asserts it; `serialport` leaves it untouched by
        // default on Windows.
        .dtr_on_open(true)
        .open()
}

/// Convenience wrapper matching the engine-style signature: open `path` at
/// `baud_rate` (8N1, no flow control) or return a human-readable error string.
pub fn open_serial(path: &str, baud_rate: u32) -> Result<Box<dyn SerialPort>, String> {
    open_with_config(path, &SerialConfig::new(baud_rate))
        .map_err(|err| format!("failed to open serial port {path} at {baud_rate} baud: {err}"))
}

// ---------------------------------------------------------------------------
// Port enumeration
// ---------------------------------------------------------------------------

/// One serial port discovered on the system.
///
/// Field names follow the vendor / frontend vocabulary; serialising with
/// `serde` yields camelCase (`vendorId`, `locationInfo`, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortInfo {
    /// Port path suitable for [`open`], e.g. `"COM7"` on Windows or
    /// `"/dev/ttyUSB0"` on Linux.
    pub path: String,
    pub vendor_id: Option<u16>,
    pub product_id: Option<u16>,
    pub serial_number: Option<String>,
    /// Product / friendly name reported by the device driver.
    pub product: Option<String>,
    pub manufacturer: Option<String>,
    /// `true` when the port is exposed by a USB device.
    pub is_usb: bool,
    /// Physical-port location string. On Windows this is the vendor-style
    /// `Port_#0003.Hub_#0006` value obtained from the USB device tree.
    /// `None` when it cannot be determined (non-USB ports, or the device does
    /// not expose the property).
    pub location_info: Option<String>,
    /// Stable identity for a physical device/port, used to correlate devices
    /// across re-enumeration (COM numbers may change). Order of preference:
    /// [`Self::location_info`], then [`Self::serial_number`], then
    /// [`Self::path`]. When `location_info` is missing this falls back to the
    /// serial number or port name, which may change if the device is moved to
    /// another USB port or re-numbered.
    pub stable_id: String,
}

fn com_sort_key(path: &str) -> (u8, u32, String) {
    // Sort COM1, COM2, ..., COM10 numerically and other paths after them.
    let upper = path.to_ascii_uppercase();
    if let Some(rest) = upper.strip_prefix("COM") {
        if let Ok(number) = rest.parse::<u32>() {
            return (0, number, path.to_string());
        }
    }
    (1, 0, path.to_string())
}

/// Enumerate serial ports, swallowing enumeration errors (returns an empty
/// list). Use [`try_list_ports`] when the error matters.
pub fn list_ports() -> Vec<PortInfo> {
    try_list_ports().unwrap_or_default()
}

/// Enumerate serial ports, preserving enumeration errors.
///
/// The list is sorted by numeric COM index on Windows (so `COM2` precedes
/// `COM10`); other paths are sorted lexicographically afterwards. Ports whose
/// USB metadata cannot be read are still returned.
pub fn try_list_ports() -> Result<Vec<PortInfo>, TransportError> {
    let found = serialport::available_ports()
        .map_err(|err| TransportError::Io(format!("failed to enumerate serial ports: {err}")))?;

    let mut ports: Vec<PortInfo> = found
        .into_iter()
        .map(|info| {
            let path = info.port_name;
            let (vendor_id, product_id, serial_number, product, manufacturer, is_usb) =
                match info.port_type {
                    serialport::SerialPortType::UsbPort(usb) => (
                        Some(usb.vid),
                        Some(usb.pid),
                        usb.serial_number,
                        usb.product,
                        usb.manufacturer,
                        true,
                    ),
                    _ => (None, None, None, None, None, false),
                };
            let location_info = location_info_for_port(&path);
            let stable_id = location_info
                .clone()
                .or_else(|| serial_number.clone())
                .unwrap_or_else(|| path.clone());
            PortInfo {
                path,
                vendor_id,
                product_id,
                serial_number,
                product,
                manufacturer,
                is_usb,
                location_info,
                stable_id,
            }
        })
        .collect();

    ports.sort_by(|a, b| com_sort_key(&a.path).cmp(&com_sort_key(&b.path)));
    Ok(ports)
}

/// Best-effort physical-port location (`Port_#0003.Hub_#0006` on Windows).
///
/// Returns `None` on non-Windows platforms and when the location cannot be
/// determined. This is a convenience for callers that only have a COM path;
/// [`list_ports`] fills [`PortInfo::location_info`] using the same helper.
pub fn location_info_for_port(path: &str) -> Option<String> {
    #[cfg(windows)]
    {
        win_location::location_info(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// Windows SetupAPI / cfgmgr32 helper for USB `LocationInfo`.
///
/// The vendor engine identifies devices by the `LocationInfo` registry value
/// of the USB device node (e.g. `Port_#0003.Hub_#0006`). For a composite USB
/// CDC-ACM device the COM port is a child of the USB composite device, and the
/// interesting value lives on the parent (often the grandparent for
/// CDC-ACM interfaces), so we walk up a few ancestors and prefer the first
/// value that looks like a USB port path.
///
/// This is intentionally best-effort and isolated behind `cfg(windows)`; the
/// rest of the engine never depends on it being present.
#[cfg(windows)]
mod win_location {
    #![allow(non_snake_case)]

    use std::ptr;

    type HdevInfo = isize;
    type DevInst = u32;
    type Cr = u32;

    const INVALID_HANDLE_VALUE: isize = -1;
    const DIGCF_PRESENT: u32 = 0x0000_0002;
    const CR_SUCCESS: u32 = 0;
    const CR_BUFFER_SMALL: u32 = 0x1A;
    const SPDRP_FRIENDLYNAME: u32 = 0x0000_000C;
    const SPDRP_DEVICEDESC: u32 = 0x0000_0000;

    /// `GUID_DEVCLASS_PORTS` = {4d36e978-e325-11ce-bfc1-08002be10318}.
    const GUID_DEVCLASS_PORTS: Guid = Guid {
        data1: 0x4d36_e978,
        data2: 0xe325,
        data3: 0x11ce,
        data4: [0xbf, 0xc1, 0x08, 0x00, 0x2b, 0xe1, 0x03, 0x18],
    };

    /// `DEVPKEY_Device_LocationInfo`:
    /// fmtid {a45c254e-df1c-4efd-8020-67d146a850e0}, pid 15.
    const DEVPKEY_DEVICE_LOCATION_INFO: DevPropKey = DevPropKey {
        fmtid: Guid {
            data1: 0xa45c_254e,
            data2: 0xdf1c,
            data3: 0x4efd,
            data4: [0x80, 0x20, 0x67, 0xd1, 0x46, 0xa8, 0x50, 0xe0],
        },
        pid: 15,
    };

    /// `DEVPROP_TYPE_STRING`.
    const DEVPROP_TYPE_STRING: u32 = 0x0000_0012;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    struct SpDevinfoData {
        cb_size: u32,
        class_guid: Guid,
        dev_inst: DevInst,
        reserved: usize,
    }

    #[repr(C)]
    struct DevPropKey {
        fmtid: Guid,
        pid: u32,
    }

    #[link(name = "setupapi")]
    unsafe extern "system" {
        fn SetupDiGetClassDevsW(
            class_guid: *const Guid,
            enumerator: *const u16,
            hwnd_parent: isize,
            flags: u32,
        ) -> HdevInfo;
        fn SetupDiEnumDeviceInfo(
            device_info_set: HdevInfo,
            member_index: u32,
            device_info_data: *mut SpDevinfoData,
        ) -> i32;
        fn SetupDiDestroyDeviceInfoList(device_info_set: HdevInfo) -> i32;
        fn SetupDiGetDeviceRegistryPropertyW(
            device_info_set: HdevInfo,
            device_info_data: *mut SpDevinfoData,
            property: u32,
            property_reg_data_type: *mut u32,
            property_buffer: *mut u8,
            property_buffer_size: u32,
            required_size: *mut u32,
        ) -> i32;
    }

    #[link(name = "cfgmgr32")]
    unsafe extern "system" {
        fn CM_Get_Parent(dev_inst: *mut DevInst, dev_inst_child: DevInst, flags: u32) -> Cr;
        fn CM_Get_DevNode_PropertyW(
            dev_inst: DevInst,
            property_key: *const DevPropKey,
            property_type: *mut u32,
            property_buffer: *mut u8,
            property_buffer_size: *mut u32,
            flags: u32,
        ) -> Cr;
    }

    fn from_wide(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
            .trim()
            .to_string()
    }

    struct DevInfoSet(HdevInfo);

    impl Drop for DevInfoSet {
        fn drop(&mut self) {
            if self.0 != INVALID_HANDLE_VALUE && self.0 != 0 {
                // SAFETY: `self.0` came from `SetupDiGetClassDevsW` and has not
                // been destroyed yet.
                unsafe {
                    SetupDiDestroyDeviceInfoList(self.0);
                }
            }
        }
    }

    /// Read a `REG_SZ` registry property from the device node. Returns `None`
    /// on any failure.
    fn registry_string(
        set: HdevInfo,
        dev: &mut SpDevinfoData,
        property: u32,
    ) -> Option<String> {
        let mut buffer = [0u16; 512];
        let mut reg_type = 0u32;
        // SAFETY: `set` is a valid HDEVINFO, `dev` is a valid SP_DEVINFO_DATA
        // owned by `set`, and `buffer` is writable for its full byte length.
        let ok = unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                set,
                dev,
                property,
                &mut reg_type,
                buffer.as_mut_ptr() as *mut u8,
                (buffer.len() * 2) as u32,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        let text = from_wide(&buffer);
        if text.is_empty() { None } else { Some(text) }
    }

    /// Read `DEVPKEY_Device_LocationInfo` from a device node.
    fn devnode_location(dev_inst: DevInst) -> Option<String> {
        let mut buffer = [0u8; 1024];
        let mut size = buffer.len() as u32;
        let mut prop_type = 0u32;
        // SAFETY: all pointers are valid for the duration of the call; the
        // property key is a static constant.
        let cr = unsafe {
            CM_Get_DevNode_PropertyW(
                dev_inst,
                &DEVPKEY_DEVICE_LOCATION_INFO,
                &mut prop_type,
                buffer.as_mut_ptr(),
                &mut size,
                0,
            )
        };
        if cr == CR_BUFFER_SMALL {
            // Retry once with the required size (bounded to avoid a hostile
            // driver requesting an absurd allocation).
            if size == 0 || size > 64 * 1024 {
                return None;
            }
            let mut bigger = vec![0u8; size as usize];
            let mut prop_type = 0u32;
            // SAFETY: as above; `bigger` is `size` bytes long.
            let cr = unsafe {
                CM_Get_DevNode_PropertyW(
                    dev_inst,
                    &DEVPKEY_DEVICE_LOCATION_INFO,
                    &mut prop_type,
                    bigger.as_mut_ptr(),
                    &mut size,
                    0,
                )
            };
            if cr != CR_SUCCESS || prop_type != DEVPROP_TYPE_STRING {
                return None;
            }
            return bytes_to_string(&bigger[..size as usize]);
        }
        if cr != CR_SUCCESS || prop_type != DEVPROP_TYPE_STRING {
            return None;
        }
        bytes_to_string(&buffer[..size as usize])
    }

    fn bytes_to_string(bytes: &[u8]) -> Option<String> {
        // The buffer holds a NUL-terminated UTF-16 string; `size` is in bytes.
        let mut units = Vec::with_capacity(bytes.len() / 2);
        for chunk in bytes.chunks_exact(2) {
            units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        let text = from_wide(&units);
        if text.is_empty() { None } else { Some(text) }
    }

    fn looks_like_location(text: &str) -> bool {
        // Vendor format: "Port_#0003.Hub_#0006". Windows USB device nodes use
        // this `LocationInfo` form; other buses use different strings (e.g.
        // "PCI bus 0, device 1, function 0"), which we deliberately reject so
        // `location_info` stays USB-port specific.
        text.contains("Port_#") || text.contains("Hub_#")
    }

    /// Best-effort `LocationInfo` for the port whose COM name matches `path`
    /// (e.g. `"COM7"`).
    pub fn location_info(path: &str) -> Option<String> {
        if path.is_empty() {
            return None;
        }
        let wanted = path.to_ascii_uppercase();
        // SAFETY: null enumerator/parent are explicitly allowed; the class GUID
        // is a valid static.
        let handle = unsafe {
            SetupDiGetClassDevsW(
                &GUID_DEVCLASS_PORTS,
                ptr::null(),
                0,
                DIGCF_PRESENT,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle == 0 {
            return None;
        }
        let set = DevInfoSet(handle);

        let mut location = None;
        let mut index = 0u32;
        loop {
            let mut dev = SpDevinfoData {
                cb_size: std::mem::size_of::<SpDevinfoData>() as u32,
                class_guid: Guid {
                    data1: 0,
                    data2: 0,
                    data3: 0,
                    data4: [0; 8],
                },
                dev_inst: 0,
                reserved: 0,
            };
            // SAFETY: `set.0` is valid; `dev` is a properly sized, zeroed
            // SP_DEVINFO_DATA with `cb_size` set.
            let ok = unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut dev) };
            if ok == 0 {
                break;
            }
            index += 1;

            // Match the COM name at the end of the friendly name, e.g.
            // "USB Serial Port (COM7)" or "USB 串行设备 (COM7)".
            let friendly = registry_string(set.0, &mut dev, SPDRP_FRIENDLYNAME)
                .or_else(|| registry_string(set.0, &mut dev, SPDRP_DEVICEDESC));
            let Some(friendly) = friendly else {
                continue;
            };
            let upper = friendly.to_ascii_uppercase();
            let matches = upper == wanted || upper.ends_with(&format!("({wanted})"));
            if !matches {
                continue;
            }

            // Prefer the nearest ancestor's USB port location; fall back to
            // the device node itself.
            let mut candidates: Vec<String> = Vec::new();
            let mut current = dev.dev_inst;
            for _ in 0..4 {
                if let Some(text) = devnode_location(current) {
                    candidates.push(text);
                }
                let mut parent: DevInst = 0;
                // SAFETY: `current` is a valid device instance.
                let cr = unsafe { CM_Get_Parent(&mut parent, current, 0) };
                if cr != CR_SUCCESS || parent == 0 || parent == current {
                    break;
                }
                current = parent;
            }
            location = candidates
                .iter()
                .find(|candidate| candidate.contains("Port_#"))
                .or_else(|| candidates.iter().find(|candidate| looks_like_location(candidate)))
                .cloned();
            if location.is_some() {
                break;
            }
        }
        location
    }
}

// ---------------------------------------------------------------------------
// TransportIo abstraction
// ---------------------------------------------------------------------------

/// Thread-safe, object-safe byte-stream abstraction used by the SMUX client.
///
/// Contract:
///
/// * [`TransportIo::read`] waits up to `timeout` for at least one byte. It
///   returns `Ok(0)` when the timeout expires without data, `Err(Closed)` when
///   the transport/device is gone, and `Err(Io(_))` for other failures. It
///   never blocks longer than roughly `timeout` (implementations may round up
///   to a scheduler tick).
/// * [`TransportIo::write_all`] writes the whole slice, retrying short writes
///   and timeouts until done or cancelled. A single call's bytes are not
///   interleaved with another `write_all` call on the same transport/clone.
/// * [`TransportIo::shutdown`] is idempotent, wakes blocked readers/writers
///   promptly and makes subsequent operations fail with [`TransportError::Closed`].
/// * [`TransportIo::clone_box`] returns a handle to the same underlying
///   stream, so reader and writer can run on different threads.
pub trait TransportIo: Send + Sync {
    /// Read available bytes, waiting up to `timeout` for the first byte.
    ///
    /// `Ok(0)` means "timed out, no data"; it is not EOF. EOF/disconnect is
    /// reported as [`TransportError::Closed`].
    fn read(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, TransportError>;

    /// Write all bytes of `data` (atomic with respect to other `write_all`
    /// calls on the same transport).
    fn write_all(&self, data: &[u8]) -> Result<(), TransportError>;

    /// Flush any buffered output to the device. Best-effort on platforms where
    /// the OS already writes synchronously.
    fn flush(&self) -> Result<(), TransportError>;

    /// Cancel pending I/O and mark the transport closed. Idempotent.
    fn shutdown(&self);

    /// Clone a handle to the same underlying transport.
    fn clone_box(&self) -> Box<dyn TransportIo>;
}

impl fmt::Debug for dyn TransportIo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TransportIo")
    }
}

// ---------------------------------------------------------------------------
// Real serial transport
// ---------------------------------------------------------------------------

struct SerialTransportInner {
    /// Dedicated read handle. Only the reader thread uses it, so changing its
    /// timeout per read cannot disturb the writer handle's timeout.
    reader: Mutex<Box<dyn SerialPort>>,
    writer: Mutex<Box<dyn SerialPort>>,
    closed: AtomicBool,
    path: String,
}

/// [`TransportIo`] backed by a real serial port.
///
/// Opening creates two handles to the same device: one for reads (the read
/// timeout is set before every read, so the SMUX client controls its polling
/// granularity) and one for writes. Writing retries short writes, interrupted
/// calls and timeouts, so a single `WriteFile` timing out part-way through a
/// large frame does not corrupt the stream.
#[derive(Clone)]
pub struct SerialTransport {
    inner: Arc<SerialTransportInner>,
}

impl SerialTransport {
    /// Open `path` at `baud_rate` and wrap it as a [`TransportIo`].
    pub fn open(path: &str, baud_rate: u32) -> Result<Self, TransportError> {
        Self::open_with_config(path, &SerialConfig::new(baud_rate))
    }

    /// Open `path` using `config` and wrap it as a [`TransportIo`].
    pub fn open_with_config(
        path: &str,
        config: &SerialConfig,
    ) -> Result<Self, TransportError> {
        let reader = open_with_config(path, config)
            .map_err(|err| TransportError::Io(format!("failed to open serial port {path}: {err}")))?;
        let writer = reader
            .try_clone()
            .map_err(|err| TransportError::Io(format!("failed to clone serial port {path}: {err}")))?;
        Ok(Self {
            inner: Arc::new(SerialTransportInner {
                reader: Mutex::new(reader),
                writer: Mutex::new(writer),
                closed: AtomicBool::new(false),
                path: path.to_string(),
            }),
        })
    }

    /// Wrap an already-open serial port (for example from [`open_serial`]).
    ///
    /// The port is duplicated for the read and write directions; the read
    /// timeout is set before every read, so the caller's current timeout does
    /// not matter.
    pub fn from_port(port: Box<dyn SerialPort>) -> Result<Self, TransportError> {
        let path = port.name().unwrap_or_else(|| "<serial>".to_string());
        let writer = port
            .try_clone()
            .map_err(|err| TransportError::Io(format!("failed to clone serial port {path}: {err}")))?;
        Ok(Self {
            inner: Arc::new(SerialTransportInner {
                reader: Mutex::new(port),
                writer: Mutex::new(writer),
                closed: AtomicBool::new(false),
                path,
            }),
        })
    }

    /// Port path this transport was opened on.
    pub fn path(&self) -> &str {
        &self.inner.path
    }

    /// Whether [`TransportIo::shutdown`] has been called.
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl TransportIo for SerialTransport {
    fn read(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, TransportError> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(TransportError::Closed);
        }
        let mut port = lock_unpoisoned(&self.inner.reader);
        let timeout = timeout.max(Duration::from_millis(1));
        // `SerialPort::set_timeout` takes `&mut self`; only this reader handle
        // calls it, so per-read timeout changes are race-free on our side.
        if let Err(err) = port.set_timeout(timeout) {
            return Err(if self.inner.closed.load(Ordering::SeqCst) {
                TransportError::Closed
            } else {
                TransportError::Io(format!(
                    "failed to set timeout on {}: {err}",
                    self.inner.path
                ))
            });
        }
        match io::Read::read(&mut **port, buf) {
            Ok(0) => Ok(0),
            Ok(n) => Ok(n),
            Err(err) => match err.kind() {
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => {
                    Ok(0)
                }
                _ => {
                    if self.inner.closed.load(Ordering::SeqCst) {
                        Err(TransportError::Closed)
                    } else {
                        Err(TransportError::Io(format!(
                            "read from {} failed: {err}",
                            self.inner.path
                        )))
                    }
                }
            },
        }
    }

    fn write_all(&self, data: &[u8]) -> Result<(), TransportError> {
        if data.is_empty() {
            return Ok(());
        }
        let mut port = lock_unpoisoned(&self.inner.writer);
        let mut offset = 0usize;
        let mut zero_progress = 0u32;
        while offset < data.len() {
            if self.inner.closed.load(Ordering::SeqCst) {
                return Err(TransportError::Closed);
            }
            match io::Write::write(&mut **port, &data[offset..]) {
                Ok(0) => {
                    // A serial driver with a full transmit buffer can report a
                    // zero-byte write; wait briefly and retry.
                    zero_progress += 1;
                    if zero_progress > 5_000 {
                        return Err(TransportError::Io(format!(
                            "write to {} made no progress",
                            self.inner.path
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(n) => {
                    offset += n;
                    zero_progress = 0;
                }
                Err(err) => {
                    if self.inner.closed.load(Ordering::SeqCst) {
                        return Err(TransportError::Closed);
                    }
                    match err.kind() {
                        io::ErrorKind::Interrupted => continue,
                        // A single WriteFile may hit the port's write timeout
                        // before the whole slice is drained (especially on a
                        // slow UART). Retry the remaining bytes.
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
                            zero_progress += 1;
                            if zero_progress > 5_000 {
                                return Err(TransportError::Io(format!(
                                    "write to {} kept timing out",
                                    self.inner.path
                                )));
                            }
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        _ => {
                            return Err(TransportError::Io(format!(
                                "write to {} failed: {err}",
                                self.inner.path
                            )));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), TransportError> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(TransportError::Closed);
        }
        let mut port = lock_unpoisoned(&self.inner.writer);
        match io::Write::flush(&mut **port) {
            Ok(()) => Ok(()),
            Err(err) => {
                if self.inner.closed.load(Ordering::SeqCst) {
                    Err(TransportError::Closed)
                } else {
                    Err(TransportError::Io(format!(
                        "flush of {} failed: {err}",
                        self.inner.path
                    )))
                }
            }
        }
    }

    fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
    }

    fn clone_box(&self) -> Box<dyn TransportIo> {
        Box::new(self.clone())
    }
}

// ---------------------------------------------------------------------------
// In-memory duplex pipe (tests / simulator)
// ---------------------------------------------------------------------------

const SIDE_A: usize = 0;
const SIDE_B: usize = 1;

struct MemoryShared {
    /// `queues[side]` holds bytes that `side` has received and not yet read.
    queues: [Mutex<VecDeque<u8>>; 2],
    conds: [Condvar; 2],
    /// Once either endpoint is shut down the whole link is considered dead
    /// (mirrors unplugging a serial cable).
    closed: [AtomicBool; 2],
}

/// One endpoint of an in-memory full-duplex byte pipe.
///
/// `write_all` on one endpoint makes bytes readable from the other endpoint;
/// [`memory_pair`] returns the two connected endpoints. This is what the SMUX
/// handshake / session tests and any future simulator use instead of a COM
/// port.
#[derive(Clone)]
pub struct MemoryPort {
    shared: Arc<MemoryShared>,
    side: usize,
}

/// Create a connected pair of in-memory endpoints: `(client, device)`.
///
/// Bytes written to `client` are read from `device`, and vice versa. Calling
/// [`TransportIo::shutdown`] on either end closes both directions and wakes
/// blocked readers.
pub fn memory_pair() -> (MemoryPort, MemoryPort) {
    let shared = Arc::new(MemoryShared {
        queues: [Mutex::new(VecDeque::new()), Mutex::new(VecDeque::new())],
        conds: [Condvar::new(), Condvar::new()],
        closed: [AtomicBool::new(false), AtomicBool::new(false)],
    });
    (
        MemoryPort {
            shared: Arc::clone(&shared),
            side: SIDE_A,
        },
        MemoryPort {
            shared,
            side: SIDE_B,
        },
    )
}

impl MemoryPort {
    fn peer(&self) -> usize {
        1 - self.side
    }

    fn is_closed(&self) -> bool {
        self.shared.closed[SIDE_A].load(Ordering::SeqCst)
            || self.shared.closed[SIDE_B].load(Ordering::SeqCst)
    }

    /// Number of bytes waiting to be read from this endpoint.
    pub fn pending_incoming(&self) -> usize {
        lock_unpoisoned(&self.shared.queues[self.side]).len()
    }

    /// Take all bytes currently waiting to be read from this endpoint without
    /// blocking. Useful in tests to inspect what the peer wrote.
    pub fn take_incoming(&self) -> Vec<u8> {
        let mut queue = lock_unpoisoned(&self.shared.queues[self.side]);
        queue.drain(..).collect()
    }
}

impl fmt::Debug for MemoryPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryPort")
            .field("side", &self.side)
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl TransportIo for MemoryPort {
    fn read(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, TransportError> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut queue = lock_unpoisoned(&self.shared.queues[self.side]);
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if !queue.is_empty() {
                let count = queue.len().min(buf.len());
                for slot in buf.iter_mut().take(count) {
                    *slot = queue.pop_front().expect("queue length was checked");
                }
                return Ok(count);
            }
            if self.is_closed() {
                return Err(TransportError::Closed);
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Ok(0);
            }
            let remaining = deadline.saturating_duration_since(now);
            let (guard, wait_result) = self.shared.conds[self.side]
                .wait_timeout(queue, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue = guard;
            if wait_result.timed_out() && queue.is_empty() {
                if self.is_closed() {
                    return Err(TransportError::Closed);
                }
                return Ok(0);
            }
        }
    }

    fn write_all(&self, data: &[u8]) -> Result<(), TransportError> {
        if data.is_empty() {
            return Ok(());
        }
        let peer = self.peer();
        let mut queue = lock_unpoisoned(&self.shared.queues[peer]);
        if self.is_closed() {
            return Err(TransportError::Closed);
        }
        queue.extend(data.iter().copied());
        self.shared.conds[peer].notify_all();
        Ok(())
    }

    fn flush(&self) -> Result<(), TransportError> {
        if self.is_closed() {
            Err(TransportError::Closed)
        } else {
            Ok(())
        }
    }

    fn shutdown(&self) {
        // A serial cable has two ends: closing either end makes the link dead
        // in both directions.
        for side in [SIDE_A, SIDE_B] {
            self.shared.closed[side].store(true, Ordering::SeqCst);
        }
        for cond in &self.shared.conds {
            cond.notify_all();
        }
    }

    fn clone_box(&self) -> Box<dyn TransportIo> {
        Box::new(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn com_sort_key_orders_numerically() {
        let mut paths = vec!["COM10", "COM2", "COM1", "/dev/ttyUSB0"];
        paths.sort_by(|a, b| com_sort_key(a).cmp(&com_sort_key(b)));
        assert_eq!(paths, vec!["COM1", "COM2", "COM10", "/dev/ttyUSB0"]);
    }

    #[test]
    fn memory_pair_round_trip() {
        let (client, device) = memory_pair();
        client.write_all(b"hello").unwrap();
        assert_eq!(device.pending_incoming(), 5);
        let mut buf = [0u8; 8];
        let n = device.read(&mut buf, Duration::from_millis(50)).unwrap();
        assert_eq!(&buf[..n], b"hello");
        device.write_all(b"world").unwrap();
        let mut out = [0u8; 8];
        let n = client.read(&mut out, Duration::from_millis(50)).unwrap();
        assert_eq!(&out[..n], b"world");
    }

    #[test]
    fn memory_read_times_out_with_zero() {
        let (client, _device) = memory_pair();
        let mut buf = [0u8; 4];
        let started = std::time::Instant::now();
        assert_eq!(client.read(&mut buf, Duration::from_millis(30)).unwrap(), 0);
        assert!(started.elapsed() >= Duration::from_millis(20));
    }

    #[test]
    fn memory_shutdown_wakes_reader_and_closes_peer() {
        let (client, device) = memory_pair();
        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 8];
            device.read(&mut buf, Duration::from_secs(5))
        });
        std::thread::sleep(Duration::from_millis(20));
        client.shutdown();
        let result = handle.join().unwrap();
        assert_eq!(result, Err(TransportError::Closed));
        assert_eq!(client.write_all(b"x"), Err(TransportError::Closed));
    }

    #[test]
    fn list_ports_smoke() {
        // Never panics; on a machine without ports this is simply empty.
        let ports = list_ports();
        for port in &ports {
            assert!(!port.path.is_empty());
            if port.location_info.is_some() {
                assert!(!port.stable_id.is_empty());
            }
        }
    }
}

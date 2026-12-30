//! Engine event sink and event JSON builders.
//!
//! The native engine emits the same raw callback JSON that the vendor
//! `aboot.dll` used to emit, so the existing `lib.rs` event mapper and the
//! frontend contract keep working unchanged:
//!
//! - event 0: `{ event: 0, locationInfo, message }`
//! - event 1: DOWNLOAD_INIT (package parsed)
//! - event 2: DOWNLOAD_START
//! - event 3: DOWNLOAD_STOP
//! - event 4: DOWNLOAD_GET_TRAININGS
//! - event 5: DEVICE_NEW
//! - event 6: DEVICE_CHANGE

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

/// Listener callback invoked for every event emitted by the engine.
pub type Listener = Arc<dyn Fn(Value) + Send + Sync>;

static LISTENER: Mutex<Option<Listener>> = Mutex::new(None);

/// Install the event listener (used by the engine host process).
pub fn set_listener(listener: Listener) {
    let mut guard = LISTENER.lock().unwrap_or_else(|p| p.into_inner());
    *guard = Some(listener);
}

/// Remove the event listener.
pub fn clear_listener() {
    let mut guard = LISTENER.lock().unwrap_or_else(|p| p.into_inner());
    *guard = None;
}

/// Emit an arbitrary raw event. Never panics if a listener panics.
pub fn emit(value: Value) {
    let listener = {
        let guard = LISTENER.lock().unwrap_or_else(|p| p.into_inner());
        guard.clone()
    };
    if let Some(listener) = listener {
        // Isolate engine threads from a misbehaving host writer.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(value)));
    }
}

/// Emit a SYSTEM_LOG event. A trailing newline is appended when missing
/// (the vendor callback always terminated log lines with `\n`).
pub fn log(location_info: &str, message: impl Into<String>) {
    let mut message = message.into();
    if !message.ends_with('\n') {
        message.push('\n');
    }
    emit(json!({
        "event": 0,
        "locationInfo": location_info,
        "message": message,
    }));
}

/// Emit a SYSTEM_LOG event without appending a newline (useful when the
/// caller already formatted a multi-line block that should stay intact).
pub fn log_block(location_info: &str, message: impl Into<String>) {
    emit(json!({
        "event": 0,
        "locationInfo": location_info,
        "message": message.into(),
    }));
}

/// Emit DOWNLOAD_START (event 2).
pub fn download_start() {
    emit(json!({ "event": 2 }));
}

/// Emit DOWNLOAD_STOP (event 3).
pub fn download_stop() {
    emit(json!({ "event": 3 }));
}

/// Emit DOWNLOAD_GET_TRAININGS (event 4).
pub fn trainings(items: &[(String, u32)]) {
    let trainings: Vec<Value> = items
        .iter()
        .map(|(location, order)| json!({ "locationInfo": location, "order": order }))
        .collect();
    emit(json!({ "event": 4, "trainings": trainings }));
}

/// Device view used to build DEVICE_NEW / DEVICE_CHANGE events. Mirrors the
/// vendor event fields that the UI consumes (plus a few informational fields
/// kept for parity with the reference tool).
#[derive(Debug, Clone, Default)]
pub struct DeviceView {
    pub path: String,
    pub order: u32,
    pub status: String,
    pub enabled: bool,
    pub progress: u64,
    pub location_info: String,
    pub triggered: bool,
    pub vendor_id: u16,
    pub product_id: u16,
    pub display_name: String,
    pub description: String,
}

impl DeviceView {
    fn base_json(&self) -> Value {
        json!({
            "path": self.path,
            "order": self.order,
            "status": self.status,
            "enabled": self.enabled,
            "progress": self.progress,
            "locationInfo": self.location_info,
            "triggered": self.triggered,
            "vendorId": self.vendor_id,
            "productId": self.product_id,
            "displayName": self.display_name,
            "description": self.description,
        })
    }

    /// Build the DEVICE_NEW payload (event 5).
    pub fn new_event(&self) -> Value {
        let mut value = self.base_json();
        value["event"] = json!(5);
        value
    }

    /// Build the DEVICE_CHANGE payload (event 6).
    pub fn change_event(&self) -> Value {
        let mut value = self.base_json();
        value["event"] = json!(6);
        value
    }
}

/// Emit DEVICE_NEW (event 5).
pub fn device_new(device: &DeviceView) {
    emit(device.new_event());
}

/// Emit DEVICE_CHANGE (event 6).
pub fn device_change(device: &DeviceView) {
    emit(device.change_event());
}

/// Emit DOWNLOAD_INIT (event 1). Currently informational; kept for parity
/// with the vendor engine's callback stream.
pub fn download_init(init: Value) {
    emit(init);
}

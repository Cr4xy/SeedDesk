//! One detached, content-free observation of a native logical-unmount result.
use super::*;
use serde::{Deserialize, Serialize};

pub const MAX_BYTES: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Boundary {
    NativeAdmissionRejected,
    TransitionRejected,
    LeaseMissing,
    LogicalAliasRelease,
    GioFinish,
    EndpointReply,
    EndpointLost,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Domain {
    Gio,
    Dbus,
    Tls,
    File,
    Spawn,
    Gvfs,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeError {
    pub domain: Domain,
    // A quark is meaningful only in the native process which observed it. It
    // is diagnostic evidence, never a stable error identity or authority.
    pub quark: u32,
    pub code: i32,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct NativeResult {
    pub boundary: Boundary,
    pub native_error: Option<NativeError>,
}
impl NativeResult {
    pub fn at(boundary: Boundary) -> Self {
        Self {
            boundary,
            native_error: None,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Succeeded,
    Failed,
}

#[derive(Serialize)]
pub struct Record {
    event: &'static str,
    service: String,
    mount_id: String,
    mount_epoch: u64,
    ticket: u64,
    matched_pending: bool,
    boundary: Boundary,
    outcome: Outcome,
    failure: Option<FailureKind>,
    native_error: Option<NativeError>,
}

pub fn capture(model: &Service, event: &Event) -> Option<Record> {
    let Event::Unmounted {
        ticket,
        handle,
        failure,
        receipt: Some(receipt),
    } = event
    else {
        return None;
    };
    if !valid_epoch(&model.service)
        || handle.service != model.service
        || !valid_epoch(&handle.id)
        || handle.epoch == 0
    {
        return None;
    }
    Some(Record {
        event: "gvfs_unmount",
        service: model.service.clone(),
        mount_id: handle.id.clone(),
        mount_epoch: handle.epoch,
        ticket: *ticket,
        matched_pending: matches!(model.pending.get(ticket), Some(Pending::Unmount { handle: expected, .. }) if expected == handle),
        boundary: receipt.boundary,
        outcome: if failure.is_some() {
            Outcome::Failed
        } else {
            Outcome::Succeeded
        },
        failure: failure.as_ref().map(|f| f.kind),
        native_error: receipt.native_error,
    })
}
pub fn encode(record: &Record) -> Option<String> {
    let encoded = serde_json::to_string(record).ok()?;
    (encoded.len() <= MAX_BYTES).then_some(encoded)
}
pub fn publish(record: Option<Record>, sink: impl FnOnce(&str) -> std::io::Result<()>) {
    if let Some(encoded) = record.as_ref().and_then(encode) {
        let _ = sink(&encoded);
    }
}

pub fn observe(
    shared: &Shared,
    event: Event,
    sink: impl FnOnce(&str) -> std::io::Result<()>,
) -> (bool, bool, Vec<Effect>) {
    let terminal = event.terminal();
    let mut model = shared.lock().unwrap();
    let was_ready = matches!(model.readiness, Readiness::Ready);
    let receipt = capture(&model, &event);
    let effects = model.event(event);
    drop(model);
    publish(receipt, sink);
    (terminal, was_ready, effects)
}

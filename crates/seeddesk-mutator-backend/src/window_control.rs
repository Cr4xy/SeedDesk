//! The chat's narrow window-control portal. The sandbox gets operations, while
//! its trusted host supplies the session identity and the person's decisions.

mod app_call;
mod sequence;
pub use app_call::tool_schema as app_call_tool_schema;
pub use app_call::{AppCallRequest, FileRoots};
pub use sequence::{WindowControlRequest, WindowSequence};
#[cfg(test)]
mod transport_tests;

use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use anyhow::{ensure, Context, Result};
use seeddesk_core::window_access::{
    WindowOperation, WindowSessionCommand, WindowSessionReply, WindowSessionStatus,
    MAX_RESPONSE_BYTES,
};
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::Shutdown,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

/// 30s (stretched by host contention): once written, reply timeout drops the ack as unknown
/// delivery; 3s hit EAGAIN under VM-gate load.
const WINDOW_CONTROL_REPLY_BUDGET: Duration = Duration::from_secs(30);
/// The broker's window control is a real peer that may stop answering.
const WINDOW_CONTROL_REPLY: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.window_control_reply");
/// Kernel waits only yield to the watchdog; they never decide delivery.
const WINDOW_CONTROL_IO_SLICE: Duration = Duration::from_millis(100);
/// How long the compositor's window-control endpoint has to accept a
/// connection. Reaching this one proves nothing was written, so it is the one
/// bound here that is safe to hit.
const WINDOW_CONTROL_CONNECT_BUDGET: Duration = Duration::from_secs(10);

#[derive(Debug)]
struct WindowDeliveryUnknown;
impl std::fmt::Display for WindowDeliveryUnknown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The connection ended without a confirmed result. Some input may have arrived. Check status and take a snapshot before sending more input; do not repeat this request automatically.")
    }
}
impl std::error::Error for WindowDeliveryUnknown {}

#[derive(Debug)]
pub struct WindowGateway {
    session: String,
    state: Mutex<Option<WindowSessionStatus>>,
    exchange: Mutex<()>,
    operation: Mutex<()>,
    polled: Mutex<Instant>,
    revoked: AtomicBool,
    release_pending: AtomicBool,
    revocation: AtomicU64,
    polling: AtomicBool,
    changed: AtomicBool,
    /// Mutate only while state is locked.
    badge_answered: AtomicU64,
    /// Where the running agent may name files for app calls, recorded when
    /// its sandbox was built. None before an agent started: no file passes.
    file_roots: Mutex<Option<FileRoots>>,
}

impl Default for WindowGateway {
    fn default() -> Self {
        Self {
            session: uuid::Uuid::new_v4().simple().to_string(),
            state: Mutex::new(None),
            exchange: Mutex::new(()),
            operation: Mutex::new(()),
            polled: Mutex::new(seeddesk_core::clock::behaviour()),
            revoked: AtomicBool::new(true),
            release_pending: AtomicBool::new(false),
            revocation: AtomicU64::new(0),
            polling: AtomicBool::new(false),
            changed: AtomicBool::new(false),
            badge_answered: AtomicU64::new(0),
            file_roots: Mutex::new(None),
        }
    }
}

impl WindowGateway {
    pub fn deadline(&self) -> Option<Instant> {
        let active = self
            .state
            .lock()
            .expect("window status")
            .as_ref()
            .is_some_and(|state| state.phase != "off")
            || self.release_pending.load(Ordering::SeqCst);
        (active && !self.polling.load(Ordering::SeqCst)).then(|| {
            *self.polled.lock().expect("window polling clock") + Duration::from_millis(500)
        })
    }

    pub fn state(&self) -> Option<WindowSessionStatus> {
        self.state.lock().expect("window status").clone()
    }

    /// How many of the status's badge presses are answered, so that a window
    /// opened since can tell a press that still waits from one that was
    /// served. Absent while the person has pressed no badge of this grant.
    pub fn badge_answered(&self) -> Option<u64> {
        let state = self.state.lock().expect("window status");
        state
            .as_ref()
            .is_some_and(|state| state.badge_presses > 0)
            .then(|| self.badge_answered.load(Ordering::SeqCst))
    }

    /// Records that a Mutator window answered the first `presses` badge
    /// presses. Saying so twice changes nothing, and a count the present
    /// grant has not reached names presses of an earlier one.
    pub fn answer_badge(&self, presses: u64) {
        let state = self.state.lock().expect("window status");
        let counted = state.as_ref().map_or(0, |state| state.badge_presses);
        if presses <= counted {
            self.badge_answered.fetch_max(presses, Ordering::SeqCst);
        }
    }

    pub fn refresh(self: &Arc<Self>, archived: bool) -> bool {
        let changed = self.changed.swap(false, Ordering::SeqCst);
        let Some(before) = self.state() else {
            return changed;
        };
        if before.phase == "off" && !self.release_pending.load(Ordering::SeqCst) {
            return changed;
        }
        if archived && !self.revoked.swap(true, Ordering::SeqCst) {
            self.revocation.fetch_add(1, Ordering::SeqCst);
        }
        // The status poll's cadence is the product's own: behaviour time.
        let now = seeddesk_core::clock::behaviour();
        let mut polled = self.polled.lock().expect("window polling clock");
        if now.duration_since(*polled) < Duration::from_millis(500)
            || self.polling.swap(true, Ordering::SeqCst)
        {
            return changed;
        }
        *polled = now;
        drop(polled);
        let gateway = Arc::clone(self);
        let started = std::thread::Builder::new()
            .name("window-status".to_owned())
            .spawn(move || {
                // Skip background poll if an operation or sequence holds the lock so polling never
                // interferes.
                let Ok(_operation) = gateway.operation.try_lock() else {
                    gateway.polling.store(false, Ordering::SeqCst);
                    crate::events::notify();
                    return;
                };
                let command = if archived || gateway.release_pending.load(Ordering::SeqCst) {
                    WindowSessionCommand::Operate {
                        request: WindowOperation::Release,
                    }
                } else {
                    WindowSessionCommand::Inspect
                };
                let _ = gateway.request(command);
                gateway.polling.store(false, Ordering::SeqCst);
                crate::events::notify();
            });
        if started.is_err() {
            self.polling.store(false, Ordering::SeqCst);
        }
        changed
    }

    pub fn request(&self, request: WindowSessionCommand) -> Result<WindowSessionReply> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(path) = crate::hosted_hooks::hosted_broker_control_socket() {
            return self.request_for(request, &path, None);
        }
        let layout = seeddesk_core::locations::RuntimeLocations::from_session()?;
        self.request_for(
            request,
            &layout.resolve(crate::GENERATION_CONTROL_PATH),
            Some(&layout),
        )
    }

    #[cfg(test)]
    fn request_at(&self, request: WindowSessionCommand, path: &Path) -> Result<WindowSessionReply> {
        self.request_for(request, path, None)
    }

    fn request_for(
        &self,
        request: WindowSessionCommand,
        path: &Path,
        layout: Option<&seeddesk_core::locations::RuntimeLocations>,
    ) -> Result<WindowSessionReply> {
        self.request_with_descriptors(request, &[], path, layout)
    }

    /// Send `request` with `descriptors` attached to its first bytes, in
    /// order, for the broker to take over with it.
    fn request_with_descriptors(
        &self,
        request: WindowSessionCommand,
        descriptors: &[std::os::fd::BorrowedFd<'_>],
        path: &Path,
        layout: Option<&seeddesk_core::locations::RuntimeLocations>,
    ) -> Result<WindowSessionReply> {
        let release = matches!(
            request,
            WindowSessionCommand::Operate {
                request: WindowOperation::Release
            }
        );
        let grants = matches!(
            request,
            WindowSessionCommand::Confirm { .. } | WindowSessionCommand::Resume
        );
        let update_presentation =
            release || !matches!(request, WindowSessionCommand::Operate { .. });
        if release {
            self.revoked.store(true, Ordering::SeqCst);
            self.release_pending.store(true, Ordering::SeqCst);
            self.revocation.fetch_add(1, Ordering::SeqCst);
        }
        let revocation = self.revocation.load(Ordering::SeqCst);
        // Block on operation for user/release requests so a background poll doesn't fail them;
        // agent/poll requests use try_lock.
        let ordered = release
            || matches!(
                request,
                WindowSessionCommand::Pick
                    | WindowSessionCommand::Confirm { .. }
                    | WindowSessionCommand::Label { .. }
                    | WindowSessionCommand::Resume
                    | WindowSessionCommand::Dismiss { .. }
            );
        let _exchange = if ordered {
            self.exchange
                .lock()
                .map_err(|_| anyhow::anyhow!("The window-control connection stopped."))?
        } else {
            self.exchange.try_lock().map_err(|_| {
                anyhow::anyhow!("Window control is busy. Wait for the current operation to finish.")
            })?
        };
        ensure!(
            release || !self.release_pending.load(Ordering::SeqCst),
            "Window control is still stopping. Wait for it to finish before sharing again."
        );
        if matches!(
            &request,
            WindowSessionCommand::Operate {
                request: WindowOperation::Input { .. }
                    | WindowOperation::TypeText { .. }
                    | WindowOperation::Snapshot { .. }
                    | WindowOperation::AppCall { .. }
            }
        ) {
            ensure!(
                !self.revoked.load(Ordering::SeqCst),
                "Window control has been stopped."
            );
        }
        let budget = crate::host_pressure::dilated(WINDOW_CONTROL_CONNECT_BUDGET);
        let mut stream = match layout {
            Some(layout) => seeddesk_core::unix_socket::connect_broker(layout, "generation-control.sock", Some(budget)),
            None => seeddesk_core::unix_socket::connect_with_timeout(path, budget),
        }
        .context("SeedDesk window control is unavailable. The installed compositor must support this feature.")?;
        let reply_budget = crate::host_pressure::dilated(WINDOW_CONTROL_REPLY_BUDGET);
        let reply_deadline = WINDOW_CONTROL_REPLY.deadline(reply_budget);
        stream.set_read_timeout(Some(WINDOW_CONTROL_IO_SLICE))?;
        stream.set_write_timeout(Some(WINDOW_CONTROL_IO_SLICE))?;
        let encoded = serde_json::to_vec(&json!({ "version": crate::GENERATION_CONTROL_VERSION,
            "command": "window_session", "session": self.session, "request": request }))?;
        // From the first write onwards, losing the acknowledgement cannot
        // establish that an input request was refused without side effects.
        let value: Value = (|| -> Result<Value> {
            let sent = send_descriptors(&stream, &encoded, descriptors, reply_deadline)?;
            write_window_request(&mut stream, &encoded[sent..], reply_deadline)?;
            stream.flush()?;
            stream.shutdown(Shutdown::Write)?;
            let bytes = read_window_response(&mut stream, reply_deadline)?;
            ensure!(bytes.len() <= MAX_RESPONSE_BYTES, "The window-control response exceeded its limit.");
            let value: Value = serde_json::from_slice(&bytes)?;
            ensure!(value["version"] == crate::GENERATION_CONTROL_VERSION,
                "SeedDesk window control uses a different protocol version. Restart SeedDesk after updating it.");
            Ok(value)
        })().context(WindowDeliveryUnknown)?;
        ensure!(
            value["status"] != "rejected",
            "{}",
            value["reason"]
                .as_str()
                .unwrap_or("Window control returned no result.")
        );
        ensure!(value["status"] == "window_session", WindowDeliveryUnknown);
        let reply: WindowSessionReply =
            serde_json::from_value(value["reply"].clone()).context(WindowDeliveryUnknown)?;
        ensure!(reply.state.session == self.session, WindowDeliveryUnknown);
        if release && reply.state.phase == "off" {
            self.release_pending.store(false, Ordering::SeqCst);
        }
        if grants && self.revocation.load(Ordering::SeqCst) == revocation {
            self.revoked.store(false, Ordering::SeqCst);
        }
        // Update presentation state only for non-agent replies; agent replies strip pending and
        // must not clear UI confirmation/Resume state.
        if update_presentation {
            let mut state = self.state.lock().expect("window status");
            // The count starts over with the broker's session, which every
            // grant opens with a picker before any badge can be pressed.
            self.badge_answered
                .fetch_min(reply.state.badge_presses, Ordering::SeqCst);
            if state.as_ref() != Some(&reply.state) {
                *state = Some(reply.state.clone());
                self.changed.store(true, Ordering::SeqCst);
                crate::events::notify();
            }
        }
        Ok(reply)
    }

    pub fn answer(&self, request: &WindowOperation) -> VmPortalReply {
        if let Err(error) = self.validate_request(request) {
            return VmPortalReply::new(
                VmPortalOutcome::Refused,
                format!("{error:#}"),
                json!({"tool":"window_control", "delivery_unknown":false}),
            );
        }
        let layout = match seeddesk_core::locations::RuntimeLocations::from_session() {
            Ok(layout) => layout,
            Err(error) => {
                return VmPortalReply::new(
                    VmPortalOutcome::Refused,
                    format!("{error:#}"),
                    json!({"tool":"window_control", "delivery_unknown":false}),
                )
            }
        };
        self.answer_for(
            request,
            &layout.resolve(crate::GENERATION_CONTROL_PATH),
            Some(&layout),
        )
    }

    #[cfg(test)]
    fn answer_at(&self, request: &WindowOperation, path: &Path) -> VmPortalReply {
        self.answer_for(request, path, None)
    }

    fn answer_for(
        &self,
        request: &WindowOperation,
        path: &Path,
        layout: Option<&seeddesk_core::locations::RuntimeLocations>,
    ) -> VmPortalReply {
        let result = self.validate_request(request).and_then(|()| {
            self.request_for(
                WindowSessionCommand::Operate {
                    request: request.clone(),
                },
                path,
                layout,
            )
        });
        match result {
            Ok(mut reply) => {
                if !matches!(request, WindowOperation::Status | WindowOperation::Release)
                    && self.revoked.load(Ordering::SeqCst)
                {
                    return VmPortalReply::new(
                        VmPortalOutcome::Revoked,
                        "Window control was stopped before this result could be delivered.",
                        json!({"tool": "window_control"}),
                    );
                }
                // Pending window identity and title are for the person's
                // confirmation only, never for an agent without that grant.
                reply.state.pending = None;
                let mut answer = VmPortalReply::new(
                    if reply.error.is_none() {
                        VmPortalOutcome::Ok
                    } else if reply
                        .delivery
                        .as_ref()
                        .is_some_and(|delivery| delivery.completed > 0)
                    {
                        VmPortalOutcome::Failed
                    } else {
                        VmPortalOutcome::Refused
                    },
                    reply
                        .error
                        .as_deref()
                        .or_else(|| pause_summary(&reply.state))
                        .unwrap_or("Window control"),
                    json!({
                        "tool": "window_control", "state": reply.state, "captured": reply.captured,
                        "delivery": reply.delivery, "broker_timing": reply.timing,
                    }),
                );
                if let Some(png) = reply.image_png_base64 {
                    answer = answer.with_image(png);
                }
                answer
            }
            Err(error) => {
                let unknown = error.is::<WindowDeliveryUnknown>();
                VmPortalReply::new(
                    if unknown {
                        VmPortalOutcome::Failed
                    } else {
                        VmPortalOutcome::Refused
                    },
                    format!("{error:#}"),
                    json!({"tool": "window_control", "delivery_unknown": unknown}),
                )
            }
        }
    }

    fn validate_request(&self, request: &WindowOperation) -> Result<()> {
        request.validate()?;
        ensure!(self.state().is_some(), "No window has been shared. The person reading this chat can use Take Over to select and confirm one.");
        Ok(())
    }
}

/// Send the first bytes of `encoded` with `descriptors`, when there are
/// any, and answer how many bytes went. Nothing is sent without them.
fn send_descriptors(
    stream: &std::os::unix::net::UnixStream,
    encoded: &[u8],
    descriptors: &[std::os::fd::BorrowedFd<'_>],
    deadline: Instant,
) -> std::io::Result<usize> {
    if descriptors.is_empty() {
        return Ok(0);
    }
    let first = &encoded[..encoded.len().min(4096)];
    loop {
        match seeddesk_core::unix_socket::send_with_descriptors(stream, first, descriptors) {
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) && !WINDOW_CONTROL_REPLY.expired(deadline) => {}
            result => return result,
        }
    }
}

pub(crate) fn pause_summary(state: &WindowSessionStatus) -> Option<&'static str> {
    (state.phase == "paused").then_some(if state.input_paused {
        "The person is using the shared window. app_call describe and call still work; input, text, snapshots, commands and presses wait until they press Resume in the Mutator window."
    } else {
        "Window control is paused. Nothing reaches the shared windows until the person presses Resume in the Mutator window."
    })
}

/// The kernel's receive timeout only ends one read early. The watchdog
/// decides whether the broker stopped answering, retaining any response
/// bytes already received before a timeout.
fn read_window_response(reader: &mut impl Read, deadline: Instant) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut response = reader.take((MAX_RESPONSE_BYTES + 1) as u64);
    loop {
        match response.read_to_end(&mut bytes) {
            Ok(_) => return Ok(bytes),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) && !WINDOW_CONTROL_REPLY.expired(deadline) => {}
            Err(error) => return Err(error),
        }
    }
}

/// Advance the slice across partial writes instead of retrying write_all, which would duplicate
/// leading bytes.
fn write_window_request(
    writer: &mut impl Write,
    mut bytes: &[u8],
    deadline: Instant,
) -> std::io::Result<()> {
    while !bytes.is_empty() {
        match writer.write(bytes) {
            Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) && !WINDOW_CONTROL_REPLY.expired(deadline) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

impl Drop for WindowGateway {
    fn drop(&mut self) {
        if self.state().is_some_and(|state| state.phase != "off") {
            let _ = self.request(WindowSessionCommand::Operate {
                request: WindowOperation::Release,
            });
        }
    }
}

pub fn tool_schema() -> Value {
    json!({"type": "object", "properties": {
        "operation": {"type": "string", "enum": ["status", "snapshot", "input", "type_text", "release", "sequence"]},
        "observe_timeout_ms": {"type": "integer", "minimum": 0, "maximum": sequence::MAX_OBSERVE_MS},
        "steps": {"type": "array", "maxItems": sequence::MAX_STEPS, "items": {
            "type": "object", "properties": {
                "kind": {"type": "string", "enum": ["key_chord", "click", "text"]},
                "codes": {"type": "array", "minItems": 1, "maxItems": 8, "uniqueItems": true,
                    "items": {"type": "integer", "minimum": 1, "maximum": 255}},
                "x": {"type": "integer", "minimum": 0}, "y": {"type": "integer", "minimum": 0},
                "button": {"type": "integer", "minimum": 272, "maximum": 276},
                "text": {"type": "string", "maxLength": 256}
            }, "required": ["kind"], "additionalProperties": false
        }},
        "window": {"type": "integer", "minimum": 1},
        "geometry": {"type": "object", "properties": {
            "epoch": {"type": "integer", "minimum": 1},
            "origin_x": {"type": "integer"}, "origin_y": {"type": "integer"},
            "width": {"type": "integer", "minimum": 1, "maximum": 8192},
            "height": {"type": "integer", "minimum": 1, "maximum": 8192},
            "scale_percent": {"type": "integer", "minimum": 1, "maximum": 100}
        }, "required": ["width", "height", "scale_percent", "epoch", "origin_x", "origin_y"], "additionalProperties": false},
        "text": {"type": "string", "maxLength": 256},
        "events": {"type": "array", "minItems": 1, "maxItems": 64, "items": {
            "type": "object", "properties": {
                "kind": {"type": "string", "enum": ["motion", "relative_motion", "button", "scroll", "key"]},
                "x": {"type": "integer", "minimum": 0}, "y": {"type": "integer", "minimum": 0},
                "dx": {"type": "integer", "minimum": -4096, "maximum": 4096},
                "dy": {"type": "integer", "minimum": -4096, "maximum": 4096},
                "button": {"type": "integer", "minimum": 272, "maximum": 276},
                "pressed": {"type": "boolean"}, "horizontal": {"type": "integer", "minimum": -20, "maximum": 20},
                "vertical": {"type": "integer", "minimum": -20, "maximum": 20},
                "code": {"type": "integer", "minimum": 1, "maximum": 255}
            }, "required": ["kind"], "additionalProperties": false
        }}
    }, "required": ["operation"], "additionalProperties": false})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::test_deadline;
    use std::os::unix::net::UnixListener;

    #[test]
    fn a_lost_input_acknowledgement_is_never_a_safe_retry() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("window-control.sock");
        let gateway = WindowGateway::default();
        gateway.revoked.store(false, Ordering::SeqCst);
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(!seeddesk_test_seal::hang_guard::passed(deadline));
                        assert!(seeddesk_wait::ready(
                            &listener,
                            seeddesk_wait::Interest::Readable,
                            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                        )
                        .unwrap());
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request["request"]["request"]["operation"], "type_text");
            // The peer received everything and could have acted, then closed
            // before the acknowledgement reached the caller.
        });
        let request = WindowSessionCommand::Operate {
            request: serde_json::from_value(json!({"operation":"type_text", "window":1,
                "geometry":{"epoch":1,"origin_x":0,"origin_y":0,"width":100,"height":100,"scale_percent":100}, "text":"once"})).unwrap(),
        };
        let error = gateway.request_at(request, &path).unwrap_err();
        server.join().unwrap();
        assert!(error.is::<WindowDeliveryUnknown>());
        assert!(error.to_string().contains("do not repeat"));
    }

    fn answer_once(path: &Path, reply: Value) -> std::thread::JoinHandle<()> {
        let listener = UnixListener::bind(path).unwrap();
        listener.set_nonblocking(true).unwrap();
        std::thread::spawn(move || {
            let deadline = test_deadline(Duration::from_secs(5));
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(!seeddesk_test_seal::hang_guard::passed(deadline));
                        assert!(seeddesk_wait::ready(
                            &listener,
                            seeddesk_wait::Interest::Readable,
                            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                        )
                        .unwrap());
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            stream
                .write_all(&serde_json::to_vec(&reply).unwrap())
                .unwrap();
        })
    }

    #[test]
    fn the_agent_is_told_what_still_works_while_control_is_paused() {
        for (input_paused, told, not_told) in [
            (
                true,
                "The person is using the shared window",
                "Nothing reaches",
            ),
            (false, "Nothing reaches the shared windows", "still work"),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("window-control.sock");
            let gateway = WindowGateway::default();
            gateway.revoked.store(false, Ordering::SeqCst);
            let state = json!({
                "session": gateway.session, "epoch": 3, "phase": "paused",
                "windows": [], "pending": null, "detail": null, "input_paused": input_paused,
            });
            *gateway.state.lock().unwrap() = Some(serde_json::from_value(state.clone()).unwrap());
            let server = answer_once(
                &path,
                json!({
                    "version": crate::GENERATION_CONTROL_VERSION, "status": "window_session",
                    "reply": {"state": state, "image_png_base64": null, "captured": null}
                }),
            );
            let reply = gateway.answer_at(&WindowOperation::Status, &path);
            server.join().unwrap();
            assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
            assert!(reply.summary.contains(told), "{}", reply.summary);
            assert!(!reply.summary.contains(not_told), "{}", reply.summary);
            assert!(reply.summary.contains("Resume"), "{}", reply.summary);
            assert_eq!(
                reply.data["state"]["input_paused"]
                    .as_bool()
                    .unwrap_or(false),
                input_paused
            );
            *gateway.state.lock().unwrap() = None;
        }
    }

    #[test]
    fn agent_status_cannot_erase_the_persons_pending_confirmation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("window-control.sock");
        let gateway = WindowGateway::default();
        let pending: WindowSessionStatus = serde_json::from_value(json!({
            "session": gateway.session, "epoch": 2, "phase": "confirmation",
            "windows": [], "pending": {"window": 17, "title": "Selected window",
                "hidden": false, "input_ready": false, "geometry": {
                    "epoch": 2, "origin_x": 0, "origin_y": 0,
                    "width": 640, "height": 480, "scale_percent": 100}},
            "detail": null
        }))
        .unwrap();
        *gateway.state.lock().unwrap() = Some(pending.clone());
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut redacted = pending.clone();
        redacted.pending = None;
        let server = std::thread::spawn(move || {
            let deadline = test_deadline(Duration::from_secs(5));
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            !seeddesk_test_seal::hang_guard::passed(deadline),
                            "status was not requested"
                        );
                        assert!(seeddesk_wait::ready(
                            &listener,
                            seeddesk_wait::Interest::Readable,
                            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                        )
                        .unwrap());
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request["request"]["request"]["operation"], "status");
            serde_json::to_writer(
                &mut stream,
                &json!({
                    "version": crate::GENERATION_CONTROL_VERSION, "status": "window_session",
                    "reply": {"state": redacted, "image_png_base64": null, "captured": null}
                }),
            )
            .unwrap();
        });
        let reply = gateway
            .request_at(
                WindowSessionCommand::Operate {
                    request: WindowOperation::Status,
                },
                &path,
            )
            .unwrap();
        server.join().unwrap();
        assert!(
            reply.state.pending.is_none(),
            "the agent must not see the selection"
        );
        assert_eq!(gateway.state(), Some(pending));
        assert!(!gateway.changed.load(Ordering::SeqCst));
        *gateway.state.lock().unwrap() = None;
    }

    /// Verifies bare refusal (no window state or image) before any grant or after a cancelled
    /// picker; the compositor's own refusal is covered by headless session test
    /// `take_over_grants_scopes_pauses_and_releases_exactly_the_confirmed_windows`.
    #[test]
    fn an_agent_asking_before_any_grant_is_refused_with_nothing_of_a_window() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("window-control.sock");
        let gateway = WindowGateway::default();
        let assert_bare_refusal = |reply: VmPortalReply, what: &str| {
            assert_eq!(reply.outcome, VmPortalOutcome::Refused, "{what}: {reply:?}");
            assert!(reply.data.get("state").is_none(), "{what}: {reply:?}");
            assert!(
                reply.image_png_base64.is_none() && reply.images_png_base64.is_empty(),
                "{what} returned an image"
            );
        };
        // Nothing was ever shared, so nothing is asked of the compositor.
        assert_bare_refusal(
            gateway.answer_at(&WindowOperation::Status, &path),
            "status before Take Over",
        );

        // The person opened the picker and cancelled it; the compositor
        // refuses the agent's status.
        *gateway.state.lock().unwrap() = Some(
            serde_json::from_value(json!({
                "session": gateway.session, "epoch": 1, "phase": "off",
                "windows": [], "pending": null, "detail": null
            }))
            .unwrap(),
        );
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let deadline = test_deadline(Duration::from_secs(5));
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            !seeddesk_test_seal::hang_guard::passed(deadline),
                            "status was not requested"
                        );
                        assert!(seeddesk_wait::ready(
                            &listener,
                            seeddesk_wait::Interest::Readable,
                            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                        )
                        .unwrap());
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request["request"]["request"]["operation"], "status");
            serde_json::to_writer(
                &mut stream,
                &json!({
                    "version": crate::GENERATION_CONTROL_VERSION, "status": "rejected",
                    "reason": "No window is shared with this chat."
                }),
            )
            .unwrap();
        });
        assert_bare_refusal(
            gateway.answer_at(&WindowOperation::Status, &path),
            "status after a cancelled pick",
        );
        server.join().unwrap();
        *gateway.state.lock().unwrap() = None;
    }

    #[test]
    fn badge_presses_stay_unanswered_until_a_window_answers_them_once_per_grant() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("window-control.sock");
        let gateway = WindowGateway::default();
        let inspect = |phase: &str, presses: u64| {
            let server = answer_once(
                &path,
                json!({
                    "version": crate::GENERATION_CONTROL_VERSION,
                    "status": "window_session",
                    "reply": {"state": {"session": gateway.session, "epoch": 2, "phase": phase,
                        "windows": [], "pending": null, "detail": null,
                        "badge_presses": presses},
                        "image_png_base64": null, "captured": null}
                }),
            );
            gateway
                .request_at(WindowSessionCommand::Inspect, &path)
                .unwrap();
            server.join().unwrap();
            std::fs::remove_file(&path).unwrap();
        };
        assert_eq!(gateway.badge_answered(), None, "nothing was ever shared");
        inspect("active", 0);
        assert_eq!(gateway.badge_answered(), None, "no badge was pressed");
        inspect("active", 2);
        inspect("active", 2);
        assert_eq!(gateway.badge_answered(), Some(0), "two presses wait");
        gateway.answer_badge(2);
        gateway.answer_badge(1);
        assert_eq!(gateway.badge_answered(), Some(2), "both are answered");
        inspect("active", 3);
        assert_eq!(gateway.badge_answered(), Some(2), "a third press waits");

        inspect("off", 0);
        inspect("picking", 0);
        gateway.answer_badge(3);
        inspect("active", 1);
        assert_eq!(
            gateway.badge_answered(),
            Some(0),
            "an answer to the ended grant's presses answered the new one's"
        );
        *gateway.state.lock().unwrap() = None;
    }

    #[test]
    fn failed_release_blocks_access_until_a_retried_release_is_acknowledged() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("window-control.sock");
        let gateway = WindowGateway::default();
        gateway.revoked.store(false, Ordering::SeqCst);
        let release = || WindowSessionCommand::Operate {
            request: WindowOperation::Release,
        };
        // The compositor is unavailable when the person presses Stop.
        assert!(gateway.request_at(release(), &path).is_err());
        assert!(gateway.revoked.load(Ordering::SeqCst));
        assert!(gateway.release_pending.load(Ordering::SeqCst));
        assert!(gateway
            .request_at(WindowSessionCommand::Pick, &path)
            .unwrap_err()
            .to_string()
            .contains("still stopping"));

        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let deadline = test_deadline(Duration::from_secs(5));
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            !seeddesk_test_seal::hang_guard::passed(deadline),
                            "release was not retried"
                        );
                        assert!(seeddesk_wait::ready(
                            &listener,
                            seeddesk_wait::Interest::Readable,
                            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                        )
                        .unwrap());
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request["request"]["request"]["operation"], "release");
            serde_json::to_writer(
                &mut stream,
                &json!({
                    "version": crate::GENERATION_CONTROL_VERSION,
                    "status": "window_session",
                    "reply": {"state": {"session": request["session"], "epoch": 2,
                        "phase": "off", "windows": [], "pending": null, "detail": null},
                        "image_png_base64": null, "captured": null}
                }),
            )
            .unwrap();
        });
        assert_eq!(
            gateway.request_at(release(), &path).unwrap().state.phase,
            "off"
        );
        server.join().unwrap();
        assert!(!gateway.release_pending.load(Ordering::SeqCst));
        assert!(gateway.revoked.load(Ordering::SeqCst));
    }
}

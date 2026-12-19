//! One content-free, best-effort diagnostic at the existing owner exit.
use super::*;
use serde::Serialize;

pub const MAX_BYTES: usize = 1024;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    CommandWriteFailed,
    NativeFailed,
    EventStreamEnded,
    SupervisorExited,
    FailedDiscoverRetry,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Starting,
    Ready,
    Failed,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Domain {
    Gio,
    Tls,
    LinuxWaitStatus,
    LinuxErrno,
    Other,
}

#[derive(Serialize)]
struct NativeFact {
    domain: Domain,
    code: i32,
}
impl From<&NativeFailure> for NativeFact {
    fn from(native: &NativeFailure) -> Self {
        Self {
            domain: match native.domain.as_str() {
                "g-io-error-quark" => Domain::Gio,
                "g-tls-error-quark" => Domain::Tls,
                "linux-wait-status" => Domain::LinuxWaitStatus,
                "posix-errno" | "linux-errno" => Domain::LinuxErrno,
                _ => Domain::Other,
            },
            code: native.code,
        }
    }
}

#[derive(Serialize)]
struct FailureFact {
    specific: bool,
    kind: FailureKind,
    native: Option<NativeFact>,
}

#[derive(Serialize)]
struct ExitReceipt<'a> {
    event: &'static str,
    service: &'a str,
    reason: Reason,
    phase: lifecycle::Phase,
    readiness: State,
    ever_ready: bool,
    failure: Option<FailureFact>,
    component: Option<lifecycle::Component>,
    supervisor_status: Option<i32>,
}

pub fn encode(model: &Service, reason: Reason) -> Option<String> {
    // Service identity is generated locally. Refuse rather than serialize an
    // unexpected string if a future caller changes that ownership invariant.
    if !valid_epoch(&model.service) {
        return None;
    }
    let (readiness, failure) = match &model.readiness {
        Readiness::Starting => (State::Starting, None),
        Readiness::Ready => (State::Ready, None),
        Readiness::Failed { failure } => (
            State::Failed,
            Some(FailureFact {
                specific: model.native_receipt.specific,
                kind: failure.kind,
                native: failure.native.as_ref().map(NativeFact::from),
            }),
        ),
    };
    // Only the fixed enums, numbers and validated opaque service identity
    // reach the encoder. In particular, Failure.message and unknown native
    // domain strings never enter the journal, even when supplied by a backend.
    let message = serde_json::to_string(&ExitReceipt {
        event: "gvfs_owner_exit",
        service: &model.service,
        reason,
        phase: model.native_receipt.phase,
        readiness,
        ever_ready: model.native_receipt.ever_ready,
        failure,
        component: model.native_receipt.component,
        supervisor_status: model.native_receipt.status,
    })
    .ok()?;
    (message.len() <= MAX_BYTES).then_some(message)
}

pub fn finish_exit<R>(
    shared: &Shared,
    reason: Reason,
    sink: impl FnOnce(&str, u8) -> std::io::Result<()>,
    exit: impl FnOnce(i32) -> R,
) -> R {
    let message = encode(&shared.lock().unwrap(), reason);
    if let Some(message) = message {
        // The existing journald sender is nonblocking. Failure is deliberately
        // ignored: admission, retry and any wait would alter owner recovery.
        // Neither journal I/O nor exit holds the service model mutex.
        let _ = sink(&message, 3);
    }
    exit(1)
}

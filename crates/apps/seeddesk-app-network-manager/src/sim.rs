//! Deliberate SIM PIN/PUK recovery with no automatic retries: submits one snapshot once and pairs
//! the reply with a fresh readback.
//! Opening another form or cancelling invalidates late replies and cancels queued work.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use seeddesk_app_services::wait::Flag;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    Unknown,
    None,
    Pin,
    Puk,
    /// PIN2, PUK2, network and provider locks are outside this operation.
    Unsupported(u32),
}

impl Lock {
    pub fn from_code(code: u32) -> Self {
        match code {
            0 => Self::Unknown,
            1 => Self::None,
            2 => Self::Pin,
            4 => Self::Puk,
            other => Self::Unsupported(other),
        }
    }

    pub fn code(self) -> u32 {
        match self {
            Self::Unknown => 0,
            Self::None => 1,
            Self::Pin => 2,
            Self::Puk => 4,
            Self::Unsupported(code) => code,
        }
    }
}

/// Object paths belong to these exact service incarnations. ICCID adds a
/// fail-closed check for providers that keep a SIM object across a SIM change.
#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub network_owner: String,
    pub device: String,
    pub modem_owner: String,
    pub modem: String,
    pub sim: String,
    pub sim_identifier: Option<String>,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("device", &self.device)
            .field("network_owner", &self.network_owner)
            .field("modem_owner", &self.modem_owner)
            .field("modem", &self.modem)
            .field("sim", &self.sim)
            .field("has_sim_identifier", &self.sim_identifier.is_some())
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub target: Target,
    pub lock: Lock,
    /// The provider's dictionary, never an inferred decrement or reset.
    pub retries: BTreeMap<u32, u32>,
    /// Older providers may omit Active. A reported inactive SIM is refused.
    pub active: Option<bool>,
}

impl Snapshot {
    pub fn remaining(&self) -> Option<u32> {
        // libmm's unknown marker and MBIM's unknown marker are not attempt budgets.
        self.retries
            .get(&self.lock.code())
            .copied()
            .filter(|count| !matches!(*count, 999 | u32::MAX))
    }

    pub fn can_submit(&self) -> Result<(), Failure> {
        match self.lock {
            Lock::None => return Err(Failure::AlreadyUnlocked),
            Lock::Unknown => return Err(Failure::UnknownLock),
            Lock::Unsupported(_) => return Err(Failure::UnsupportedLock),
            Lock::Pin | Lock::Puk => {}
        }
        if self.active == Some(false) {
            return Err(Failure::InactiveSim);
        }
        if self
            .target
            .sim_identifier
            .as_ref()
            .is_none_or(String::is_empty)
        {
            return Err(Failure::UnknownIdentity);
        }
        match self.remaining() {
            None => Err(Failure::UnknownRetries),
            Some(0) => Err(Failure::Exhausted),
            Some(_) => Ok(()),
        }
    }
}

/// Owned form/queue text. Debug never prints a PIN, PUK or confirmation.
/// Wiping covers this owned buffer; D-Bus and the installed modem service may
/// make their own transport copies. This is not an allocator or swap guarantee.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(text: String) -> Self {
        Self(text)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn clear(&mut self) {
        seeddesk_app_services::keyring::wipe_text(&mut self.0);
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret([redacted])")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.clear();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Credentials {
    Pin(Secret),
    Puk {
        puk: Secret,
        new_pin: Secret,
        confirmation: Secret,
    },
}

impl Credentials {
    pub fn validate(&self, lock: Lock) -> Result<(), Failure> {
        match (self, lock) {
            (Self::Pin(pin), Lock::Pin) => pin_digits(pin.as_str()),
            (
                Self::Puk {
                    puk,
                    new_pin,
                    confirmation,
                },
                Lock::Puk,
            ) => {
                if puk.as_str().len() != 8 || !puk.as_str().bytes().all(|b| b.is_ascii_digit()) {
                    return Err(Failure::InvalidPuk);
                }
                pin_digits(new_pin.as_str())?;
                if new_pin != confirmation {
                    return Err(Failure::ConfirmationMismatch);
                }
                Ok(())
            }
            _ => Err(Failure::LockChanged),
        }
    }
}

fn pin_digits(pin: &str) -> Result<(), Failure> {
    if (4..=8).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit()) {
        Ok(())
    } else {
        Err(Failure::InvalidPin)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    MissingNetworkManager,
    MissingModemManager,
    NotModem,
    NoSim,
    UnknownIdentity,
    UnknownLock,
    UnknownRetries,
    InactiveSim,
    AlreadyUnlocked,
    UnsupportedLock,
    Exhausted,
    InvalidPin,
    InvalidPuk,
    ConfirmationMismatch,
    TargetChanged,
    LockChanged,
    RetriesChanged,
    Denied,
    Unsupported,
    IncorrectCode,
    Refused,
    Unavailable,
    InvalidReply,
    Transport,
    Cancelled,
    Busy,
    ReadRequired,
    AlreadyHandled,
}

impl Failure {
    /// Static locale keys only: never include remote detail that could echo a code.
    pub fn message(self) -> &'static str {
        match self {
            Self::MissingNetworkManager => "NetworkManager is not running. Reopen SIM recovery when it is available.",
            Self::MissingModemManager => "ModemManager is not running. SIM recovery needs an already installed, running ModemManager service.",
            Self::NotModem => "The selected device is not a supported ModemManager modem.",
            Self::NoSim => "The modem does not report a SIM card.",
            Self::UnknownIdentity => "The modem cannot identify this SIM while it is locked. This form cannot safely send a code.",
            Self::UnknownLock => "The modem has not reported the SIM lock state. Read it again before sending a code.",
            Self::UnknownRetries => "The modem has not reported remaining attempts for this lock. This form cannot safely send a code.",
            Self::InactiveSim => "This SIM is not active in the modem.",
            Self::AlreadyUnlocked => "The modem reports that the SIM is already unlocked.",
            Self::UnsupportedLock => "This lock cannot be recovered here. Only the SIM PIN and SIM PUK are supported.",
            Self::Exhausted => "The modem reports no attempts remaining for this code. Contact the SIM provider for recovery.",
            Self::InvalidPin => "Enter a PIN containing 4 to 8 digits.",
            Self::InvalidPuk => "Enter the 8-digit PUK supplied by your SIM provider.",
            Self::ConfirmationMismatch => "The new PIN and its confirmation do not match.",
            Self::TargetChanged => "The modem service, device or SIM changed. Reopen SIM recovery before sending a code.",
            Self::LockChanged => "The SIM lock changed. Read its current state before sending another code.",
            Self::RetriesChanged => "The reported number of attempts changed. Review the current state before sending a code.",
            Self::Denied => "This session is not allowed to unlock the SIM. Complete system authorization before trying again.",
            Self::Unsupported => "The installed modem service or this modem does not support this recovery operation.",
            Self::IncorrectCode => "The modem refused the code. Review the current lock and remaining attempts before trying again.",
            Self::Refused => "The modem refused SIM recovery. Review its current state before trying again.",
            Self::Unavailable => "The selected modem or SIM is no longer available. Reopen SIM recovery.",
            Self::InvalidReply => "The modem service did not return a usable SIM description.",
            Self::Transport => "The modem service stopped answering. Read the SIM state before deciding whether to try again.",
            Self::Cancelled => "SIM recovery was cancelled before a code was sent.",
            Self::Busy => "A SIM recovery request is already pending.",
            Self::ReadRequired => "Read the current SIM state before sending a code.",
            Self::AlreadyHandled => "This recovery request has already been handled. Read the current SIM state before sending another code.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Read {
        device: String,
    },
    Submit {
        shown: Box<Snapshot>,
        credentials: Credentials,
    },
}

/// A reply to the one mutation. Uncertain includes any transport/protocol
/// failure after dispatch; it must never be turned into an automatic retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Accepted,
    Rejected(Failure),
    Uncertain,
}

impl Reply {
    pub fn message(self) -> &'static str {
        match self {
            Self::Accepted => "The modem accepted the recovery request. Review its current SIM state below.",
            Self::Rejected(reason) => reason.message(),
            Self::Uncertain => "The code may have been tried, but the reply was lost. Review the SIM state before deciding whether to try again.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Read(Result<Snapshot, Failure>),
    NotSent {
        reason: Failure,
        current: Option<Snapshot>,
    },
    Attempted {
        reply: Reply,
        current: Result<Snapshot, Failure>,
    },
}

impl Outcome {
    pub fn snapshot(&self) -> Option<&Snapshot> {
        match self {
            Self::Read(Ok(current))
            | Self::NotSent {
                current: Some(current),
                ..
            }
            | Self::Attempted {
                current: Ok(current),
                ..
            } => Some(current),
            _ => None,
        }
    }

    pub fn reports_unlocked(&self) -> bool {
        self.snapshot().is_some_and(|s| s.lock == Lock::None)
    }
}

pub trait Provider {
    fn read(&mut self, device: &str) -> Result<Snapshot, Failure>;
    fn send(&mut self, target: &Target, credentials: &Credentials) -> Reply;
}

/// One request, with no retry path and no guessed state after a mutation.
pub fn perform(
    provider: &mut impl Provider,
    action: &Action,
    cancelled: impl Fn() -> bool,
) -> Outcome {
    if cancelled() {
        return Outcome::NotSent {
            reason: Failure::Cancelled,
            current: None,
        };
    }
    let Action::Submit { shown, credentials } = action else {
        let Action::Read { device } = action else {
            unreachable!()
        };
        return Outcome::Read(provider.read(device));
    };
    let refuse = |reason, current| Outcome::NotSent { reason, current };
    if let Err(reason) = credentials
        .validate(shown.lock)
        .and_then(|()| shown.can_submit())
    {
        return refuse(reason, None);
    }
    let current = match provider.read(&shown.target.device) {
        Ok(current) => current,
        Err(reason) => return refuse(reason, None),
    };
    if current.target != shown.target {
        // Do not present a replacement SIM's lock as the selected SIM's state.
        return refuse(Failure::TargetChanged, None);
    }
    let refusal = if current.lock != shown.lock {
        Some(Failure::LockChanged)
    } else if current.retries != shown.retries {
        Some(Failure::RetriesChanged)
    } else {
        current.can_submit().err()
    };
    if let Some(reason) = refusal {
        return refuse(reason, Some(current));
    }
    // Cancel during validation prevents the mutation. Once dispatched, neither
    // cancellation nor a lost reply can retract a physical unlock attempt.
    if cancelled() {
        return refuse(Failure::Cancelled, Some(current));
    }
    let reply = provider.send(&current.target, credentials);
    // Always read back, even after denial or an uncertain transport outcome.
    // A replacement device's state must never be attributed to this request.
    let current = provider.read(&shown.target.device).and_then(|current| {
        if current.target == shown.target {
            Ok(current)
        } else {
            Err(Failure::TargetChanged)
        }
    });
    Outcome::Attempted { reply, current }
}

/// Request clones share their one-use guard. Re-delivery of the same queued
/// request can never consume another attempt, even after a lost reply.
pub fn perform_request(provider: &mut impl Provider, request: &Request) -> Outcome {
    if request.started.swap(true, Ordering::AcqRel) {
        return Outcome::NotSent {
            reason: Failure::AlreadyHandled,
            current: None,
        };
    }
    perform(provider, &request.action, || request.is_cancelled())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket(u64);

// Tickets must also distinguish forms recreated in one Settings process. An
// older form's result can remain queued while a new Conversation is created.
static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

fn next_ticket() -> Result<Ticket, Failure> {
    let mut ticket = NEXT_TICKET.load(Ordering::Relaxed);
    loop {
        let next = ticket.checked_add(1).ok_or(Failure::Busy)?;
        match NEXT_TICKET.compare_exchange_weak(ticket, next, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => return Ok(Ticket(ticket)),
            Err(observed) => ticket = observed,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub ticket: Ticket,
    pub action: Action,
    cancelled: Arc<Flag>,
    started: Arc<AtomicBool>,
}

impl PartialEq for Request {
    fn eq(&self, other: &Self) -> bool {
        self.ticket == other.ticket
            && self.action == other.action
            && Arc::ptr_eq(&self.cancelled, &other.cancelled)
    }
}

impl Request {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.is_raised()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Closed,
    Loading,
    Ready(Snapshot),
    Pending(Snapshot),
    Finished(Outcome),
    /// A sent request cannot be undone by closing its form.
    Cancelled {
        submission_was_pending: bool,
    },
}

#[derive(Debug, Default)]
pub struct Conversation {
    pub phase: Phase,
    pending: Option<(Ticket, Arc<Flag>)>,
}

impl Conversation {
    pub fn read(&mut self, device: String) -> Result<Request, Failure> {
        self.cancel();
        let (ticket, cancelled) = self.allocate()?;
        self.phase = Phase::Loading;
        Ok(Self::request(ticket, Action::Read { device }, cancelled))
    }

    /// The caller moves its draft into this action; the conversation itself
    /// retains no code. A validation failure leaves the draft with the caller.
    pub fn submit(&mut self, credentials: Credentials) -> Result<Request, (Failure, Credentials)> {
        let shown = match &self.phase {
            Phase::Ready(shown) => shown,
            Phase::Loading | Phase::Pending(_) => return Err((Failure::Busy, credentials)),
            _ => return Err((Failure::ReadRequired, credentials)),
        };
        if let Err(reason) = credentials
            .validate(shown.lock)
            .and_then(|()| shown.can_submit())
        {
            return Err((reason, credentials));
        }
        let shown = shown.clone();
        // Allocate before moving the draft, so allocation failure can return it.
        let (ticket, cancelled) = match self.allocate() {
            Ok(allocated) => allocated,
            Err(reason) => return Err((reason, credentials)),
        };
        self.phase = Phase::Pending(shown.clone());
        Ok(Self::request(
            ticket,
            Action::Submit {
                shown: Box::new(shown),
                credentials,
            },
            cancelled,
        ))
    }

    fn allocate(&mut self) -> Result<(Ticket, Arc<Flag>), Failure> {
        let cancelled = Arc::new(Flag::new().map_err(|_| Failure::Transport)?);
        let ticket = next_ticket()?;
        self.pending = Some((ticket, cancelled.clone()));
        Ok((ticket, cancelled))
    }

    fn request(ticket: Ticket, action: Action, cancelled: Arc<Flag>) -> Request {
        Request {
            ticket,
            action,
            cancelled,
            started: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn finish(&mut self, ticket: Ticket, outcome: Outcome) -> bool {
        if self.pending.as_ref().map(|(ticket, _)| *ticket) != Some(ticket) {
            return false;
        }
        let compatible = matches!(
            (&self.phase, &outcome),
            (Phase::Loading, Outcome::Read(_) | Outcome::NotSent { .. })
                | (
                    Phase::Pending(_),
                    Outcome::NotSent { .. } | Outcome::Attempted { .. }
                )
        );
        if !compatible {
            return false;
        }
        self.pending = None;
        self.phase = match outcome {
            Outcome::Read(Ok(snapshot)) => Phase::Ready(snapshot),
            outcome => Phase::Finished(outcome),
        };
        true
    }

    /// No code is sent by cancel. The worker checks the shared flag immediately
    /// before dispatch; an already dispatched request still requires readback.
    pub fn cancel(&mut self) {
        if matches!(self.phase, Phase::Cancelled { .. }) {
            return;
        }
        let submission_was_pending = matches!(self.phase, Phase::Pending(_));
        if let Some((_, flag)) = self.pending.take() {
            flag.raise();
        }
        self.phase = Phase::Cancelled {
            submission_was_pending,
        };
    }
}

impl Drop for Conversation {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Named, entirely synthetic states for Settings' debug fixtures. These paths
/// deliberately cannot pass the installed-provider device-path validation.
/// No sample contains a usable code or opens a provider.
#[cfg(any(test, feature = "test-support"))]
pub fn synthetic_samples() -> Vec<(&'static str, Outcome)> {
    let base = Snapshot {
        target: Target {
            network_owner: ":synthetic.nm".into(),
            device: "/synthetic/device".into(),
            modem_owner: ":synthetic.mm".into(),
            modem: "/synthetic/modem".into(),
            sim: "/synthetic/sim".into(),
            sim_identifier: Some("synthetic-only".into()),
        },
        lock: Lock::Pin,
        retries: BTreeMap::from([(2, 3), (4, 10)]),
        active: Some(true),
    };
    let mut samples = vec![];
    for (name, lock, count) in [
        ("PIN required", Lock::Pin, Some(3)),
        ("last PIN attempt", Lock::Pin, Some(1)),
        ("PUK required", Lock::Puk, Some(10)),
        ("PUK exhausted", Lock::Puk, Some(0)),
        ("retry count unknown", Lock::Pin, None),
        ("unlocked", Lock::None, None),
        ("lock unknown", Lock::Unknown, None),
        ("PIN2 unsupported", Lock::Unsupported(3), Some(3)),
    ] {
        let mut snapshot = base.clone();
        snapshot.lock = lock;
        snapshot.retries = count
            .map(|count| (lock.code(), count))
            .into_iter()
            .collect();
        samples.push((name, Outcome::Read(Ok(snapshot))));
    }
    let mut unidentified = base.clone();
    unidentified.target.sim_identifier = None;
    samples.push(("SIM identity unavailable", Outcome::Read(Ok(unidentified))));
    for (name, reason) in [
        ("provider absent", Failure::MissingModemManager),
        ("SIM absent", Failure::NoSim),
        ("authorization denied", Failure::Denied),
        ("device changed", Failure::TargetChanged),
    ] {
        samples.push((name, Outcome::Read(Err(reason))));
    }
    samples.push((
        "uncertain attempt",
        Outcome::Attempted {
            reply: Reply::Uncertain,
            current: Ok(base),
        },
    ));
    samples.push((
        "readback unavailable",
        Outcome::Attempted {
            reply: Reply::Accepted,
            current: Err(Failure::Transport),
        },
    ));
    samples
}

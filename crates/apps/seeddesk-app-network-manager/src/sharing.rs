//! Explicit current-WPA2 PSK handoff: Prepare reads metadata only, while Reveal alone asks NM for a
//! persistent PSK.
//! No clipboard, serialization, file export, keyring write, or QR path exists.
use super::{
    model::{Kind, Machine, Security, State},
    radio::Cancellation,
};
use std::{
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub const SECRET_LIFETIME: Duration = Duration::from_secs(90);
pub(super) use seeddesk_app_services::keyring::wipe_text;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub owner: String,
    pub device: String,
    pub interface: String,
    pub hardware_address: String,
    pub active: String,
    pub access_point: String,
    pub ssid: Vec<u8>,
}
impl Target {
    /// Capture what the person selected, before asynchronous dispatch can replace it.
    pub fn current(machine: &Machine, device: &str) -> Result<Self, Failure> {
        let device = machine
            .devices
            .iter()
            .find(|d| d.path == device)
            .ok_or(Failure::Changed)?;
        let network = device.joined().ok_or(Failure::NotConnected)?;
        if device.kind != Kind::Wireless || device.state != State::Connected {
            return Err(Failure::NotConnected);
        }
        if network.security != Security::Wpa2 || simple_ssid(&network.raw_name).is_none() {
            return Err(Failure::Unsupported);
        }
        if machine.manager_owner.is_empty() {
            return Err(Failure::Unavailable);
        }
        Ok(Self {
            owner: machine.manager_owner.clone(),
            device: device.path.clone(),
            interface: device.interface.clone(),
            hardware_address: device.hardware_address.clone(),
            active: device
                .active
                .as_ref()
                .ok_or(Failure::NotConnected)?
                .path
                .clone(),
            access_point: network.path.clone(),
            ssid: network.raw_name.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub target: Target,
    pub device_udi: String,
    pub access_point_address: String,
    pub profile: String,
    pub uuid: String,
    pub version: u64,
    pub ssid: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Prepare {
        target: Target,
        cancel: Cancellation,
    },
    Reveal {
        candidate: Candidate,
        cancel: Cancellation,
    },
}
impl Action {
    pub fn cancel(&self) {
        self.cancellation().cancel();
    }
    pub fn cancellation(&self) -> &Cancellation {
        match self {
            Self::Prepare { cancel, .. } | Self::Reveal { cancel, .. } => cancel,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Unavailable,
    NotConnected,
    Unsupported,
    VersionUnavailable,
    NotPersistent,
    AgentOwned,
    Denied,
    Missing,
    InvalidSecret,
    Changed,
    Cancelled,
    Expired,
}
impl Failure {
    pub fn message(self) -> &'static str {
        match self {
            Self::Unavailable => "The network service could not answer. Refresh before trying again.",
            Self::NotConnected => "This Wi-Fi device is no longer connected.",
            Self::Unsupported => "Sharing is available here for a visible WPA2-Personal network with a readable name.",
            Self::VersionUnavailable => "This network service cannot verify the saved profile version needed for sharing.",
            Self::NotPersistent => "This connection has no NetworkManager-owned persistent passphrase to share.",
            Self::AgentOwned => "Another credential agent owns this passphrase. It is not available for sharing here.",
            Self::Denied => "NetworkManager did not authorize reading this passphrase. Being connected does not grant permission to share it.",
            Self::Missing => "NetworkManager has no available saved passphrase for this connection.",
            Self::InvalidSecret => "The saved credential is not a supported WPA2 passphrase.",
            Self::Changed => "The connection, saved profile or network service changed. Reopen sharing for the current connection.",
            Self::Cancelled => "Sharing was cancelled.",
            Self::Expired => "The shared details expired. Reveal them again if still needed.",
        }
    }
}

pub fn simple_ssid(bytes: &[u8]) -> Option<&str> {
    let name = std::str::from_utf8(bytes).ok()?;
    (!name.trim().is_empty() && !name.chars().any(char::is_control)).then_some(name)
}

struct Contents {
    text: String,
    expires: Instant,
}
impl Contents {
    fn clear(&mut self) {
        wipe_text(&mut self.text);
    }
}
impl Drop for Contents {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Clones share one revocable allocation and one deadline, never copied plaintext.
#[derive(Clone)]
pub struct Secret(Arc<Mutex<Contents>>);
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([redacted])")
    }
}
impl PartialEq for Secret {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Secret {}
impl Secret {
    pub fn new(mut text: String, now: Instant) -> Result<Self, Failure> {
        let bytes = text.as_bytes();
        let valid =
            (bytes.len() >= 8 && bytes.len() <= 63 && bytes.iter().all(|b| (32..=126).contains(b)))
                || (bytes.len() == 64 && bytes.iter().all(u8::is_ascii_hexdigit));
        if !valid {
            wipe_text(&mut text);
            return Err(Failure::InvalidSecret);
        }
        Ok(Self(Arc::new(Mutex::new(Contents {
            text,
            expires: now + SECRET_LIFETIME,
        }))))
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Contents> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub fn revoke(&self) {
        self.lock().clear();
    }
    /// Use an uncached painter; do not put the borrowed value in text/history caches.
    pub fn with_text<T>(&self, now: Instant, use_text: impl FnOnce(&str) -> T) -> Option<T> {
        let mut contents = self.lock();
        if now >= contents.expires {
            contents.clear();
        }
        if contents.text.is_empty() {
            return None;
        }
        Some(use_text(&contents.text))
    }
    pub fn is_live(&self, now: Instant) -> bool {
        self.with_text(now, |_| ()).is_some()
    }
    fn deadline(&self) -> Instant {
        self.lock().expires
    }
}

/// Expiry is independent of bus calls: an authorization dialog or a long radio
/// transaction cannot keep plaintext alive. The timer sleeps when idle and
/// starts lazily only after a successful secret read. Teardown revokes and joins.
#[derive(Default)]
pub struct Leases {
    state: Arc<seeddesk_app_services::wait::Shared<LeaseState>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
#[derive(Default)]
struct LeaseState {
    secrets: Vec<Secret>,
    stopped: bool,
    generation: u64,
}
impl Leases {
    pub fn retain(&mut self, secret: Secret) -> Result<(), Failure> {
        if self.thread.is_none() {
            let state = self.state.clone();
            self.thread = Some(
                std::thread::Builder::new()
                    .name("settings-share-expiry".into())
                    .spawn(move || {
                        let mut guard = state.lock();
                        while !guard.stopped {
                            guard
                                .secrets
                                .retain(|secret| secret.is_live(Instant::now()));
                            let next = guard.secrets.iter().map(Secret::deadline).min();
                            let seen = guard.generation;
                            guard = if let Some(next) = next {
                                state
                                    .wait_until_guard(
                                        guard,
                                        &|| {
                                            let remaining =
                                                next.saturating_duration_since(Instant::now());
                                            (!remaining.is_zero()).then_some(remaining)
                                        },
                                        |s| s.stopped || s.generation != seen,
                                    )
                                    .0
                            } else {
                                state
                                    .wait_until_guard(
                                        guard,
                                        &seeddesk_app_services::wait::Forever,
                                        |s| s.stopped || s.generation != seen,
                                    )
                                    .0
                            };
                        }
                    })
                    .map_err(|_| {
                        secret.revoke();
                        Failure::Unavailable
                    })?,
            );
        }
        self.state.update(|state| {
            state.secrets.push(secret);
            state.generation = state.generation.wrapping_add(1);
        });
        Ok(())
    }
}
impl Drop for Leases {
    fn drop(&mut self) {
        self.state.update(|state| {
            state.stopped = true;
            for secret in &state.secrets {
                secret.revoke();
            }
        });
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Details {
    pub candidate: Candidate,
    pub secret: Secret,
}
#[cfg(test)]
impl Details {
    pub const fn security(&self) -> &'static str {
        "WPA2-Personal"
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ready(Candidate),
    Revealed(Details),
}
impl Outcome {
    pub fn revoke(&self) {
        if let Self::Revealed(details) = self {
            details.secret.revoke();
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Empty,
    Loading,
    Ready,
    Pending,
    Revealed,
    Refused,
    Cancelled,
    Expired,
}

/// The UI owns the conversation, while the worker owns bus calls and expiry.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Conversation {
    pub phase: Phase,
    pub candidate: Option<Candidate>,
    pub details: Option<Details>,
    pub failure: Option<Failure>,
    pub pending: Option<(u64, Action)>,
}
impl Conversation {
    pub fn prepare(&mut self, sequence: u64, target: Target) -> Action {
        self.cancel();
        self.candidate = None;
        self.failure = None;
        self.phase = Phase::Loading;
        let action = Action::Prepare {
            target,
            cancel: Cancellation::default(),
        };
        self.pending = Some((sequence, action.clone()));
        action
    }
    fn revoke_details(&mut self) {
        if let Some(details) = self.details.take() {
            details.secret.revoke();
        }
    }
    /// Call only for a deliberate Reveal press; opening/refreshing calls Prepare.
    pub fn reveal(&mut self, sequence: u64) -> Option<Action> {
        if self.pending.is_some() {
            return None;
        }
        let action = Action::Reveal {
            candidate: self.candidate.clone()?,
            cancel: Cancellation::default(),
        };
        self.revoke_details();
        self.failure = None;
        self.phase = Phase::Pending;
        self.pending = Some((sequence, action.clone()));
        Some(action)
    }
    pub fn finish(&mut self, sequence: u64, result: Result<Outcome, Failure>) -> bool {
        if self.pending.as_ref().map(|p| p.0) != Some(sequence) {
            if let Ok(outcome) = result {
                outcome.revoke();
            }
            return false;
        }
        self.pending = None;
        match result {
            Ok(Outcome::Ready(candidate)) => {
                self.candidate = Some(candidate);
                self.phase = Phase::Ready;
            }
            Ok(Outcome::Revealed(details)) => {
                self.candidate = Some(details.candidate.clone());
                self.details = Some(details);
                self.phase = Phase::Revealed;
            }
            Err(failure) => {
                self.failure = Some(failure);
                self.phase = if failure == Failure::Cancelled {
                    Phase::Cancelled
                } else {
                    Phase::Refused
                };
            }
        }
        true
    }
    pub fn cancel(&mut self) {
        if let Some((_, action)) = self.pending.take() {
            action.cancel();
        }
        self.revoke_details();
        self.phase = Phase::Cancelled;
    }
    /// The page can repaint expiry at its deadline without polling a provider.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.details
            .as_ref()
            .map(|details| details.secret.deadline().saturating_duration_since(now))
    }

    pub fn expire(&mut self, now: Instant) -> bool {
        if self
            .details
            .as_ref()
            .is_some_and(|d| !d.secret.is_live(now))
        {
            self.details = None;
            self.phase = Phase::Expired;
            self.failure = Some(Failure::Expired);
            return true;
        }
        false
    }
}
impl Drop for Conversation {
    fn drop(&mut self) {
        self.cancel();
    }
}

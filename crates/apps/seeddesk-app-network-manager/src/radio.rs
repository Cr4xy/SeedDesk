//! Radio-only transactions (never disables networking); airplane-off restores only radios recorded
//! on at airplane-on for this session.
//! Without a session receipt, explicit Enable turns current radios on; opening Settings never
//! fabricates prior state or mutates radios.
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

#[derive(Clone, Debug, Default)]
pub struct Cancellation(Arc<AtomicBool>);
impl PartialEq for Cancellation {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Cancellation {}
impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Wifi,
    Wwan,
    Bluetooth,
}

/// A group identity for NM's aggregate radio switch, or one BlueZ adapter.
/// `devices` holds sorted immutable device facts, never display labels alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub owner: String,
    pub kind: Kind,
    pub path: String,
    pub devices: Vec<(String, String)>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Radio {
    pub identity: Identity,
    pub enabled: Option<bool>,
    pub hardware_enabled: Option<bool>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Unavailable,
    Unknown,
    Changed,
    Blocked,
    Refused,
    Cancelled,
}
impl Failure {
    pub fn message(self) -> &'static str {
        match self {
            Self::Unavailable => "The radio service is unavailable. Refresh before trying again.",
            Self::Unknown => "The radio did not report its state. Refresh before trying again.",
            Self::Changed => "The radio or its service changed. Refresh before trying again.",
            Self::Blocked => "A hardware switch or the system is blocking this radio.",
            Self::Refused => {
                "The radio service refused this change. Check system radio controls and this session's permission."
            }
            Self::Cancelled => {
                "The radio request was cancelled. Changes already made are shown below."
            }
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub radios: Vec<Radio>,
    /// Missing/unknown providers are not silently represented as no hardware.
    pub issues: Vec<(Kind, Failure)>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    NoRadios,
    Off,
    On,
    Mixed,
    Blocked,
    Unknown,
}
impl Snapshot {
    pub fn state(&self) -> State {
        if !self.issues.is_empty() || self.radios.iter().any(|r| r.enabled.is_none()) {
            return State::Unknown;
        }
        if self.radios.is_empty() {
            return State::NoRadios;
        }
        let blocked = self
            .radios
            .iter()
            .any(|r| r.hardware_enabled == Some(false));
        if self.radios.iter().any(|r| {
            r.enabled == Some(true)
                && r.hardware_enabled.is_none()
                && r.identity.kind != Kind::Bluetooth
        }) {
            return State::Unknown;
        }
        let on = self
            .radios
            .iter()
            .filter(|r| r.enabled == Some(true) && r.hardware_enabled != Some(false))
            .count();
        if on == 0 {
            if blocked {
                State::Blocked
            } else {
                State::Off
            }
        } else if on == self.radios.len() {
            State::On
        } else {
            State::Mixed
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restore {
    pub radios: Vec<Identity>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Read,
    Disable {
        selected: Snapshot,
        cancel: Cancellation,
    },
    /// Explicit "Turn current radios on", also usable to replace a stale receipt.
    Enable {
        selected: Snapshot,
        cancel: Cancellation,
    },
    Restore {
        saved: Restore,
        cancel: Cancellation,
    },
}
impl Action {
    pub fn cancel(&self) {
        match self {
            Self::Disable { cancel, .. }
            | Self::Enable { cancel, .. }
            | Self::Restore { cancel, .. } => cancel.cancel(),
            Self::Read => {}
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResultState {
    Unchanged,
    Applied,
    /// The write returned, but the authoritative readback has not agreed yet.
    Pending,
    Failed(Failure),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RadioResult {
    pub identity: Identity,
    pub requested: bool,
    pub before: Option<bool>,
    pub after: Option<bool>,
    pub result: ResultState,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Completion {
    Empty,
    Complete,
    Pending,
    Partial,
    Failed,
    Cancelled,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub results: Vec<RadioResult>,
    pub readback: Snapshot,
    pub restore: Option<Restore>,
    pub cancelled: bool,
    pub restoring: bool,
}
impl Report {
    pub fn completion(&self) -> Completion {
        if self.cancelled {
            return Completion::Cancelled;
        }
        if self.results.is_empty() {
            return if self.readback.issues.is_empty() {
                Completion::Empty
            } else {
                Completion::Failed
            };
        }
        let failed = self
            .results
            .iter()
            .filter(|r| matches!(r.result, ResultState::Failed(_)))
            .count();
        if failed == self.results.len() {
            Completion::Failed
        } else if failed != 0 || !self.readback.issues.is_empty() {
            Completion::Partial
        } else if self
            .results
            .iter()
            .any(|r| r.result == ResultState::Pending)
        {
            Completion::Pending
        } else if !self.restoring
            && self
                .readback
                .radios
                .iter()
                .any(|r| r.enabled != Some(false))
        {
            Completion::Partial
        } else {
            Completion::Complete
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Read(Snapshot),
    Applied(Report),
}

pub trait Provider {
    fn snapshot(&mut self) -> Snapshot;
    fn set(&mut self, identity: &Identity, enabled: bool) -> Result<(), Failure>;
}

pub fn perform(provider: &mut impl Provider, action: &Action) -> Outcome {
    if matches!(action, Action::Read) {
        return Outcome::Read(provider.snapshot());
    }
    let initial = provider.snapshot();
    let (selected, requested, cancel) = match action {
        Action::Disable { selected, cancel } | Action::Enable { selected, cancel } => (
            selected
                .radios
                .iter()
                .map(|r| r.identity.clone())
                .collect::<Vec<_>>(),
            matches!(action, Action::Enable { .. }),
            cancel,
        ),
        Action::Restore { saved, cancel } => (saved.radios.clone(), true, cancel),
        Action::Read => unreachable!(),
    };
    let mut report = Report {
        results: Vec::new(),
        readback: initial.clone(),
        restore: (!requested).then(Restore::default),
        cancelled: false,
        restoring: requested,
    };
    for identity in selected {
        // There is no limit on chosen radios, and no rewrite-until-agreement loop.
        let before = initial.radios.iter().find(|r| r.identity == identity);
        let mut result = RadioResult {
            identity: identity.clone(),
            requested,
            before: before.and_then(|r| r.enabled),
            after: None,
            result: ResultState::Failed(Failure::Changed),
        };
        if cancel.cancelled() {
            report.cancelled = true;
            result.result = ResultState::Failed(Failure::Cancelled);
        } else if let Some(before) = before {
            if before.enabled == Some(requested) {
                result.after = before.enabled;
                result.result = ResultState::Unchanged;
            } else if before.enabled.is_none() {
                result.result = ResultState::Failed(Failure::Unknown);
            } else if requested && before.hardware_enabled == Some(false) {
                result.result = ResultState::Failed(Failure::Blocked);
            } else {
                // Remember the pre-action state even if the write/readback is uncertain.
                if let Some(restore) = &mut report.restore {
                    restore.radios.push(identity.clone());
                }
                let written = provider.set(&identity, requested);
                let readback = provider.snapshot();
                let after = readback.radios.iter().find(|r| r.identity == identity);
                result.after = after.and_then(|r| r.enabled);
                result.result = match written {
                    Err(error) => ResultState::Failed(error),
                    Ok(()) if after.is_none() => ResultState::Failed(Failure::Changed),
                    Ok(()) if result.after == Some(requested) => ResultState::Applied,
                    Ok(()) if result.after.is_none() => ResultState::Failed(Failure::Unknown),
                    Ok(()) => ResultState::Pending,
                };
                report.readback = readback;
            }
        }
        report.results.push(result);
    }
    report.cancelled |= cancel.cancelled();
    Outcome::Applied(report)
}

/// The window owns this state. A cancel immediately prevents subsequent writes.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Conversation {
    pub snapshot: Option<Snapshot>,
    pub pending: Option<(u64, Action)>,
    pub report: Option<Report>,
    pub restore: Option<Restore>,
    pub cancelled: bool,
}
impl Drop for Conversation {
    fn drop(&mut self) {
        self.cancel();
    }
}
impl Conversation {
    pub fn begin(&mut self, sequence: u64, action: Action) -> bool {
        if self.pending.is_some() {
            return false;
        }
        self.report = None;
        self.cancelled = false;
        self.pending = Some((sequence, action));
        true
    }
    fn when_idle(&self, make: impl FnOnce(Cancellation) -> Option<Action>) -> Option<Action> {
        self.pending
            .is_none()
            .then(Cancellation::default)
            .and_then(make)
    }
    pub fn disable(&self) -> Option<Action> {
        self.when_idle(|cancel| {
            Some(Action::Disable {
                selected: self.snapshot.clone()?,
                cancel,
            })
        })
    }
    pub fn restore_action(&self) -> Option<Action> {
        self.when_idle(|cancel| {
            Some(Action::Restore {
                saved: self.restore.clone()?,
                cancel,
            })
        })
    }
    /// Choose the truthful on-policy. A missing session receipt means explicit
    /// enable-current, never a claim to remember what was on before reopening.
    #[cfg(test)]
    pub fn on_action(&self) -> Option<Action> {
        self.restore_action()
            .or_else(|| self.enable_current_action())
    }
    pub fn enable_current_action(&self) -> Option<Action> {
        self.when_idle(|cancel| {
            Some(Action::Enable {
                selected: self.snapshot.clone()?,
                cancel,
            })
        })
    }
    pub fn cancel(&mut self) {
        if let Some((_, action)) = &self.pending {
            action.cancel();
            self.cancelled = true;
        }
        // Keep the pending receipt: its partial writes and restore state still matter.
    }
    pub fn finish(&mut self, sequence: u64, outcome: Outcome) -> bool {
        if self.pending.as_ref().map(|p| p.0) != Some(sequence) {
            return false;
        }
        let (_, action) = self.pending.take().expect("checked pending request");
        match outcome {
            Outcome::Read(snapshot) => self.snapshot = Some(snapshot),
            Outcome::Applied(report) => {
                self.snapshot = Some(report.readback.clone());
                if let Some(restore) = &report.restore {
                    let saved = self.restore.get_or_insert_with(Restore::default);
                    for identity in &restore.radios {
                        if !saved.radios.contains(identity) {
                            saved.radios.push(identity.clone());
                        }
                    }
                }
                // This explicit policy replaces the old restore intent even if
                // some current radios refused; its per-radio receipt stays visible.
                if matches!(action, Action::Enable { .. }) {
                    self.restore = None;
                }
                if matches!(action, Action::Restore { .. })
                    && matches!(
                        report.completion(),
                        Completion::Complete | Completion::Empty
                    )
                {
                    self.restore = None;
                }
                self.report = Some(report);
            }
        }
        true
    }
}

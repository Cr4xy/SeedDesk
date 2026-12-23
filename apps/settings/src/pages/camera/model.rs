use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use seeddesk_app_services::camera_portal::{
    CameraError, CameraPermission, CameraPersistenceStatus, CameraSettingsCommand, CameraSnapshot,
};
use seeddesk_app_services::desktop_service::{subscription_pair, SubscriptionCancel};
use seeddesk_app_storage::owned_work::{Completion, OwnedWorkLane, WorkerReply};
use seeddesk_app_ui::inventory::WorkSnapshot;
use seeddesk_ui::stable_list::StableList;

use super::service::{self, Failure};

const REFRESH_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    Permission(String),
    Grant(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    SetPermission {
        principal: String,
        permission: CameraPermission,
    },
    Forget {
        principal: String,
    },
    Stop {
        grant: u64,
    },
}

impl Action {
    pub(crate) fn command(&self) -> CameraSettingsCommand {
        match self {
            Self::SetPermission {
                principal,
                permission,
            } => CameraSettingsCommand::SetPermission {
                principal: principal.clone(),
                permission: *permission,
            },
            Self::Forget { principal } => CameraSettingsCommand::Forget {
                principal: principal.clone(),
            },
            Self::Stop { grant } => CameraSettingsCommand::Stop { grant: *grant },
        }
    }
}

type Answer = Result<CameraSnapshot, Failure>;

struct Confirmation {
    cancel: SubscriptionCancel,
    pending: Receiver<CameraSnapshot>,
    awaiting: bool,
    invalid: bool,
}

/// One owned request at a time, with identity-bound actions and read-only refresh.
/// A lost write reply is never retried. Later observations only describe current
/// state; they do not turn that write into a confirmed successful operation.
#[derive(Default)]
pub(crate) struct Model {
    pub(crate) shown: Option<CameraSnapshot>,
    pub(crate) selected: Option<Selection>,
    pub(crate) failure: Option<Failure>,
    latest: Option<CameraSnapshot>,
    stable: StableList<CameraSnapshot, Action>,
    lane: OwnedWorkLane<Answer>,
    confirmation: Option<Confirmation>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    visible: bool,
    next_refresh: Option<Instant>,
    /// Tests: the requests started, each with the senders of its answer and of
    /// a protected change's pending confirmation, in place of the desktop
    /// service.
    #[cfg(test)]
    pub(super) sent: Option<Vec<SentForTest>>,
}

#[cfg(test)]
pub(super) struct SentForTest {
    pub(super) command: CameraSettingsCommand,
    pub(super) answer: mpsc::Sender<Answer>,
    pub(super) pending: mpsc::Sender<CameraSnapshot>,
}

impl Model {
    pub(crate) fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let mut model = Self::default();
        model.lane.wake_with(Arc::clone(&wake));
        model.wake = Some(wake);
        model
    }

    pub(crate) fn busy(&self) -> bool {
        self.lane.work.is_busy()
    }
    pub(crate) fn awaiting_confirmation(&self) -> bool {
        self.confirmation
            .as_ref()
            .is_some_and(|confirmation| confirmation.awaiting)
    }
    pub(crate) fn foreground_work(&self) -> Option<&WorkSnapshot> {
        self.lane.work.foreground_work()
    }

    pub(crate) fn visibility(&mut self, visible: bool, now: Instant) {
        if visible && !self.visible {
            self.next_refresh = Some(now);
        }
        self.visible = visible;
        if !visible {
            self.next_refresh = None;
            if let Some(confirmation) = &mut self.confirmation {
                confirmation.awaiting = false;
                confirmation.cancel.cancel();
            }
        }
    }

    pub(crate) fn refresh(&mut self, now: Instant, explicit: bool) -> bool {
        self.start(CameraSettingsCommand::Snapshot, !explicit, now)
    }

    pub(crate) fn act(&mut self, action: Action, now: Instant) -> bool {
        if !self.allowed(&action) {
            self.failure = Some(Failure::Refused(CameraError::Stale));
            return false;
        }
        self.start(action.command(), false, now)
    }

    fn allowed(&self, action: &Action) -> bool {
        let Some(snapshot) = &self.latest else {
            return false;
        };
        match action {
            Action::SetPermission { principal, .. } | Action::Forget { principal } => {
                snapshot
                    .entries
                    .iter()
                    .any(|entry| entry.principal == *principal)
                    || snapshot
                        .grants
                        .iter()
                        .any(|grant| grant.principal.as_ref() == Some(principal))
            }
            Action::Stop { grant } => snapshot.grants.iter().any(|entry| entry.id == *grant),
        }
    }

    fn start(&mut self, command: CameraSettingsCommand, observer: bool, now: Instant) -> bool {
        #[cfg(test)]
        if self.sent.is_some() {
            return self.start_recorded(command, observer, now);
        }
        let request = command.clone();
        if service::needs_confirmation(&command) {
            let (cancel, token) = subscription_pair();
            let (send, pending) = mpsc::channel();
            let wake = self.wake.clone();
            if !self.lane.start(observer, move || {
                service::confirm(&request, token, |snapshot| {
                    let delivered = send.send(snapshot.clone()).is_ok();
                    if let Some(wake) = &wake {
                        wake();
                    }
                    delivered
                })
            }) {
                return false;
            }
            self.confirmation = Some(Confirmation {
                cancel,
                pending,
                awaiting: false,
                invalid: false,
            });
        } else if !self.lane.start(observer, move || service::call(&request)) {
            return false;
        }
        self.admitted(observer, now);
        true
    }

    fn admitted(&mut self, observer: bool, now: Instant) {
        self.next_refresh = self.visible.then_some(now + REFRESH_INTERVAL);
        if !observer {
            self.failure = None;
            self.stable.discard_pending();
        }
    }

    /// How long until the desktop is read again, or nothing while it is not
    /// to be: the page is hidden, or an answer is on its way.
    pub(crate) fn wait(&self, now: Instant) -> Option<Duration> {
        self.next_refresh
            .filter(|_| self.visible && !self.busy())
            .map(|at| at.saturating_duration_since(now))
    }

    pub(crate) fn poll(&mut self, now: Instant) -> bool {
        let changed = self.receive();
        if self.visible && !self.busy() && self.next_refresh.is_some_and(|at| now >= at) {
            self.refresh(now, false);
        }
        changed
    }

    fn receive(&mut self) -> bool {
        let mut changed = false;
        if let Some(confirmation) = &mut self.confirmation {
            if let Ok(snapshot) = confirmation.pending.try_recv() {
                changed = true;
                if snapshot.validate()
                    && self
                        .latest
                        .as_ref()
                        .is_none_or(|old| snapshot.revision >= old.revision)
                {
                    confirmation.awaiting = self.visible && !confirmation.cancel.is_cancelled();
                } else {
                    confirmation.invalid = true;
                    confirmation.cancel.cancel();
                }
            }
        }
        let Some(received) = self.lane.work.try_receive() else {
            return changed;
        };
        let observation = received.token.is_observation();
        let mut answer = match received.reply {
            WorkerReply::Answer(answer) => answer,
            WorkerReply::Disconnected => Err(Failure::Unconfirmed),
        };
        if self
            .confirmation
            .take()
            .is_some_and(|confirmation| confirmation.invalid)
        {
            answer = Err(Failure::InvalidReply);
        }
        let completion = match answer {
            Ok(snapshot)
                if snapshot.validate()
                    && self
                        .latest
                        .as_ref()
                        .is_none_or(|old| snapshot.revision >= old.revision) =>
            {
                let unsaved = matches!(
                    &snapshot.persistence,
                    CameraPersistenceStatus::Failed { .. }
                );
                self.latest = Some(snapshot.clone());
                if observation {
                    if let Some(ready) = self.stable.offer(snapshot) {
                        self.install(ready);
                    }
                } else {
                    self.stable.discard_pending();
                    self.install(snapshot);
                    self.failure = None;
                }
                if unsaved && self.failure.is_none() {
                    self.failure = Some(Failure::Refused(CameraError::PersistenceFailed));
                }
                Completion::Succeeded
            }
            Ok(_) => {
                self.stable.discard_pending();
                if !observation || self.failure.is_none() {
                    self.failure = Some(Failure::InvalidReply);
                }
                Completion::Failed
            }
            Err(error) => {
                self.stable.discard_pending();
                // Background reads must not erase an uncertain foreground write.
                if !observation || self.failure.is_none() {
                    self.failure = Some(error);
                }
                Completion::Failed
            }
        };
        self.lane
            .work
            .accept(&received.token, completion)
            .expect("the reply belongs to this controller's active worker");
        true
    }

    fn install(&mut self, snapshot: CameraSnapshot) {
        if self
            .selected
            .as_ref()
            .is_some_and(|selected| !contains(&snapshot, selected))
        {
            self.selected = None;
        }
        self.shown = Some(snapshot);
    }

    pub(crate) fn select(&mut self, selected: Selection) -> bool {
        if !self
            .shown
            .as_ref()
            .is_some_and(|snapshot| contains(snapshot, &selected))
        {
            return false;
        }
        self.selected = Some(selected);
        true
    }

    pub(crate) fn pointer(&mut self, over_list: bool) {
        if let Some(snapshot) = self.stable.pointer(over_list) {
            self.install(snapshot);
        }
    }

    pub(crate) fn press(&mut self, action: Action) {
        self.stable.press(action);
    }

    pub(crate) fn release(&mut self, activate: bool, now: Instant) -> bool {
        let action = self.stable.release();
        let admitted = activate && action.is_some_and(|action| self.act(action, now));
        if let Some(snapshot) = self.stable.take_ready() {
            self.install(snapshot);
        }
        admitted
    }

    #[cfg(test)]
    fn start_recorded(
        &mut self,
        command: CameraSettingsCommand,
        observer: bool,
        now: Instant,
    ) -> bool {
        let (answer, receive) = mpsc::channel();
        let (pending, pending_receive) = mpsc::channel();
        // The model keeps the cancellation half and reads only it; nothing
        // receives on the other half when no desktop service is called.
        let admitted = if service::needs_confirmation(&command) {
            let (cancel, _) = subscription_pair();
            self.start_confirmation_using(command.clone(), now, receive, pending_receive, cancel)
        } else {
            self.start_using(command.clone(), observer, now, || receive)
        };
        if !admitted {
            return false;
        }
        self.sent.get_or_insert_with(Vec::new).push(SentForTest {
            command,
            answer,
            pending,
        });
        true
    }

    #[cfg(test)]
    pub(super) fn start_confirmation_using(
        &mut self,
        command: CameraSettingsCommand,
        now: Instant,
        receive: Receiver<Answer>,
        pending: Receiver<CameraSnapshot>,
        cancel: SubscriptionCancel,
    ) -> bool {
        if !self.start_using(command, false, now, || receive) {
            return false;
        }
        self.confirmation = Some(Confirmation {
            cancel,
            pending,
            awaiting: false,
            invalid: false,
        });
        true
    }

    #[cfg(test)]
    pub(super) fn start_using(
        &mut self,
        _command: CameraSettingsCommand,
        observer: bool,
        now: Instant,
        start: impl FnOnce() -> Receiver<Answer>,
    ) -> bool {
        let admitted = if observer {
            self.lane.work.start_observation(start)
        } else {
            self.lane.work.start_foreground(start)
        }
        .is_ok();
        if admitted {
            self.admitted(observer, now);
        }
        admitted
    }
}

fn contains(snapshot: &CameraSnapshot, selected: &Selection) -> bool {
    match selected {
        Selection::Permission(principal) => snapshot
            .entries
            .iter()
            .any(|entry| entry.principal == *principal),
        Selection::Grant(id) => snapshot.grants.iter().any(|entry| entry.id == *id),
    }
}

//! Background details beside an existing Startup row, or a permission-only row.
//!
//! The generation authenticates Settings, draws consent, and owns every write.
//! This leaf sends one request and retains its identity until its terminal reply.
//! It never scans processes, writes autostart files, or schedules idle polling.

use crate::service_locale::{self, DeferredText};
use seeddesk_app_services::{
    background_portal::{
        BackgroundOperation, BackgroundOwner, BackgroundOwnerView, BackgroundPermission,
        BackgroundReply, BackgroundRequest, BackgroundSettingsOperation, BackgroundSnapshot,
        ManagedStartupEntry, RegisteredPrincipalId, BACKGROUND_SERVICE, BACKGROUND_VERSION,
        MAX_BACKGROUND_REQUEST_MILLIS,
    },
    desktop_service::{subscription_pair, SubscriptionCancel, SubscriptionToken},
};
#[cfg(test)]
use seeddesk_app_storage::owned_work::AdmissionError;
use seeddesk_app_storage::owned_work::{Completion, OwnedWorkLane, WorkerReply};
use seeddesk_app_widgets::{
    controls::Look,
    status_line::{Status, Tone},
};
#[cfg(test)]
use std::sync::mpsc::Receiver;
use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Revoke,
    Forget,
    RemoveStartup,
    EnableSeparateStartup,
}

impl Action {
    fn operation(
        self,
        principal: RegisteredPrincipalId,
        expected_revision: u64,
    ) -> BackgroundSettingsOperation {
        match self {
            Self::Revoke => BackgroundSettingsOperation::Revoke {
                principal,
                expected_revision,
            },
            Self::Forget => BackgroundSettingsOperation::Forget {
                principal,
                expected_revision,
            },
            Self::RemoveStartup => BackgroundSettingsOperation::RemoveStartup {
                principal,
                expected_revision,
            },
            Self::EnableSeparateStartup => BackgroundSettingsOperation::SetStartup {
                principal,
                expected_revision,
                enabled: true,
            },
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Revoke => "Revoke background permission",
            Self::Forget => "Forget background choices",
            Self::RemoveStartup => "Remove managed login startup",
            Self::EnableSeparateStartup => "Start a separate instance at next login",
        }
    }
}

/// A rendered control keeps this exact target until the person presses it.
/// These retained owners are display/completion identity, never caller authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionTarget {
    pub principal: RegisteredPrincipalId,
    pub expected_revision: u64,
    pub action: Action,
    pub owners: Vec<BackgroundOwner>,
}

pub struct Control {
    pub target: ActionTarget,
    pub label: DeferredText,
    pub look: Look,
    pub enabled: bool,
}

/// Paint with the existing common controls. Labels render in the current locale;
/// principal IDs, owner identity, and app-reported status remain opaque data.
pub struct Panel {
    pub principal: RegisteredPrincipalId,
    pub permission_label: DeferredText,
    pub startup: Option<ManagedStartupEntry>,
    pub owners: Vec<BackgroundOwnerView>,
    pub controls: Vec<Control>,
    pub cooperative_explanation: DeferredText,
    pub status_explanation: DeferredText,
    pub startup_explanation: DeferredText,
    pub forget_explanation: DeferredText,
}

fn msg(key: &'static str) -> DeferredText {
    service_locale::deferred(key, &[])
}

/// The remembered choice above is separate from permission for each exact
/// cooperative request. Neither label claims a process is alive or healthy.
pub fn owner_permission_label(view: &BackgroundOwnerView) -> DeferredText {
    msg(if view.background {
        "Background permission granted for this request"
    } else {
        "Background permission not granted for this request"
    })
}

/// Local UI progress. Pending means the exact authenticated call is outstanding;
/// the native page supplies no consent button or simulation of a confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionState {
    Pending,
    Changed,
    Refused,
    Unconfirmed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionSnapshot {
    pub identity: u64,
    pub target: ActionTarget,
    pub state: ActionState,
    pub snapshot: Option<BackgroundSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
    identity: u64,
    revision: u64,
    target: Option<ActionTarget>,
}

impl Request {
    fn wire(&self) -> BackgroundRequest {
        BackgroundRequest {
            service: BACKGROUND_SERVICE.into(),
            version: BACKGROUND_VERSION,
            issued_at_millis: None,
            operation: BackgroundOperation::Settings {
                operation: self.target.as_ref().map_or(
                    BackgroundSettingsOperation::Snapshot,
                    |target| {
                        target
                            .action
                            .operation(target.principal.clone(), target.expected_revision)
                    },
                ),
            },
        }
    }
}

struct Answer {
    request: Request,
    result: Result<BackgroundReply, DeferredText>,
}

#[derive(Default)]
pub struct Model {
    snapshot: Option<BackgroundSnapshot>,
    expected: Option<Request>,
    next_identity: u64,
    needs_refresh: bool,
    pub action: Option<ActionSnapshot>,
}

impl Model {
    #[cfg(test)]
    pub fn snapshot(&self) -> Option<&BackgroundSnapshot> {
        self.snapshot.as_ref()
    }

    /// Includes principals with no Startup entry. The parent associates entries
    /// only through their trusted principal field, never a filename or app title.
    pub fn principals(&self) -> Vec<RegisteredPrincipalId> {
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        snapshot
            .preferences
            .iter()
            .map(|record| record.principal.clone())
            .chain(
                snapshot
                    .owners
                    .iter()
                    .map(|view| view.owner.principal.clone()),
            )
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub fn panel(&self, principal: &RegisteredPrincipalId) -> Option<Panel> {
        let snapshot = self.snapshot.as_ref()?;
        let preference = snapshot
            .preferences
            .iter()
            .find(|record| &record.principal == principal);
        let owners: Vec<_> = snapshot
            .owners
            .iter()
            .filter(|view| &view.owner.principal == principal)
            .cloned()
            .collect();
        if preference.is_none() && owners.is_empty() {
            return None;
        }
        let permission = preference.map_or(BackgroundPermission::Ask, |record| record.permission);
        let startup = preference.and_then(|record| record.startup.clone());
        let controls = [
            Action::Revoke,
            Action::Forget,
            Action::RemoveStartup,
            Action::EnableSeparateStartup,
        ]
        .into_iter()
        .map(|action| {
            let available = match action {
                Action::Revoke => {
                    permission != BackgroundPermission::Block
                        || owners.iter().any(|view| view.background)
                }
                Action::Forget => {
                    preference.is_some()
                        || owners
                            .iter()
                            .any(|view| view.background || view.status.is_some())
                }
                Action::RemoveStartup => startup.is_some(),
                Action::EnableSeparateStartup => {
                    permission != BackgroundPermission::Block
                        && startup.as_ref().is_none_or(|entry| !entry.enabled)
                }
            };
            Control {
                target: ActionTarget {
                    principal: principal.clone(),
                    expected_revision: snapshot.revision,
                    action,
                    owners: owners.iter().map(|view| view.owner.clone()).collect(),
                },
                label: msg(action.label()),
                look: if action == Action::EnableSeparateStartup {
                    Look::Plain
                } else {
                    Look::Danger
                },
                enabled: available
                    && !self.needs_refresh
                    && self
                        .expected
                        .as_ref()
                        .is_none_or(|request| request.target.is_none()),
            }
        })
        .collect();
        Some(Panel {
            principal: principal.clone(),
            permission_label: msg(match permission {
                BackgroundPermission::Ask => "Remembered background choice: ask",
                BackgroundPermission::Allow => "Remembered background choice: allow",
                BackgroundPermission::Block => "Remembered background choice: block",
            }),
            startup, owners, controls,
            cooperative_explanation: msg("Background permission is cooperative. Revoking it does not stop or freeze an unrestricted app."),
            status_explanation: msg("The last status was reported by the app. It does not show process health or whether the app is still running."),
            startup_explanation: msg("Managed login startup uses the app's registered default launch. Existing startup choices and duplicate checks still apply; unknown duplicate evidence does not promise a launch."),
            forget_explanation: msg("Forgetting clears this app's background choices and managed login startup. Ordinary startup files are kept."),
        })
    }

    fn request(&mut self, target: Option<ActionTarget>) -> Result<Request, DeferredText> {
        if let Some(target) = &target {
            let valid = self.panel(&target.principal).is_some_and(|panel| {
                panel
                    .controls
                    .into_iter()
                    .any(|control| control.enabled && &control.target == target)
            });
            if !valid {
                return Err(msg("Refresh background settings before changing this app."));
            }
        }
        let identity = self.next_identity.checked_add(1).ok_or_else(|| {
            msg("Close and reopen Settings before making another background request.")
        })?;
        self.next_identity = identity;
        Ok(Request {
            identity,
            revision: self
                .snapshot
                .as_ref()
                .map_or(0, |snapshot| snapshot.revision),
            target,
        })
    }

    fn admit(&mut self, request: Request) {
        if let Some(target) = &request.target {
            self.action = Some(ActionSnapshot {
                identity: request.identity,
                target: target.clone(),
                state: ActionState::Pending,
                snapshot: self.snapshot.clone(),
            });
        }
        self.expected = Some(request);
    }

    fn finish(&mut self, answer: Answer) -> (Completion, Option<DeferredText>) {
        let expected = self
            .expected
            .take()
            .expect("only an admitted Background worker completes");
        let result = if answer.request == expected {
            answer.result
        } else {
            Err(msg("The background reply belongs to a different request. Refresh before changing this app."))
        };
        let (state, error) = match result {
            Ok(BackgroundReply::Settings { snapshot }) => {
                if snapshot.validate().is_err()
                    || snapshot.revision < expected.revision
                    || expected.target.as_ref().is_some_and(|target| {
                        !confirms_change(target, &snapshot, self.snapshot.as_ref())
                    })
                {
                    (
                        ActionState::Unconfirmed,
                        Some(msg("The background change was not confirmed. Refresh and check it before trying again.")),
                    )
                } else {
                    self.snapshot = Some(snapshot);
                    self.needs_refresh = false;
                    (ActionState::Changed, None)
                }
            }
            Ok(
                reply @ (BackgroundReply::NotAllowed
                | BackgroundReply::Invalid
                | BackgroundReply::Busy
                | BackgroundReply::Expired
                | BackgroundReply::Stale
                | BackgroundReply::Failed),
            ) => (ActionState::Refused, Some(refusal(&reply))),
            Ok(reply) => (ActionState::Unconfirmed, Some(refusal(&reply))),
            Err(error) => (ActionState::Unconfirmed, Some(error)),
        };
        if error.is_some() {
            // Keep the previous view, but require a new read before any other
            // mutation. A timeout is uncertainty, never grounds for retransmit.
            self.needs_refresh = true;
        }
        if expected.target.is_some() {
            let action = self
                .action
                .as_mut()
                .expect("an admitted mutation has its receipt");
            action.state = state;
            action.snapshot = self.snapshot.clone();
        }
        (
            if error.is_some() {
                Completion::Failed
            } else {
                Completion::Succeeded
            },
            error,
        )
    }
}

fn confirms_change(
    target: &ActionTarget,
    snapshot: &BackgroundSnapshot,
    previous: Option<&BackgroundSnapshot>,
) -> bool {
    // Clearing transient grants/status may leave the durable revision unchanged.
    if snapshot.revision < target.expected_revision {
        return false;
    }
    let record = snapshot
        .preferences
        .iter()
        .find(|record| record.principal == target.principal);
    match target.action {
        Action::Revoke => {
            record.is_some_and(|record| {
                record.permission == BackgroundPermission::Block
                    && record.startup.as_ref().is_none_or(|entry| !entry.enabled)
            }) && snapshot
                .owners
                .iter()
                .filter(|view| view.owner.principal == target.principal)
                .all(|view| !view.background)
        }
        Action::Forget => {
            record.is_none()
                && snapshot
                    .owners
                    .iter()
                    .filter(|view| view.owner.principal == target.principal)
                    .all(|view| !view.background && view.status.is_none())
        }
        Action::RemoveStartup => record.is_some_and(|record| {
            record.startup.is_none()
                && previous
                    .and_then(|snapshot| {
                        snapshot
                            .preferences
                            .iter()
                            .find(|old| old.principal == target.principal)
                    })
                    .is_some_and(|old| old.permission == record.permission)
        }),
        Action::EnableSeparateStartup => record.is_some_and(|record| {
            record.permission != BackgroundPermission::Block
                && record.startup.as_ref().is_some_and(|entry| entry.enabled)
        }),
    }
}

fn refusal(reply: &BackgroundReply) -> DeferredText {
    msg(match reply {
        BackgroundReply::NotAllowed => "The desktop refused this background change.",
        BackgroundReply::Busy => "Another background change is pending. Refresh after it finishes.",
        BackgroundReply::Expired => "The background request expired. Refresh and check the app's choices.",
        BackgroundReply::Stale => "Background settings changed elsewhere. Refresh before changing this app.",
        BackgroundReply::Failed => "The desktop could not save the background change. Refresh and check the app's choices.",
        _ => "The desktop did not answer the requested background operation. Refresh before changing this app.",
    })
}

pub struct Background {
    pub model: Model,
    pub message: Status,
    work: OwnedWorkLane<Answer>,
    cancel: Option<SubscriptionCancel>,
    #[cfg(test)]
    test_calls: Option<Vec<TestCall>>,
}

impl Default for Background {
    fn default() -> Self {
        let mut work = OwnedWorkLane::default();
        work.wake_with(Arc::new(crate::wake::ring));
        Self {
            model: Model::default(),
            message: Status::new(),
            work,
            cancel: None,
            #[cfg(test)]
            test_calls: None,
        }
    }
}

impl Background {
    #[cfg(test)]
    pub fn is_busy(&self) -> bool {
        self.work.work.is_busy()
    }

    /// Explicit refresh and page activation are reads. No mutation is repeated
    /// to discover its outcome; an admitted foreground command keeps the slot.
    pub fn refresh(&mut self) -> bool {
        self.send_to_desktop(None, None)
    }

    pub fn mutate(&mut self, target: ActionTarget) -> bool {
        let (cancel, token) = subscription_pair();
        let admitted = self.send_to_desktop(Some(target), Some(token));
        if admitted {
            self.cancel = Some(cancel);
        }
        admitted
    }

    /// Page hiding ends the actual socket; it does not infer that a submitted
    /// write was undone. Poll accepts the resulting uncertain completion once.
    pub fn cancel_pending(&mut self) -> bool {
        let Some(cancel) = self.cancel.take() else {
            return false;
        };
        drop(cancel);
        true
    }

    fn prepare_request(&mut self, target: Option<ActionTarget>) -> Option<Request> {
        let observation = target.is_none();
        if self.work.work.is_busy() && (observation || !self.work.work.is_observation()) {
            return None;
        }
        match self.model.request(target) {
            Ok(request) => Some(request),
            Err(error) => {
                service_locale::say(&mut self.message, error, Tone::Trouble);
                None
            }
        }
    }

    fn send_to_desktop(
        &mut self,
        target: Option<ActionTarget>,
        token: Option<SubscriptionToken>,
    ) -> bool {
        let observation = target.is_none();
        let Some(request) = self.prepare_request(target) else {
            return false;
        };
        #[cfg(test)]
        if self.test_calls.is_some() {
            let (send, receive) = std::sync::mpsc::sync_channel(1);
            let mut captured = None;
            let admitted = self.send_using(request, observation, |request| {
                captured = Some(request);
                receive
            });
            if let Some(request) = captured {
                self.test_calls
                    .as_mut()
                    .unwrap()
                    .push(TestCall { request, send });
            }
            return admitted;
        }
        let expected = request.clone();
        if !self.work.start(observation, move || Answer {
            result: call(&request, token),
            request,
        }) {
            return false;
        }
        self.admitted(expected, observation);
        true
    }

    #[cfg(test)]
    fn refresh_using(&mut self, start: impl FnOnce(Request) -> Receiver<Answer>) -> bool {
        self.prepare_request(None)
            .is_some_and(|request| self.send_using(request, true, start))
    }

    #[cfg(test)]
    fn mutate_using(
        &mut self,
        target: ActionTarget,
        start: impl FnOnce(Request) -> Receiver<Answer>,
    ) -> bool {
        self.prepare_request(Some(target))
            .is_some_and(|request| self.send_using(request, false, start))
    }

    #[cfg(test)]
    fn send_using(
        &mut self,
        request: Request,
        observation: bool,
        start: impl FnOnce(Request) -> Receiver<Answer>,
    ) -> bool {
        let expected = request.clone();
        let admitted = if observation {
            self.work.work.start_observation(|| start(request))
        } else {
            self.work.work.start_foreground(|| start(request))
        };
        match admitted {
            Ok(()) => {
                self.admitted(expected, observation);
                true
            }
            Err(AdmissionError::Busy) => false,
            Err(AdmissionError::IdentityExhausted) => {
                service_locale::say(
                    &mut self.message,
                    msg("Close and reopen Settings before making another background request."),
                    Tone::Trouble,
                );
                false
            }
        }
    }

    fn admitted(&mut self, expected: Request, observation: bool) {
        self.model.admit(expected);
        service_locale::say(
            &mut self.message,
            msg(if observation {
                "Reading background settings…"
            } else {
                "Waiting for the desktop to confirm the background change…"
            }),
            Tone::Quiet,
        );
    }

    /// Called by the existing page poll hook. Idle calls do no transport work.
    /// The worker wakes Settings on completion, so this leaf needs no timer.
    pub fn poll(&mut self) -> bool {
        let Some(received) = self.work.work.try_receive() else {
            return false;
        };
        let answer = match received.reply {
            WorkerReply::Answer(answer) => answer,
            WorkerReply::Disconnected => Answer {
                request: self
                    .model
                    .expected
                    .as_ref()
                    .expect("a pending slot has an expected request")
                    .clone(),
                result: Err(msg(
                    "The background request was interrupted. Refresh and check it before trying again.",
                )),
            },
        };
        let (completion, error) = self.model.finish(answer);
        match error {
            Some(error) => service_locale::say(&mut self.message, error, Tone::Trouble),
            None => {
                self.message.clear();
            }
        }
        self.work
            .work
            .accept(&received.token, completion)
            .expect("Background accepts only its delivered worker");
        drop(self.cancel.take());
        true
    }

    /// Presentation only: retain the request, owner, revision, and action.
    pub fn refresh_locale(&mut self) -> bool {
        self.message
            .refresh_language()
            .expect("validated retained Background messages")
    }
}

fn call(
    request: &Request,
    token: Option<SubscriptionToken>,
) -> Result<BackgroundReply, DeferredText> {
    call_using(request, Instant::now(), |body, deadline, mutation| {
        relay(body, deadline, mutation, token)
    })
}

/// One send, one terminal answer, no retry. A timeout leaves an uncertain
/// mutation that only a later explicit Snapshot read can reconcile.
fn call_using(
    request: &Request,
    now: Instant,
    relay: impl FnOnce(&[u8], Instant, bool) -> Result<Vec<u8>, DeferredText>,
) -> Result<BackgroundReply, DeferredText> {
    let wire = request.wire();
    wire.validate()
        .map_err(|_| msg("Refresh background settings before changing this app."))?;
    let body =
        serde_json::to_vec(&wire).map_err(|_| msg("Could not prepare the background request."))?;
    let deadline = now + Duration::from_millis(MAX_BACKGROUND_REQUEST_MILLIS);
    let answer = relay(&body, deadline, request.target.is_some())?;
    BackgroundReply::decode(&answer).map_err(|_| {
        msg("The desktop sent an invalid background reply. Refresh before changing this app.")
    })
}

#[cfg(not(test))]
fn relay(
    body: &[u8],
    deadline: Instant,
    mutation: bool,
    token: Option<SubscriptionToken>,
) -> Result<Vec<u8>, DeferredText> {
    if !mutation {
        return seeddesk_app_services::desktop_service::call_for_answer_until(body, deadline)
            .map_err(|error| {
                service_locale::with_detail(
                    "The background request was not confirmed. Refresh and check it before trying again.",
                    error.to_string(),
                )
            });
    }
    // The generation owns the protocol's 120-second expiry and the terminal
    // reply. The UI keeps cancellation ownership of this exact socket.
    let token = token.ok_or_else(|| msg("Could not prepare the background request."))?;
    let mut subscription = token.subscribe(body).map_err(subscription_error)?;
    subscription
        .next_message()
        .map(Vec::from)
        .map_err(subscription_error)
}

#[cfg(not(test))]
fn subscription_error(
    error: seeddesk_app_services::desktop_service::SubscriptionError,
) -> DeferredText {
    use seeddesk_app_services::desktop_service::SubscriptionError;
    match error {
        SubscriptionError::Request(error) => service_locale::with_detail(
            "The background request was not confirmed. Refresh and check it before trying again.",
            error.to_string(),
        ),
        SubscriptionError::Cancelled => {
            msg("The background request was cancelled. Refresh and check it before trying again.")
        }
        SubscriptionError::Disconnected => {
            msg("The background request was interrupted. Refresh and check it before trying again.")
        }
        SubscriptionError::InvalidMessage => {
            msg("The desktop sent an invalid background reply. Refresh before changing this app.")
        }
    }
}

#[cfg(test)]
fn relay(
    _: &[u8],
    _: Instant,
    _: bool,
    _: Option<SubscriptionToken>,
) -> Result<Vec<u8>, DeferredText> {
    Err(msg(
        "No fixture desktop is connected for background settings.",
    ))
}

#[cfg(test)]
#[path = "background_tests.rs"]
mod tests;

/// Deterministic transport double for the page's existing TestWindow tests.
/// It enters the same request admission and completion paths, with no worker.
#[cfg(test)]
pub(super) struct TestCall {
    request: Request,
    send: std::sync::mpsc::SyncSender<Answer>,
}
#[cfg(test)]
impl TestCall {
    pub(super) fn target(&self) -> Option<&ActionTarget> {
        self.request.target.as_ref()
    }
    pub(super) fn complete(self, reply: BackgroundReply) {
        self.send
            .send(Answer {
                request: self.request,
                result: Ok(reply),
            })
            .unwrap();
    }
}
#[cfg(test)]
impl Background {
    pub(super) fn fixture(snapshot: BackgroundSnapshot) -> Self {
        snapshot.validate().unwrap();
        Self {
            model: Model {
                snapshot: Some(snapshot),
                ..Default::default()
            },
            test_calls: Some(Vec::new()),
            ..Default::default()
        }
    }
    pub(super) fn take_test_calls(&mut self) -> Vec<TestCall> {
        std::mem::take(self.test_calls.as_mut().expect("fixture transport"))
    }
}

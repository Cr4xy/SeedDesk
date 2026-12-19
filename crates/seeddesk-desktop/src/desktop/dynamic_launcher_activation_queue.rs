//! Ordinary owned activation shares the portal's one bounded IO worker/store.
//! Addresses and catalog rows grant no creation, deletion or foreground power.
use super::super::dynamic_launcher_activation::{self as activation, Selection};
use super::*;
use crate::dynamic_launcher::{authority::OwnerKey, invocation};
use seeddesk_core::desktop_protocol::DesktopIntentId;

pub(super) enum Origin {
    Menu {
        intent: Option<DesktopIntentId>,
        output: ShellOutput,
    },
    Service {
        request: u64,
        token: Option<String>,
        output: ShellOutput,
    },
}
pub(super) struct PendingActivation {
    pub id: u64,
    selector: invocation::Selector,
    selection: Selection,
    origin: Origin,
    deadline: u64,
    pub cancellation: Cancellation,
    source: Option<SourceSnapshot>,
    owner: Option<OwnerKey>,
    candidate: Option<worker::ActivationCandidate>,
    pub lease: Option<ExecutableRequestId>,
}
pub(super) fn permitted(state: &DesktopState) -> bool {
    let route = InteractionRoute::of(state);
    state.power.session_active
        && !state.power.preparing
        && !state.power.lock_required
        && route.pointer() == InteractionOwner::Shell
        && route.keyboard() == InteractionOwner::Shell
}
impl PendingActivation {
    fn live(&self, state: &DesktopState, now: u64, permitted: bool) -> bool {
        self.deadline > now
            && self.selection.current()
            && self.source.as_ref().is_none_or(|source| {
                self.owner
                    .as_ref()
                    .is_some_and(|owner| source.current_owner(owner))
            })
            && match &self.origin {
                Origin::Menu { output, .. } => permitted && shell_outputs(state).contains(output),
                Origin::Service { .. } => true,
            }
    }
    fn ready(&self, state: &DesktopState) -> bool {
        !matches!(self.origin, Origin::Menu { intent: None, .. })
            && self.lease.is_none_or(|lease| {
                state
                    .prepared_executables
                    .iter()
                    .any(|receipt| receipt.request == lease)
            })
    }
    fn failed(self) -> Option<DesktopAction> {
        self.cancellation.cancel();
        match self.origin {
            Origin::Menu { .. } => None,
            Origin::Service { request, .. } => {
                Some(frontend_answer(request, invocation::Reply::Unavailable))
            }
        }
    }
}
fn frontend_answer(request: u64, reply: invocation::Reply) -> DesktopAction {
    DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: serde_json::to_vec(&reply).expect("fixed owned launch reply"),
    }
}
impl Runtime {
    pub(super) fn activation_count(&self) -> usize {
        self.activations.len()
    }
    pub(super) fn cancel_frontend(&mut self, request: u64) {
        self.activations.retain(|pending| {
            if matches!(pending.origin, Origin::Service { request: held, .. } if held == request) {
                pending.cancellation.cancel();
                false
            } else {
                true
            }
        });
    }
    pub(super) fn begin_activation(
        &mut self,
        state: &mut DesktopState,
        selector: invocation::Selector,
        selection: Selection,
        origin: Origin,
        now: u64,
    ) -> DesktopAction {
        let unavailable = match &origin {
            Origin::Service { request, .. } => {
                frontend_answer(*request, invocation::Reply::Unavailable)
            }
            _ => DesktopAction::None,
        };
        if self.pending.len() + self.deferred.len() + self.activations.len() >= MAX_PENDING {
            return unavailable;
        }
        let Some(deadline) = now.checked_add(SOURCE_MICROS) else {
            return unavailable;
        };
        let Some(id) = super::super::desktop_intent::allocate_request() else {
            return unavailable;
        };
        let pending = PendingActivation {
            id,
            selector,
            selection,
            origin,
            deadline,
            cancellation: Cancellation::default(),
            source: None,
            owner: None,
            candidate: None,
            lease: None,
        };
        if !pending.live(
            state,
            now,
            self.local_permitted && self.authority.pending_prompts().is_empty(),
        ) {
            return unavailable;
        }
        let action = if matches!(pending.origin, Origin::Menu { .. }) {
            DesktopAction::RetainDesktopIntent { request: id }
        } else {
            DesktopAction::None
        };
        self.activations.push_back(pending);
        request_wake(state, MIN_DESKTOP_WAKE_MICROS);
        action
    }
    pub(super) fn expire_activations(
        &mut self,
        state: &DesktopState,
        now: u64,
        actions: &mut Vec<DesktopAction>,
    ) {
        let mut retained = VecDeque::new();
        for pending in std::mem::take(&mut self.activations) {
            if pending.live(
                state,
                now,
                self.local_permitted && self.authority.pending_prompts().is_empty(),
            ) {
                retained.push_back(pending);
            } else {
                actions.extend(pending.failed());
            }
        }
        self.activations = retained;
    }
    /// Select one ready local job by original deadline. A public request
    /// waiting for its broker lease cannot block unrelated ready work.
    pub(super) fn dispatch_activation(
        &mut self,
        state: &mut DesktopState,
        now: u64,
        actions: &mut Vec<DesktopAction>,
    ) {
        if self.reading.is_some() {
            return;
        }
        let Some(index) = self.activations.iter().position(|p| p.ready(state)) else {
            return;
        };
        let pending = &self.activations[index];
        if self.pending.front().is_some_and(|p| {
            p.deadline <= pending.deadline
                && p.lease.is_none_or(|lease| {
                    state
                        .prepared_executables
                        .iter()
                        .any(|r| r.request == lease)
                })
        }) {
            return;
        }
        let mut pending = self
            .activations
            .remove(index)
            .expect("selected owned activation");
        if !pending.live(
            state,
            now,
            self.local_permitted && self.authority.pending_prompts().is_empty(),
        ) {
            actions.extend(pending.failed());
            return;
        }
        let operation = if let Some(candidate) = pending.candidate.take() {
            ActivationJob::Prepare(Box::new(worker::ActivationPreparation {
                selector: pending.selector.clone(),
                selection: Box::new(pending.selection.clone()),
                candidate,
                snapshot: pending.source.as_ref().expect("candidate source").clone(),
                receipt: pending
                    .lease
                    .and_then(|lease| {
                        state
                            .prepared_executables
                            .iter()
                            .find(|r| r.request == lease)
                    })
                    .map(|receipt| ExpectedReceipt {
                        request: receipt.request,
                        reference: receipt.reference.clone(),
                        receipt: receipt.clone(),
                    }),
                cancellation: pending.cancellation.clone(),
                deadline: pending.deadline,
            }))
        } else {
            ActivationJob::Inspect {
                selector: pending.selector.clone(),
                selection: Box::new(pending.selection.clone()),
                cancellation: pending.cancellation.clone(),
            }
        };
        let job = SourceJob {
            request: JobKey::Activation(pending.id),
            preparation: None,
            icons: Vec::new(),
            data_root: self.data_root.clone(),
            stage: None,
            discard: Vec::new(),
            pictures: Vec::new(),
            install: None,
            owned: None,
            activation: Some(operation),
            icon: None,
        };
        if self.submit(job) {
            self.reading = Some(JobKey::Activation(pending.id));
            // Keep the original lease, deadline, selection and intent while IO runs.
            self.activations.push_front(pending);
        } else {
            actions.extend(pending.failed());
        }
    }
    pub(super) fn adopt_activation(
        &mut self,
        state: &mut DesktopState,
        id: u64,
        result: Option<std::result::Result<ActivationAnswer, wire::Failure>>,
        now: u64,
    ) -> Vec<DesktopAction> {
        let Some(index) = self.activations.iter().position(|p| p.id == id) else {
            return Vec::new();
        };
        let mut pending = self
            .activations
            .remove(index)
            .expect("completed owned activation");
        if !pending.live(
            state,
            now,
            self.local_permitted && self.authority.pending_prompts().is_empty(),
        ) {
            return pending.failed().into_iter().collect();
        }
        match result {
            Some(Ok(ActivationAnswer::Candidate(candidate))) => {
                let owner = &candidate.metadata.owner;
                let Some(source) = SourceSnapshot::for_owner(owner)
                    .filter(super::super::dynamic_launcher_recipe::supported)
                else {
                    return pending.failed().into_iter().collect();
                };
                let lease = source.registered().then(ExecutableRequestId::allocate);
                if lease.is_some() && self.snapshot.leases.len() >= MAX_PENDING {
                    return pending.failed().into_iter().collect();
                }
                let action = lease.map(|request| DesktopAction::PrepareExecutable {
                    request,
                    application_id: source.spec().id.clone(),
                    expires_monotonic_micros: pending.deadline,
                });
                if let Some(lease) = lease {
                    self.snapshot.leases.push(lease);
                    self.dirty = true;
                }
                pending.owner = Some(owner.clone());
                pending.source = Some(source);
                pending.lease = lease;
                pending.candidate = Some(*candidate);
                self.activations.push_back(pending);
                action.into_iter().collect()
            }
            Some(Ok(ActivationAnswer::Prepared(prepared))) => {
                if !prepared.selection.current()
                    || !prepared.source.usable_for_owner(
                        &prepared.metadata.owner,
                        &state.prepared_executables,
                        pending.lease,
                        now,
                    )
                {
                    return pending.failed().into_iter().collect();
                }
                let (output, activation_source) = match &pending.origin {
                    Origin::Menu { output, .. } => (*output, LaunchActivationSource::Desktop),
                    Origin::Service {
                        request,
                        token,
                        output,
                    } => (
                        *output,
                        match token {
                            Some(token) => LaunchActivationSource::DesktopServiceRequestWithToken {
                                request: *request,
                                token: token.clone(),
                            },
                            None => {
                                LaunchActivationSource::DesktopServiceRequest { request: *request }
                            }
                        },
                    ),
                };
                let Some(mut operation) = activation::launch_at(
                    &prepared.source,
                    &prepared.metadata,
                    output,
                    activation_source,
                ) else {
                    return pending.failed().into_iter().collect();
                };
                if let Origin::Menu {
                    intent: Some(intent),
                    ..
                } = pending.origin
                {
                    operation = DesktopAction::WithDesktopIntent {
                        intent,
                        operation: Box::new(operation),
                    };
                }
                if let Some(lease) = pending.lease {
                    self.snapshot.leases.retain(|owned| *owned != lease);
                    self.dirty = true;
                }
                let mut actions = vec![operation];
                if let Origin::Service { request, .. } = pending.origin {
                    actions.push(frontend_answer(request, invocation::Reply::Launched));
                }
                actions
            }
            _ => pending.failed().into_iter().collect(),
        }
    }
}

/// Pure comparison with captured trusted layout. The worker independently
/// verifies this exact argv against its own store paths before any launch.
pub(super) fn selector(
    application: &program::Application,
    frontend: &(PathBuf, PathBuf),
) -> Option<invocation::Selector> {
    let [_, _, _, _, encoded] = application.command.as_slice() else {
        return None;
    };
    let selector = invocation::Selector::decode(encoded.as_bytes()).ok()?;
    (application.command == invocation::command(&frontend.0, &frontend.1, &selector).ok()?)
        .then_some(selector)
}

pub(in crate::desktop) fn menu(
    state: &mut DesktopState,
    application: &program::Application,
    output: ShellOutput,
) -> Option<DesktopAction> {
    if application.command.len() != 5
        || application.command[1] != seeddesk_core::activation_exports::EXEC_ARGUMENT
        || application.command[3] != invocation::EXPORT_RECIPE
    {
        return None;
    }
    let permitted = permitted(state);
    let now = clock()?;
    let mut recognized = false;
    let action = with_runtime(state, now, DesktopAction::None, |runtime, state| {
        runtime.local_permitted = permitted;
        let Some(frontend) = &runtime.frontend else {
            return DesktopAction::None;
        };
        let Some(selector) = selector(application, frontend) else {
            return DesktopAction::None;
        };
        recognized = true;
        let Some(selection) = runtime
            .data_root
            .as_deref()
            .and_then(|root| Selection::capture(root, selector.desktop_file_id()))
        else {
            return DesktopAction::None;
        };
        // An external row with the same ID remains its ordinary command.
        if !selection.matches_command(&application.command) {
            return DesktopAction::None;
        }
        runtime.begin_activation(
            state,
            selector,
            selection,
            Origin::Menu {
                intent: None,
                output,
            },
            now,
        )
    });
    recognized.then_some(action)
}

pub(in crate::desktop) fn frontend(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let unavailable = frontend_answer(request, invocation::Reply::Unavailable);
    if descriptor || request == 0 {
        return unavailable;
    }
    let Ok(input) = invocation::Request::decode(body) else {
        return unavailable;
    };
    let Some(now) = clock() else {
        return unavailable;
    };
    with_runtime(state, now, unavailable, |runtime, state| {
        let Some(selection) = runtime
            .data_root
            .as_deref()
            .and_then(|root| Selection::capture(root, input.selector.desktop_file_id()))
        else {
            return frontend_answer(request, invocation::Reply::Unavailable);
        };
        let Some(output) = shell_outputs(state).first().copied() else {
            return frontend_answer(request, invocation::Reply::Unavailable);
        };
        runtime.begin_activation(
            state,
            input.selector,
            selection,
            Origin::Service {
                request,
                token: input.activation_token,
                output,
            },
            now,
        )
    })
}

pub(in crate::desktop) fn intent_ready(
    state: &mut DesktopState,
    request: u64,
    intent: Option<DesktopIntentId>,
) -> Option<DesktopAction> {
    let permitted = permitted(state);
    RUNTIME.with(|held| {
        let mut held = held.borrow_mut();
        let runtime = held.as_mut()?;
        let index = runtime
            .activations
            .iter()
            .position(|p| p.id == request && matches!(p.origin, Origin::Menu { .. }))?;
        let pending = &mut runtime.activations[index];
        if !matches!(pending.origin, Origin::Menu { intent: None, .. }) {
            return Some(DesktopAction::None);
        }
        if intent.is_none() || !pending.live(state, clock().unwrap_or(u64::MAX), permitted) {
            runtime
                .activations
                .remove(index)
                .expect("located intent")
                .cancellation
                .cancel();
        } else if let Origin::Menu { intent: held, .. } = &mut pending.origin {
            *held = intent;
            request_wake(state, MIN_DESKTOP_WAKE_MICROS);
        }
        Some(DesktopAction::None)
    })
}

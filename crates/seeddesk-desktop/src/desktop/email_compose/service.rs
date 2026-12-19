//! Authenticated ingress and generation-owned composition lifecycle. Reader
//! mailboxes carry only repeatable file work; checkpointed state owns authority.
use super::super::*;
use super::{
    handler::{Candidate, Envelope, Refusal},
    operations::{self, Authority, Draft, Id, Request, Source},
};
use crate::portal_dbus::email_compose::{
    messages::Notice,
    wire::{self, Call, Operation, Reply},
    Fields, Invalid,
};
use anyhow::ensure;
use seeddesk_core::{
    desktop_protocol::ApplicationSpec,
    launch_image::application_recipe_revision,
    process_facts::ProcessReference,
    resource_choice::{Handler, ProgramKind, Question, Resource},
};

pub(in crate::desktop) const CONTEXT_KEY: &str = "email_composition";
const MAILTO: &str = "x-scheme-handler/mailto";
type Admission = super::super::portal_notification_service::Admission;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CandidateKey {
    id: String,
    key: String,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Slot {
    id: Id,
    candidates: Vec<CandidateKey>,
    association: Option<String>,
    choosing: bool,
    #[serde(default)]
    completed: bool,
    #[serde(default)]
    save_claimed: bool,
    #[serde(default)]
    receipt_waiter: Option<u64>,
    job: Option<Job>,
}
// Presentation may outlive worker admission, but never the existing chooser
// result. It owns no input content, token, authority, file or consumer lease.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Presentation {
    source: Source,
    notice: Notice,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    nonce: Id,
    request: u64,
    key: CandidateKey,
    spec: ApplicationSpec,
    kind: JobKind,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum JobKind {
    Prepare {
        staged: Option<crate::file_view::Manifest>,
    },
    Publish {
        custody: Option<Box<crate::portal_dbus::email_compose::custody::Receipt>>,
    },
}
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::desktop) struct State {
    authority: Authority,
    slots: Vec<Slot>,
    #[serde(default)]
    presentations: Vec<Presentation>,
}
impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmailState")
            .field("authority", &self.authority)
            .finish()
    }
}
impl State {
    pub(in crate::desktop) fn validate(&self) -> Result<()> {
        self.authority.validate()?;
        ensure!(
            self.presentations.len() <= seeddesk_core::resource_choice::MAX_PENDING,
            "too many composition presentations"
        );
        let mut presentations = BTreeSet::new();
        for presentation in &self.presentations {
            presentation.source.validate()?;
            ensure!(
                presentations.insert(serde_json::to_vec(&presentation.source)?),
                "duplicate composition presentation"
            );
        }
        ensure!(
            self.slots.len() == self.authority.sources().len(),
            "composition slots changed"
        );
        let mut ids = BTreeSet::new();
        let mut waiters = BTreeSet::new();
        for slot in &self.slots {
            ensure!(
                ids.insert(slot.id)
                    && self.authority.source(slot.id).is_some()
                    && slot.candidates.len() <= seeddesk_core::resource_choice::MAX_HANDLERS,
                "invalid composition slot"
            );
            let mut candidates = BTreeSet::new();
            for key in &slot.candidates {
                ensure!(
                    seeddesk_core::resource_choice::valid_id(&key.id)
                        && !key.key.is_empty()
                        && key.key.len() <= 256
                        && candidates.insert(&key.id),
                    "invalid composition candidate"
                );
            }
            if let Some(waiter) = slot.receipt_waiter {
                ensure!(
                    waiter != 0
                        && waiters.insert(waiter)
                        && self.authority.dispatched_target(slot.id).is_some(),
                    "invalid composition receipt wait"
                );
            }
            if let Some(job) = &slot.job {
                ensure!(
                    job.nonce != [0; 16]
                        && job.request != 0
                        && waiters.insert(job.request)
                        && slot.candidates.contains(&job.key)
                        && application_recipe_revision(&job.spec).is_ok(),
                    "invalid composition job"
                );
            }
        }
        Ok(())
    }
    pub(in crate::desktop) fn active(&self) -> bool {
        !self.slots.is_empty()
    }
}

fn answer(request: u64, reply: &Reply) -> DesktopAction {
    DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: wire::encode(reply).expect("bounded composition reply"),
    }
}
fn unavailable(request: u64, notice: Notice) -> DesktopAction {
    answer(request, &Reply::Unavailable { notice })
}
/// The answer to a draft its caller may not start: the email wire carries no
/// reason, and the person is told why by a notice of its own.
pub(in crate::desktop) fn refused(request: u64) -> DesktopAction {
    unavailable(request, Notice::Unavailable)
}
/// Why no installed program qualifies for this draft. Only a draft too long
/// for an ordinary `mailto:` link reaches this declared path without
/// attachments; shorter ones go to the person's default email program.
fn no_capable_handler(attachments: usize, fields: &Fields) -> Notice {
    if attachments != 0 {
        Notice::NoCapableAttachmentHandler
    } else if fields.mailto_for_transport(&[], seeddesk_core::resource_choice::MAX_URI)
        == Err(Invalid::TransportLimit)
    {
        Notice::DraftTooLong
    } else {
        Notice::NoCapableHandler
    }
}
/// Callers show none of a refusal's detail, so the person sees here why
/// nothing opened. The notice carries no draft content.
fn refuse_visibly(state: &mut DesktopState, request: u64, notice: Notice) -> DesktopAction {
    let language = persistent_state(state).locale.language;
    let text = |notice: Notice| {
        notice
            .owned()
            .render(language)
            .expect("validated Email catalog")
    };
    report_direct_notice(state, text(Notice::NotOpened), text(notice), None);
    unavailable(request, notice)
}
fn refresh_presentations(state: &mut DesktopState, email: &mut State) {
    let language = persistent_state(state).locale.language;
    opening_services::with_resources(state, |resources, _| {
        email.presentations.retain(|presentation| {
            let source = &presentation.source;
            let present = resources.has_external_selection(
                &source.application,
                source.instance,
                &source.origin,
                &source.handle,
            );
            if present {
                resources.refresh_external_warning(
                    &source.application,
                    source.instance,
                    &source.origin,
                    &source.handle,
                    presentation
                        .notice
                        .owned()
                        .render(language)
                        .expect("validated Email catalog"),
                );
            }
            present
        });
        DesktopAction::None
    });
}
fn source(
    admission: &Admission,
    principal: Option<&seeddesk_core::service_principal::DesktopServicePrincipal>,
    scope: &wire::Scope,
) -> Option<Source> {
    if admission.source != DesktopServiceRequestSource::Application || !admission.relay {
        return None;
    }
    let source = Source {
        application: admission.application.clone(),
        principal: principal.cloned(),
        instance: admission.instance,
        origin: admission.origin.clone(),
        bus: scope.bus,
        sender: scope.sender.clone(),
        handle: scope.handle.clone(),
    };
    source.validate().ok()?;
    Some(source)
}
fn permitted(state: &DesktopState) -> bool {
    !generation_state(state).locked()
        && state.power.session_active
        && !state.power.preparing
        && !state.power.lock_required
}
fn parent_current(state: &DesktopState, source: &Source, request: &Request) -> bool {
    file_chooser::parent_for_request(
        state,
        &source.application,
        source.instance,
        &request.parent_name,
    )
    .is_ok_and(|parent| parent == request.parent_window)
}
fn key_of(id: &str) -> Option<CandidateKey> {
    let selected = program::cached_entry_source(id)?;
    let key = selected.declaration_for_launch()?.source_key.clone();
    Some(CandidateKey { id: id.into(), key })
}
fn qualified(attachments: bool, default: Option<&str>) -> Option<Vec<Handler>> {
    Some(
        resource_open::candidates(MAILTO, default)?
            .into_iter()
            .filter(|handler| {
                handler.kind == ProgramKind::Entry
                    && handler.sandbox.is_none()
                    && program::cached_entry_source(&handler.program)
                        .is_some_and(|selected| Candidate::qualify(selected, attachments).is_ok())
            })
            .collect(),
    )
}
fn current_candidate(key: &CandidateKey, attachments: bool) -> Option<Candidate> {
    if key_of(&key.id).as_ref() != Some(key) {
        return None;
    }
    Candidate::qualify(program::cached_entry_source(&key.id)?, attachments).ok()
}
fn launcher_spec(id: &str) -> Option<ApplicationSpec> {
    // Bundled transport helpers are registry entries whose recipes ignore the controller argument.
    // Compose the current accepted generation's declaration without host launch-record I/O,
    // matching the installed-source activation path.
    super::super::manifest::generation_manifest_with_controller(desktop_policy(), String::new())
        .applications
        .into_iter()
        .find(|spec| spec.id == id)
}

fn current_job(job: &Job, attachments: bool) -> bool {
    current_candidate(&job.key, attachments).is_some()
        && launcher_spec(&job.spec.id).as_ref() == Some(&job.spec)
}

pub(in crate::desktop) fn handle(
    state: &mut DesktopState,
    request: u64,
    admission: &Admission,
    principal: Option<&seeddesk_core::service_principal::DesktopServicePrincipal>,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = Call::decode(body, descriptor) else {
        return unavailable(request, Notice::InvalidRequest);
    };
    let mut email = generation_state(state).email_compose.clone();
    refresh_presentations(state, &mut email);
    // Reduction-only controls must still work after the original caller died.
    // Their kernel peer must be the exact helper already stored in this scope;
    // neither a numeric PID claim nor another application's socket suffices.
    if matches!(
        call.operation,
        Operation::Cancel { .. } | Operation::Finished { .. } | Operation::Abandon
    ) {
        let id = match &call.operation {
            Operation::Cancel { id } | Operation::Finished { id } => Some(*id),
            Operation::Abandon => email
                .authority
                .sources()
                .iter()
                .find(|(_, original)| {
                    original.origin.peer == admission.origin.peer
                        && original.bus == call.scope.bus
                        && original.sender == call.scope.sender
                        && original.handle == call.scope.handle
                })
                .map(|(id, _)| *id),
            _ => unreachable!(),
        };
        let Some(id) = id else {
            return answer(request, &Reply::Completed);
        };
        let Some(original) = email.authority.source(id).cloned().filter(|original| {
            admission.source == DesktopServiceRequestSource::Application
                && admission.origin.is_bounded()
                && original.origin.peer == admission.origin.peer
                && original.origin.service_context == admission.origin.service_context
                && original.bus == call.scope.bus
                && original.sender == call.scope.sender
                && original.handle == call.scope.handle
        }) else {
            return unavailable(request, Notice::Unavailable);
        };
        email.authority.cancel(&original, id);
        let completed = email
            .slots
            .iter()
            .any(|slot| slot.id == id && slot.completed);
        let mut actions = Vec::new();
        if !completed {
            actions.push(opening_services::with_resources(state, |resources, _| {
                resources.cancel_external_selection(
                    &original.application,
                    original.instance,
                    &original.origin,
                    &original.handle,
                )
            }));
        }
        if !matches!(call.operation, Operation::Cancel { .. }) {
            email.authority.worker_finished(&original, id);
            if let Some(waiter) = email
                .slots
                .iter()
                .find(|slot| slot.id == id)
                .and_then(|slot| slot.receipt_waiter)
            {
                actions.push(unavailable(waiter, Notice::Cancelled));
            }
            email.slots.retain(|slot| slot.id != id);
        }
        update_generation_state(state, |generation| generation.email_compose = email);
        actions.push(answer(request, &Reply::Completed));
        return desktop_actions(actions);
    }
    let Some(source) = source(admission, principal, &call.scope) else {
        return unavailable(request, Notice::Unavailable);
    };
    let action = match call.operation {
        Operation::Begin {
            fields,
            attachments,
            parent,
            activation_token,
            association_hint,
        } => {
            if !permitted(state)
                || association_hint
                    .as_deref()
                    .is_some_and(|id| !seeddesk_core::resource_choice::valid_id(id))
            {
                return unavailable(request, Notice::Unavailable);
            }
            let Ok(parent_window) = file_chooser::parent_for_request(
                state,
                &source.application,
                source.instance,
                &parent,
            ) else {
                return unavailable(request, Notice::InvalidRequest);
            };
            let Some(handlers) = qualified(attachments != 0, association_hint.as_deref()) else {
                return unavailable(request, Notice::Unavailable);
            };
            if handlers.is_empty() {
                let notice = no_capable_handler(attachments, &fields);
                return refuse_visibly(state, request, notice);
            }
            if handlers.len() > seeddesk_core::resource_choice::MAX_HANDLERS {
                return unavailable(request, Notice::Unavailable);
            }
            let keys: Vec<_> = handlers
                .iter()
                .filter_map(|handler| key_of(&handler.program))
                .collect();
            let input = Request {
                fields,
                attachments,
                parent_name: parent,
                parent_window,
                activation_token,
            };
            let Ok(id) =
                email
                    .authority
                    .begin(source.clone(), input, *uuid::Uuid::new_v4().as_bytes())
            else {
                return unavailable(request, Notice::Unavailable);
            };
            if !email.slots.iter().any(|slot| slot.id == id) {
                email.slots.push(Slot {
                    id,
                    candidates: keys,
                    association: association_hint,
                    choosing: false,
                    completed: false,
                    save_claimed: false,
                    receipt_waiter: None,
                    job: None,
                });
            }
            answer(
                request,
                &Reply::Begun {
                    id,
                    principal: source.principal.clone(),
                },
            )
        }
        Operation::Choose { id } => {
            let Some(input) = email.authority.request(&source, id).cloned() else {
                return unavailable(request, Notice::Unavailable);
            };
            let Some(slot) = email.slots.iter_mut().find(|slot| slot.id == id) else {
                return unavailable(request, Notice::Unavailable);
            };
            if slot.choosing
                || email.authority.cancelled(&source, id)
                || !permitted(state)
                || !parent_current(state, &source, &input)
            {
                return unavailable(request, Notice::Cancelled);
            }
            let Some(mut handlers) = qualified(input.attachments != 0, slot.association.as_deref())
            else {
                return unavailable(request, Notice::Unavailable);
            };
            handlers.retain(|handler| {
                key_of(&handler.program).is_some_and(|key| slot.candidates.contains(&key))
            });
            if handlers.is_empty() {
                let notice = no_capable_handler(input.attachments, &input.fields);
                return refuse_visibly(state, request, notice);
            }
            slot.choosing = true;
            opening_services::with_resources(state, |resources, state| {
                resources.prepare_external_selection(
                    state,
                    request,
                    source.application.clone(),
                    source.instance,
                    source.origin.clone(),
                    source.handle.clone(),
                    Question {
                        resource: Resource::Uri {
                            uri: b"mailto:".to_vec(),
                        },
                        mime_type: MAILTO.into(),
                        handlers,
                        writable: false,
                        omitted: 0,
                        remember: Default::default(),
                    },
                    input.activation_token,
                )
            })
        }
        Operation::Prepare { id, staged } => queue(
            state,
            &mut email,
            request,
            &source,
            id,
            JobKind::Prepare { staged },
        ),
        Operation::Publish { id, custody } => {
            if email.authority.dispatched_target(id).is_some()
                && !email
                    .authority
                    .publication_matches(&source, id, custody.as_ref())
            {
                return answer(
                    request,
                    &Reply::Status {
                        cancelled: true,
                        outcome: Some(wire::Outcome::Unconfirmed),
                    },
                );
            }
            if let Some(Some(outcome)) = email.authority.receipt(&source, id) {
                answer(
                    request,
                    &Reply::Status {
                        cancelled: email.authority.cancelled(&source, id),
                        outcome: Some(wire_outcome(outcome)),
                    },
                )
            } else if email.authority.dispatched_target(id).is_some() {
                answer(request, &Reply::Dispatched)
            } else {
                queue(
                    state,
                    &mut email,
                    request,
                    &source,
                    id,
                    JobKind::Publish {
                        custody: custody.map(Box::new),
                    },
                )
            }
        }
        Operation::Receipt { id } => match email.authority.receipt(&source, id) {
            Some(outcome) => answer(
                request,
                &Reply::Status {
                    cancelled: email.authority.cancelled(&source, id),
                    outcome: outcome.map(wire_outcome),
                },
            ),
            None => unavailable(request, Notice::Unavailable),
        },
        Operation::WaitReceipt { id } => {
            let Some(outcome) = email.authority.receipt(&source, id) else {
                return unavailable(request, Notice::Unavailable);
            };
            let cancelled = email.authority.cancelled(&source, id);
            if cancelled || outcome.is_some() || email.authority.dispatched_target(id).is_none() {
                answer(
                    request,
                    &Reply::Status {
                        cancelled,
                        outcome: outcome.map(wire_outcome),
                    },
                )
            } else {
                let Some(slot) = email.slots.iter_mut().find(|slot| slot.id == id) else {
                    return unavailable(request, Notice::Unavailable);
                };
                if slot.receipt_waiter.is_some() {
                    return unavailable(request, Notice::Unavailable);
                }
                slot.receipt_waiter = Some(request);
                DesktopAction::None
            }
        }
        Operation::SaveDefault { id } => {
            let target_current = email.authority.dispatched_target(id).is_some_and(|target| {
                current_candidate(
                    &CandidateKey {
                        id: target.desktop_id.clone(),
                        key: target.declaration.source_key.clone(),
                    },
                    email
                        .authority
                        .request(&source, id)
                        .is_some_and(|input| input.attachments != 0),
                )
                .is_some()
                    && launcher_spec(&target.launcher_id)
                        .and_then(|spec| application_recipe_revision(&spec).ok())
                        .as_ref()
                        == Some(&target.recipe)
            });
            if !target_current
                || email
                    .authority
                    .request(&source, id)
                    .is_none_or(|input| !parent_current(state, &source, input))
            {
                return unavailable(request, Notice::Unavailable);
            }
            let selection = generation_state(state).resource_open.external_selection(
                &source.application,
                source.instance,
                &source.origin,
                &source.handle,
            );
            if !permitted(state)
                || email.authority.cancelled(&source, id)
                || email.authority.receipt(&source, id)
                    != Some(Some(operations::Outcome::Acknowledged))
                || selection.as_ref().is_none_or(|choice| !choice.persist)
            {
                return unavailable(request, Notice::Cancelled);
            }
            let Some(slot) = email.slots.iter_mut().find(|slot| slot.id == id) else {
                return unavailable(request, Notice::Unavailable);
            };
            if slot.save_claimed {
                return unavailable(request, Notice::Unavailable);
            }
            slot.save_claimed = true;
            answer(request, &Reply::SaveAllowed)
        }
        Operation::Complete { id, saved, warning } => {
            let confirmed = email.authority.receipt(&source, id)
                == Some(Some(operations::Outcome::Acknowledged));
            let cancelled = email.authority.cancelled(&source, id);
            if saved
                && (!confirmed
                    || cancelled
                    || email
                        .slots
                        .iter()
                        .find(|slot| slot.id == id)
                        .is_none_or(|slot| !slot.save_claimed))
            {
                return unavailable(request, Notice::Unavailable);
            }
            let notice = warning.or((!confirmed).then_some(Notice::HandoffUnconfirmed));
            opening_services::with_resources(state, |resources, state| {
                let warning = notice.map(|notice| {
                    notice
                        .owned()
                        .render(persistent_state(state).locale.language)
                        .expect("validated Email catalog")
                });
                let completed = resources.complete_external_selection(
                    &source.application,
                    source.instance,
                    &source.origin,
                    &source.handle,
                    confirmed,
                    saved,
                    warning,
                );
                if completed {
                    if let Some(slot) = email.slots.iter_mut().find(|slot| slot.id == id) {
                        slot.completed = true;
                    }
                    if let Some(notice) = notice.filter(|_| {
                        resources.has_external_selection(
                            &source.application,
                            source.instance,
                            &source.origin,
                            &source.handle,
                        )
                    }) {
                        email.presentations.retain(|held| held.source != source);
                        email.presentations.push(Presentation {
                            source: source.clone(),
                            notice,
                        });
                    }
                }
                answer(request, &Reply::Completed)
            })
        }
        Operation::Cancel { .. } | Operation::Finished { .. } | Operation::Abandon => {
            unreachable!()
        }
    };
    update_generation_state(state, |generation| generation.email_compose = email);
    action
}

fn wire_outcome(outcome: operations::Outcome) -> wire::Outcome {
    match outcome {
        operations::Outcome::Acknowledged => wire::Outcome::Acknowledged,
        operations::Outcome::RefusedBeforeDispatch => wire::Outcome::RefusedBeforeDispatch,
        operations::Outcome::Unconfirmed => wire::Outcome::Unconfirmed,
    }
}
fn queue(
    state: &mut DesktopState,
    email: &mut State,
    request: u64,
    source: &Source,
    id: Id,
    kind: JobKind,
) -> DesktopAction {
    let Some(input) = email.authority.request(source, id) else {
        return unavailable(request, Notice::Unavailable);
    };
    if email.authority.cancelled(source, id)
        || !permitted(state)
        || !parent_current(state, source, input)
    {
        return unavailable(request, Notice::Cancelled);
    }
    let Some(choice) = generation_state(state).resource_open.external_selection(
        &source.application,
        source.instance,
        &source.origin,
        &source.handle,
    ) else {
        return unavailable(request, Notice::Cancelled);
    };
    let Some(slot) = email.slots.iter_mut().find(|slot| slot.id == id) else {
        return unavailable(request, Notice::Unavailable);
    };
    let Some(key) = slot
        .candidates
        .iter()
        .find(|key| key.id == choice.handler.program)
        .cloned()
    else {
        return unavailable(request, Notice::Unavailable);
    };
    let Some(candidate) = current_candidate(&key, input.attachments != 0) else {
        return unavailable(request, Notice::Unavailable);
    };
    let Some(spec) = launcher_spec(candidate.launcher_id()) else {
        return unavailable(request, Notice::Unavailable);
    };
    if slot.job.is_some() {
        return unavailable(request, Notice::Unavailable);
    }
    if let JobKind::Prepare { staged } = &kind {
        if let Some((draft, _)) = email.authority.prepared_draft(source, id) {
            return if draft.staged == *staged {
                // Recompute only a read-only exact binding, with no activation.
                answer(
                    request,
                    &Reply::Prepared {
                        binding: email
                            .authority
                            .prepared_binding(source, id)
                            .expect("prepared binding"),
                    },
                )
            } else {
                unavailable(request, Notice::AttachmentChanged)
            };
        }
    } else if email.authority.prepared_draft(source, id).is_none() {
        return unavailable(request, Notice::Unavailable);
    }
    slot.job = Some(Job {
        nonce: *uuid::Uuid::new_v4().as_bytes(),
        request,
        key,
        spec,
        kind,
    });
    request_wake(state, MIN_DESKTOP_WAKE_MICROS);
    DesktopAction::None
}

struct Read {
    id: Id,
    job: Job,
    input: Request,
    staged: Option<crate::file_view::Manifest>,
    candidate: Candidate,
}
struct ReadAnswer {
    id: Id,
    nonce: Id,
    result: std::result::Result<(Draft, Envelope), Refusal>,
}
#[derive(Default)]
struct Runtime {
    reader: Option<desktop_reader::DesktopReader<Read, ReadAnswer>>,
    in_flight: Option<(Id, Id)>,
    reaper: Option<desktop_reader::DesktopReader<Vec<ProcessReference>, Vec<ProcessReference>>>,
    reaping: bool,
    next_reap: Duration,
}
thread_local! { static RUNTIME: RefCell<Runtime> = RefCell::new(Runtime::default()); }
fn read(work: Read) -> ReadAnswer {
    let result = work.candidate.prepare(&work.job.spec).and_then(|prepared| {
        let uris = work
            .staged
            .as_ref()
            .map(|manifest| {
                manifest
                    .paths()
                    .iter()
                    .map(|path| program::file_uri(path.as_os_str().as_encoded_bytes()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let envelope = prepared.compose(&work.input.fields, &uris)?;
        let draft =
            Draft::from_envelope(&envelope, work.staged).map_err(|_| Refusal::TransportLimit)?;
        Ok((draft, envelope))
    });
    ReadAnswer {
        id: work.id,
        nonce: work.job.nonce,
        result,
    }
}

fn helper_gone_at(root: &Path, helper: ProcessReference) -> bool {
    let path = root.join(helper.pid.to_string());
    match seeddesk_core::process_facts::reference(&path, helper.pid) {
        Ok(None) => true,
        Ok(Some(actual)) => actual != helper,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            matches!(fs::metadata(&path),Err(error) if error.kind()==io::ErrorKind::NotFound)
        }
        Err(_) => false,
    }
}
fn reap_helpers(helpers: Vec<ProcessReference>) -> Vec<ProcessReference> {
    helpers
        .into_iter()
        .filter(|helper| helper_gone_at(Path::new("/proc"), *helper))
        .collect()
}

pub(in crate::desktop) fn poll(state: &mut DesktopState) -> DesktopAction {
    let mut email = generation_state(state).email_compose.clone();
    refresh_presentations(state, &mut email);
    if !email.active() {
        update_generation_state(state, |generation| generation.email_compose = email);
        return DesktopAction::None;
    }
    let mut actions = Vec::new();
    let helpers = email
        .authority
        .sources()
        .into_iter()
        .map(|(_, source)| source.helper())
        .collect::<Vec<_>>();
    let ended = RUNTIME.with(|held| {
        let mut runtime = held.borrow_mut();
        let ended = runtime.reaper.as_ref().and_then(|reader| reader.answer());
        if ended.is_some() {
            runtime.reaping = false;
        }
        let now = seeddesk_core::clock::behaviour_monotonic();
        if !runtime.reaping && now >= runtime.next_reap {
            if runtime.reaper.is_none() {
                runtime.reaper =
                    desktop_reader::DesktopReader::start("Email helper liveness", reap_helpers);
            }
            if runtime
                .reaper
                .as_ref()
                .is_some_and(|reader| reader.request(helpers))
            {
                runtime.reaping = true;
                runtime.next_reap = now.saturating_add(Duration::from_secs(1));
            }
        }
        ended.unwrap_or_default()
    });
    for helper in ended {
        for (id, source) in email
            .authority
            .sources()
            .into_iter()
            .filter(|(_, source)| source.helper() == helper)
        {
            if let Some(slot) = email.slots.iter().find(|slot| slot.id == id) {
                if let Some(job) = &slot.job {
                    actions.push(unavailable(job.request, Notice::Cancelled));
                }
                if let Some(waiter) = slot.receipt_waiter {
                    actions.push(unavailable(waiter, Notice::Cancelled));
                }
                if !slot.completed {
                    actions.push(opening_services::with_resources(state, |resources, _| {
                        resources.cancel_external_selection(
                            &source.application,
                            source.instance,
                            &source.origin,
                            &source.handle,
                        )
                    }));
                }
            }
            email.slots.retain(|slot| slot.id != id);
        }
        email.authority.helper_ended(helper);
    }

    for (id, source) in email.authority.sources() {
        let choosing = email
            .slots
            .iter()
            .any(|slot| slot.id == id && slot.choosing);
        if !permitted(state)
            || choosing
                && !generation_state(state)
                    .resource_open
                    .has_external_selection(
                        &source.application,
                        source.instance,
                        &source.origin,
                        &source.handle,
                    )
        {
            email.authority.cancel(&source, id);
        }
    }
    for slot in &mut email.slots {
        let Some(waiter) = slot.receipt_waiter else {
            continue;
        };
        let Some(source) = email.authority.source(slot.id) else {
            continue;
        };
        let cancelled = email.authority.cancelled(source, slot.id);
        let outcome = email.authority.receipt(source, slot.id).flatten();
        if cancelled || outcome.is_some() {
            slot.receipt_waiter = None;
            actions.push(answer(
                waiter,
                &Reply::Status {
                    cancelled,
                    outcome: outcome.map(wire_outcome),
                },
            ));
        }
    }
    let finished = RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let answer = runtime.reader.as_ref().and_then(|reader| reader.answer());
        if answer.is_some() {
            runtime.in_flight = None;
        }
        answer
    });
    if let Some(finished) = finished {
        let slot = email.slots.iter_mut().find(|slot| slot.id == finished.id);
        if let Some(slot) = slot {
            if slot
                .job
                .as_ref()
                .is_some_and(|job| job.nonce == finished.nonce)
            {
                let job = slot.job.take().unwrap();
                let source = email
                    .authority
                    .source(slot.id)
                    .cloned()
                    .expect("admitted job");
                let input = email
                    .authority
                    .request(&source, slot.id)
                    .expect("admitted job");
                let live = !email.authority.cancelled(&source, slot.id)
                    && permitted(state)
                    && parent_current(state, &source, input)
                    && current_job(&job, input.attachments != 0);
                let action = if live {
                    match finished.result {
                        Ok((draft, envelope)) => adopt(
                            state,
                            &mut email,
                            finished.id,
                            &source,
                            job,
                            draft,
                            envelope,
                        ),
                        Err(Refusal::TransportLimit) => {
                            unavailable(job.request, Notice::TransportLimit)
                        }
                        Err(_) => unavailable(job.request, Notice::HandoffFailed),
                    }
                } else {
                    unavailable(job.request, Notice::Cancelled)
                };
                actions.push(action);
            }
        }
    }
    // A rejected proposal may have consumed an answer. Its checkpoint still
    // has the job: the next poll repeats only this read-only preparation.
    let next = email
        .slots
        .iter()
        .find_map(|slot| slot.job.as_ref().map(|job| (slot.id, job.clone())));
    if let Some((id, job)) = next {
        let prepared = email.authority.source(id).cloned().and_then(|source| {
            let input = email.authority.request(&source, id)?.clone();
            if email.authority.cancelled(&source, id) || !current_job(&job, input.attachments != 0)
            {
                return None;
            }
            let staged = match &job.kind {
                JobKind::Prepare { staged } => staged.clone(),
                JobKind::Publish { .. } => email
                    .authority
                    .prepared_draft(&source, id)
                    .and_then(|(draft, _)| draft.staged.clone()),
            };
            Some(Read {
                id,
                job: job.clone(),
                candidate: current_candidate(&job.key, input.attachments != 0)?,
                input,
                staged,
            })
        });
        let scheduled = prepared.is_some_and(|work| {
            RUNTIME.with(|runtime| {
                let mut runtime = runtime.borrow_mut();
                // The one reader may still be retiring a cancelled job. No second
                // reader or queue is created, and the checkpoint retains this work.
                if runtime.in_flight.is_some() {
                    return true;
                }
                if runtime.reader.is_none() {
                    runtime.reader =
                        desktop_reader::DesktopReader::start("Email source preparation", read);
                }
                if runtime
                    .reader
                    .as_ref()
                    .is_some_and(|reader| reader.request(work))
                {
                    runtime.in_flight = Some((id, job.nonce));
                    true
                } else {
                    false
                }
            })
        });
        if !scheduled {
            if let Some(slot) = email.slots.iter_mut().find(|slot| slot.id == id) {
                slot.job = None;
            }
            actions.push(unavailable(job.request, Notice::Unavailable));
        }
    }
    update_generation_state(state, |generation| generation.email_compose = email);
    // Active workers are bounded separately from the public helper. No idle
    // work is scheduled when all exact workers have finished.
    request_wake(state, 100_000);
    desktop_actions(actions)
}

fn adopt(
    state: &mut DesktopState,
    email: &mut State,
    id: Id,
    source: &Source,
    job: Job,
    draft: Draft,
    envelope: Envelope,
) -> DesktopAction {
    match job.kind {
        JobKind::Prepare { .. } => match email.authority.prepared(source, id, draft, envelope) {
            Ok(binding) => answer(job.request, &Reply::Prepared { binding }),
            Err(_) => unavailable(job.request, Notice::AttachmentChanged),
        },
        JobKind::Publish { custody } => {
            if email
                .authority
                .ready(source, id, draft, envelope, custody.map(|receipt| *receipt))
                .is_err()
            {
                return unavailable(job.request, Notice::AttachmentChanged);
            }
            let Some(choice) = generation_state(state).resource_open.external_selection(
                &source.application,
                source.instance,
                &source.origin,
                &source.handle,
            ) else {
                return unavailable(job.request, Notice::Cancelled);
            };
            let envelope = email
                .authority
                .ready_envelope(source, id)
                .expect("prepared envelope")
                .clone();
            let output = shell_outputs(state)
                .get(notification_output(state))
                .copied();
            let Some(output) = output else {
                return unavailable(job.request, Notice::Unavailable);
            };
            let mut launch = launch_application_with_activation_source(
                &envelope.target.launcher_id,
                centered_in_work_area(output, OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT),
                LaunchSize::Program,
                envelope.parameters,
                LaunchActivationTarget::ApplicationId {
                    app_id: envelope.target.desktop_id.clone(),
                },
                resource_open::handoff_source(
                    job.request,
                    choice.activation_token.as_deref(),
                    choice.confirmed,
                ),
            );
            let DesktopAction::LaunchApplication {
                image_declaration,
                service_context,
                parameters,
                ..
            } = &mut launch
            else {
                unreachable!()
            };
            if validate_launch_parameters(&job.spec, parameters).is_err() {
                return unavailable(job.request, Notice::TransportLimit);
            }
            *image_declaration = Some(envelope.target.declaration);
            service_context.insert("desktop_application".into(), envelope.target.desktop_id);
            service_context.insert(
                CONTEXT_KEY.into(),
                uuid::Uuid::from_bytes(id).simple().to_string(),
            );
            match email.authority.dispatch(source, id) {
                operations::Dispatch::First(committed) => {
                    // Emit the exact committed transport while retaining the
                    // launch's independently supplied regional snapshot.
                    let DesktopAction::LaunchApplication { parameters, .. } = &mut launch else {
                        unreachable!()
                    };
                    parameters.extend(committed.parameters);
                    desktop_actions([launch, answer(job.request, &Reply::Dispatched)])
                }
                operations::Dispatch::Receipt(outcome) => answer(
                    job.request,
                    &Reply::Status {
                        cancelled: email.authority.cancelled(source, id),
                        outcome: outcome.map(wire_outcome),
                    },
                ),
                operations::Dispatch::Refused => unavailable(job.request, Notice::Cancelled),
            }
        }
    }
}

/// The holder supplies no target authority in the body. The broker attached
/// this immutable nonce, exact helper and actual selected image independently.
fn recipient(email: &State, admission: &Admission) -> Option<(Id, Source, ProcessReference)> {
    if admission.source != DesktopServiceRequestSource::Application
        || !admission.relay
        || !admission.origin.is_bounded()
    {
        return None;
    }
    let nonce = admission.origin.service_context.get(CONTEXT_KEY)?;
    let id = *uuid::Uuid::parse_str(nonce).ok()?.as_bytes();
    if uuid::Uuid::from_bytes(id).simple().to_string() != *nonce {
        return None;
    }
    let target = email.authority.dispatched_target(id)?;
    let image = admission.image.as_ref()?;
    let caller = admission.origin.delegated.as_ref()?;
    if admission.application != target.launcher_id
        || admission.origin.service_context.get("desktop_application") != Some(&target.desktop_id)
        || image.subject
            != (ProcessReference {
                pid: caller.pid,
                start_ticks: caller.start_ticks,
            })
        || key_of(&target.desktop_id)?.key != target.declaration.source_key
        || launcher_spec(&target.launcher_id)
            .and_then(|spec| application_recipe_revision(&spec).ok())
            .as_ref()
            != Some(&target.recipe)
    {
        return None;
    }
    Some((
        id,
        email.authority.source(id)?.clone(),
        ProcessReference {
            pid: admission.origin.peer.pid,
            start_ticks: admission.origin.peer.start_ticks,
        },
    ))
}

pub(in crate::desktop) fn preflight(
    state: &mut DesktopState,
    request: u64,
    admission: &Admission,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let mut email = generation_state(state).email_compose.clone();
    let allowed = seeddesk_core::application_activation::decode_bound_request(body, descriptor)
        .ok()
        .filter(|nonce| {
            nonce.as_ref().is_none_or(|nonce| {
                admission.origin.service_context.get(CONTEXT_KEY) == Some(nonce)
            })
        })
        .and_then(|_| recipient(&email, admission))
        .is_some_and(|(id, source, helper)| {
            !email.authority.cancelled(&source, id)
                && permitted(state)
                && email.authority.admit_recipient(
                    id,
                    admission.instance,
                    helper,
                    admission.image.as_ref().expect("checked image"),
                )
        });
    update_generation_state(state, |generation| generation.email_compose = email);
    DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: seeddesk_core::application_activation::encode_reply(
            &seeddesk_core::application_activation::Reply::new(allowed),
        )
        .expect("bounded admission"),
    }
}

pub(in crate::desktop) fn observation(
    state: &mut DesktopState,
    request: u64,
    admission: &Admission,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let mut email = generation_state(state).email_compose.clone();
    let recorded = crate::application_handoff::decode(body, descriptor)
        .ok()
        .and_then(|outcome| recipient(&email, admission).map(|facts| (outcome, facts)))
        .is_some_and(|(outcome, (id, source, helper))| {
            email.authority.observe(
                &source,
                id,
                admission.instance,
                helper,
                admission.image.as_ref().expect("checked image"),
                outcome,
            )
        });
    update_generation_state(state, |generation| generation.email_compose = email);
    DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: crate::application_handoff::encode_reply(recorded).expect("bounded observation"),
    }
}

pub(in crate::desktop) fn request_closed(state: &mut DesktopState, request: u64) {
    update_generation_state(state, |generation| {
        let email = &mut generation.email_compose;
        for slot in &mut email.slots {
            if slot.receipt_waiter == Some(request) {
                slot.receipt_waiter = None;
            }
        }
        let ids: Vec<_> = email
            .slots
            .iter()
            .filter(|slot| slot.job.as_ref().is_some_and(|job| job.request == request))
            .map(|slot| slot.id)
            .collect();
        for id in ids {
            if let Some(source) = email.authority.source(id).cloned() {
                email.authority.cancel(&source, id);
            }
            if let Some(slot) = email.slots.iter_mut().find(|slot| slot.id == id) {
                slot.job = None;
            }
        }
    });
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;

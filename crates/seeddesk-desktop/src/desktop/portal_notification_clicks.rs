//! Explicit notification activation. Only original broker-held local input
//! can redeem prepared source metadata. Pending work and operation nonces live
//! in RAM, never in the archive, exported state or automatic restoration.
use super::portal_notification_registered::RegisteredActivation;
use super::portal_notification_service::{
    self as service, Admission, PreparedSource, SourceSnapshot,
};
use super::portal_notification_sources::InstalledActivation;
use super::*;
use crate::notification_portal::lifetime::{Approval, RetainedScope, Selection};
use seeddesk_core::{
    application_activation,
    desktop_protocol::{DesktopIntentId, ExecutableRequestId, PreparedExecutableState},
    process_facts::ProcessReference,
};

const MAX_CLICKS: usize = 8;
const SOURCE_MICROS: u64 = 3_000_000;
const DISPATCH_MICROS: u64 = seeddesk_core::desktop_protocol::MAX_EXECUTABLE_LEASE_MICROS;
pub(super) const CONTEXT_KEY: &str = "notification_activation";

struct Click {
    key: notifications::NotificationKey,
    revision: u64,
    selection: Selection,
    scope: RetainedScope,
    snapshot: SourceSnapshot,
    deadline: u64,
    intent: Option<DesktopIntentId>,
}

enum Destination {
    Launch {
        application: String,
        context: Option<u64>,
        query: bool,
    },
    Signal {
        application: String,
        instance: DesktopApplicationInstance,
        helper: ProcessReference,
        caller: ProcessReference,
    },
}

struct Active {
    nonce: String,
    click: Click,
    prepared: PreparedSource,
    destination: Destination,
    deadline: u64,
}

#[derive(Default)]
struct Runtime {
    pending: BTreeMap<u64, Click>,
    active: Vec<Active>,
}
thread_local! { static RUNTIME: RefCell<Runtime> = RefCell::new(Runtime::default()); }

fn permitted(state: &DesktopState) -> bool {
    let route = InteractionRoute::of(state);
    route.pointer() == InteractionOwner::Shell && route.keyboard() == InteractionOwner::Shell
}

fn live(state: &DesktopState, click: &Click) -> bool {
    if !permitted(state) || !click.snapshot.current_scope(&click.scope) {
        return false;
    }
    let generation = generation_state(state);
    generation.notifications.items.iter().any(|record| {
        record.active
            && record.notification.key == click.key
            && record.origin
                == NotificationOrigin::Portal {
                    revision: click.revision,
                }
    }) && generation
        .portal_notifications
        .lookup(&click.key)
        .is_some_and(|record| {
            record.revision() == click.revision
                && record.scope() == &click.scope
                && !record.withdrawn()
                && match click.selection {
                    Selection::Default => true,
                    Selection::Button(index) => record.actions().buttons().get(index).is_some(),
                }
        })
}

pub(super) fn begin(
    state: &mut DesktopState,
    key: &notifications::NotificationKey,
    revision: u64,
    selection: Selection,
) -> DesktopAction {
    let generation = generation_state(state);
    let Some(record) = generation
        .portal_notifications
        .lookup(key)
        .filter(|record| record.revision() == revision)
    else {
        return DesktopAction::None;
    };
    let scope = record.scope().clone();
    let Some(snapshot) = SourceSnapshot::for_scope(&scope) else {
        return DesktopAction::None;
    };
    let Some(deadline) = super::autostart::monotonic_micros()
        .ok()
        .and_then(|now| now.checked_add(SOURCE_MICROS))
    else {
        return DesktopAction::None;
    };
    let click = Click {
        key: key.clone(),
        revision,
        selection,
        scope,
        snapshot,
        deadline,
        intent: None,
    };
    if !live(state, &click) {
        return DesktopAction::None;
    }
    let request = RUNTIME.with(|held| {
        let mut runtime = held.borrow_mut();
        if runtime.pending.len() + runtime.active.len() >= MAX_CLICKS {
            return None;
        }
        let request = super::desktop_intent::allocate_request()?;
        runtime.pending.insert(request, click);
        Some(request)
    });
    let Some(request) = request else {
        return DesktopAction::None;
    };
    request_wake(state, MIN_DESKTOP_WAKE_MICROS);
    DesktopAction::RetainDesktopIntent { request }
}

pub(super) fn intent_ready(
    state: &mut DesktopState,
    request: u64,
    intent: Option<DesktopIntentId>,
) -> DesktopAction {
    let queued = RUNTIME.with(|held| {
        let mut runtime = held.borrow_mut();
        let click = runtime.pending.get_mut(&request)?;
        let now = super::autostart::monotonic_micros().unwrap_or(u64::MAX);
        if click.intent.is_some() {
            return None;
        }
        if intent.is_none() || click.deadline <= now || !live(state, click) {
            runtime.pending.remove(&request);
            return None;
        }
        click.intent = intent;
        Some((click.scope.clone(), click.snapshot.clone(), click.deadline))
    });
    let Some((scope, snapshot, deadline)) = queued else {
        return DesktopAction::None;
    };
    match service::prepare_click(state, request, scope, snapshot, deadline) {
        Some(action) => action,
        None => {
            RUNTIME.with(|held| {
                held.borrow_mut().pending.remove(&request);
            });
            DesktopAction::None
        }
    }
}

pub(super) fn owns_lease(request: ExecutableRequestId) -> bool {
    RUNTIME.with(|held| {
        held.borrow().active.iter().any(|active| {
            matches!(&active.prepared,
        PreparedSource::Registered(source) if source.receipt().request == request)
        })
    })
}

pub(super) fn reset() {
    RUNTIME.with(|held| *held.borrow_mut() = Runtime::default());
}

pub(super) fn source_ready(
    state: &mut DesktopState,
    request: u64,
    prepared: Option<PreparedSource>,
) -> DesktopAction {
    let Some(click) = RUNTIME.with(|held| held.borrow_mut().pending.remove(&request)) else {
        return DesktopAction::None;
    };
    let Some(prepared) = prepared else {
        return DesktopAction::None;
    };
    let Some(intent) = click.intent else {
        return DesktopAction::None;
    };
    let now = super::autostart::monotonic_micros().unwrap_or(u64::MAX);
    if now >= click.deadline || !live(state, &click) {
        return DesktopAction::None;
    }
    let generation = generation_state(state);
    let Some(record) = generation.portal_notifications.lookup(&click.key) else {
        return DesktopAction::None;
    };
    if !record
        .binding()
        .is_some_and(|binding| prepared.current().accepts_retained_binding(binding))
    {
        return DesktopAction::None;
    }
    let approvals = generation
        .portal_notifications
        .records()
        .iter()
        .map(|record| {
            let current = record.scope() == &click.scope
                && record
                    .binding()
                    .is_some_and(|binding| prepared.current().accepts_retained_binding(binding));
            (
                record.key().clone(),
                Approval {
                    source_allowed: current,
                    binding_current: current,
                    route_current: current
                        && record
                            .route()
                            .is_some_and(|route| service::route_live(&generation, route)),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    // Revalidate on a local clone so approvals stay transient and are never persisted into
    // generation state.
    let mut retained = generation.portal_notifications.clone();
    retained.revalidate(|record| approvals.get(record.key()).copied().unwrap_or_default());
    let Some(invocation) = retained.invoke(&click.key, click.revision, click.selection) else {
        return DesktopAction::None;
    };
    if invocation.binding.is_none() {
        return DesktopAction::None;
    }
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let Some((operation, destination)) = operation(
        state,
        &click,
        &prepared,
        invocation.action,
        invocation.route,
        &nonce,
    ) else {
        return DesktopAction::None;
    };
    let Some(deadline) = now.checked_add(DISPATCH_MICROS) else {
        return DesktopAction::None;
    };
    let added = RUNTIME.with(|held| {
        let mut runtime = held.borrow_mut();
        if runtime.active.len() + runtime.pending.len() >= MAX_CLICKS
            || runtime.active.iter().any(|active| active.nonce == nonce)
        {
            return false;
        }
        runtime.active.push(Active {
            nonce,
            click,
            prepared,
            destination,
            deadline,
        });
        true
    });
    if !added {
        return DesktopAction::None;
    }
    DesktopAction::WithDesktopIntent {
        intent,
        operation: Box::new(operation),
    }
}

fn operation(
    state: &DesktopState,
    click: &Click,
    prepared: &PreparedSource,
    action: Option<&crate::notification_portal::Action>,
    route: Option<&crate::notification_portal::lifetime::LiveRoute>,
    nonce: &str,
) -> Option<(DesktopAction, Destination)> {
    enum Choice {
        Registered,
        Exec,
        Dbus(crate::dbus_activation_payload::ActivationPayload),
        Signal,
    }
    let choice = match prepared {
        PreparedSource::Installed(source) => match source.activation(action).ok()? {
            InstalledActivation::Exec => Choice::Exec,
            InstalledActivation::Dbus(payload) => Choice::Dbus(payload),
            InstalledActivation::DirectedSignal => Choice::Signal,
        },
        PreparedSource::Registered(source) => match source.activation(action).ok()? {
            RegisteredActivation::PlainRegisteredDefault => Choice::Registered,
            RegisteredActivation::DirectedSignal => Choice::Signal,
        },
    };
    if matches!(choice, Choice::Signal) {
        let route = route?;
        let id = generation_state(state)
            .portal_notifications
            .lookup(&click.key)?
            .id()
            .to_owned();
        let delivery =
            service::action_delivery(&generation_state(state), route, &id, action?, nonce.into())?;
        return Some((
            delivery.operation,
            Destination::Signal {
                application: delivery.application,
                instance: delivery.instance,
                helper: delivery.helper,
                caller: route.caller,
            },
        ));
    }
    let output = shell_outputs(state)
        .get(notification_output(state))
        .copied()?;
    let query = matches!(choice, Choice::Dbus(_));
    let mut launch = match (choice, prepared) {
        (Choice::Registered, PreparedSource::Registered(source)) => {
            let applications = catalog_applications();
            let application = applications
                .iter()
                .find(|entry| entry.id == source.spec().id)?;
            let mut launch = launch_application(
                &source.spec().id,
                centered_in_work_area(output, application.width, application.height),
                LaunchSize::Desktop,
                BTreeMap::new(),
            );
            if let DesktopAction::LaunchApplication {
                required_executable,
                ..
            } = &mut launch
            {
                *required_executable = Some(source.receipt().reference.clone());
            }
            launch
        }
        (Choice::Exec, PreparedSource::Installed(source)) => {
            let mut arguments = source
                .selected()
                .application()
                .command
                .iter()
                .map(|part| part.as_bytes().to_vec())
                .collect::<Vec<_>>();
            *arguments.first_mut()? = source
                .native()
                .executable()
                .as_os_str()
                .as_encoded_bytes()
                .to_vec();
            let parameters = desktop_command_parameters(&arguments, None)?;
            launch_application_with_activation(
                DESKTOP_ENTRY_APPLICATION_ID,
                centered_in_work_area(output, OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT),
                LaunchSize::Program,
                parameters,
                LaunchActivationTarget::ApplicationId {
                    app_id: source.selected().source().desktop_id().into(),
                },
            )
        }
        (Choice::Dbus(payload), PreparedSource::Installed(source)) => {
            let mut parameters =
                crate::dbus_activation_payload::launch_parameters(&payload).ok()?;
            parameters.insert(
                DESKTOP_ENTRY_DBUS_NAME_PARAMETER.into(),
                source
                    .selected()
                    .application()
                    .dbus_name
                    .as_ref()?
                    .as_bytes()
                    .to_vec(),
            );
            launch_application_with_activation(
                DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID,
                centered_in_work_area(output, OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT),
                LaunchSize::Program,
                parameters,
                LaunchActivationTarget::ApplicationId {
                    app_id: source.selected().source().desktop_id().into(),
                },
            )
        }
        _ => return None,
    };
    let DesktopAction::LaunchApplication {
        application_id,
        image_declaration,
        service_context,
        parameters,
        ..
    } = &mut launch
    else {
        return None;
    };
    let spec = click.snapshot.spec(application_id)?;
    if validate_launch_parameters(spec, parameters).is_err() {
        return None;
    }
    *image_declaration = Some(match prepared {
        PreparedSource::Installed(source) => source.declaration().clone(),
        PreparedSource::Registered(source) => source.declaration().clone(),
    });
    service_context.insert(CONTEXT_KEY.into(), nonce.into());
    let destination = Destination::Launch {
        application: application_id.clone(),
        context: None,
        query,
    };
    Some((launch, destination))
}

pub(super) fn launch_registered(nonce: Option<&String>, context: u64) {
    let Some(nonce) = nonce else {
        return;
    };
    RUNTIME.with(|held| {
        if let Some(active) = held
            .borrow_mut()
            .active
            .iter_mut()
            .find(|active| &active.nonce == nonce)
        {
            if let Destination::Launch {
                context: actual, ..
            } = &mut active.destination
            {
                *actual = Some(context);
            }
        }
    });
}

pub(super) fn launch_ended(context: u64) {
    RUNTIME.with(|held| {
        held.borrow_mut().active.retain(|active| {
            !matches!(&active.destination,
        Destination::Launch { context: Some(expected), .. } if *expected == context)
        })
    });
}

pub(super) fn preflight(
    state: &mut DesktopState,
    request: u64,
    admission: &Admission,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let operation = application_activation::decode_bound_request(body, descriptor);
    let nonce = match operation {
        Ok(Some(nonce)) => Some(nonce),
        Ok(None) => admission.origin.service_context.get(CONTEXT_KEY).cloned(),
        Err(_) => None,
    };
    let allowed = nonce
        .and_then(|nonce| {
            RUNTIME.with(|held| {
                let mut runtime = held.borrow_mut();
                let index = runtime
                    .active
                    .iter()
                    .position(|active| active.nonce == nonce)?;
                let active = &runtime.active[index];
                if admission.source != DesktopServiceRequestSource::Application
                    || !admission.relay
                    || !admission.origin.is_bounded()
                {
                    return None;
                }
                let helper = ProcessReference {
                    pid: admission.origin.peer.pid,
                    start_ticks: admission.origin.peer.start_ticks,
                };
                let addressed = match &active.destination {
                    Destination::Launch {
                        application, query, ..
                    } => {
                        *query
                            && &admission.application == application
                            && admission.origin.service_context.get(CONTEXT_KEY)
                                == Some(&active.nonce)
                    }
                    Destination::Signal {
                        application,
                        instance,
                        helper: expected,
                        ..
                    } => {
                        &admission.application == application
                            && admission.instance == *instance
                            && helper == *expected
                    }
                };
                if !addressed {
                    return None;
                }
                let active = runtime.active.remove(index);
                let now = super::autostart::monotonic_micros().unwrap_or(u64::MAX);
                let image = admission.image.as_ref()?;
                let delegated = admission.origin.delegated.as_ref()?;
                let caller = ProcessReference {
                    pid: delegated.pid,
                    start_ticks: delegated.start_ticks,
                };
                let DesktopApplicationInstance::Launch { serial } = admission.instance else {
                    return None;
                };
                let current = active.prepared.current();
                let record = generation_state(state)
                    .portal_notifications
                    .lookup(&active.click.key)?
                    .clone();
                Some(
                    request != 0
                        && serial != 0
                        && helper.pid != 0
                        && helper.start_ticks != 0
                        && !descriptor
                        && now < active.deadline
                        && live(state, &active.click)
                        && image.subject == caller
                        && image.validate().is_ok()
                        && current.launch_recipe(&admission.application)
                            == image.launch_recipe.as_ref()
                        && record.binding().is_some_and(|binding| {
                            current.binding(image).as_ref() == Some(binding)
                        })
                        && match active.destination {
                            Destination::Signal {
                                caller: expected, ..
                            } => caller == expected,
                            Destination::Launch { .. } => true,
                        },
                )
            })
        })
        .unwrap_or(false);
    let body = application_activation::encode_reply(&application_activation::Reply::new(allowed))
        .expect("bounded activation reply");
    DesktopAction::AnswerDesktopServiceRequest { request, body }
}

/// Called before source polling, so a newly dispatched receipt is inspected
/// only on a subsequent broker request, after its launch action was handled.
pub(super) fn poll(state: &mut DesktopState) {
    let now = super::autostart::monotonic_micros().unwrap_or(u64::MAX);
    let cancelled = RUNTIME.with(|held| {
        let mut runtime = held.borrow_mut();
        let cancelled = runtime
            .pending
            .iter()
            .filter(|(_, click)| click.deadline <= now || !live(state, click))
            .map(|(request, _)| *request)
            .collect::<Vec<_>>();
        runtime
            .pending
            .retain(|request, _| !cancelled.contains(request));
        runtime.active.retain(|active| {
            if active.deadline <= now || !live(state, &active.click) {
                return false;
            }
            if let PreparedSource::Registered(source) = &active.prepared {
                if !state.prepared_executables.iter().any(|receipt| {
                    receipt.request == source.receipt().request
                        && receipt.reference == source.receipt().reference
                        && matches!(receipt.result, PreparedExecutableState::Dispatched)
                }) {
                    return false;
                }
            }
            match &active.destination {
                Destination::Launch {
                    context: Some(context),
                    query: false,
                    ..
                } => !state
                    .windows
                    .iter()
                    .any(|window| window.launch_context == *context),
                _ => true,
            }
        });
        if !runtime.pending.is_empty() {
            request_wake(state, 50_000);
        }
        if let Some(deadline) = runtime.active.iter().map(|active| active.deadline).min() {
            request_wake(state, deadline.saturating_sub(now).max(1));
        }
        cancelled
    });
    for request in cancelled {
        service::cancel_click(request);
    }
}

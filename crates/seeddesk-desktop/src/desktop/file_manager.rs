//! FileManager1 launch, subscription, and reveal policy (no filesystem IO). External callers never
//! take desktop foreground authority: launch actions name the original live broker request,
//! existing instances receive the exact activation token for xdg-activation, and installed
//! directory openers are not assumed to support item selection.

use super::*;
use seeddesk_ui::file_manager::{self as wire, DirectoryHandler, Intent, Kind, Reply, Request};

const MAX_PENDING: usize = 16;
const WAIT_MICROS: u64 = 20 * MICROS_PER_SECOND;
const TICKET_CONTEXT: &str = "file_manager_ticket";
const LAUNCH_CONTEXT_PREFIX: u64 = 0x464d_0000_0000_0000;
const MAX_CORRELATION: u64 = 0x0000_ffff_ffff_ffff;

fn ticket(correlation: u64) -> String {
    #[cfg(not(test))]
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    #[cfg(test)]
    let suffix = format!("{correlation:032x}");
    #[cfg(not(test))]
    let _ = correlation;
    format!("{}{suffix}", wire::TICKET_PREFIX)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct FileManagerState {
    next: u64,
    pending: Vec<Pending>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    intent: Intent,
    ticket: String,
    launch_context: u64,
    owner_id: String,
    owner: DesktopApplicationInstance,
    target: Option<DesktopApplicationInstance>,
    sent: bool,
    remaining: u64,
}

fn answer(request: u64, reply: Reply) -> DesktopAction {
    json_service_reply(request, reply)
}
fn unavailable(request: u64, reason: impl Into<String>) -> DesktopAction {
    answer(
        request,
        Reply::Unavailable {
            version: wire::VERSION,
            reason: reason.into(),
        },
    )
}

/// Public caller identity must come only from the broker's delegated process; never substitute a
/// helper's own PID.
fn authenticated_public_origin(origin: &DesktopServiceOrigin) -> bool {
    origin.is_bounded()
        && origin
            .delegated
            .as_ref()
            .is_some_and(|p| p.pid != 0 && p.start_ticks != 0)
}

/// Selects path in its parent even when path is a directory; returns no reply action because the
/// caller owns the single final reply.
pub(crate) fn reveal_directory(
    state: &mut DesktopState,
    broker_request: u64,
    application_id: &str,
    instance: DesktopApplicationInstance,
    origin: &DesktopServiceOrigin,
    path: PathBuf,
    startup_id: String,
) -> Result<DesktopAction, String> {
    if !authenticated_public_origin(origin) {
        return Err("The program asking to reveal this item could not be identified.".into());
    }
    queue_intents(
        state,
        broker_request,
        application_id,
        instance,
        Kind::Items,
        vec![path.as_os_str().as_bytes().to_vec()],
        startup_id,
        None,
    )
    .map(|(action, _)| action)
}

/// Reveal the Mutator's file link in an existing or new File Explorer (broker-authenticated Mutator
/// launch, no public bus caller). New explorers take foreground as a launch by the active program;
/// existing ones redeem the press's own token, and the caller owns the single final reply.
pub(super) fn reveal_mutator_item(
    state: &mut DesktopState,
    broker_request: u64,
    instance: DesktopApplicationInstance,
    path: Vec<u8>,
    startup_id: String,
) -> Result<DesktopAction, String> {
    fn foreground(action: &mut DesktopAction, request: u64) {
        match action {
            DesktopAction::LaunchApplication {
                activation_source, ..
            } if *activation_source == LaunchActivationSource::Background => {
                *activation_source = LaunchActivationSource::DesktopServiceRequest { request };
            }
            DesktopAction::Batch { actions } => {
                for action in actions {
                    foreground(action, request);
                }
            }
            _ => {}
        }
    }
    let (mut action, _) = queue_intents(
        state,
        broker_request,
        MUTATOR_APPLICATION_ID,
        instance,
        Kind::Items,
        vec![path],
        startup_id,
        None,
    )?;
    foreground(&mut action, broker_request);
    Ok(action)
}

/// Handles the private typed relay. Public Show requests require the original
/// bus caller; subscribe/claim/ack require a real Explorer instance. The
/// broker already authenticates source and instance before this is called.
pub(super) fn handle_file_manager_service_request(
    state: &mut DesktopState,
    request: u64,
    application_id: String,
    instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    if descriptor {
        return unavailable(
            request,
            "This file-manager request cannot carry a descriptor.",
        );
    }
    let Ok(call) = serde_json::from_slice::<Request>(&body) else {
        return unavailable(request, "This file-manager request is malformed.");
    };
    let (service, version) = match &call {
        Request::Show {
            service, version, ..
        }
        | Request::Subscribe { service, version }
        | Request::Claim {
            service, version, ..
        }
        | Request::Acknowledge {
            service, version, ..
        }
        | Request::Cancel {
            service, version, ..
        } => (service, *version),
    };
    if service != wire::SERVICE || version != wire::VERSION {
        return unavailable(
            request,
            "This application and desktop disagree about file-manager requests.",
        );
    }
    match call {
        Request::Show {
            kind,
            paths,
            startup_id,
            directory_handler,
            ..
        } => {
            if !authenticated_public_origin(&origin) {
                return unavailable(
                    request,
                    "The program asking to show these files could not be identified.",
                );
            }
            match queue_intents(
                state,
                request,
                &application_id,
                instance,
                kind,
                paths,
                startup_id,
                directory_handler,
            ) {
                Ok((action, correlations)) => desktop_actions([
                    action,
                    answer(
                        request,
                        Reply::Accepted {
                            version: wire::VERSION,
                            correlations,
                        },
                    ),
                ]),
                Err(reason) => unavailable(request, reason),
            }
        }
        Request::Subscribe { .. } => subscribe(state, request, &application_id, instance),
        Request::Claim { ticket, .. } => {
            if application_id != FILE_EXPLORER_APPLICATION_ID {
                return unavailable(
                    request,
                    "Only File Explorer can claim this file-manager request.",
                );
            }
            let found = generation_state(state)
                .activation
                .file_manager
                .pending
                .iter()
                .position(|p| {
                    p.ticket == ticket
                        && origin.service_context.get(TICKET_CONTEXT) == Some(&ticket)
                        && p.target.is_none_or(|target| target == instance)
                });
            let Some(index) = found else {
                return unavailable(
                    request,
                    "This File Explorer was not started for that request.",
                );
            };
            let intent = generation_state(state).activation.file_manager.pending[index]
                .intent
                .clone();
            update_generation_state(state, |g| {
                let pending = &mut g.activation.file_manager.pending[index];
                pending.target = Some(instance);
                pending.sent = true;
            });
            answer(
                request,
                Reply::Intent {
                    version: wire::VERSION,
                    intent,
                },
            )
        }
        Request::Acknowledge { correlation, .. } => {
            let pending = &generation_state(state).activation.file_manager.pending;
            let mine = pending.iter().any(|p| {
                p.intent.correlation == correlation
                    && p.target == Some(instance)
                    && p.sent
                    && application_id == FILE_EXPLORER_APPLICATION_ID
            });
            if !mine {
                return unavailable(
                    request,
                    "This window does not own that file-manager request.",
                );
            }
            update_generation_state(state, |g| {
                g.activation
                    .file_manager
                    .pending
                    .retain(|p| p.intent.correlation != correlation)
            });
            answer(
                request,
                Reply::Finished {
                    version: wire::VERSION,
                },
            )
        }
        Request::Cancel { correlation, .. } => {
            let pending = generation_state(state)
                .activation
                .file_manager
                .pending
                .iter()
                .find(|p| p.intent.correlation == correlation)
                .cloned();
            let Some(pending) = pending else {
                return answer(
                    request,
                    Reply::Finished {
                        version: wire::VERSION,
                    },
                );
            };
            if pending.owner != instance || pending.owner_id != application_id {
                return unavailable(
                    request,
                    "This program does not own that file-manager request.",
                );
            }
            let event = pending.target.and_then(|target| {
                generation_state(state)
                    .activation
                    .sessions
                    .iter()
                    .find(|s| s.files && s.instance == target)
                    .map(|s| s.request)
            });
            update_generation_state(state, |g| {
                g.activation
                    .file_manager
                    .pending
                    .retain(|p| p.intent.correlation != correlation)
            });
            desktop_actions(
                event
                    .into_iter()
                    .map(|request| DesktopAction::SendDesktopServiceEvent {
                        request,
                        body: serde_json::to_vec(&wire::Event::Cancelled {
                            version: wire::VERSION,
                            correlation,
                        })
                        .unwrap(),
                    })
                    .chain(std::iter::once(answer(
                        request,
                        Reply::Finished {
                            version: wire::VERSION,
                        },
                    ))),
            )
        }
    }
}

#[allow(clippy::too_many_arguments)] // Keep authenticated caller identity separate from the requested delivery.
fn queue_intents(
    state: &mut DesktopState,
    request: u64,
    application_id: &str,
    owner: DesktopApplicationInstance,
    kind: Kind,
    paths: Vec<Vec<u8>>,
    startup_id: String,
    directory_handler: Option<DirectoryHandler>,
) -> Result<(DesktopAction, Vec<u64>), String> {
    if request == 0 {
        return Err("This file-manager request has no authenticated launch source.".into());
    }
    let intents = wire::batches(kind, paths, &startup_id)?;
    if kind == Kind::Folders {
        if let Some(handler) = directory_handler {
            // This route opens directories only. It never forwards an item as
            // an executable, and never describes a plain parent-open as reveal.
            if !matches!(&handler, DirectoryHandler::App { application } if application == FILE_EXPLORER_APPLICATION_ID)
            {
                let actions = intents
                    .iter()
                    .map(|i| {
                        directory_handler_action(
                            state,
                            request,
                            &handler,
                            &i.directory,
                            &startup_id,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                return Ok((desktop_actions(actions), Vec::new()));
            }
        }
    }
    let applications = catalog_applications();
    let explorer = applications
        .iter()
        .find(|a| a.id == FILE_EXPLORER_APPLICATION_ID && a.open_path)
        .ok_or("File Explorer is not available to show these items.")?;
    let rectangle = application_placement(
        state.pointer,
        &sized_outputs(state),
        explorer.width,
        explorer.height,
    )
    .ok_or("No display is available for File Explorer.")?;
    let mut held = generation_state(state).activation.file_manager.clone();
    let additional = intents
        .iter()
        .filter(|intent| {
            !held.pending.iter().any(|p| {
                !p.sent
                    && p.target.is_none()
                    && p.intent.directory == intent.directory
                    && p.intent.kind == intent.kind
            })
        })
        .count();
    if held.pending.len() + additional > MAX_PENDING {
        return Err("File Explorer is already waiting for several requests. Try again after those windows open.".into());
    }
    let mut actions = Vec::new();
    let mut correlations = Vec::new();
    for mut intent in intents {
        held.next = held
            .next
            .checked_add(1)
            .ok_or("The file-manager request identities are exhausted.")?
            .max(1);
        if held.next > MAX_CORRELATION {
            return Err("The file-manager request identities are exhausted.".into());
        }
        intent.correlation = held.next;
        // Coalesce an identical still-starting folder. Keep its launch ticket
        // and context, but replace the requested selection and caller lifetime.
        if let Some(pending) = held.pending.iter_mut().find(|p| {
            !p.sent
                && p.target.is_none()
                && p.intent.directory == intent.directory
                && p.intent.kind == intent.kind
        }) {
            pending.intent = intent.clone();
            pending.owner_id = application_id.into();
            pending.owner = owner;
            pending.remaining = WAIT_MICROS;
            correlations.push(intent.correlation);
            continue;
        }
        if held.pending.len() == MAX_PENDING {
            return Err("File Explorer is already waiting for several requests. Try again after those windows open.".into());
        }
        let target = state
            .windows
            .iter()
            .rev()
            .filter(|w| {
                w.mapped && w.application_id.as_deref() == Some(FILE_EXPLORER_APPLICATION_ID)
            })
            .filter_map(|w| w.application_instance)
            .find(|instance| {
                generation_state(state)
                    .activation
                    .sessions
                    .iter()
                    .any(|s| s.files && s.instance == *instance)
                    && !held.pending.iter().any(|p| p.target == Some(*instance))
            });
        let ticket = ticket(intent.correlation);
        let pending = Pending {
            intent: intent.clone(),
            ticket: ticket.clone(),
            launch_context: LAUNCH_CONTEXT_PREFIX | intent.correlation,
            owner_id: application_id.into(),
            owner,
            target,
            sent: false,
            remaining: WAIT_MICROS,
        };
        if target.is_none() {
            let parameters = BTreeMap::from([
                (
                    REPOSITORY_APP_OPEN_PATH_PARAMETER.into(),
                    intent.directory.clone(),
                ),
                (
                    DESKTOP_REQUEST_PARAMETER.into(),
                    ticket.clone().into_bytes(),
                ),
            ]);
            validate_launch_parameters(&repository_program_spec(explorer), &parameters)
                .map_err(|e| e.to_string())?;
            let mut launch = launch_application_from_service(
                &explorer.id,
                rectangle,
                LaunchSize::Desktop,
                parameters,
                request,
            );
            carry_startup(&mut launch, request, &startup_id);
            if let DesktopAction::LaunchApplication {
                service_context,
                launch_context,
                ..
            } = &mut launch
            {
                service_context.insert(TICKET_CONTEXT.into(), ticket);
                *launch_context = pending.launch_context;
            }
            actions.push(launch);
        }
        correlations.push(intent.correlation);
        held.pending.push(pending);
    }
    update_generation_state(state, |g| g.activation.file_manager = held);
    actions.push(deliver(state));
    Ok((desktop_actions(actions), correlations))
}

fn directory_handler_action(
    state: &DesktopState,
    request: u64,
    handler: &DirectoryHandler,
    directory: &[u8],
    startup_id: &str,
) -> Result<DesktopAction, String> {
    match handler {
        DirectoryHandler::Unavailable { reason } => Err(reason.clone()),
        DirectoryHandler::App { application } => {
            let apps = catalog_applications();
            let app = open_with::app_for_program(&apps, application)
                .filter(|a| a.open_path && a.open_types.iter().any(|m| m == "inode/directory"))
                .ok_or("The chosen directory application is unavailable or does not open directories. Choose another default in Settings.")?;
            let parameters = BTreeMap::from([(
                REPOSITORY_APP_OPEN_PATH_PARAMETER.into(),
                directory.to_vec(),
            )]);
            validate_launch_parameters(&repository_program_spec(app), &parameters)
                .map_err(|e| e.to_string())?;
            let rectangle =
                application_placement(state.pointer, &sized_outputs(state), app.width, app.height)
                    .ok_or("No display is available for the chosen file manager.")?;
            let mut action = launch_application_from_service(
                &app.id,
                rectangle,
                LaunchSize::Desktop,
                parameters,
                request,
            );
            carry_startup(&mut action, request, startup_id);
            Ok(action)
        }
        DirectoryHandler::Entry { desktop_id } => {
            if program::handler_types().is_none() {
                return Err("The installed application list is still loading. Try opening the folder again shortly.".into());
            }
            let app = program::cached_entry_launch(desktop_id)
                .ok_or("The chosen file manager is no longer installed. Choose another default in Settings.")?;
            if !app.takes_file || !app.mime_types.iter().any(|mime| mime == "inode/directory") {
                return Err("The chosen application does not accept directories. Choose another default in Settings.".into());
            }
            let outputs = shell_outputs(state);
            let output = outputs
                .iter()
                .find(|o| o.rectangle.contains(state.pointer))
                .or(outputs.first())
                .copied()
                .ok_or("No display is available for the chosen file manager.")?;
            let (action, accepted) =
                entry_launch_action(&app, OpenWithResource::File(directory), output, request)
                    .ok_or("The chosen file manager could not be started with this directory.")?;
            if !accepted {
                return Err("The chosen file manager cannot accept this directory.".into());
            }
            let mut action = action;
            carry_startup(&mut action, request, startup_id);
            Ok(action)
        }
    }
}

fn carry_startup(action: &mut DesktopAction, request: u64, startup_id: &str) {
    match action {
        DesktopAction::LaunchApplication {
            activation_source, ..
        } => {
            *activation_source = wire::activation_token(startup_id).map_or(
                LaunchActivationSource::Background,
                |token| LaunchActivationSource::DesktopServiceRequestWithToken {
                    request,
                    token: token.into(),
                },
            );
        }
        DesktopAction::Batch { actions } => {
            for action in actions {
                carry_startup(action, request, startup_id);
            }
        }
        _ => {}
    }
}

fn subscription_unavailable(request: u64, reason: &str) -> DesktopAction {
    json_service_reply(
        request,
        wire::Event::Unavailable {
            version: wire::VERSION,
            reason: reason.into(),
        },
    )
}

fn subscribe(
    state: &mut DesktopState,
    request: u64,
    application_id: &str,
    instance: DesktopApplicationInstance,
) -> DesktopAction {
    if application_id != FILE_EXPLORER_APPLICATION_ID {
        return subscription_unavailable(
            request,
            "Only File Explorer can receive these file-manager requests.",
        );
    }
    let generation = generation_state(state);
    if generation.activation.sessions.len() >= MAX_ACTIVATION_ENTRIES
        && !generation
            .activation
            .sessions
            .iter()
            .any(|s| s.instance == instance)
    {
        return subscription_unavailable(
            request,
            "This desktop is already holding several application subscriptions.",
        );
    }
    let replaced: Vec<_> = generation_state(state)
        .activation
        .sessions
        .iter()
        .filter(|s| s.instance == instance)
        .map(|s| s.request)
        .collect();
    update_generation_state(state, |g| {
        for pending in &mut g.activation.file_manager.pending {
            if pending.target == Some(instance) {
                pending.sent = false;
            }
        }
        g.activation.sessions.retain(|s| s.instance != instance);
        g.activation.sessions.push(ActivationSession {
            request,
            application_id: application_id.into(),
            instance,
            files: true,
            open_path: false,
        });
    });
    desktop_actions(
        replaced
            .into_iter()
            .map(|request| {
                subscription_unavailable(
                    request,
                    "This window replaced its file-manager subscription.",
                )
            })
            .chain([
                DesktopAction::SendDesktopServiceEvent {
                    request,
                    body: serde_json::to_vec(&wire::Event::Ready {
                        version: wire::VERSION,
                    })
                    .unwrap(),
                },
                deliver(state),
            ]),
    )
}

pub(super) fn deliver(state: &mut DesktopState) -> DesktopAction {
    let g = generation_state(state);
    let sent: Vec<(u64, u64, Intent)> = g
        .activation
        .file_manager
        .pending
        .iter()
        .filter(|p| !p.sent)
        .filter_map(|p| {
            g.activation
                .sessions
                .iter()
                .find(|s| s.files && Some(s.instance) == p.target)
                .map(|s| (s.request, p.intent.correlation, p.intent.clone()))
        })
        .collect();
    if sent.is_empty() {
        return DesktopAction::None;
    }
    update_generation_state(state, |g| {
        for pending in &mut g.activation.file_manager.pending {
            if sent
                .iter()
                .any(|(_, correlation, _)| *correlation == pending.intent.correlation)
            {
                pending.sent = true;
            }
        }
    });
    desktop_actions(sent.into_iter().map(|(request, _, intent)| {
        DesktopAction::SendDesktopServiceEvent {
            request,
            body: serde_json::to_vec(&ActivationEvent::Files {
                version: wire::VERSION,
                intent,
            })
            .unwrap(),
        }
    }))
}

pub(super) fn advance(activation: &mut ApplicationActivation, elapsed: u64) {
    activation.file_manager.pending.retain_mut(|p| {
        p.remaining = p.remaining.saturating_sub(elapsed);
        p.remaining > 0
    });
}
pub(super) fn next_wake(activation: &ApplicationActivation) -> Option<u64> {
    activation
        .file_manager
        .pending
        .iter()
        .map(|p| p.remaining)
        .min()
}
pub(super) fn subscription_closed(activation: &mut ApplicationActivation, request: u64) {
    let target = activation
        .sessions
        .iter()
        .find(|s| s.files && s.request == request)
        .map(|s| s.instance);
    if let Some(target) = target {
        for pending in &mut activation.file_manager.pending {
            if pending.target == Some(target) {
                pending.sent = false;
            }
        }
    }
}
pub(super) fn exited(activation: &mut ApplicationActivation, instance: DesktopApplicationInstance) {
    activation
        .file_manager
        .pending
        .retain(|p| p.target != Some(instance));
}
pub(super) fn launch_failed(state: &mut DesktopState, context: u64) {
    update_generation_state(state, |g| {
        g.activation
            .file_manager
            .pending
            .retain(|p| p.launch_context != context)
    });
}

pub(super) fn validate(activation: &ApplicationActivation) -> Result<()> {
    if activation.file_manager.pending.len() > MAX_PENDING {
        bail!("too many pending file-manager intents");
    }
    let mut correlations = BTreeSet::new();
    let mut tickets = BTreeSet::new();
    for p in &activation.file_manager.pending {
        if !p.intent.valid()
            || !correlations.insert(p.intent.correlation)
            || !tickets.insert(p.ticket.clone())
            || p.remaining == 0
            || p.remaining > WAIT_MICROS
            || p.ticket.len() != wire::TICKET_PREFIX.len() + 32
            || !p.ticket.starts_with(wire::TICKET_PREFIX)
            || !p.ticket[wire::TICKET_PREFIX.len()..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
            || p.sent && p.target.is_none()
            || p.launch_context & !MAX_CORRELATION != LAUNCH_CONTEXT_PREFIX
            || p.intent.correlation > activation.file_manager.next
            || p.owner_id.is_empty()
            || p.owner_id.len() > 256
            || !valid_instance(p.owner)
            || p.target.is_some_and(|target| !valid_instance(target))
        {
            bail!("invalid file-manager intent lifetime or ticket");
        }
    }
    Ok(())
}

fn valid_instance(instance: DesktopApplicationInstance) -> bool {
    match instance {
        DesktopApplicationInstance::Launch { serial } => serial != 0,
        DesktopApplicationInstance::Process { pid, start_ticks } => pid != 0 && start_ticks != 0,
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{catalog_app, desk_state, hold_catalog};
    use super::*;
    use seeddesk_core::desktop_protocol::DesktopServiceProcess;

    fn explorer() -> CatalogApplication {
        let mut app = catalog_app(FILE_EXPLORER_APPLICATION_ID, 800, 600);
        app.open_path = true;
        app.open_types = vec!["inode/directory".into()];
        app
    }
    fn instance(serial: u64) -> DesktopApplicationInstance {
        DesktopApplicationInstance::Launch { serial }
    }
    fn origin() -> DesktopServiceOrigin {
        DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            peer: DesktopServiceProcess {
                pid: 42,
                start_ticks: 42,
                program: "helper".into(),
            },
            delegated: Some(DesktopServiceProcess {
                pid: 7,
                start_ticks: 7,
                program: "caller".into(),
            }),
            bus_application_id: Some("caller".into()),
            service_context: BTreeMap::new(),
        }
    }
    fn call(
        state: &mut DesktopState,
        request: u64,
        app: &str,
        owner: DesktopApplicationInstance,
        origin: DesktopServiceOrigin,
        call: Request,
    ) -> DesktopAction {
        handle_file_manager_service_request(
            state,
            request,
            app.into(),
            owner,
            origin,
            serde_json::to_vec(&call).unwrap(),
            false,
        )
    }
    fn actions(action: &DesktopAction) -> Vec<&DesktopAction> {
        match action {
            DesktopAction::Batch { actions: inner } => inner.iter().flat_map(actions).collect(),
            DesktopAction::None => vec![],
            action => vec![action],
        }
    }
    fn show(kind: Kind, paths: Vec<Vec<u8>>) -> Request {
        Request::Show {
            service: wire::SERVICE.into(),
            version: wire::VERSION,
            kind,
            paths,
            startup_id: String::new(),
            directory_handler: None,
        }
    }
    fn claim(
        state: &mut DesktopState,
        target: DesktopApplicationInstance,
        ticket: &str,
    ) -> DesktopAction {
        let mut origin = origin();
        origin.delegated = None;
        origin
            .service_context
            .insert(TICKET_CONTEXT.into(), ticket.into());
        call(
            state,
            20,
            FILE_EXPLORER_APPLICATION_ID,
            target,
            origin,
            Request::Claim {
                service: wire::SERVICE.into(),
                version: wire::VERSION,
                ticket: ticket.into(),
            },
        )
    }
    #[test]
    fn launches_preserve_original_service_authority_and_byte_paths() {
        let _catalog = hold_catalog(vec![explorer()]);
        let mut state = desk_state();
        let focus = state.focused_window;
        let mut name = b"/tmp/".to_vec();
        name.extend(vec![0xff; 1024]);
        let action = queue_intents(
            &mut state,
            19,
            "caller",
            instance(1),
            Kind::Items,
            vec![name.clone()],
            "token".into(),
            None,
        )
        .unwrap()
        .0;
        let all = actions(&action);
        let launch = all
            .iter()
            .find(|a| matches!(a, DesktopAction::LaunchApplication { .. }))
            .unwrap();
        let DesktopAction::LaunchApplication {
            activation_source,
            parameters,
            service_context,
            launch_context,
            ..
        } = launch
        else {
            panic!()
        };
        assert_eq!(
            *activation_source,
            LaunchActivationSource::DesktopServiceRequestWithToken {
                request: 19,
                token: "token".into()
            }
        );
        assert_eq!(
            parameters.get(REPOSITORY_APP_OPEN_PATH_PARAMETER).unwrap(),
            b"/tmp"
        );
        assert!(service_context.contains_key(TICKET_CONTEXT));
        assert_ne!(*launch_context, 0);
        assert_eq!(state.focused_window, focus);
        assert_eq!(
            generation_state(&state).activation.file_manager.pending[0]
                .intent
                .selection,
            [name]
        );
        assert!(all
            .iter()
            .all(|a| !matches!(a, DesktopAction::AnswerDesktopServiceRequest { .. })));
    }
    #[test]
    fn launch_ticket_claim_and_ack_are_pinned_to_the_exact_instance() {
        let _catalog = hold_catalog(vec![explorer()]);
        let mut state = desk_state();
        queue_intents(
            &mut state,
            1,
            "caller",
            instance(1),
            Kind::Items,
            vec![b"/tmp/one".to_vec()],
            "".into(),
            None,
        )
        .unwrap();
        let pending = generation_state(&state).activation.file_manager.pending[0].clone();
        let wrong = call(
            &mut state,
            10,
            FILE_EXPLORER_APPLICATION_ID,
            instance(2),
            origin(),
            Request::Claim {
                service: wire::SERVICE.into(),
                version: wire::VERSION,
                ticket: pending.ticket.clone(),
            },
        );
        assert!(matches!(
            wrong,
            DesktopAction::AnswerDesktopServiceRequest { .. }
        ));
        assert!(generation_state(&state).activation.file_manager.pending[0]
            .target
            .is_none());
        let delivered = claim(&mut state, instance(3), &pending.ticket);
        assert!(matches!(
            delivered,
            DesktopAction::AnswerDesktopServiceRequest { request: 20, .. }
        ));
        let old = claim(&mut state, instance(4), &pending.ticket);
        assert!(matches!(
            old,
            DesktopAction::AnswerDesktopServiceRequest { .. }
        ));
        let ack = || Request::Acknowledge {
            service: wire::SERVICE.into(),
            version: wire::VERSION,
            correlation: pending.intent.correlation,
        };
        call(
            &mut state,
            30,
            FILE_EXPLORER_APPLICATION_ID,
            instance(4),
            origin(),
            ack(),
        );
        assert_eq!(
            generation_state(&state)
                .activation
                .file_manager
                .pending
                .len(),
            1
        );
        call(
            &mut state,
            31,
            FILE_EXPLORER_APPLICATION_ID,
            instance(3),
            origin(),
            ack(),
        );
        assert!(generation_state(&state)
            .activation
            .file_manager
            .pending
            .is_empty());
    }
    #[test]
    fn existing_explorer_receives_intent_without_unconditional_focus_or_launch() {
        let _catalog = hold_catalog(vec![explorer()]);
        let mut state = desk_state();
        state.windows[0].application_id = Some(FILE_EXPLORER_APPLICATION_ID.into());
        state.windows[0].application_instance = Some(instance(3));
        update_generation_state(&mut state, |g| {
            g.activation.sessions.push(ActivationSession {
                request: 20,
                application_id: FILE_EXPLORER_APPLICATION_ID.into(),
                instance: instance(3),
                files: true,
                open_path: false,
            })
        });
        let focus = state.focused_window;
        let desktops = generation_state(&state).desktops.clone();
        let action = queue_intents(
            &mut state,
            1,
            "caller",
            instance(1),
            Kind::Items,
            vec![b"/tmp/file".to_vec()],
            "".into(),
            None,
        )
        .unwrap()
        .0;
        assert!(matches!(
            action,
            DesktopAction::SendDesktopServiceEvent { request: 20, .. }
        ));
        assert_eq!(state.focused_window, focus);
        assert_eq!(generation_state(&state).desktops, desktops);
        assert!(matches!(deliver(&mut state), DesktopAction::None));
    }
    #[test]
    fn batches_launch_separate_parents_and_coalesce_only_undelivered_launches() {
        let _catalog = hold_catalog(vec![explorer()]);
        let mut state = desk_state();
        let action = queue_intents(
            &mut state,
            1,
            "caller",
            instance(1),
            Kind::Items,
            vec![b"/a/one".to_vec(), b"/b/two".to_vec()],
            "".into(),
            None,
        )
        .unwrap()
        .0;
        assert_eq!(
            actions(&action)
                .iter()
                .filter(|a| matches!(a, DesktopAction::LaunchApplication { .. }))
                .count(),
            2
        );
        let context = generation_state(&state).activation.file_manager.pending[0].launch_context;
        let second = queue_intents(
            &mut state,
            2,
            "caller",
            instance(1),
            Kind::Items,
            vec![b"/a/three".to_vec()],
            "".into(),
            None,
        )
        .unwrap()
        .0;
        assert!(matches!(second, DesktopAction::None));
        let g = generation_state(&state);
        assert_eq!(g.activation.file_manager.pending.len(), 2);
        assert_eq!(g.activation.file_manager.pending[0].launch_context, context);
        assert_eq!(
            g.activation.file_manager.pending[0].intent.selection,
            [b"/a/three".to_vec()]
        );
    }
    #[test]
    fn public_owner_refusal_cancellation_and_manual_clock_expiry_are_exact() {
        let _catalog = hold_catalog(vec![explorer()]);
        let mut state = desk_state();
        let mut missing = origin();
        missing.delegated = None;
        call(
            &mut state,
            1,
            "caller",
            instance(1),
            missing,
            show(Kind::Items, vec![b"/a/one".to_vec()]),
        );
        assert!(generation_state(&state)
            .activation
            .file_manager
            .pending
            .is_empty());
        call(
            &mut state,
            2,
            "caller",
            instance(1),
            origin(),
            show(Kind::Items, vec![b"/a/one".to_vec()]),
        );
        let correlation = generation_state(&state).activation.file_manager.pending[0]
            .intent
            .correlation;
        let cancel = || Request::Cancel {
            service: wire::SERVICE.into(),
            version: wire::VERSION,
            correlation,
        };
        call(&mut state, 3, "caller", instance(2), origin(), cancel());
        assert_eq!(
            generation_state(&state)
                .activation
                .file_manager
                .pending
                .len(),
            1
        );
        call(&mut state, 4, "caller", instance(1), origin(), cancel());
        assert!(generation_state(&state)
            .activation
            .file_manager
            .pending
            .is_empty());
        call(
            &mut state,
            5,
            "caller",
            instance(1),
            origin(),
            show(Kind::Items, vec![b"/b/two".to_vec()]),
        );
        advance_activation(&mut state, WAIT_MICROS - 1);
        assert!(file_manager::next_wake(&generation_state(&state).activation).is_some());
        advance_activation(&mut state, 1);
        assert!(generation_state(&state)
            .activation
            .file_manager
            .pending
            .is_empty());
    }
    #[test]
    fn directory_routes_use_cached_recipes_and_distinguish_loading_from_missing() {
        let _catalog = hold_catalog(vec![explorer()]);
        let installed = program::hold_test_catalog();
        let scratch = tempfile::tempdir().unwrap();
        seeddesk_atomic_file::write(scratch.path().join("manager.desktop"), "[Desktop Entry]\nType=Application\nName=Manager\nExec=/bin/sh %f\nMimeType=inode/directory;\n").unwrap();
        let publication = installed.pending(scratch.path());
        let state = desk_state();
        let handler = DirectoryHandler::Entry {
            desktop_id: "manager.desktop".into(),
        };
        let loading = directory_handler_action(&state, 19, &handler, b"/a/folder", "").unwrap_err();
        assert!(loading.contains("still loading"));
        publication.publish();
        assert!(program::handler_types().is_some());
        // The prepared recipe remains usable after every source entry has gone;
        // dispatch must never need a filesystem rescan to build this action.
        fs::remove_file(scratch.path().join("manager.desktop")).unwrap();
        let action = directory_handler_action(&state, 19, &handler, b"/a/folder", "").unwrap();
        assert!(actions(&action).iter().any(|a| matches!(
            a,
            DesktopAction::LaunchApplication {
                activation_source: LaunchActivationSource::Background,
                ..
            }
        )));
        let missing = DirectoryHandler::Entry {
            desktop_id: "missing.desktop".into(),
        };
        let error = directory_handler_action(&state, 19, &missing, b"/a/folder", "").unwrap_err();
        assert!(error.contains("no longer installed"));
    }

    #[test]
    fn explicit_directory_choice_failures_do_not_fallback_or_fake_reveal() {
        let _catalog = hold_catalog(vec![explorer()]);
        let mut state = desk_state();
        let bad = DirectoryHandler::Unavailable {
            reason: "chosen manager is missing".into(),
        };
        assert!(queue_intents(
            &mut state,
            1,
            "caller",
            instance(1),
            Kind::Folders,
            vec![b"/tmp".to_vec()],
            "".into(),
            Some(bad.clone())
        )
        .is_err());
        assert!(generation_state(&state)
            .activation
            .file_manager
            .pending
            .is_empty());
        // Item/properties operations use the provider's implemented semantics,
        // irrespective of an unrelated generic directory opener preference.
        queue_intents(
            &mut state,
            2,
            "caller",
            instance(1),
            Kind::Items,
            vec![b"/tmp/file".to_vec()],
            "".into(),
            Some(bad),
        )
        .unwrap();
        assert_eq!(
            generation_state(&state).activation.file_manager.pending[0]
                .intent
                .kind,
            Kind::Items
        );
    }

    #[test]
    fn repository_directory_handler_matches_only_its_repository() {
        let mut folders = super::super::tests::catalog_app("folders", 900, 620);
        folders.repository = Some("photos".to_owned());
        folders.open_path = true;
        folders.open_types = vec!["inode/directory".to_owned()];
        let _catalog = hold_catalog(vec![folders]);
        let state = desk_state();

        let matching = DirectoryHandler::App {
            application: "folders.photos".to_owned(),
        };
        let action = directory_handler_action(&state, 19, &matching, b"/a/folder", "").unwrap();
        assert!(actions(&action).iter().any(|a| matches!(
            a,
            DesktopAction::LaunchApplication { application_id, .. } if application_id == "folders"
        )));

        let short = DirectoryHandler::App {
            application: "folders".to_owned(),
        };
        let short_action = directory_handler_action(&state, 20, &short, b"/a/folder", "").unwrap();
        assert!(actions(&short_action).iter().any(|a| matches!(
            a,
            DesktopAction::LaunchApplication { application_id, .. } if application_id == "folders"
        )));

        let other_repo = DirectoryHandler::App {
            application: "folders.studio".to_owned(),
        };
        assert!(directory_handler_action(&state, 21, &other_repo, b"/a/folder", "").is_err());
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;
    #[test]
    fn startup_notification_metadata_never_becomes_fresh_input_focus_authority() {
        let template = DesktopAction::LaunchApplication {
            application_id: "file-explorer".into(),
            image_declaration: None,
            required_executable: None,
            service_context: BTreeMap::new(),
            rectangle: Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            },
            launch_context: 0,
            size: LaunchSize::Desktop,
            parameters: BTreeMap::new(),
            kept_open_paths: Vec::new(),
            activation_target: LaunchActivationTarget::RegisteredApplication,
            activation_source: LaunchActivationSource::Desktop,
            clipboard_without_focus: false,
            desktop_tools: false,
        };
        for metadata in ["", "startup notification", "启动"] {
            let mut action = template.clone();
            carry_startup(&mut action, 19, metadata);
            assert!(matches!(
                action,
                DesktopAction::LaunchApplication {
                    activation_source: LaunchActivationSource::Background,
                    ..
                }
            ));
        }
        let mut action = template;
        carry_startup(&mut action, 19, "opaque-token");
        assert!(matches!(
            action,
            DesktopAction::LaunchApplication {
                activation_source: LaunchActivationSource::DesktopServiceRequestWithToken {
                    request: 19,
                    ..
                },
                ..
            }
        ));
    }
}

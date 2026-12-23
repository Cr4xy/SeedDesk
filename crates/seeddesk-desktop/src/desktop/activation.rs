use super::*;

// Registry launches cannot target already-open windows, so apps subscribe to opaque section/device
// hints relayed by the broker over an authenticated connection. Nothing in the protocol is a
// privileged command; tab mapping and device reveal remain the app's own decision.

pub(super) const ACTIVATION_SERVICE: &str = "app_activation";
pub(super) const ACTIVATION_SERVICE_VERSION: u32 = 1;

/// Known section names; apps ignore unknown names while still raising their window. Settings
/// handles all of them (including sound outputs/inputs and keyboard shortcuts).
pub(super) const SECTION_BACKGROUND: &str = "appearance-background";
pub(super) const SECTION_TIME: &str = "time";
pub(super) const SECTION_KEYBOARD: &str = "keyboard";
pub(super) const SECTION_SHORTCUTS: &str = "shortcuts";
pub(super) const SECTION_OUTPUTS: &str = "outputs";
pub(super) const SECTION_INPUTS: &str = "inputs";
pub(super) const SECTION_NETWORK: &str = "network";
pub(super) const SECTION_BLUETOOTH: &str = "bluetooth";
pub(super) const SECTION_POWER: &str = "power";
pub(super) const SECTION_DISPLAYS: &str = "displays";
pub(super) const SECTION_DISPLAY_COLOR: &str = "display-color";

pub(super) const MAX_SECTION_BYTES: usize = 256;

/// Max time to wait for a launching app to start, draw, and subscribe before dropping the section
/// request—switching tabs much later under the user is worse than not switching.
pub(super) const SECTION_WAIT_MICROS: u64 = 20 * MICROS_PER_SECOND;

/// Coalescing window while an app is starting so repeated presses during launch do not spawn
/// duplicate windows.
pub(super) const LAUNCH_COALESCE_MICROS: u64 = 20 * MICROS_PER_SECOND;

/// Kept well below the broker's 16-connection cap so portals and auth prompts keep room.
pub(super) const MAX_ACTIVATION_ENTRIES: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ActivationSession {
    /// The still-open service request the events travel on. The broker owns
    /// the socket and keeps it across a generation reload.
    pub(super) request: u64,
    /// The identity the broker derived from the caller's own credentials.
    /// Nothing an application says about itself takes part in this.
    pub(super) application_id: String,
    pub(super) instance: DesktopApplicationInstance,
    #[serde(default)]
    pub(super) files: bool,
    #[serde(default)]
    pub(super) open_path: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingSection {
    pub(super) application_id: String,
    pub(super) section: String,
    /// Service-owned device identifier; if the device disappears before delivery, lookup misses
    /// rather than revealing another device now in its place.
    pub(super) device: Option<String>,
    pub(super) remaining_micros: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingLaunch {
    pub(super) application_id: String,
    pub(super) remaining_micros: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ApplicationActivation {
    pub(super) sessions: Vec<ActivationSession>,
    pub(super) pending: Vec<PendingSection>,
    pub(super) launches: Vec<PendingLaunch>,
    #[serde(default)]
    pub(super) file_manager: file_manager::FileManagerState,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ActivationRequest {
    Subscribe {
        service: String,
        version: u32,
        #[serde(default)]
        open_path: bool,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ActivationEvent {
    /// Sent once when the subscription is standing so the app can distinguish a listening desktop
    /// from one that never understood the request.
    Ready {
        version: u32,
    },
    Show {
        version: u32,
        section: String,
        device: Option<String>,
    },
    /// Typed byte-path intent, distinct from bounded section/device text.
    Files {
        version: u32,
        intent: seeddesk_ui::file_manager::Intent,
    },
    Open {
        version: u32,
        path: Vec<u8>,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

pub(super) fn validate_application_activation(generation: &GenerationState) -> Result<()> {
    let activation = &generation.activation;
    file_manager::validate(activation)?;
    if activation.sessions.len() > MAX_ACTIVATION_ENTRIES
        || activation.pending.len() > MAX_ACTIVATION_ENTRIES
        || activation.launches.len() > MAX_ACTIVATION_ENTRIES
    {
        bail!("more application activations are carried than this desktop tracks");
    }
    let mut requests = BTreeSet::new();
    for session in &activation.sessions {
        if session.request == 0 || !requests.insert(session.request) {
            bail!("an application activation subscription repeats or misnames its request");
        }
        if !seeddesk_core::repository_apps::valid_repository_app_id(&session.application_id) {
            bail!("an application activation subscription names no repository application");
        }
    }
    let mut applications = BTreeSet::new();
    for pending in &activation.pending {
        if !applications.insert(pending.application_id.clone()) {
            bail!("two pending sections name the same application");
        }
        if !seeddesk_core::repository_apps::valid_repository_app_id(&pending.application_id)
            || pending.section.is_empty()
            || pending.section.len() > MAX_SECTION_BYTES
            || pending
                .device
                .as_ref()
                .is_some_and(|device| device.is_empty() || device.len() > MAX_SECTION_BYTES)
            || pending.remaining_micros == 0
            || pending.remaining_micros > SECTION_WAIT_MICROS
        {
            bail!("a pending application section is not one this desktop could have asked for");
        }
    }
    let mut launching = BTreeSet::new();
    for launch in &activation.launches {
        if !launching.insert(launch.application_id.clone()) {
            bail!("two pending launches name the same application");
        }
        if !seeddesk_core::repository_apps::valid_repository_app_id(&launch.application_id)
            || launch.remaining_micros == 0
            || launch.remaining_micros > LAUNCH_COALESCE_MICROS
        {
            bail!("a pending application launch is not one this desktop could have started");
        }
    }
    if generation.activation_section_targets.len() > MAX_ACTIVATION_ENTRIES {
        bail!("too many application section recipients");
    }
    for (application, instance) in &generation.activation_section_targets {
        let valid_instance = match instance {
            DesktopApplicationInstance::Launch { serial } => *serial != 0,
            DesktopApplicationInstance::Process { pid, start_ticks } => {
                *pid != 0 && *start_ticks != 0
            }
        };
        if !seeddesk_core::repository_apps::valid_repository_app_id(application) || !valid_instance
        {
            bail!("an application section recipient is invalid");
        }
    }
    Ok(())
}

/// The mapped windows one application already has, newest last.
fn windows_of(state: &DesktopState, application_id: &str) -> Vec<u64> {
    state
        .windows
        .iter()
        .filter(|window| window.mapped && window.application_id.as_deref() == Some(application_id))
        .map(|window| window.id)
        .collect()
}

/// Raises an existing window (even on another virtual desktop or put away) and requests `section`;
/// launches only if none exists, coalescing repeat presses while in flight.
pub(super) fn reach_application(
    state: &mut DesktopState,
    application_id: &str,
    section: Option<&str>,
    device: Option<String>,
) -> DesktopAction {
    reach_application_with(state, application_id, section, device, |state| {
        let (_, output) = pointer_or_first_output(state)?;
        catalog_applications()
            .iter()
            .find(|application| application.id == application_id)
            .map(|application| launch_catalog_application(application, output))
    })
}

/// Like [`reach_application`], using `launch` when a new instance is needed. Returning `None`
/// (missing from catalog or no display) cancels pending state instead of waiting forever.
pub(super) fn reach_application_with(
    state: &mut DesktopState,
    application_id: &str,
    section: Option<&str>,
    device: Option<String>,
    launch: impl FnOnce(&DesktopState) -> Option<DesktopAction>,
) -> DesktopAction {
    // The section is parked first, so it is there whether the window is
    // already open, is opening now, or opens in a moment.
    if let Some(section) = section {
        remember_section(state, application_id, section, device);
    }
    let windows = windows_of(state, application_id);
    if let Some(target) = windows.last().copied() {
        forget_launch(state, application_id);
        reach_existing_window(state, target);
        return deliver_sections(state);
    }
    if launching(state, application_id) {
        return DesktopAction::None;
    }
    let Some(action) = launch(state) else {
        forget_section(state, application_id);
        return DesktopAction::None;
    };
    remember_launch(state, application_id);
    action
}

/// Hand a file to the newest mapped instance that opted into file delivery.
/// Match the broker-authenticated instance as well as the application identity:
/// another window of the same app must never receive this window's files.
pub(super) fn open_in_existing_application(
    state: &mut DesktopState,
    application_id: &str,
    path: &[u8],
) -> Option<DesktopAction> {
    let generation = generation_state(state);
    let (window, request) = state.windows.iter().rev().find_map(|window| {
        if !window.mapped || window.application_id.as_deref() != Some(application_id) {
            return None;
        }
        let instance = window.application_instance?;
        let session = generation.activation.sessions.iter().find(|session| {
            session.open_path
                && session.application_id == application_id
                && session.instance == instance
        })?;
        Some((window.id, session.request))
    })?;
    let body = serde_json::to_vec(&ActivationEvent::Open {
        version: ACTIVATION_SERVICE_VERSION,
        path: path.to_vec(),
    })
    .expect("serialize a bounded file activation");
    reach_existing_window(state, window);
    Some(DesktopAction::SendDesktopServiceEvent { request, body })
}

/// Switches to the window's virtual desktop first, then raises it and its attached dialogs above
/// covering windows.
fn reach_existing_window(state: &mut DesktopState, target: u64) {
    reach_window_desktop(state, target);
    reach_window(state, target);
}

pub(super) fn pointer_or_first_output(state: &DesktopState) -> Option<(usize, ShellOutput)> {
    let outputs = shell_outputs(state);
    outputs
        .iter()
        .position(|output| output.rectangle.contains(state.pointer))
        .or((!outputs.is_empty()).then_some(0))
        .map(|index| (index, outputs[index]))
}

fn remember_section(
    state: &mut DesktopState,
    application_id: &str,
    section: &str,
    device: Option<String>,
) {
    let section = bounded_section(section);
    let device = device.and_then(|device| {
        (!device.is_empty() && device.len() <= MAX_SECTION_BYTES).then_some(device)
    });
    update_generation_state(state, |generation| {
        generation.activation_section_targets.remove(application_id);
        let pending = &mut generation.activation.pending;
        pending.retain(|entry| entry.application_id != application_id);
        if pending.len() < MAX_ACTIVATION_ENTRIES {
            pending.push(PendingSection {
                application_id: application_id.to_owned(),
                section,
                device,
                remaining_micros: SECTION_WAIT_MICROS,
            });
        }
    });
}

fn bounded_section(section: &str) -> String {
    section.chars().take(MAX_SECTION_BYTES / 4).collect()
}

fn forget_section(state: &mut DesktopState, application_id: &str) {
    update_generation_state(state, |generation| {
        generation.activation_section_targets.remove(application_id);
        generation
            .activation
            .pending
            .retain(|entry| entry.application_id != application_id);
    });
}

fn launching(state: &DesktopState, application_id: &str) -> bool {
    generation_state(state)
        .activation
        .launches
        .iter()
        .any(|launch| launch.application_id == application_id)
}

fn remember_launch(state: &mut DesktopState, application_id: &str) {
    update_generation_state(state, |generation| {
        let launches = &mut generation.activation.launches;
        launches.retain(|launch| launch.application_id != application_id);
        if launches.len() < MAX_ACTIVATION_ENTRIES {
            launches.push(PendingLaunch {
                application_id: application_id.to_owned(),
                remaining_micros: LAUNCH_COALESCE_MICROS,
            });
        }
    });
}

fn forget_launch(state: &mut DesktopState, application_id: &str) {
    update_generation_state(state, |generation| {
        generation
            .activation
            .launches
            .retain(|launch| launch.application_id != application_id);
    });
}

/// Delivers parked sections once and removes them on send so a user's later manual tab choice is
/// never overruled.
pub(super) fn deliver_sections(state: &mut DesktopState) -> DesktopAction {
    reconcile_section_targets(state);
    let generation = generation_state(state);
    if generation.activation.pending.is_empty() || generation.activation.sessions.is_empty() {
        return DesktopAction::None;
    }
    let mut sent = Vec::new();
    let mut delivered = Vec::new();
    for pending in &generation.activation.pending {
        let Some(session) = generation.activation.sessions.iter().find(|session| {
            if session.files || session.application_id != pending.application_id {
                return false;
            }
            match generation
                .activation_section_targets
                .get(&pending.application_id)
            {
                Some(instance) => session.instance == *instance,
                None => windows_of(state, &pending.application_id).is_empty(),
            }
        }) else {
            continue;
        };
        sent.push(DesktopAction::EstablishDesktopServiceSubscription {
            request: session.request,
            body: serde_json::to_vec(&ActivationEvent::Show {
                version: ACTIVATION_SERVICE_VERSION,
                section: pending.section.clone(),
                device: pending.device.clone(),
            })
            .expect("serialize a bounded activation event"),
        });
        delivered.push(pending.application_id.clone());
    }
    if delivered.is_empty() {
        return DesktopAction::None;
    }
    update_generation_state(state, |generation| {
        generation
            .activation
            .pending
            .retain(|entry| !delivered.contains(&entry.application_id));
    });
    reconcile_section_targets(state);
    desktop_actions(sent)
}

fn reconcile_section_targets(state: &mut DesktopState) {
    let generation = generation_state(state);
    let pending: BTreeSet<_> = generation
        .activation
        .pending
        .iter()
        .map(|entry| entry.application_id.clone())
        .collect();
    let mut targets = generation.activation_section_targets.clone();
    targets.retain(|application, _| pending.contains(application));
    for application in pending {
        if targets.contains_key(&application) {
            continue;
        }
        if let Some(window) =
            state.windows.iter().rev().find(|window| {
                window.mapped && window.application_id.as_deref() == Some(&application)
            })
        {
            if let Some(instance) = window.application_instance {
                targets.insert(application, instance);
            }
        }
    }
    if targets != generation.activation_section_targets {
        update_generation_state(state, |generation| {
            generation.activation_section_targets = targets
        });
    }
}

pub(super) fn advance_activation(state: &mut DesktopState, elapsed_micros: u64) {
    // Skip update_generation_state when idle to avoid serializing all generation state on every
    // animation tick.
    {
        let generation = generation_state(state);
        if generation.activation.pending.is_empty()
            && generation.activation.launches.is_empty()
            && file_manager::next_wake(&generation.activation).is_none()
        {
            return;
        }
    }
    update_generation_state(state, |generation| {
        file_manager::advance(&mut generation.activation, elapsed_micros);
        generation.activation.pending.retain_mut(|pending| {
            pending.remaining_micros = pending.remaining_micros.saturating_sub(elapsed_micros);
            pending.remaining_micros > 0
        });
        generation.activation.launches.retain_mut(|launch| {
            launch.remaining_micros = launch.remaining_micros.saturating_sub(elapsed_micros);
            launch.remaining_micros > 0
        });
    });
    reconcile_section_targets(state);
}

pub(super) fn settle_activation(state: &mut DesktopState) -> DesktopAction {
    reconcile_section_targets(state);
    let generation = generation_state(state);
    if generation.activation.launches.is_empty()
        && generation.activation.pending.is_empty()
        && generation.activation.sessions.is_empty()
        && file_manager::next_wake(&generation.activation).is_none()
    {
        return DesktopAction::None;
    }
    // A launch that has produced a window is finished. Its window is what the
    // next press reaches, so keeping the launch would only delay that press.
    let arrived: Vec<String> = generation
        .activation
        .launches
        .iter()
        .filter(|launch| !windows_of(state, &launch.application_id).is_empty())
        .map(|launch| launch.application_id.clone())
        .collect();
    // Do not prune sessions with no mapped windows yet: apps subscribe during startup before
    // mapping.
    if !arrived.is_empty() {
        update_generation_state(state, |generation| {
            generation
                .activation
                .launches
                .retain(|launch| !arrived.contains(&launch.application_id));
        });
    }
    let sections = deliver_sections(state);
    let files = file_manager::deliver(state);
    let action = desktop_actions([sections, files]);
    let generation = generation_state(state);
    let soonest = generation
        .activation
        .pending
        .iter()
        .map(|pending| pending.remaining_micros)
        .chain(
            generation
                .activation
                .launches
                .iter()
                .map(|launch| launch.remaining_micros),
        )
        .chain(file_manager::next_wake(&generation.activation))
        .min();
    if let Some(remaining) = soonest {
        request_wake(state, remaining.max(MIN_DESKTOP_WAKE_MICROS));
    }
    action
}

/// Handles an activation subscription using the broker-authenticated `application_id` from process
/// credentials so an app cannot subscribe for or receive another app's events.
pub(super) fn handle_activation_service_request(
    state: &mut DesktopState,
    request: u64,
    application_id: String,
    instance: DesktopApplicationInstance,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let refuse = |reason: &str| DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: serde_json::to_vec(&ActivationEvent::Unavailable {
            version: ACTIVATION_SERVICE_VERSION,
            reason: reason.to_owned(),
        })
        .expect("serialize a bounded activation refusal"),
    };
    let Ok(call) = serde_json::from_slice::<ActivationRequest>(&body) else {
        return refuse(
            "This desktop does not understand that request. Close and reopen the application, \
             then try again.",
        );
    };
    let ActivationRequest::Subscribe {
        service,
        version,
        open_path,
    } = call;
    if descriptor || service != ACTIVATION_SERVICE || version != ACTIVATION_SERVICE_VERSION {
        return refuse(
            "This application and this desktop do not agree about opening one of its sections. \
             Close and reopen the application, then try again.",
        );
    }
    if !seeddesk_core::repository_apps::valid_repository_app_id(&application_id) {
        return refuse("Only a SeedDesk application can be asked to show one of its sections.");
    }
    let taken = generation_state(state).activation.sessions.len() >= MAX_ACTIVATION_ENTRIES;
    if taken {
        return refuse("This desktop is already holding as many of these as it can.");
    }
    update_generation_state(state, |generation| {
        let sessions = &mut generation.activation.sessions;
        // One subscription per launch. A window that subscribed twice keeps
        // the newest connection, which is the one it is listening on.
        sessions.retain(|session| session.instance != instance);
        sessions.push(ActivationSession {
            request,
            application_id: application_id.clone(),
            instance,
            files: false,
            open_path,
        });
    });
    let ready = DesktopAction::EstablishDesktopServiceSubscription {
        request,
        body: serde_json::to_vec(&ActivationEvent::Ready {
            version: ACTIVATION_SERVICE_VERSION,
        })
        .expect("serialize a bounded activation event"),
    };
    desktop_actions([ready, deliver_sections(state)])
}

/// Rejoin only a migrated application that still owns this exact stream.
pub(super) fn activation_subscription_restored(
    state: &DesktopState,
    request: u64,
) -> DesktopAction {
    if !generation_state(state)
        .activation
        .sessions
        .iter()
        .any(|session| session.request == request)
    {
        return DesktopAction::None;
    }
    DesktopAction::EstablishDesktopServiceSubscription {
        request,
        body: serde_json::to_vec(&ActivationEvent::Ready {
            version: ACTIVATION_SERVICE_VERSION,
        })
        .expect("serialize a bounded activation event"),
    }
}

pub(super) fn activation_request_closed(state: &mut DesktopState, request: u64) -> DesktopAction {
    if !generation_state(state)
        .activation
        .sessions
        .iter()
        .any(|session| session.request == request)
    {
        return DesktopAction::None;
    }
    update_generation_state(state, |generation| {
        file_manager::subscription_closed(&mut generation.activation, request);
        generation
            .activation
            .sessions
            .retain(|session| session.request != request);
    });
    DesktopAction::None
}

/// Clears activation/launch state when an app exits so a failed launch that never mapped a window
/// can be retried immediately without waiting out the coalescing interval.
pub(super) fn activation_application_exited(
    state: &mut DesktopState,
    application_id: &str,
    instance: DesktopApplicationInstance,
) -> DesktopAction {
    let still_open = !windows_of(state, application_id).is_empty();
    update_generation_state(state, |generation| {
        file_manager::exited(&mut generation.activation, instance);
        generation
            .activation
            .sessions
            .retain(|session| session.instance != instance);
        let bound_exit =
            generation.activation_section_targets.get(application_id) == Some(&instance);
        if bound_exit {
            generation.activation_section_targets.remove(application_id);
            generation
                .activation
                .pending
                .retain(|pending| pending.application_id != application_id);
        }
        if !still_open {
            generation
                .activation
                .launches
                .retain(|launch| launch.application_id != application_id);
            generation
                .activation
                .pending
                .retain(|pending| pending.application_id != application_id);
        }
    });
    DesktopAction::None
}

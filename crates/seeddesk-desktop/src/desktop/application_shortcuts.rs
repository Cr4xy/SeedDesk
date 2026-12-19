use super::*;
use crate::global_shortcuts::{
    self as gs, Assignment, Bound, Call, Envelope, Event, Reply, Resolver, Trigger,
};
use seeddesk_ui::appearance::skin;

pub(super) fn shortcut_application_label(application: &str) -> String {
    // Resolve presentation only from the identity established at launch. A
    // portal action description never supplies the application's name.
    let identity = application.strip_prefix("desktop:").unwrap_or(application);
    let name = if application.starts_with("desktop:") {
        program::describe(identity).name.clone()
    } else {
        catalog_applications()
            .iter()
            .find(|app| app.id == application)
            .map(|app| app.title.clone())
            .or_else(|| {
                own_menu_applications()
                    .find(|(app, _)| app.application_id == application)
                    .map(|(app, _)| app.label.to_owned())
            })
            .unwrap_or_else(|| identity.to_owned())
    };
    if name != identity && gs::bounded_text(&name, 128) {
        format!("{name} ({identity})")
    } else {
        identity.to_owned()
    }
}

pub(super) fn shortcut_row_label(state: &DesktopState, application: &str) -> String {
    if let Some(repository) = persistent_state(state)
        .shortcut_repositories
        .get(application)
    {
        if catalog_repository_for(application).as_deref() != Some(repository.as_str()) {
            return format!("{repository} · {application}");
        }
    }
    shortcut_application_label(application)
}

fn prompt_repository(prompt: &ShortcutPrompt) -> Option<&str> {
    let id = prompt.assignments.first()?.application.as_str();
    prompt
        .application
        .strip_prefix(id)?
        .strip_prefix('.')
        .filter(|repository| !repository.is_empty())
}

fn shortcut_prompt_application_label(state: &DesktopState, prompt: &ShortcutPrompt) -> String {
    if prompt.desktop.is_some() {
        return "Desktop action or launcher".to_owned();
    }
    let id = prompt
        .assignments
        .first()
        .map_or(prompt.application.as_str(), |a| a.application.as_str());
    if prompt.session.is_none() {
        return shortcut_row_label(state, id);
    }
    if let Some(repository) = prompt_repository(prompt) {
        if catalog_repository_for(id).as_deref() != Some(repository) {
            return format!("{repository} · {id}");
        }
    }
    shortcut_application_label(id)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApplicationShortcuts {
    pub sessions: Vec<ShortcutSession>,
    pub prompt: Option<ShortcutPrompt>,
    pub held: BTreeSet<u32>,
    pub keyboard_epoch: u64,
    pub keyboard_group: u32,
    pub clock: u64,
    /// Amount a key timestamp moved clock ahead of wake-ups; subtracted from the next wake-up to
    /// avoid double-counting.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub clock_lead: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Max lead a key timestamp can move the shortcut clock ahead of wake-ups (`SHORTCUT_WAKE_MICROS`).
/// Larger jumps mean the clock stood behind (first key or resumed session) and reset it with no
/// wake-up owed.
const SHORTCUT_CLOCK_LEAD_MICROS: u64 = SHORTCUT_WAKE_MICROS;

/// How often the desktop asks to be woken while a shortcut session or the
/// combination dialog counts time down.
const SHORTCUT_WAKE_MICROS: u64 = 500_000;

/// Advances the shortcut clock by `elapsed` up to `keyboard_millis` without double-counting lead
/// already consumed by a key timestamp; otherwise the clock outruns keys and later transitions
/// inherit earlier timestamps.
pub(super) fn advance_shortcut_clock(
    r: &mut ApplicationShortcuts,
    elapsed: u64,
    keyboard_millis: u64,
) {
    let counted = r.clock.saturating_add(elapsed.saturating_sub(r.clock_lead));
    r.clock_lead = r.clock_lead.saturating_sub(elapsed);
    let typed = keyboard_millis.saturating_mul(1000);
    if typed > counted {
        let raised = typed - counted;
        r.clock_lead = if raised > SHORTCUT_CLOCK_LEAD_MICROS {
            0
        } else {
            r.clock_lead
                .saturating_add(raised)
                .min(SHORTCUT_CLOCK_LEAD_MICROS)
        };
        r.clock = typed;
    } else {
        r.clock = counted;
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ShortcutSession {
    handle: String,
    application: String,
    instance: DesktopApplicationInstance,
    helper: (u32, u64),
    caller: (u32, u64),
    actions: Vec<gs::Action>,
    bound: bool,
    pending: Option<(u64, String)>,
    waiting: Option<u64>,
    lease_micros: u64,
    sequence: u64,
    events: Vec<(u64, Event)>,
    active: Vec<(String, u32)>,
    reported: Vec<Bound>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ShortcutPrompt {
    pub application: String,
    pub output: usize,
    pub output_bounds: Rect,
    pub session: Option<(u32, u64, String)>,
    pub assignments: Vec<Assignment>,
    pub displaced: Vec<Assignment>,
    pub selected: usize,
    pub capture: bool,
    pub message: String,
    pub candidate: Option<String>,
    pub ready_micros: u64,
    pub pressed: Option<usize>,
    #[serde(default)]
    pub desktop: Option<DesktopShortcutEdit>,
    #[serde(default)]
    pub desktop_displaced: Option<(DesktopShortcutPreferences, DesktopShortcutPreferences)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ShortcutGrantIdentity {
    request: Option<u64>,
    owner: Option<(u32, u64, String)>,
    operation: usize,
}

pub(super) fn shortcut_grant_identity(
    state: &DesktopState,
    operation: usize,
) -> Option<ShortcutGrantIdentity> {
    if ![2, 5, 6].contains(&operation) {
        return None;
    }
    let registry = &generation_state(state).application_shortcuts;
    let prompt = registry.prompt.as_ref()?;
    if prompt.capture || prompt.ready_micros != 0 {
        return None;
    }
    let request = if let Some(owner) = prompt.session.as_ref() {
        Some(
            registry
                .sessions
                .iter()
                .find(|session| short_owner(session) == *owner)?
                .pending
                .as_ref()
                .filter(|(request, _)| *request != 0)?
                .0,
        )
    } else {
        None
    };
    Some(ShortcutGrantIdentity {
        request,
        owner: prompt.session.clone(),
        operation,
    })
}

pub(super) fn shortcut_grant_still_current(
    state: &DesktopState,
    identity: &ShortcutGrantIdentity,
) -> bool {
    if shortcut_grant_identity(state, identity.operation).as_ref() != Some(identity) {
        return false;
    }
    let Some((_, _, buttons)) = shortcut_prompt_layout(state) else {
        return false;
    };
    generation_state(state)
        .shell_focus
        .as_ref()
        .is_some_and(|focus| {
            focus.outline == Some(SceneRect::from_logical(buttons[identity.operation]))
        })
}

/// Retire only the ring walking this prompt. Closing an unrelated session
/// or updating the staged choices must not interrupt a legitimate hold.
pub(super) fn retire_shortcut_ring(state: &mut DesktopState) {
    let source = SHORTCUT_PROMPT_DRAW.source();
    let walking = generation_state(state)
        .shell_focus
        .as_ref()
        .is_some_and(|focus| {
            focus
                .panel
                .as_ref()
                .is_some_and(|(file, line)| *file == source.file && *line == source.line)
        });
    if walking {
        end_shell_focus(state);
    }
}

fn saved(state: &DesktopState) -> Vec<Assignment> {
    persistent_state(state).application_shortcuts.clone()
}
pub(super) fn save(state: &mut DesktopState, assignments: Vec<Assignment>) -> Result<(), String> {
    let before = state.persistent_state.clone();
    update_persistent_state(state, |p| p.application_shortcuts = assignments);
    if !persistent_state_fits(&persistent_state(state)) {
        state.persistent_state = before;
        return Err("There is no room for more saved actions.".to_owned());
    }
    Ok(())
}
fn gs_reply(request: u64, reply: Reply) -> DesktopAction {
    json_service_reply(request, reply)
}
fn stream_events(session: &mut ShortcutSession, request: u64) -> DesktopAction {
    let reply = Reply::Events {
        sequence: session.sequence,
        events: std::mem::take(&mut session.events)
            .into_iter()
            .map(|(_, e)| e)
            .collect(),
    };
    // Every freshly derived stream event can revalidate this exact socket
    // after replacement, before its explicit restore turn reaches the queue.
    DesktopAction::EstablishDesktopServiceSubscription {
        request,
        body: serde_json::to_vec(&reply).expect("bounded shortcut events"),
    }
}
fn gs_refuse(request: u64, reason: &str, cancelled: bool) -> DesktopAction {
    gs_reply(
        request,
        Reply::Refused {
            reason: reason.to_owned(),
            cancelled,
        },
    )
}
fn append_event(session: &mut ShortcutSession, event: Event) {
    session.sequence = session.sequence.saturating_add(1);
    session.events.push((session.sequence, event));
}
fn deactivate(session: &mut ShortcutSession, timestamp: u64) {
    for id in std::mem::take(&mut session.active)
        .into_iter()
        .map(|(id, _)| id)
        .collect::<BTreeSet<_>>()
    {
        append_event(session, Event::Deactivated { id, timestamp });
    }
}
fn short_owner(s: &ShortcutSession) -> (u32, u64, String) {
    (s.helper.0, s.helper.1, s.handle.clone())
}

fn reserved(state: &DesktopState, resolver: &Resolver, trigger: &Trigger) -> Option<String> {
    desktop_binding_reservation(state, resolver, trigger)
}
pub(super) fn display_trigger(trigger: &str) -> String {
    let Ok(parsed) = Trigger::parse(trigger) else {
        return "Unavailable combination".to_owned();
    };
    let canonical = parsed.canonical();
    let mut parts = canonical.split('+').map(str::to_owned).collect::<Vec<_>>();
    let key = parts.pop().unwrap_or_default();
    let character = xkbcommon::xkb::keysym_to_utf8(parsed.symbol);
    let label = match key.as_str() {
        "Return" => "Enter".to_owned(),
        "space" => "Space".to_owned(),
        "BackSpace" => "Backspace".to_owned(),
        "XF86AudioMute" => "Mute".to_owned(),
        "XF86AudioRaiseVolume" => "Volume up".to_owned(),
        "XF86AudioLowerVolume" => "Volume down".to_owned(),
        "XF86MonBrightnessUp" => "Brightness up".to_owned(),
        "XF86MonBrightnessDown" => "Brightness down".to_owned(),
        _ if key.starts_with("KP_") => format!("Keypad {}", key[3..].replace('_', " ")),
        _ if !character.is_empty()
            && character
                .chars()
                .all(|c| !c.is_control() && !c.is_whitespace()) =>
        {
            character
        }
        _ => key.replace('_', " "),
    };
    for part in &mut parts {
        *part = match part.as_str() {
            "CTRL" => "Ctrl",
            "ALT" => "Alt",
            "SHIFT" => "Shift",
            "LOGO" => "Super",
            "NUM" => "Num Lock",
            _ => part,
        }
        .to_owned();
    }
    parts.push(label);
    parts.join("+")
}

fn overlap(resolver: &Resolver, a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (Trigger::parse(a), Trigger::parse(b)) else {
        return false;
    };
    a.modifiers == b.modifiers
        && resolver
            .codes(&a)
            .iter()
            .any(|c| resolver.codes(&b).contains(c))
}
fn problem(
    state: &DesktopState,
    resolver: Option<&Resolver>,
    assignment: &Assignment,
    assignments: &[Assignment],
) -> Option<String> {
    if assignment.revoked {
        return Some("Permission forgotten. Enable this action to approve it again.".to_owned());
    }
    if !assignment.enabled {
        return None;
    }
    let trigger = assignment.trigger.as_ref()?;
    let Some(resolver) = resolver else {
        return Some("The current keyboard layout is unavailable.".to_owned());
    };
    let Ok(parsed) = Trigger::parse(trigger) else {
        return Some("This combination is unavailable. Choose another.".to_owned());
    };
    if resolver.codes(&parsed).is_empty() {
        return Some("This key is unavailable in the current keyboard layout.".to_owned());
    }
    if let Some(name) = reserved(state, resolver, &parsed) {
        return Some(format!("This combination is reserved for {name}."));
    }
    assignments
        .iter()
        .find(|other| {
            other.enabled
                && !other.revoked
                && (other.application != assignment.application || other.id != assignment.id)
                && other
                    .trigger
                    .as_ref()
                    .is_some_and(|t| overlap(resolver, trigger, t))
        })
        .map(|other| {
            format!(
                "This combination is assigned to {} in {}.",
                other.description,
                shortcut_row_label(state, &other.application)
            )
        })
}
/// Input events reuse the previous validation until either the saved choices
/// or the actual resolved layout changes. No timing or caller identity enters
/// this cache; a replacement worker derives it afresh from migrated state.
fn assignment_problems(
    state: &DesktopState,
    resolver: Option<&Resolver>,
    assignments: &[Assignment],
) -> Vec<Option<String>> {
    type Cached = (
        Option<Resolver>,
        Vec<Assignment>,
        DesktopShortcutPreferences,
        Vec<Option<String>>,
    );
    thread_local! {static VALIDATED: std::cell::RefCell<Option<Cached>> = const {std::cell::RefCell::new(None)};}
    VALIDATED.with(|cache| {
        let mut cache = cache.borrow_mut();
        let desktop = persistent_state(state).desktop_shortcuts.clone();
        if let Some((_, _, _, problems)) = cache.as_ref().filter(|(r, a, d, _)| {
            a == assignments
                && d == &desktop
                && match (r.as_ref(), resolver) {
                    (None, None) => true,
                    (Some(a), Some(b)) => a.same_layout(b),
                    _ => false,
                }
        }) {
            return problems.clone();
        }
        let problems = assignments
            .iter()
            .map(|a| problem(state, resolver, a, assignments))
            .collect::<Vec<_>>();
        *cache = Some((
            resolver.cloned(),
            assignments.to_vec(),
            desktop,
            problems.clone(),
        ));
        problems
    })
}
fn bound_for(
    state: &DesktopState,
    session: &ShortcutSession,
    assignments: &[Assignment],
    resolver: Option<&Resolver>,
) -> Vec<Bound> {
    let problems = assignment_problems(state, resolver, assignments);
    assignments
        .iter()
        .enumerate()
        .filter(|(index, a)| {
            a.application == session.application
                && a.enabled
                && !a.revoked
                && a.trigger.is_some()
                && (!session.bound || session.actions.iter().any(|x| x.id == a.id))
                && problems[*index].is_none()
        })
        .map(|(_, a)| Bound {
            id: a.id.clone(),
            description: a.description.clone(),
            trigger_description: display_trigger(a.trigger.as_deref().unwrap_or_default()),
        })
        .collect()
}
/// Retained workflow state, including a prompt suspended beneath another
/// surface. Admission and shortcut deactivation must not start a second one.
pub(super) fn shortcut_prompt_pending(state: &DesktopState) -> bool {
    generation_state(state)
        .application_shortcuts
        .prompt
        .is_some()
}
pub(super) fn shortcut_prompt_caption(state: &DesktopState) -> &'static str {
    if generation_state(state)
        .application_shortcuts
        .prompt
        .as_ref()
        .is_some_and(|p| p.desktop.is_some())
    {
        "Desktop shortcut"
    } else {
        "Application shortcuts"
    }
}
pub(super) fn blocked(state: &DesktopState) -> bool {
    let g = generation_state(state);
    curtain_modal_active(state, &g)
        || g.portal_picker.is_some()
        || g.snip.is_some()
        || g.shutdown.is_some()
}
fn desktop_owns_shortcut_input(state: &DesktopState) -> bool {
    let g = generation_state(state);
    blocked(state)
        || g.widget_picker.is_some()
        || g.menu_output.is_some()
        || g.window_menu.is_some()
        || g.desktop_menu.is_some()
        || g.bar_menu.is_some()
        || g.switcher.is_some()
        || g.notification_center.is_some()
        || desktop_rename_has_keys(state)
}
pub(super) fn permit_prompt(state: &DesktopState) -> bool {
    !blocked(state)
        && generation_state(state).widget_picker.is_none()
        && !shortcut_prompt_pending(state)
        && shortcut_prompt_output(state).is_some()
}
pub(super) fn shortcut_prompt_output(state: &DesktopState) -> Option<usize> {
    let usable = |r: &&Rect| r.width >= 600 && r.height >= 400;
    state
        .outputs
        .iter()
        .enumerate()
        .filter(|(_, r)| usable(r))
        .find(|(_, r)| r.contains(state.pointer))
        .or_else(|| state.outputs.iter().enumerate().find(|(_, r)| usable(r)))
        .map(|(i, _)| i)
}

fn shortcut_permission_identity(
    application: &str,
    origin: &DesktopServiceOrigin,
) -> Option<String> {
    if !origin.is_bounded() {
        return None;
    }
    if matches!(
        application,
        DESKTOP_ENTRY_APPLICATION_ID
            | DESKTOP_ENTRY_DBUS_APPLICATION_ID
            | AUTOSTART_APPLICATION_ID
            | SEEDTERM_APPLICATION_ID
    ) {
        if let Some(id) = origin.service_context.get("desktop_application") {
            let identity = format!("desktop:{id}");
            return gs::bounded_text(&identity, 256).then_some(identity);
        }
    }
    match application {
        DESKTOP_ENTRY_APPLICATION_ID
        | DESKTOP_ENTRY_DBUS_APPLICATION_ID
        | FILE_OPENER_APPLICATION_ID
        | AUTOSTART_APPLICATION_ID => None,
        _ => Some(application.to_owned()),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_global_shortcuts(
    state: &mut DesktopState,
    request: u64,
    application: String,
    instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let Ok(envelope) = serde_json::from_slice::<Envelope>(&body) else {
        return gs_refuse(
            request,
            "The application sent an invalid shortcut request.",
            false,
        );
    };
    if descriptor
        || envelope.version != 1
        || envelope.service != gs::PORTAL_SERVICE
        || !valid_portal_handle(&envelope.session, "session")
    {
        return gs_refuse(
            request,
            "The application sent an invalid shortcut request.",
            false,
        );
    }
    let helper = (origin.peer.pid, origin.peer.start_ticks);
    let caller = origin.delegated.as_ref().map(|p| (p.pid, p.start_ticks));
    let mut registry = generation_state(state).application_shortcuts.clone();
    let found = registry
        .sessions
        .iter()
        .position(|s| s.handle == envelope.session && s.helper == helper);
    // Cleanup remains possible after the delegated process has vanished. Only
    // the exact kernel-authenticated helper can close its own object.
    if matches!(envelope.call, Call::Close) {
        if let Some(index) = found {
            let mut session = registry.sessions.remove(index);
            deactivate(&mut session, registry.clock / 1000);
            if registry
                .prompt
                .as_ref()
                .is_some_and(|p| p.session.as_ref() == Some(&short_owner(&session)))
            {
                retire_shortcut_ring(state);
                registry.prompt = None;
            }
            let mut actions = vec![gs_reply(
                request,
                Reply::Accepted {
                    shortcuts: Vec::new(),
                },
            )];
            if let Some((request, _)) = session.pending {
                actions.push(gs_refuse(
                    request,
                    "The application closed its shortcut request.",
                    true,
                ));
            }
            if let Some(request) = session.waiting {
                actions.push(gs_refuse(
                    request,
                    "The application closed its shortcuts.",
                    true,
                ));
            }
            update_generation_state(state, |g| g.application_shortcuts = registry);
            return desktop_actions(actions);
        }
        return gs_reply(
            request,
            Reply::Accepted {
                shortcuts: Vec::new(),
            },
        );
    }
    let Some(caller) = caller else {
        return gs_refuse(
            request,
            "SeedDesk could not identify the application asking for shortcuts.",
            false,
        );
    };
    if !gs::bounded_text(&application, 256)
        || origin.bus_application_id.as_deref() != Some(application.as_str())
        || !matches!(instance, DesktopApplicationInstance::Launch { .. })
    {
        return gs_refuse(
            request,
            "Open the application from SeedDesk before requesting global shortcuts.",
            false,
        );
    }
    let Some(application) = shortcut_permission_identity(&application, &origin) else {
        return gs_refuse(request, "Open this application from its own entry in SeedDesk's menu before requesting shortcuts.", false);
    };
    let repository = requesting_repository(&application, &origin);
    if matches!(envelope.call, Call::Create) {
        if registry.sessions.is_empty() && registry.prompt.is_none() {
            registry.held.clear();
        }
        if found.is_some() || registry.sessions.len() >= gs::MAX_SESSIONS {
            return gs_refuse(
                request,
                "Too many shortcut sessions are open. Close an application and try again.",
                false,
            );
        }
        registry.sessions.push(ShortcutSession {
            handle: envelope.session,
            application,
            instance,
            helper,
            caller,
            actions: Vec::new(),
            bound: false,
            pending: None,
            waiting: None,
            lease_micros: 30_000_000,
            sequence: 0,
            events: Vec::new(),
            active: Vec::new(),
            reported: Vec::new(),
        });
        update_generation_state(state, |g| g.application_shortcuts = registry);
        return gs_reply(
            request,
            Reply::Accepted {
                shortcuts: Vec::new(),
            },
        );
    }
    let Some(index) = found.filter(|&i| {
        let s = &registry.sessions[i];
        s.application == application && s.instance == instance && s.caller == caller
    }) else {
        return gs_refuse(
            request,
            "These shortcuts belong to another application session.",
            false,
        );
    };
    let mut assignments = saved(state);
    if !counts_for(
        &persistent_state(state).shortcut_repositories,
        &application,
        repository.as_deref(),
    ) {
        assignments.retain(|a| a.application != application);
    }
    let resolver = Resolver::new(&state.keyboard);
    let answer = match envelope.call {
        Call::List => gs_reply(
            request,
            Reply::Accepted {
                shortcuts: bound_for(
                    state,
                    &registry.sessions[index],
                    &assignments,
                    resolver.as_ref(),
                ),
            },
        ),
        Call::Bind {
            request: handle,
            actions,
        } => {
            if !gs::valid_actions(&actions)
                || !valid_portal_handle(&handle, "request")
                || registry.sessions[index].bound
            {
                return gs_refuse(
                    request,
                    "This shortcut session has already been bound, or its actions are invalid.",
                    false,
                );
            }
            // First bound session owns delivery. Another instance never takes
            // over on focus or startup order, and a closed owner never transfers
            // registration to a different caller without that caller binding.
            if registry
                .sessions
                .iter()
                .enumerate()
                .any(|(i, s)| i != index && s.application == application && s.bound)
            {
                return gs_refuse(request,"Another instance of this application already registered its shortcuts. Close it before registering here.",false);
            }
            let new_count = actions
                .iter()
                .filter(|a| {
                    !assignments
                        .iter()
                        .any(|s| s.application == application && s.id == a.id)
                })
                .count();
            let new = new_count > 0;
            if assignments.len() + new_count > gs::MAX_SAVED {
                return gs_refuse(
                    request,
                    "SeedDesk cannot remember more application actions.",
                    false,
                );
            }
            if new && !permit_prompt(state) {
                return gs_refuse(
                    request,
                    "Finish the open desktop dialog and use a display at least 600 by 400 pixels, then ask the application to try again.",
                    false,
                );
            }
            registry.sessions[index].bound = true;
            registry.sessions[index].actions = actions.clone();
            if new {
                let choices = actions
                    .into_iter()
                    .map(|a| {
                        assignments
                            .iter()
                            .find(|s| s.application == application && s.id == a.id)
                            .cloned()
                            .unwrap_or(Assignment {
                                application: application.clone(),
                                id: a.id,
                                description: a.description,
                                trigger: None,
                                enabled: true,
                                revoked: false,
                            })
                    })
                    .collect();
                let output = shortcut_prompt_output(state).expect("approval display checked above");
                retire_shortcut_ring(state);
                let prompt_application = match repository.as_deref() {
                    Some(repository) => format!("{application}.{repository}"),
                    None => application,
                };
                registry.prompt = Some(ShortcutPrompt {
                    output,
                    output_bounds: state.outputs[output],
                    application: prompt_application,
                    session: Some(short_owner(&registry.sessions[index])),
                    assignments: choices,
                    displaced: Vec::new(),
                    selected: 0,
                    capture: false,
                    message: "Choose which actions may work while another window has focus."
                        .to_owned(),
                    candidate: None,
                    ready_micros: 500_000,
                    pressed: None,
                    desktop: None,
                    desktop_displaced: None,
                });
                registry.sessions[index].pending = Some((request, handle));
                DesktopAction::None
            } else {
                gs_reply(
                    request,
                    Reply::Accepted {
                        shortcuts: bound_for(
                            state,
                            &registry.sessions[index],
                            &assignments,
                            resolver.as_ref(),
                        ),
                    },
                )
            }
        }
        Call::Cancel { request: handle } => {
            if registry.sessions[index]
                .pending
                .as_ref()
                .is_some_and(|(_, h)| *h == handle)
            {
                let (pending, _) = registry.sessions[index].pending.take().unwrap();
                registry.sessions[index].actions.clear();
                if registry.prompt.as_ref().is_some_and(|p| {
                    p.session.as_ref() == Some(&short_owner(&registry.sessions[index]))
                }) {
                    retire_shortcut_ring(state);
                    registry.prompt = None;
                }
                desktop_actions([
                    gs_refuse(pending, "Shortcut approval was cancelled.", true),
                    gs_reply(
                        request,
                        Reply::Accepted {
                            shortcuts: Vec::new(),
                        },
                    ),
                ])
            } else {
                gs_reply(
                    request,
                    Reply::Accepted {
                        shortcuts: Vec::new(),
                    },
                )
            }
        }
        Call::Events { acknowledged } => {
            let session = &mut registry.sessions[index];
            if acknowledged != 0 || session.waiting.is_some() {
                return gs_refuse(
                    request,
                    "This shortcut session already has an event connection.",
                    false,
                );
            }
            session.waiting = Some(request);
            stream_events(session, request)
        }
        Call::Configure => {
            if blocked(state) {
                return gs_refuse(
                    request,
                    "Unlock the desktop and finish its open dialog before configuring shortcuts.",
                    false,
                );
            }
            let Some(launch) = open_shortcut_settings(state, request, &application) else {
                return gs_refuse(
                    request,
                    "Settings could not be opened. Check that it is installed and a display is connected.",
                    false,
                );
            };
            desktop_actions([
                launch,
                gs_reply(
                    request,
                    Reply::Accepted {
                        shortcuts: Vec::new(),
                    },
                ),
            ])
        }
        Call::Create | Call::Close => unreachable!(),
    };
    update_generation_state(state, |g| g.application_shortcuts = registry);
    answer
}

/// Opens or focuses Settings' keyboard page for `for_application`, passing the target at launch so
/// its shortcuts show before the section message arrives. Answers nothing if Settings cannot open.
fn open_shortcut_settings(
    state: &mut DesktopState,
    request: u64,
    for_application: &str,
) -> Option<DesktopAction> {
    let applications = catalog_applications();
    let application = applications
        .iter()
        .find(|application| application.id == SETTINGS_APPLICATION_ID)?;
    let rectangle = application_placement(
        state.pointer,
        &sized_outputs(state),
        application.width,
        application.height,
    )?;
    Some(activation::reach_application_with(
        state,
        SETTINGS_APPLICATION_ID,
        Some(activation::SECTION_SHORTCUTS),
        Some(for_application.to_owned()),
        |_| {
            let mut launch = launch_application_from_service(
                &application.id,
                rectangle,
                LaunchSize::Desktop,
                BTreeMap::new(),
                request,
            );
            if let DesktopAction::LaunchApplication {
                service_context, ..
            } = &mut launch
            {
                service_context.insert(
                    "shortcut_settings_application".to_owned(),
                    for_application.to_owned(),
                );
            }
            Some(launch)
        },
    ))
}

/// Keep wakes active while prompt is open because dialog opens and refused presses bypass
/// settle_application_shortcuts.
pub(super) fn application_shortcuts_wake_pending(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    let shortcuts = &generation.application_shortcuts;
    shortcuts.sessions.iter().any(|s| s.waiting.is_none()) || shortcuts.prompt.is_some()
}

pub(super) fn application_shortcuts_wake(state: &mut DesktopState) {
    let shortcuts = &generation_state(state).application_shortcuts;
    if shortcuts.sessions.iter().any(|s| s.waiting.is_none()) || shortcuts.prompt.is_some() {
        request_wake(state, SHORTCUT_WAKE_MICROS);
    }
}

pub(super) fn settle_application_shortcuts(
    state: &mut DesktopState,
    elapsed: u64,
    reset: bool,
) -> DesktopAction {
    let registry = generation_state(state).application_shortcuts.clone();
    if registry.sessions.is_empty() && registry.prompt.is_none() {
        return DesktopAction::None;
    }
    let assignments = saved(state);
    let resolver = Resolver::new(&state.keyboard);
    let disabled = desktop_owns_shortcut_input(state) || shortcut_prompt_pending(state) || reset;
    let mut r = generation_state(state).application_shortcuts.clone();
    advance_shortcut_clock(&mut r, elapsed, state.keyboard.timestamp_millis);
    let changed =
        r.keyboard_epoch != state.keyboard.epoch || r.keyboard_group != state.keyboard.group;
    r.keyboard_epoch = state.keyboard.epoch;
    r.keyboard_group = state.keyboard.group;
    let mut answers = Vec::new();
    if let Some(p) = r.prompt.as_mut() {
        p.ready_micros = p.ready_micros.saturating_sub(elapsed);
    }
    let display_changed = r
        .prompt
        .as_ref()
        .is_some_and(|p| state.outputs.get(p.output) != Some(&p.output_bounds));
    if blocked(state) || reset || display_changed {
        if let Some(p) = r.prompt.take() {
            retire_shortcut_ring(state);
            if let Some(edit) = p.desktop.as_ref() {
                answers.push(desktop_shortcut_edit_reply(
                    state,
                    edit.request,
                    &edit.id,
                    Some("Shortcut approval was cancelled by the desktop.".into()),
                ));
            }
            for s in &mut r.sessions {
                if p.session.as_ref() == Some(&short_owner(s)) {
                    if let Some((request, _)) = s.pending.take() {
                        answers.push(gs_refuse(
                            request,
                            "Shortcut approval was cancelled by the desktop.",
                            true,
                        ));
                        s.actions.clear();
                    }
                }
            }
        }
    }
    for s in &mut r.sessions {
        let bound = bound_for(state, s, &assignments, resolver.as_ref());
        if disabled || changed || bound != s.reported {
            deactivate(s, r.clock / 1000);
        }
        if s.bound && s.pending.is_none() && bound != s.reported {
            s.reported = bound.clone();
            append_event(s, Event::Changed { shortcuts: bound });
        }
        if s.waiting.is_none() {
            s.lease_micros = s.lease_micros.saturating_sub(elapsed);
        }
        if s.events.len() > gs::MAX_EVENTS {
            s.lease_micros = 0;
        }
        if s.lease_micros == 0 {
            if let Some((request, _)) = s.pending.take() {
                answers.push(gs_refuse(
                    request,
                    "The application stopped responding.",
                    true,
                ));
            }
            if let Some(request) = s.waiting {
                answers.push(gs_refuse(
                    request,
                    "The shortcut connection stopped responding. Reopen the application.",
                    false,
                ));
            }
        } else if let Some(request) = s.waiting.filter(|_| !s.events.is_empty()) {
            answers.push(stream_events(s, request));
        }
    }

    let expired = r
        .sessions
        .iter()
        .filter(|s| s.lease_micros == 0)
        .map(short_owner)
        .collect::<Vec<_>>();
    r.sessions.retain(|s| s.lease_micros != 0);
    if r.prompt
        .as_ref()
        .is_some_and(|p| p.session.as_ref().is_some_and(|s| expired.contains(s)))
    {
        retire_shortcut_ring(state);
        r.prompt = None;
    }
    if r.sessions.iter().any(|s| s.waiting.is_none()) || r.prompt.is_some() {
        request_wake(state, SHORTCUT_WAKE_MICROS);
    }
    update_generation_state(state, |g| g.application_shortcuts = r);
    desktop_actions(answers)
}

/// Call before global/modal owners consume the key so held shortcuts still observe modifier changes
/// and retire.
pub(super) fn track_application_shortcut_key(state: &mut DesktopState, key: KeyPress) -> bool {
    let mut r = generation_state(state).application_shortcuts.clone();
    if r.sessions.is_empty()
        && r.prompt.is_none()
        && persistent_state(state).desktop_shortcuts.0.is_empty()
        && !r.held.contains(&key.evdev_code)
        && !shortcut_declarations().iter().any(|d| {
            d.editable && d.action.once_per_press() && d.matches(key.modifiers, key.evdev_code)
        })
    {
        return false;
    }
    let assignments = saved(state);
    let (held, already) = source_shortcut_transition(&r.held, key);
    r.held = held;
    retire_inactive_shortcuts(
        &mut r,
        &assignments,
        key.modifiers,
        state.keyboard.other_modifiers,
        state.keyboard.num_lock,
    );
    update_generation_state(state, |g| g.application_shortcuts = r);
    already
}

fn retire_inactive_shortcuts(
    r: &mut ApplicationShortcuts,
    assignments: &[Assignment],
    modifiers: ShortcutModifiers,
    other_modifiers: bool,
    num_lock: bool,
) -> bool {
    let mut changed = false;
    for session in &mut r.sessions {
        let ended = session
            .active
            .iter()
            .filter(|(id, code)| {
                !r.held.contains(code)
                    || other_modifiers
                    || assignments
                        .iter()
                        .find(|a| a.application == session.application && a.id == *id)
                        .and_then(|a| a.trigger.as_ref())
                        .and_then(|t| Trigger::parse(t).ok())
                        .is_none_or(|t| t.modifiers != modifiers || (t.num && !num_lock))
            })
            .cloned()
            .collect::<Vec<_>>();
        for (id, code) in ended {
            changed = true;
            session.active.retain(|(_, c)| *c != code);
            if !session.active.iter().any(|(active, _)| *active == id) {
                append_event(
                    session,
                    Event::Deactivated {
                        id,
                        timestamp: r.clock / 1000,
                    },
                );
            }
        }
    }
    changed
}

/// Revalidate active actions against the current accepted broker facts. This
/// only balances existing activations; it never invents a key release or press.
pub(super) fn revalidate_current_application_shortcuts(state: &mut DesktopState) {
    let mut r = generation_state(state).application_shortcuts.clone();
    if !r.sessions.iter().any(|session| !session.active.is_empty()) {
        return;
    }
    // Current broker facts can retire an activation before ordinary shortcut
    // settlement. Its event belongs to this snapshot, not the preceding input.
    advance_shortcut_clock(&mut r, 0, state.keyboard.timestamp_millis);
    if retire_inactive_shortcuts(
        &mut r,
        &saved(state),
        state.input_routing.modifiers,
        state.input_routing.level_three || state.input_routing.level_five,
        state.keyboard.num_lock,
    ) {
        update_generation_state(state, |g| g.application_shortcuts = r);
    }
}

/// Cleanup retires only one known virtual source, without a fabricated key Up.
pub(super) fn retire_virtual_shortcut_source(state: &mut DesktopState, source: u64) {
    retire_shortcut_input_source(state, ShortcutInputSource::Virtual(source));
}
pub(super) fn retire_shortcut_input_source(state: &mut DesktopState, source: ShortcutInputSource) {
    let mut r = generation_state(state).application_shortcuts.clone();
    let Some(held) = shortcut_input_source_ended(&r.held, source) else {
        return;
    };
    r.held = held;
    retire_inactive_shortcuts(
        &mut r,
        &saved(state),
        state.input_routing.modifiers,
        state.input_routing.level_three || state.input_routing.level_five,
        state.keyboard.num_lock,
    );
    update_generation_state(state, |g| g.application_shortcuts = r);
}

pub(super) fn application_shortcut_key(
    state: &mut DesktopState,
    key: KeyPress,
    already: bool,
) -> Option<(DesktopAction, bool)> {
    application_shortcut_key_for_destination(state, key, already, false)
}

/// A current admitted client key bypasses stale shell panels, while real modal
/// owners still block application shortcuts. Matching and activation are shared.
pub(super) fn application_shortcut_key_for_destination(
    state: &mut DesktopState,
    key: KeyPress,
    already: bool,
    client_destination: bool,
) -> Option<(DesktopAction, bool)> {
    if client_destination && InteractionRoute::of(state).keyboard() != InteractionOwner::Shell {
        return None;
    }
    let mut r = generation_state(state).application_shortcuts.clone();
    if r.sessions.is_empty() && r.prompt.is_none() {
        return None;
    }
    let assignments = saved(state);
    if key.broker_owned || generation_state(state).widget_picker.is_some() {
        return None;
    }
    if InteractionRoute::of(state).keyboard() == InteractionOwner::ShortcutPrompt {
        return Some((
            shortcut_prompt_key(state, key),
            key.state == ShortcutKeyState::Pressed,
        ));
    }
    if (if client_destination {
        blocked(state)
    } else {
        desktop_owns_shortcut_input(state)
    }) || state.keyboard.other_modifiers
        || key.state != ShortcutKeyState::Pressed
    {
        return None;
    }
    let resolver = Resolver::new(&state.keyboard)?;
    for session in &mut r.sessions {
        if !session.bound || session.pending.is_some() {
            continue;
        }
        for a in assignments.iter().filter(|a| {
            a.application == session.application
                && a.enabled
                && !a.revoked
                && session.actions.iter().any(|action| action.id == a.id)
        }) {
            let Some(t) = a.trigger.as_ref().and_then(|t| Trigger::parse(t).ok()) else {
                continue;
            };
            if t.modifiers != key.modifiers
                || (t.num && !state.keyboard.num_lock)
                || !resolver.codes(&t).contains(&key.evdev_code)
                || problem(state, Some(&resolver), a, &assignments).is_some()
            {
                continue;
            }
            if !already {
                let was_active = session.active.iter().any(|(id, _)| *id == a.id);
                session.active.push((a.id.clone(), key.evdev_code));
                if !was_active {
                    append_event(
                        session,
                        Event::Activated {
                            id: a.id.clone(),
                            timestamp: r.clock / 1000,
                        },
                    );
                }
            }
            update_generation_state(state, |g| {
                g.super_tap = false;
                g.application_shortcuts = r;
            });
            return Some((DesktopAction::None, true));
        }
    }
    None
}

/// Rejoin only a migrated session that still owns this exact event stream.
pub(super) fn application_shortcut_subscription_restored(
    state: &mut DesktopState,
    request: u64,
) -> DesktopAction {
    let mut registry = generation_state(state).application_shortcuts.clone();
    let Some(session) = registry
        .sessions
        .iter_mut()
        .find(|session| session.waiting == Some(request))
    else {
        return DesktopAction::None;
    };
    let action = stream_events(session, request);
    update_generation_state(state, |generation| {
        generation.application_shortcuts = registry
    });
    action
}

pub(super) fn application_shortcut_request_closed(
    state: &mut DesktopState,
    request: u64,
) -> DesktopAction {
    let had_prompt = shortcut_prompt_pending(state);
    update_generation_state(state, |g| {
        let r = &mut g.application_shortcuts;
        let owners = r
            .sessions
            .iter()
            .filter(|s| {
                s.waiting == Some(request)
                    || s.pending.as_ref().is_some_and(|(id, _)| *id == request)
            })
            .map(short_owner)
            .collect::<Vec<_>>();
        r.sessions.retain(|s| !owners.contains(&short_owner(s)));
        if r.prompt.as_ref().is_some_and(|p| {
            p.session.as_ref().is_some_and(|o| owners.contains(o))
                || p.desktop
                    .as_ref()
                    .is_some_and(|edit| edit.request == Some(request))
        }) {
            r.prompt = None;
        }
    });
    if had_prompt && !shortcut_prompt_pending(state) {
        retire_shortcut_ring(state);
    }
    DesktopAction::None
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagementRequest {
    service: String,
    version: u32,
    operation: String,
    #[serde(default)]
    application: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    name: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    terminal: bool,
}
const MANAGEMENT_PAGE_SIZE: usize = 16;
fn management_reply(
    request: u64,
    state: &DesktopState,
    offset: usize,
    settings_application: Option<&str>,
    reason: Option<String>,
) -> DesktopAction {
    let mut assignments = saved(state);
    assignments.sort_by(|a, b| (&a.application, &a.id).cmp(&(&b.application, &b.id)));
    let resolver = Resolver::new(&state.keyboard);
    let r = generation_state(state).application_shortcuts.clone();
    let rows = assignments.iter().skip(offset).take(MANAGEMENT_PAGE_SIZE).map(|a|serde_json::json!({
        "application":a.application,"application_label":shortcut_row_label(state, &a.application),"id":a.id,"description":a.description,"trigger":a.trigger.as_ref().map(|s|display_trigger(s)),
        "enabled":a.enabled&&!a.revoked,"revoked":a.revoked,"problem":problem(state,resolver.as_ref(),a,&assignments),
        "live":r.sessions.iter().any(|s|s.application==a.application&&s.bound&&s.pending.is_none()&&s.actions.iter().any(|x|x.id==a.id)),
    })).collect::<Vec<_>>();
    let end = offset.saturating_add(rows.len());
    let next = (end < assignments.len()).then_some(end);
    json_service_reply(
        request,
        serde_json::json!({"version":1,"rows":rows,"next":next,"application":settings_application,"reason":reason}),
    )
}

pub(super) fn handle_shortcut_management(
    state: &mut DesktopState,
    request: u64,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let settings_application = origin
        .service_context
        .get("shortcut_settings_application")
        .map(String::as_str);
    let Ok(call) = serde_json::from_slice::<ManagementRequest>(&body) else {
        return management_reply(
            request,
            state,
            0,
            settings_application,
            Some("Settings sent an invalid request.".to_owned()),
        );
    };
    if descriptor || call.version != 1 || call.service != gs::SERVICE {
        return management_reply(
            request,
            state,
            0,
            settings_application,
            Some("Reopen Settings to manage application shortcuts.".to_owned()),
        );
    }
    if call.application == DESKTOP_SHORTCUT_CATEGORY
        && matches!(
            call.operation.as_str(),
            "add-command" | "edit-command" | "remove-command"
        )
    {
        return handle_desktop_command_management(
            state,
            request,
            &call.operation,
            &call.id,
            &call.name,
            &call.command,
            call.terminal,
        );
    }
    if call.application == DESKTOP_SHORTCUT_CATEGORY {
        return handle_desktop_shortcut_management(
            state,
            request,
            &call.operation,
            &call.id,
            call.offset,
        );
    }
    if call.operation == "query" {
        return management_reply(request, state, call.offset, settings_application, None);
    }
    // Include the edited row even when it belongs to a later query page.
    let offset = saved(state)
        .iter()
        .filter(|a| (&a.application, &a.id) < (&call.application, &call.id))
        .count()
        / MANAGEMENT_PAGE_SIZE
        * MANAGEMENT_PAGE_SIZE;
    if blocked(state)
        || generation_state(state).widget_picker.is_some()
        || shortcut_prompt_pending(state)
    {
        return management_reply(
            request,
            state,
            offset,
            settings_application,
            Some("Finish the desktop dialog before changing shortcuts.".to_owned()),
        );
    }
    let mut assignments = saved(state);
    let Some(index) = assignments
        .iter()
        .position(|a| a.application == call.application && a.id == call.id)
    else {
        return management_reply(
            request,
            state,
            offset,
            settings_application,
            Some("That application action is no longer remembered.".to_owned()),
        );
    };
    match call.operation.as_str() {
        "disable" => assignments[index].enabled = false,
        "forget" => {
            assignments[index].enabled = false;
            assignments[index].revoked = true;
            assignments[index].trigger = None;
        }
        "enable" => {
            assignments[index].enabled = true;
            assignments[index].revoked = false;
            if let Some(reason) = problem(
                state,
                Resolver::new(&state.keyboard).as_ref(),
                &assignments[index],
                &assignments,
            ) {
                return management_reply(
                    request,
                    state,
                    offset,
                    settings_application,
                    Some(reason),
                );
            }
        }
        "change" => {
            if !permit_prompt(state) {
                return management_reply(
                    request,
                    state,
                    offset,
                    settings_application,
                    Some("Finish the open shortcut dialog first.".to_owned()),
                );
            }
            let mut choice = assignments[index].clone();
            choice.enabled = true;
            choice.revoked = false;
            let output = shortcut_prompt_output(state).expect("approval display checked above");
            let output_bounds = state.outputs[output];
            retire_shortcut_ring(state);
            update_generation_state(state, |g| {
                g.application_shortcuts.prompt=Some(ShortcutPrompt {output,output_bounds,application:call.application,session:None,assignments:vec![choice],displaced:Vec::new(),selected:0,capture:false,message:"Press shortcut to choose a combination. Global shortcuts can interfere with typing inside applications.".to_owned(),candidate:None,ready_micros:500_000,pressed:None,desktop:None,desktop_displaced:None})
            });
            return management_reply(request, state, offset, settings_application, None);
        }
        _ => {
            return management_reply(
                request,
                state,
                offset,
                settings_application,
                Some("Settings sent an unknown shortcut action.".to_owned()),
            )
        }
    }
    if let Err(reason) = save(state, assignments) {
        return management_reply(request, state, offset, settings_application, Some(reason));
    }
    let effects = settle_application_shortcuts(state, 0, false);
    desktop_actions([
        effects,
        management_reply(request, state, offset, settings_application, None),
    ])
}
fn prompt_choices(state: &DesktopState, prompt: &ShortcutPrompt) -> Vec<Assignment> {
    let mut choices = saved(state);
    if prompt.session.is_some() {
        if let Some(application) = prompt.assignments.first().map(|a| a.application.as_str()) {
            if !counts_for(
                &persistent_state(state).shortcut_repositories,
                application,
                prompt_repository(prompt),
            ) {
                choices.retain(|choice| choice.application != application);
            }
        }
    }
    for a in prompt.assignments.iter().chain(&prompt.displaced) {
        if let Some(index) = choices
            .iter()
            .position(|c| c.application == a.application && c.id == a.id)
        {
            choices[index] = a.clone();
        } else {
            choices.push(a.clone());
        }
    }
    choices
}
fn choose_trigger(state: &mut DesktopState, trigger: String, reassign: bool) {
    if generation_state(state)
        .application_shortcuts
        .prompt
        .as_ref()
        .is_some_and(|p| p.desktop.is_some())
    {
        choose_desktop_trigger(state, trigger, reassign);
        return;
    }
    let mut p = generation_state(state)
        .application_shortcuts
        .prompt
        .clone()
        .unwrap();
    let Some(resolver) = Resolver::new(&state.keyboard) else {
        return;
    };
    let Ok(t) = Trigger::parse(&trigger) else {
        return;
    };
    let mut choice = p.assignments[p.selected].clone();
    // An app asking for another new action cannot revive a revoked old one.
    if choice.revoked && p.session.is_some() {
        p.message="Permission for this action was forgotten. Enable it on the Keyboard page in Settings to approve it again.".to_owned();
    } else {
        choice.trigger = Some(t.canonical());
        let mut choices = prompt_choices(state, &p);
        if reassign && desktop_hard_reservation(state, &resolver, &t).is_none() {
            stage_portal_desktop_reassignment(state, &mut p, &trigger);
            for a in &mut choices {
                if (a.application != choice.application || a.id != choice.id)
                    && a.enabled
                    && !a.revoked
                    && a.trigger
                        .as_ref()
                        .is_some_and(|other| overlap(&resolver, &trigger, other))
                {
                    a.enabled = false;
                }
            }
            // Stage both sides in the same consent transaction; cancellation
            // writes neither. Saving later emits notifications to both owners.
            for a in &choices {
                if !a.enabled
                    && !p
                        .assignments
                        .iter()
                        .any(|c| c.application == a.application && c.id == a.id)
                {
                    p.displaced
                        .retain(|c| c.application != a.application || c.id != a.id);
                    p.displaced.push(a.clone());
                } else if !a.enabled {
                    if let Some(staged) = p
                        .assignments
                        .iter_mut()
                        .find(|c| c.application == a.application && c.id == a.id)
                    {
                        staged.enabled = false;
                    }
                }
            }
        }
        if let Some(reason) = problem(
            &shortcut_validation_state(state, &p),
            Some(&resolver),
            &choice,
            &choices,
        ) {
            p.message = reason;
            p.candidate = Some(trigger);
        } else {
            p.assignments[p.selected] = choice;
            p.candidate = None;
            p.message = "Combination selected. Save to apply these choices.".to_owned();
        }
    }
    p.capture = false;
    update_generation_state(state, |g| g.application_shortcuts.prompt = Some(p));
}
fn finish_shortcut_prompt(state: &mut DesktopState, approve: bool) -> DesktopAction {
    if generation_state(state)
        .application_shortcuts
        .prompt
        .as_ref()
        .is_some_and(|p| p.desktop.is_some())
    {
        return finish_desktop_shortcut_prompt(state, approve);
    }
    let Some(p) = generation_state(state).application_shortcuts.prompt.clone() else {
        return DesktopAction::None;
    };
    let mut write_action = DesktopAction::None;
    if approve {
        let choices = prompt_choices(state, &p);
        let resolver = Resolver::new(&state.keyboard);
        if let Some(reason) = p
            .assignments
            .iter()
            .filter(|a| a.enabled && !a.revoked)
            .find_map(|a| {
                problem(
                    &shortcut_validation_state(state, &p),
                    resolver.as_ref(),
                    a,
                    &choices,
                )
            })
        {
            update_generation_state(state, |g| {
                g.application_shortcuts.prompt.as_mut().unwrap().message = reason
            });
            return DesktopAction::None;
        }
        if choices.len() > gs::MAX_SAVED {
            return DesktopAction::None;
        }
        let before_save = state.persistent_state.clone();
        if p.session.is_some() {
            if let Some(id) = p.assignments.first().map(|a| a.application.as_str()) {
                let repository = prompt_repository(&p).map(str::to_owned);
                let needs_update = {
                    let current = &persistent_state(state).shortcut_repositories;
                    match &repository {
                        Some(name) => current.get(id) != Some(name),
                        None => current.contains_key(id),
                    }
                };
                if needs_update {
                    update_persistent_state(state, |persistent| {
                        set_repository(&mut persistent.shortcut_repositories, id, repository);
                        if persistent.shortcut_repositories.len() > gs::MAX_SAVED {
                            persistent.shortcut_repositories.retain(|key, _| {
                                key == id || choices.iter().any(|choice| choice.application == *key)
                            });
                        }
                    });
                }
            }
        }
        match save_portal_shortcut_choices(state, &p, choices) {
            Ok(action) => write_action = action,
            Err(reason) => {
                state.persistent_state = before_save;
                update_generation_state(state, |g| {
                    g.application_shortcuts.prompt.as_mut().unwrap().message = reason
                });
                return DesktopAction::None;
            }
        }
    }
    retire_shortcut_ring(state);
    let mut r = generation_state(state).application_shortcuts.clone();
    r.prompt = None;
    let assignments = saved(state);
    let resolver = Resolver::new(&state.keyboard);
    let mut answer = DesktopAction::None;
    for s in &mut r.sessions {
        if p.session.as_ref() == Some(&short_owner(s)) {
            if let Some((request, _)) = s.pending.take() {
                if approve {
                    answer = gs_reply(
                        request,
                        Reply::Accepted {
                            shortcuts: bound_for(state, s, &assignments, resolver.as_ref()),
                        },
                    );
                } else {
                    s.actions.clear();
                    answer = gs_refuse(request, "Shortcut approval was cancelled.", true);
                }
            }
        }
    }
    update_generation_state(state, |g| g.application_shortcuts = r);
    desktop_actions([
        write_action,
        answer,
        settle_application_shortcuts(state, 0, false),
    ])
}
/// Keep prompt button positions fixed regardless of conflict text so Save never shifts under the
/// pointer.
pub(super) const SHORTCUT_PROMPT_DEFINITION: WidgetSite = widget_site!(Definition);
pub(super) const SHORTCUT_PROMPT_ACTION: WidgetSite = widget_site!(Action);
pub(super) const PROMPT_BUTTONS: [&str; 8] = [
    "Previous action",
    "Next action",
    "Use suggestion",
    "Press shortcut",
    "Leave unbound",
    "Reassign",
    "Save",
    "Cancel",
];
fn prompt_operation(state: &mut DesktopState, operation: usize) -> DesktopAction {
    let Some(mut p) = generation_state(state).application_shortcuts.prompt.clone() else {
        return DesktopAction::None;
    };
    if p.ready_micros != 0 {
        return DesktopAction::None;
    }
    match operation {
        0 => {
            p.selected = p.selected.saturating_sub(1);
            p.candidate = None;
            p.capture = false;
        }
        1 => {
            p.selected = (p.selected + 1).min(p.assignments.len().saturating_sub(1));
            p.candidate = None;
            p.capture = false;
        }
        2 => {
            let suggestion = generation_state(state)
                .application_shortcuts
                .sessions
                .iter()
                .find(|s| p.session.as_ref() == Some(&short_owner(s)))
                .and_then(|s| {
                    s.actions
                        .iter()
                        .find(|a| a.id == p.assignments[p.selected].id)
                })
                .and_then(|a| a.preferred_trigger.clone());
            if let Some(trigger) = suggestion {
                choose_trigger(state, trigger, false);
                return DesktopAction::None;
            }
            p.message = "This action has no suggested combination. Press shortcut to choose one."
                .to_owned();
        }
        3 => {
            p.capture = true;
            p.candidate = None;
            p.message="Press a combination. Escape cancels capture. Reload and console keys keep their permanent meanings.".to_owned();
        }
        4 => {
            if let Some(edit) = p.desktop.as_mut() {
                edit.choice.trigger = None;
                edit.choice.enabled = false;
            }
            p.assignments[p.selected].trigger = None;
            p.capture = false;
            p.candidate = None;
        }
        5 => {
            if let Some(trigger) = p.candidate {
                choose_trigger(state, trigger, true);
                return DesktopAction::None;
            }
        }
        6 => return finish_shortcut_prompt(state, true),
        7 => return finish_shortcut_prompt(state, false),
        _ => {}
    }
    update_generation_state(state, |g| g.application_shortcuts.prompt = Some(p));
    DesktopAction::None
}
fn shortcut_prompt_key(state: &mut DesktopState, key: KeyPress) -> DesktopAction {
    if key.state != ShortcutKeyState::Pressed {
        return DesktopAction::None;
    }
    let p = generation_state(state)
        .application_shortcuts
        .prompt
        .clone()
        .unwrap();
    if p.ready_micros != 0 {
        return DesktopAction::None;
    }
    if p.capture {
        if state.keyboard.other_modifiers {
            return DesktopAction::None;
        }
        if key.evdev_code == ESCAPE_EVDEV_CODE && key.modifiers == ShortcutModifiers::default() {
            update_generation_state(state, |g| {
                let p = g.application_shortcuts.prompt.as_mut().unwrap();
                p.capture = false;
                p.message = "Capture cancelled. Your assignment is unchanged.".to_owned();
            });
        } else if let Some(trigger) = Resolver::new(&state.keyboard)
            .and_then(|r| r.capture(key.evdev_code, key.modifiers, false))
        {
            choose_trigger(state, trigger, false);
        }
        return DesktopAction::None;
    }
    match key.evdev_code {
        ESCAPE_EVDEV_CODE => finish_shortcut_prompt(state, false),
        UP_EVDEV_CODE => prompt_operation(state, 0),
        DOWN_EVDEV_CODE => prompt_operation(state, 1),
        _ => DesktopAction::None,
    }
}
pub(super) fn shortcut_prompt_layout(state: &DesktopState) -> Option<(usize, Rect, Vec<Rect>)> {
    if !shortcut_prompt_pending(state) || blocked(state) {
        return None;
    }
    let prompt = generation_state(state)
        .application_shortcuts
        .prompt
        .clone()?;
    let output = prompt.output;
    let bounds = *state.outputs.get(output)?;
    if bounds != prompt.output_bounds || bounds.width < 600 || bounds.height < 400 {
        return None;
    }
    let width = 760.min(bounds.width);
    let height = 400.min(bounds.height);
    let panel = Rect {
        x: bounds.x + (bounds.width - width) / 2,
        y: bounds.y + (bounds.height - height) / 2,
        width,
        height,
    };
    let buttons = (0..8)
        .map(|i| Rect {
            x: panel.x + 16 + (i % 4) * (panel.width - 32) / 4,
            y: panel.bottom() - 100 + (i / 4) * 42,
            width: (panel.width - 48) / 4,
            height: 34,
        })
        .collect();
    Some((output, panel, buttons))
}
pub(super) fn shortcut_prompt_pointer(
    state: &mut DesktopState,
    button: u32,
    direction: DesktopPointerButtonState,
) -> Option<DesktopAction> {
    if generation_state(state).widget_picker.is_some() {
        return None;
    }
    let (_, _, buttons) = shortcut_prompt_layout(state)?;
    let target = buttons.iter().position(|r| r.contains(state.pointer));
    if button != PRIMARY_POINTER_BUTTON {
        return Some(DesktopAction::None);
    }
    let p = generation_state(state)
        .application_shortcuts
        .prompt
        .clone()
        .unwrap();
    if direction == DesktopPointerButtonState::Pressed {
        update_generation_state(state, |g| {
            g.application_shortcuts.prompt.as_mut().unwrap().pressed = target
        });
    } else {
        update_generation_state(state, |g| {
            g.application_shortcuts.prompt.as_mut().unwrap().pressed = None
        });
        if let Some(target) = target.filter(|_| p.pressed == target) {
            return Some(prompt_operation(state, target));
        }
    }
    Some(DesktopAction::None)
}
/// The exact fitted and wrapped text drawn inside one approval dialog.
/// Inventory joins only these visible message lines, never an undisplayed suffix.
struct ShortcutPromptText {
    rows: Vec<(&'static str, Rect, String)>,
    message: Vec<(Rect, String)>,
}

fn shortcut_prompt_text_layout(state: &DesktopState, panel: Rect) -> ShortcutPromptText {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let p = generation_state(state)
        .application_shortcuts
        .prompt
        .clone()
        .expect("the prompt layout belongs to an open approval");
    let a = &p.assignments[p.selected];
    let suggestion = generation_state(state)
        .application_shortcuts
        .sessions
        .iter()
        .find(|s| p.session.as_ref() == Some(&short_owner(s)))
        .and_then(|s| s.actions.iter().find(|x| x.id == a.id))
        .and_then(|a| a.preferred_trigger.as_ref())
        .map(|s| display_trigger(s))
        .unwrap_or_else(|| "None".to_owned());
    let lines = [
        (
            "shortcut-prompt-header",
            shortcut_prompt_caption(state).to_owned(),
        ),
        (
            "shortcut-prompt-application",
            format!(
                "Application: {}",
                shortcut_prompt_application_label(state, &p)
            ),
        ),
        (
            "shortcut-prompt-action",
            format!(
                "Action {} of {}: {}",
                p.selected + 1,
                p.assignments.len(),
                a.description
            ),
        ),
        (
            "shortcut-prompt-assigned",
            format!(
                "Assigned: {}",
                a.trigger
                    .as_ref()
                    .map(|s| display_trigger(s))
                    .unwrap_or_else(|| "Unbound".to_owned())
            ),
        ),
        (
            "shortcut-prompt-suggested",
            format!("Suggested: {suggestion}"),
        ),
    ];
    let rows = lines
        .into_iter()
        .enumerate()
        .map(|(i, (id, line))| {
            let rectangle = Rect {
                x: panel.x + 16,
                y: panel.y + 18 + i as i32 * 34,
                width: panel.width - 32,
                height: detail_font().line_height,
            };
            let text = fitted_text(detail_font(), &line, rectangle.width);
            (id, rectangle, text)
        })
        .collect();
    let message = wrapped_words(detail_font(), &p.message, panel.width - 32, 3)
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            let rectangle = Rect {
                x: panel.x + 16,
                y: panel.y + 192 + i as i32 * 25,
                width: panel.width - 32,
                height: detail_font().line_height,
            };
            (rectangle, text)
        })
        .collect();
    ShortcutPromptText { rows, message }
}

fn shortcut_prompt_text_controls(
    state: &DesktopState,
    panel: Rect,
) -> Vec<(&'static str, WidgetNode)> {
    let text = shortcut_prompt_text_layout(state, panel);
    let mut rows = text.rows;
    if let (Some((first, _)), Some((last, _))) = (text.message.first(), text.message.last()) {
        let rectangle = Rect {
            height: last.bottom() - first.y,
            ..*first
        };
        let message = text
            .message
            .iter()
            .map(|(_, line)| line.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        rows.push(("shortcut-prompt-message", rectangle, message));
    }
    rows.into_iter()
        .filter_map(|(id, rectangle, text)| {
            let label = widget_label_text(&text)?;
            Some((
                id,
                widget_node(
                    label,
                    "text",
                    false,
                    rectangle,
                    vec![SHORTCUT_PROMPT_DRAW.source()],
                ),
            ))
        })
        .collect()
}

pub(super) fn shortcut_prompt_text_nodes(state: &DesktopState, panel: Rect) -> Vec<WidgetNode> {
    shortcut_prompt_text_controls(state, panel)
        .into_iter()
        .map(|(_, node)| node)
        .collect()
}

/// Map a current point observation to its logical text slot. Labels are the
/// current visible content; the stable identity belongs to the layout slot.
pub(super) fn shortcut_prompt_text_control_id(
    state: &DesktopState,
    node: &WidgetNode,
) -> Option<&'static str> {
    if node.role != "text" || node.sources != [SHORTCUT_PROMPT_DRAW.source()] {
        return None;
    }
    let (_, panel, _) = shortcut_prompt_layout(state)?;
    shortcut_prompt_text_controls(state, panel)
        .into_iter()
        .find_map(|(id, current)| (current == *node).then_some(id))
}

/// Capture focus follows the current input owner, including temporary inspection.
pub(super) fn shortcut_prompt_control_focus(
    state: &DesktopState,
    node: &WidgetNode,
) -> Option<bool> {
    let (_, _, buttons) = shortcut_prompt_layout(state)?;
    if node.role != "button"
        || node.label != PROMPT_BUTTONS[3]
        || node.region != WidgetRegion::logical(buttons[3])
        || !node.sources.contains(&SHORTCUT_PROMPT_ACTION.source())
    {
        return None;
    }
    let ready = generation_state(state)
        .application_shortcuts
        .prompt
        .as_ref()
        .is_some_and(|prompt| prompt.ready_micros == 0 && prompt.capture);
    Some(ready && InteractionRoute::of(state).keyboard() == InteractionOwner::ShortcutPrompt)
}

pub(super) const SHORTCUT_PROMPT_DRAW: WidgetSite = widget_site!(Draw);
pub(super) fn push_shortcut_prompt(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let Some((output, panel, buttons)) = shortcut_prompt_layout(state) else {
        return;
    };
    let p = generation_state(state)
        .application_shortcuts
        .prompt
        .clone()
        .unwrap();
    push_output_veils(elements, state, portal_veil_rgba(), true);
    let grid = OutputGrid::of(state, output);
    skin::dialog(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &shell_theme(),
        area(panel),
        &panel_look(),
    );
    let text = shortcut_prompt_text_layout(state, panel);
    for (rectangle, line) in text
        .rows
        .iter()
        .map(|(_, rectangle, line)| (rectangle, line))
        .chain(
            text.message
                .iter()
                .map(|(rectangle, line)| (rectangle, line)),
        )
    {
        push_text(
            elements,
            grid,
            detail_font(),
            line,
            rectangle.x,
            rectangle.y,
            text_rgba(),
        );
    }
    for (i, button) in buttons.iter().enumerate() {
        skin::button(
            &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
            &shell_theme(),
            area(*button),
            &prompt_choice_look(),
            skin::State::REST.disabled(p.ready_micros > 0),
        );
        push_text(
            elements,
            grid,
            detail_font(),
            &fitted_text(detail_font(), PROMPT_BUTTONS[i], button.width - 8),
            button.x + 4,
            button.y + 10,
            if p.ready_micros > 0 {
                start_detail_rgba()
            } else {
                text_rgba()
            },
        );
    }
}

// Candidate restore changes only the candidate state. A rejected replacement
// leaves the old generation's queue and activation intact; an adopted one sends
// these deactivations before any fresh input can activate the same action.
pub(super) fn reset_restored_shortcuts(state: &mut DesktopState) {
    if shortcut_prompt_pending(state) {
        retire_shortcut_ring(state);
    }
    update_generation_state(state, |g| {
        let r = &mut g.application_shortcuts;
        // Safe because replacement only starts after the broker sees all physical keys released; a
        // failed worker may have missed releases.
        r.held.clear();
        for s in &mut r.sessions {
            deactivate(s, r.clock / 1000);
        }
        if let Some(p) = r.prompt.as_mut() {
            p.capture = false;
            p.pressed = None;
            p.ready_micros = 500_000;
        }
    });
}

pub(super) fn valid_saved_shortcut_assignments(assignments: &[Assignment]) -> bool {
    let mut ids = BTreeSet::new();
    assignments.len() <= gs::MAX_SAVED
        && assignments
            .iter()
            .all(|a| valid_shortcut_assignment(a) && ids.insert((&a.application, &a.id)))
}
fn valid_shortcut_assignment(a: &Assignment) -> bool {
    gs::bounded_text(&a.application, 256)
        && gs::bounded_text(&a.id, 128)
        && gs::bounded_text(&a.description, 256)
        && a.trigger.as_ref().is_none_or(|t| Trigger::parse(t).is_ok())
        && (!a.revoked || !a.enabled)
}
pub(super) fn validate_application_shortcuts(state: &DesktopState) -> Result<()> {
    let r = generation_state(state).application_shortcuts.clone();
    let assignments = saved(state);
    if !valid_saved_shortcut_assignments(&assignments) {
        bail!("invalid saved application shortcuts");
    }
    if r.sessions.len() > gs::MAX_SESSIONS || r.held.len() > 1024 {
        bail!("application shortcuts exceed session or held-input bounds");
    }
    let mut handles = BTreeSet::new();
    for s in &r.sessions {
        if !valid_portal_handle(&s.handle, "session")
            || !handles.insert((s.helper, &s.handle))
            || !gs::bounded_text(&s.application, 256)
            || s.helper.0 == 0
            || s.caller.0 == 0
            || s.actions.len() > gs::MAX_ACTIONS
            || (!s.actions.is_empty() && !gs::valid_actions(&s.actions))
            || s.events.len() > gs::MAX_EVENTS
            || s.active.len() > 1024
            || s.reported.len() > gs::MAX_SAVED
            || s.lease_micros > 30_000_000
            || s.events.iter().any(|(seq, _)| *seq > s.sequence)
        {
            bail!("invalid live application shortcut session");
        }
    }
    if let Some(p) = r.prompt {
        if p.assignments.is_empty()
            || p.assignments.len() > gs::MAX_ACTIONS
            || p.selected >= p.assignments.len()
            || p.displaced.len() > gs::MAX_SAVED
            || p.assignments.iter().any(|a| {
                if p.desktop.is_some() {
                    a.application != DESKTOP_SHORTCUT_CATEGORY
                        || !gs::bounded_text(&a.id, 262)
                        || !gs::bounded_text(&a.description, 256)
                        || a.trigger
                            .as_ref()
                            .is_some_and(|t| Trigger::parse(t).is_err())
                        || a.revoked
                } else {
                    !valid_shortcut_assignment(a)
                }
            })
            || p.displaced.iter().any(|a| !valid_shortcut_assignment(a))
            || p.message.len() > 1024
            || p.ready_micros > 500_000
            || p.session.as_ref().is_some_and(|owner| {
                !r.sessions
                    .iter()
                    .any(|s| short_owner(s) == *owner && s.pending.is_some())
            })
        {
            bail!("invalid application shortcut approval");
        }
    }
    Ok(())
}
pub(super) fn application_shortcuts_exited(
    state: &mut DesktopState,
    instance: DesktopApplicationInstance,
) -> DesktopAction {
    let requests = generation_state(state)
        .application_shortcuts
        .sessions
        .iter()
        .filter(|s| s.instance == instance)
        .flat_map(|s| {
            s.waiting
                .into_iter()
                .chain(s.pending.as_ref().map(|(r, _)| *r))
        })
        .collect::<Vec<_>>();
    let mut answers = Vec::new();
    for request in requests {
        application_shortcut_request_closed(state, request);
        answers.push(gs_refuse(request, "The application closed.", true));
    }
    update_generation_state(state, |g| {
        g.application_shortcuts
            .sessions
            .retain(|s| s.instance != instance)
    });
    desktop_actions(answers)
}

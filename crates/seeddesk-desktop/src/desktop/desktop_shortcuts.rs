//! Desktop-owned bindings. They do not register or deliver portal actions.
use super::*;
use crate::global_shortcuts::{self as gs, Assignment, Resolver, Trigger};
use seeddesk_core::desktop_protocol::{DesktopKeyboard, PermanentShortcut, PersistentWriteId};

pub(super) const DESKTOP_SHORTCUT_CATEGORY: &str = "@desktop";
pub(super) const MAX_DESKTOP_BINDINGS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DesktopTrigger {
    Symbol {
        trigger: String,
    },
    Physical {
        code: u32,
        modifiers: ShortcutModifiers,
    },
}
impl DesktopTrigger {
    fn valid(&self) -> bool {
        match self {
            Self::Symbol { trigger } => Trigger::parse(trigger).is_ok(),
            Self::Physical { code, .. } => *code > 0 && *code < 768,
        }
    }
    fn codes(&self, resolver: Option<&Resolver>) -> Vec<u32> {
        match self {
            Self::Physical { code, .. } => vec![*code],
            Self::Symbol { trigger } => resolver
                .zip(Trigger::parse(trigger).ok())
                .map_or_else(Vec::new, |(r, t)| r.codes(&t)),
        }
    }
    fn modifiers(&self) -> ShortcutModifiers {
        match self {
            Self::Physical { modifiers, .. } => *modifiers,
            Self::Symbol { trigger } => Trigger::parse(trigger)
                .map(|t| t.modifiers)
                .unwrap_or_default(),
        }
    }
    /// Keycap label the person presses in the current layout (e.g. Super+L), without encoding
    /// whether the binding follows symbol or physical position (tracked by Settings).
    fn pressed(&self, resolver: Option<&Resolver>) -> Option<String> {
        let keys = match self {
            Self::Symbol { trigger } => display_trigger(trigger),
            Self::Physical { code, modifiers } => {
                display_trigger(&resolver.and_then(|r| r.capture(*code, *modifiers, false))?)
            }
        };
        let (held, key) = keys.rsplit_once('+').unwrap_or(("", &keys));
        let mut letters = key.chars();
        Some(match (letters.next(), letters.next()) {
            (Some(letter), None) if letter.is_lowercase() => {
                let key = letter.to_uppercase().collect::<String>();
                if held.is_empty() {
                    key
                } else {
                    format!("{held}+{key}")
                }
            }
            _ => keys,
        })
    }
    pub fn display(&self, resolver: Option<&Resolver>) -> String {
        match self {
            Self::Symbol { trigger } => display_trigger(trigger),
            Self::Physical { code, modifiers } => resolver
                .and_then(|r| r.capture(*code, *modifiers, false))
                .map(|t| format!("{} (key position)", display_trigger(&t)))
                .unwrap_or_else(|| "Physical key unavailable in this layout".into()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DesktopChoice {
    pub trigger: Option<DesktopTrigger>,
    pub enabled: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct DesktopShortcutPreferences(pub BTreeMap<String, DesktopChoice>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LaunchTarget<'a> {
    Registered(&'a str),
    Installed(&'a str),
}
pub(super) fn launch_target(id: &str) -> Option<LaunchTarget<'_>> {
    id.strip_prefix("app/")
        .map(LaunchTarget::Registered)
        .or_else(|| id.strip_prefix("entry/").map(LaunchTarget::Installed))
}
fn valid_binding_id(id: &str) -> bool {
    if let Some(target) = launch_target(id) {
        let name = match target {
            LaunchTarget::Registered(s) | LaunchTarget::Installed(s) => s,
        };
        return gs::bounded_text(name, 256) && !name.contains('/') && !matches!(name, "." | "..");
    }
    gs::bounded_text(id, 128) && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}
fn preferences(state: &DesktopState) -> DesktopShortcutPreferences {
    persistent_state(state).desktop_shortcuts.clone()
}
fn default_choice(d: &ShortcutDeclaration) -> DesktopChoice {
    DesktopChoice {
        enabled: true,
        trigger: Some(DesktopTrigger::Physical {
            code: d.code,
            modifiers: d.modifiers,
        }),
    }
}
fn choice(p: &DesktopShortcutPreferences, id: &str) -> DesktopChoice {
    p.0.get(id).cloned().unwrap_or_else(|| {
        shortcut_declarations()
            .iter()
            .find(|d| d.id == id && d.editable)
            .map(default_choice)
            .unwrap_or_default()
    })
}
fn binding_ids(p: &DesktopShortcutPreferences) -> Vec<String> {
    shortcut_declarations()
        .iter()
        .filter(|d| d.editable)
        .map(|d| d.id.clone())
        .chain(
            p.0.keys()
                .filter(|id| !shortcut_declarations().iter().any(|d| &d.id == *id))
                .cloned(),
        )
        .collect()
}
fn binding_name(state: &DesktopState, id: &str) -> String {
    if launch_target(id).is_none() {
        if let Some(action) = catalogue_action(state, id) {
            return shortcut_name(&action.name);
        }
    }
    if let Some(d) = shortcut_declarations().iter().find(|d| d.id == id) {
        return d.action.name().into();
    }
    let name = match launch_target(id) {
        Some(LaunchTarget::Registered(app)) => catalog_applications()
            .iter()
            .find(|a| a.id == app)
            .map(|a| a.title.clone())
            .or_else(|| own_application(app).map(|a| a.label.into()))
            .unwrap_or_else(|| app.into()),
        Some(LaunchTarget::Installed(entry)) => program::applications()
            .iter()
            .find(|a| a.desktop_id == entry)
            .map(|a| a.name.clone())
            .unwrap_or_else(|| entry.into()),
        None => id.into(),
    };
    shortcut_name(&name)
}
fn shortcut_name(name: &str) -> String {
    let mut result = String::new();
    for c in name.chars().filter(|c| !c.is_control()) {
        if result.len() + c.len_utf8() > 253 {
            result.push('…');
            break;
        }
        result.push(c);
    }
    if result.is_empty() {
        "Unnamed application".into()
    } else {
        result
    }
}
fn action_available(state: &DesktopState, id: &str) -> bool {
    match launch_target(id) {
        Some(LaunchTarget::Registered(app)) => catalog_applications()
            .iter()
            .find(|a| a.id == app)
            .map(repository_program_spec)
            .or_else(|| application_spec(app))
            .is_some_and(|s| validate_launch_parameters(&s, &BTreeMap::new()).is_ok()),
        Some(LaunchTarget::Installed(entry)) => program::applications()
            .iter()
            .any(|a| a.desktop_id == entry),
        None => {
            shortcut_declarations()
                .iter()
                .any(|d| d.id == id && d.editable)
                || catalogue_action(state, id).is_some()
        }
    }
}

/// Permanent and fixed gestures cannot be displaced by either kind of editor.
fn hard_reservation(resolver: Option<&Resolver>, t: &DesktopTrigger) -> Option<String> {
    for code in t.codes(resolver) {
        if let Some(p) = PermanentShortcut::matching(t.modifiers(), code) {
            return Some(p.description());
        }
        if let Some(d) = shortcut_declarations()
            .iter()
            .find(|d| !d.editable && d.matches(t.modifiers(), code))
        {
            return Some(d.action.name().into());
        }
    }
    None
}
fn overlaps(resolver: Option<&Resolver>, a: &DesktopTrigger, b: &DesktopTrigger) -> bool {
    a.modifiers() == b.modifiers()
        && a.codes(resolver)
            .iter()
            .any(|code| b.codes(resolver).contains(code))
}

struct ResolvedDesktopBinding {
    id: String,
    action: Option<FixedShortcut>,
    codes: Vec<u32>,
    modifiers: ShortcutModifiers,
    symbol: bool,
    num: bool,
    active: bool,
}
impl ResolvedDesktopBinding {
    fn matches(&self, key: &KeyPress, keyboard: &DesktopKeyboard) -> bool {
        self.modifiers == key.modifiers
            && self.codes.contains(&key.evdev_code)
            && (!self.symbol || !keyboard.other_modifiers)
            && (!self.num || keyboard.num_lock)
    }
}
/// Layout compilation and pairwise conflicts are paid at configuration
/// boundaries. Ordinary keys borrow this bounded, single cached resolution.
fn resolved_bindings(state: &DesktopState) -> Rc<Vec<ResolvedDesktopBinding>> {
    type Cache = (
        Rc<PersistentState>,
        Option<Resolver>,
        Rc<Vec<ResolvedDesktopBinding>>,
    );
    thread_local! {static RESOLVED:RefCell<Option<Cache>>=const {RefCell::new(None)};}
    let saved = persistent_state(state);
    let resolver = Resolver::new(&state.keyboard);
    RESOLVED.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((before, layout, bindings)) = cache.as_ref() {
            let same_layout = match (layout.as_ref(), resolver.as_ref()) {
                (None, None) => true,
                (Some(a), Some(b)) => a.same_layout(b),
                _ => false,
            };
            if same_layout
                && (Rc::ptr_eq(before, &saved)
                    || (before.desktop_shortcuts == saved.desktop_shortcuts
                        && before.application_shortcuts == saved.application_shortcuts))
            {
                return bindings.clone();
            }
        }
        let p = &saved.desktop_shortcuts;
        let bindings: Rc<Vec<ResolvedDesktopBinding>> = Rc::new(
            binding_ids(p)
                .into_iter()
                .filter_map(|id| {
                    let c = choice(p, &id);
                    if !c.enabled {
                        return None;
                    }
                    let t = c.trigger.as_ref()?;
                    Some(ResolvedDesktopBinding {
                        action: shortcut_declarations()
                            .iter()
                            .find(|d| d.id == id && d.editable)
                            .map(|d| d.action),
                        codes: t.codes(resolver.as_ref()),
                        modifiers: t.modifiers(),
                        symbol: matches!(t, DesktopTrigger::Symbol { .. }),
                        num: match t {
                            DesktopTrigger::Symbol { trigger } => {
                                Trigger::parse(trigger).is_ok_and(|t| t.num)
                            }
                            _ => false,
                        },
                        active: conflicts(state, p, &saved.application_shortcuts, &id, &c)
                            .is_empty(),
                        id,
                    })
                })
                .collect(),
        );
        *cache = Some((saved, resolver, bindings.clone()));
        bindings
    })
}
pub(super) fn desktop_binding_reservation(
    state: &DesktopState,
    resolver: &Resolver,
    trigger: &Trigger,
) -> Option<String> {
    let p = preferences(state);
    let t = DesktopTrigger::Symbol {
        trigger: trigger.canonical(),
    };
    hard_reservation(Some(resolver), &t).or_else(|| {
        binding_ids(&p).into_iter().find_map(|id| {
            let c = choice(&p, &id);
            (c.enabled
                && c.trigger
                    .as_ref()
                    .is_some_and(|other| overlaps(Some(resolver), &t, other)))
            .then(|| binding_name(state, &id))
        })
    })
}
fn conflicts(
    state: &DesktopState,
    p: &DesktopShortcutPreferences,
    portal: &[Assignment],
    id: &str,
    c: &DesktopChoice,
) -> Vec<(String, String)> {
    if !c.enabled {
        return Vec::new();
    }
    let Some(t) = &c.trigger else {
        return Vec::new();
    };
    let resolver = Resolver::new(&state.keyboard);
    let mut result = Vec::new();
    if let Some(name) = hard_reservation(resolver.as_ref(), t) {
        result.push((String::new(), name));
    }
    for other in binding_ids(p).into_iter().filter(|other| other != id) {
        let binding = choice(p, &other);
        if binding.enabled
            && binding
                .trigger
                .as_ref()
                .is_some_and(|b| overlaps(resolver.as_ref(), t, b))
        {
            result.push((other.clone(), binding_name(state, &other)));
        }
    }
    for a in portal.iter().filter(|a| a.enabled && !a.revoked) {
        if a.trigger.as_ref().is_some_and(|b| {
            overlaps(
                resolver.as_ref(),
                t,
                &DesktopTrigger::Symbol { trigger: b.clone() },
            )
        }) {
            result.push((
                format!("portal/{}/{}", a.application, a.id),
                format!(
                    "{} in {}",
                    a.description,
                    shortcut_row_label(state, &a.application)
                ),
            ));
        }
    }
    result
}
fn binding_problem(
    state: &DesktopState,
    p: &DesktopShortcutPreferences,
    portal: &[Assignment],
    id: &str,
    c: &DesktopChoice,
) -> Option<String> {
    if !c.enabled {
        return None;
    }
    let t = c.trigger.as_ref()?;
    let resolver = Resolver::new(&state.keyboard);
    if t.codes(resolver.as_ref()).is_empty() {
        return Some("This key is unavailable in the current keyboard layout.".into());
    }
    if let Some((_, name)) = conflicts(state, p, portal, id, c).first() {
        return Some(format!("This combination is assigned to {name}."));
    }
    if !action_available(state, id) {
        return Some(
            "This action or application is unavailable. Restore it or disable this binding.".into(),
        );
    }
    None
}

#[cfg(test)]
pub(super) fn effective_fixed_shortcut(
    state: &DesktopState,
    key: KeyPress,
) -> Option<FixedShortcut> {
    effective_shortcut_declaration(state, key).map(|d| d.action)
}

/// The declaration a key press reaches: a fixed gesture, or the editable
/// action whose current binding the press matches. Which desktop, direction
/// or bar position the action means is the declaration's, not the key's.
pub(super) fn effective_shortcut_declaration(
    state: &DesktopState,
    key: KeyPress,
) -> Option<&'static ShortcutDeclaration> {
    let m = key.modifiers;
    let code = key.evdev_code;
    if let Some(d) = shortcut_declarations().iter().find(|d| {
        !d.editable
            && d.matches(m, code)
            && (d.action != FixedShortcut::PowerOff || !key.other_modifiers)
    }) {
        return Some(d);
    }
    resolved_bindings(state).iter().find_map(|b| {
        (b.active && b.action.is_some() && b.matches(&key, &state.keyboard))
            .then(|| {
                shortcut_declarations()
                    .iter()
                    .find(|d| d.id == b.id && d.editable)
            })
            .flatten()
    })
}

pub(super) fn desktop_launch_shortcut(
    state: &mut DesktopState,
    key: KeyPress,
    already: bool,
) -> Option<(DesktopAction, bool)> {
    if key.broker_owned
        || key.state != ShortcutKeyState::Pressed
        || InteractionRoute::of(state).keyboard() != InteractionOwner::Shell
        || shortcut_prompt_pending(state)
    {
        return None;
    }
    let resolved = resolved_bindings(state);
    for binding in resolved.iter() {
        let id = &binding.id;
        if launch_target(id).is_none() || !binding.active || !binding.matches(&key, &state.keyboard)
        {
            continue;
        }
        if already {
            return Some((DesktopAction::None, true));
        }
        let Some((_, output)) = shell_outputs(state)
            .into_iter()
            .enumerate()
            .find(|(_, o)| o.rectangle.contains(state.pointer))
        else {
            return Some((DesktopAction::None, true));
        };
        let action = match launch_target(id) {
            Some(LaunchTarget::Registered(app)) => {
                let apps = catalog_applications();
                if let Some(app) = apps.iter().find(|a| a.id == app) {
                    launch_catalog_application(app, output)
                } else if let Some(app) = own_application(app) {
                    launch_registered_application(
                        app.application_id,
                        centered_in_work_area(output, app.width, app.height),
                    )
                } else {
                    DesktopAction::None
                }
            }
            Some(LaunchTarget::Installed(entry)) => program::applications()
                .iter()
                .find(|a| a.desktop_id == entry)
                .map_or(DesktopAction::None, |a| {
                    launch_desktop_entry(state, a, output)
                }),
            None => DesktopAction::None,
        };
        if action == DesktopAction::None {
            let name = binding_name(state, id);
            shortcut_launch_warning(state, name);
        }
        update_generation_state(state, |g| g.super_tap = false);
        return Some((action, true));
    }
    None
}

/// Runs the catalogue action a key is bound to, for the actions no fixed
/// declaration stands for: the window and session actions, places inside
/// applications and the person's saved commands.
pub(super) fn desktop_action_shortcut(
    state: &mut DesktopState,
    key: KeyPress,
    already: bool,
) -> Option<(DesktopAction, bool)> {
    if key.broker_owned
        || key.state != ShortcutKeyState::Pressed
        || InteractionRoute::of(state).keyboard() != InteractionOwner::Shell
        || shortcut_prompt_pending(state)
    {
        return None;
    }
    let resolved = resolved_bindings(state);
    let binding = resolved.iter().find(|binding| {
        binding.active
            && binding.action.is_none()
            && launch_target(&binding.id).is_none()
            && binding.matches(&key, &state.keyboard)
    })?;
    if already {
        return Some((DesktopAction::None, true));
    }
    let Some(action) = catalogue_action(state, &binding.id) else {
        // Consume the key and warn rather than forwarding a missing-target shortcut to clients.
        let name = binding_name(state, &binding.id);
        shortcut_launch_warning(state, name);
        return Some((DesktopAction::None, true));
    };
    update_generation_state(state, |g| g.super_tap = false);
    Some((run_desktop_command(state, action.command, None), true))
}

/// The combination an action is bound to, as Settings writes it, while that
/// binding is enabled and nothing else holds it.
pub(super) fn desktop_binding_display(state: &DesktopState, id: &str) -> Option<String> {
    let p = preferences(state);
    let c = choice(&p, id);
    if binding_problem(
        state,
        &p,
        &persistent_state(state).application_shortcuts,
        id,
        &c,
    )
    .is_some()
        || !c.enabled
    {
        return None;
    }
    let resolver = Resolver::new(&state.keyboard);
    c.trigger.as_ref().map(|t| t.display(resolver.as_ref()))
}

/// Every reachable binding in editor order as current-layout keycap strings (read by Start's key
/// sheet so it shows active behavior, not saved choice). Rebuilt only when resolved_bindings
/// changes.
pub(super) fn active_binding_keys(state: &DesktopState) -> Rc<Vec<(String, String)>> {
    type Cache = (Rc<Vec<ResolvedDesktopBinding>>, Rc<Vec<(String, String)>>);
    thread_local! {static KEYS:RefCell<Option<Cache>>=const {RefCell::new(None)};}
    let resolved = resolved_bindings(state);
    KEYS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((_, keys)) = cache
            .as_ref()
            .filter(|(from, _)| Rc::ptr_eq(from, &resolved))
        {
            return keys.clone();
        }
        let p = preferences(state);
        let resolver = Resolver::new(&state.keyboard);
        let keys: Rc<Vec<(String, String)>> = Rc::new(
            resolved
                .iter()
                .filter(|binding| binding.active && !binding.codes.is_empty())
                .filter_map(|binding| {
                    let keys = choice(&p, &binding.id)
                        .trigger?
                        .pressed(resolver.as_ref())?;
                    Some((binding.id.clone(), keys))
                })
                .collect(),
        );
        *cache = Some((resolved, keys.clone()));
        keys
    })
}

/// Adds, changes or removes one saved command for Settings, answering with
/// the rows as every other desktop shortcut operation does. Removing a
/// command forgets its binding with it.
pub(super) fn handle_desktop_command_management(
    state: &mut DesktopState,
    request: u64,
    operation: &str,
    id: &str,
    name: &str,
    command: &str,
    terminal: bool,
) -> DesktopAction {
    let (rows, _) = desktop_rows(state);
    let offset = rows.iter().position(|r| r["id"] == id).unwrap_or(0) / 16 * 16;
    let refuse = |state: &DesktopState, message: &str| {
        desktop_reply(request, state, offset, Some(message.into()))
    };
    if blocked(state)
        || shortcut_prompt_pending(state)
        || generation_state(state).widget_picker.is_some()
    {
        return refuse(state, "Finish the desktop dialog before changing commands.");
    }
    let mut commands = persistent_state(state).custom_commands.clone();
    let mut p = preferences(state);
    let position = commands.iter().position(|saved| saved.id() == id);
    match operation {
        "add-command" | "edit-command" => {
            let (name, line) = match check_custom_command(name, command, command_home()) {
                Ok(checked) => checked,
                Err(reason) => return refuse(state, ui_static(reason)),
            };
            if operation == "add-command" {
                if commands.len() >= MAX_CUSTOM_COMMANDS {
                    return refuse(state, ui_static("There is no room for more commands."));
                }
                let number = commands
                    .iter()
                    .map(|saved| saved.number)
                    .max()
                    .map_or(1, |n| n + 1);
                commands.push(CustomCommand {
                    number,
                    name,
                    command: line,
                    terminal,
                });
            } else {
                let Some(position) = position else {
                    return refuse(state, ui_static("That command is no longer saved."));
                };
                commands[position].name = name;
                commands[position].command = line;
                commands[position].terminal = terminal;
            }
        }
        "remove-command" => {
            let Some(position) = position else {
                return refuse(state, ui_static("That command is no longer saved."));
            };
            commands.remove(position);
            p.0.remove(id);
        }
        _ => return refuse(state, "Settings sent an unknown shortcut action."),
    }
    let before = state.persistent_state.clone();
    update_persistent_state(state, |s| s.custom_commands = commands);
    let portal = persistent_state(state).application_shortcuts.clone();
    match save_choices(state, p, portal) {
        Err(reason) => {
            state.persistent_state = before;
            refuse(state, &reason)
        }
        Ok(action) => desktop_actions([
            action,
            settle_application_shortcuts(state, 0, false),
            desktop_reply(request, state, offset, None),
        ]),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DesktopShortcutSave {
    request: PersistentWriteId,
    expected: DesktopShortcutPreferences,
    portal: Vec<Assignment>,
    pub status: String,
    pub error: Option<String>,
}
fn save_choices(
    state: &mut DesktopState,
    p: DesktopShortcutPreferences,
    portal: Vec<Assignment>,
) -> Result<DesktopAction, String> {
    if p.0.len() > MAX_DESKTOP_BINDINGS || !valid_saved_shortcut_assignments(&portal) {
        return Err("There is no room for more saved bindings.".into());
    }
    let before = state.persistent_state.clone();
    update_persistent_state(state, |s| {
        s.desktop_shortcuts = p.clone();
        s.application_shortcuts = portal.clone();
    });
    if !persistent_state_fits(&persistent_state(state)) {
        state.persistent_state = before;
        return Err("There is no room for more saved bindings.".into());
    }
    let request = PersistentWriteId::allocate();
    update_generation_state(state, |g| {
        g.desktop_shortcut_save = Some(DesktopShortcutSave {
            request,
            expected: p,
            portal,
            status: "saving".into(),
            error: None,
        })
    });
    Ok(DesktopAction::SavePersistentState {
        request: Some(request),
    })
}

fn shortcut_launch_warning(state: &mut DesktopState, name: String) {
    let lines = vec![
        format!("{name} could not be opened."),
        "Check its shortcut in Keyboard Settings.".into(),
    ];
    update_generation_state(state, |g| {
        if g.media_warnings.len() < 8 && !g.media_warnings.iter().any(|w| w.lines == lines) {
            queue_media_warning(g, 0, None, lines);
        }
    });
}

pub(super) fn desktop_hard_reservation(
    state: &DesktopState,
    resolver: &Resolver,
    t: &Trigger,
) -> Option<String> {
    let _ = state;
    hard_reservation(
        Some(resolver),
        &DesktopTrigger::Symbol {
            trigger: t.canonical(),
        },
    )
}
pub(super) fn stage_portal_desktop_reassignment(
    state: &DesktopState,
    p: &mut ShortcutPrompt,
    trigger: &str,
) {
    let resolver = Resolver::new(&state.keyboard);
    let t = DesktopTrigger::Symbol {
        trigger: trigger.into(),
    };
    let (base, mut staged) = p.desktop_displaced.clone().unwrap_or_else(|| {
        let p = preferences(state);
        (p.clone(), p)
    });
    for id in binding_ids(&staged) {
        let mut c = choice(&staged, &id);
        if c.enabled
            && c.trigger
                .as_ref()
                .is_some_and(|b| overlaps(resolver.as_ref(), &t, b))
        {
            c.enabled = false;
            staged.0.insert(id, c);
        }
    }
    // A full preference map must not grow beyond its reload bound merely by
    // disabling an implicit default during reassignment.
    if staged != base && staged.0.len() <= MAX_DESKTOP_BINDINGS {
        p.desktop_displaced = Some((base, staged));
    }
}
pub(super) fn shortcut_validation_state(state: &DesktopState, p: &ShortcutPrompt) -> DesktopState {
    let mut checked = state.clone();
    if let Some((_, staged)) = &p.desktop_displaced {
        update_persistent_state(&mut checked, |s| s.desktop_shortcuts = staged.clone());
    }
    checked
}
pub(super) fn save_portal_shortcut_choices(
    state: &mut DesktopState,
    p: &ShortcutPrompt,
    portal: Vec<Assignment>,
) -> Result<DesktopAction, String> {
    if let Some((base, staged)) = &p.desktop_displaced {
        if preferences(state) != *base {
            return Err(
                "Desktop bindings changed while this dialog was open. Cancel and try again.".into(),
            );
        }
        save_choices(state, staged.clone(), portal)
    } else {
        application_shortcuts::save(state, portal)?;
        Ok(DesktopAction::None)
    }
}
pub(super) fn desktop_shortcut_preferences_saved(
    state: &mut DesktopState,
    request: Option<PersistentWriteId>,
    saved: &serde_json::Value,
    error: Option<&str>,
) {
    update_generation_state(state, |g| {
        let Some(record) = g
            .desktop_shortcut_save
            .as_mut()
            .filter(|r| Some(r.request) == request)
        else {
            return;
        };
        let matches = serde_json::from_value::<PersistentState>(saved.clone()).is_ok_and(|s| {
            s.desktop_shortcuts == record.expected && s.application_shortcuts == record.portal
        });
        record.status = if error.is_none() && matches {
            "saved"
        } else {
            "failed"
        }
        .into();
        record.error = error
            .map(|s| {
                let mut end = s.len().min(1021);
                while !s.is_char_boundary(end) {
                    end -= 1;
                }
                if end < s.len() {
                    format!("{}…", &s[..end])
                } else {
                    s.to_owned()
                }
            })
            .or_else(|| {
                (!matches).then(|| {
                    "The saved bindings could not be confirmed. Refresh before trying again.".into()
                })
            });
    });
}

/// The capture UI carries an explicit desktop edit, never a portal session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DesktopShortcutEdit {
    pub id: String,
    /// Keep Settings' change request until Save or Cancel closes the dialog.
    #[serde(default)]
    pub request: Option<u64>,
    pub choice: DesktopChoice,
    base: DesktopShortcutPreferences,
    portal_base: Vec<Assignment>,
    staged: DesktopShortcutPreferences,
    portal: Vec<Assignment>,
}

pub(super) fn choose_desktop_trigger(state: &mut DesktopState, trigger: String, reassign: bool) {
    let Some(mut p) = generation_state(state).application_shortcuts.prompt.clone() else {
        return;
    };
    let Some(mut edit) = p.desktop.clone() else {
        return;
    };
    let Ok(t) = Trigger::parse(&trigger) else {
        return;
    };
    let c = DesktopChoice {
        enabled: true,
        trigger: Some(DesktopTrigger::Symbol {
            trigger: t.canonical(),
        }),
    };
    let overlap = conflicts(state, &edit.staged, &edit.portal, &edit.id, &c);
    let before_reassignment = edit.clone();
    if reassign && overlap.iter().all(|(id, _)| !id.is_empty()) {
        for (id, _) in &overlap {
            if id.starts_with("portal/") {
                let resolver = Resolver::new(&state.keyboard);
                for a in &mut edit.portal {
                    if a.enabled
                        && !a.revoked
                        && a.trigger.as_ref().is_some_and(|b| {
                            overlaps(
                                resolver.as_ref(),
                                c.trigger.as_ref().unwrap(),
                                &DesktopTrigger::Symbol { trigger: b.clone() },
                            )
                        })
                    {
                        a.enabled = false;
                    }
                }
            } else {
                let mut old = choice(&edit.staged, id);
                old.enabled = false;
                edit.staged.0.insert(id.clone(), old);
            }
        }
    }
    if edit.staged.0.len() + usize::from(!edit.staged.0.contains_key(&edit.id))
        > MAX_DESKTOP_BINDINGS
    {
        p.desktop = Some(before_reassignment);
        p.message =
            "There is no room for more saved bindings. Remove an unused launch binding first."
                .into();
        p.candidate = Some(trigger);
        p.capture = false;
        update_generation_state(state, |g| g.application_shortcuts.prompt = Some(p));
        return;
    }
    if let Some((_, name)) = conflicts(state, &edit.staged, &edit.portal, &edit.id, &c).first() {
        p.message=format!("This combination is assigned to {name}. Reassign moves an editable binding; permanent keys keep their meanings.");
        p.candidate = Some(trigger);
    } else if c
        .trigger
        .as_ref()
        .is_some_and(|t| t.codes(Resolver::new(&state.keyboard).as_ref()).is_empty())
    {
        p.message = "This key is unavailable in the current keyboard layout.".into();
        p.candidate = None;
    } else {
        edit.choice = c;
        p.assignments[0].trigger = Some(t.canonical());
        p.candidate = None;
        p.message = "Combination selected. Save to apply these choices.".into();
    }
    p.desktop = Some(edit);
    p.capture = false;
    update_generation_state(state, |g| g.application_shortcuts.prompt = Some(p));
}

pub(super) fn finish_desktop_shortcut_prompt(
    state: &mut DesktopState,
    approve: bool,
) -> DesktopAction {
    let Some(p) = generation_state(state).application_shortcuts.prompt.clone() else {
        return DesktopAction::None;
    };
    let Some(mut edit) = p.desktop else {
        return DesktopAction::None;
    };
    let result = if !approve {
        Ok(DesktopAction::None)
    } else if preferences(state) != edit.base
        || persistent_state(state).application_shortcuts != edit.portal_base
    {
        Err(
            "Bindings changed while this dialog was open. Cancel and choose the action again."
                .into(),
        )
    } else {
        edit.staged.0.insert(edit.id.clone(), edit.choice.clone());
        // Missing applications remain remembered. Layout/conflict validation
        // is independent of whether an application is currently installed.
        let resolver = Resolver::new(&state.keyboard);
        if let Some((_, name)) =
            conflicts(state, &edit.staged, &edit.portal, &edit.id, &edit.choice).first()
        {
            Err(format!("This combination is assigned to {name}."))
        } else if edit.choice.enabled
            && edit
                .choice
                .trigger
                .as_ref()
                .is_some_and(|t| t.codes(resolver.as_ref()).is_empty())
        {
            Err("This key is unavailable in the current keyboard layout.".into())
        } else if edit.staged.0.len() > MAX_DESKTOP_BINDINGS {
            Err("There is no room for more saved bindings.".into())
        } else {
            save_choices(state, edit.staged, edit.portal)
        }
    };
    match result {
        Err(message) => {
            update_generation_state(state, |g| {
                g.application_shortcuts.prompt.as_mut().unwrap().message = message
            });
            DesktopAction::None
        }
        Ok(action) => {
            retire_shortcut_ring(state);
            update_generation_state(state, |g| g.application_shortcuts.prompt = None);
            desktop_actions([
                action,
                settle_application_shortcuts(state, 0, false),
                desktop_shortcut_edit_reply(state, edit.request, &edit.id, None),
            ])
        }
    }
}

pub(super) fn desktop_shortcut_edit_reply(
    state: &DesktopState,
    request: Option<u64>,
    id: &str,
    reason: Option<String>,
) -> DesktopAction {
    let Some(request) = request else {
        return DesktopAction::None;
    };
    let (rows, _) = desktop_rows(state);
    let offset = rows.iter().position(|row| row["id"] == id).unwrap_or(0) / 16 * 16;
    desktop_reply(request, state, offset, reason)
}

struct DesktopRows {
    saved: Rc<PersistentState>,
    resolver: Option<Resolver>,
    installed: Rc<Vec<program::Application>>,
    registered: Rc<Vec<CatalogApplication>>,
    receipt: Option<DesktopShortcutSave>,
    rows: Rc<Vec<serde_json::Value>>,
    revision: u64,
}
pub(super) fn desktop_rows(state: &DesktopState) -> (Rc<Vec<serde_json::Value>>, u64) {
    thread_local! {static ROWS:RefCell<Option<DesktopRows>>=const {RefCell::new(None)};}
    let saved = persistent_state(state);
    let resolver = Resolver::new(&state.keyboard);
    let installed = program::applications();
    let registered = catalog_applications();
    let receipt = generation_state(state).desktop_shortcut_save.clone();
    ROWS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(before) = cache.as_ref() {
            let same_layout = match (before.resolver.as_ref(), resolver.as_ref()) {
                (None, None) => true,
                (Some(a), Some(b)) => a.same_layout(b),
                _ => false,
            };
            if same_layout
                && Rc::ptr_eq(&before.installed, &installed)
                && Rc::ptr_eq(&before.registered, &registered)
                && before.receipt == receipt
                && (Rc::ptr_eq(&before.saved, &saved)
                    || (before.saved.desktop_shortcuts == saved.desktop_shortcuts
                        && before.saved.application_shortcuts == saved.application_shortcuts
                        && before.saved.custom_commands == saved.custom_commands
                        && before.saved.locale == saved.locale))
            {
                return (before.rows.clone(), before.revision);
            }
        }
        let rows = Rc::new(build_desktop_rows(state));
        let revision = row_revision(&rows);
        *cache = Some(DesktopRows {
            saved,
            resolver,
            installed,
            registered,
            receipt,
            rows: rows.clone(),
            revision,
        });
        (rows, revision)
    })
}
fn build_desktop_rows(state: &DesktopState) -> Vec<serde_json::Value> {
    let p = preferences(state);
    let actions = catalogue(state)
        .into_iter()
        .filter(|action| valid_binding_id(&action.id))
        .map(|action| (action.id.clone(), action))
        .collect::<BTreeMap<_, _>>();
    let mut targets: BTreeMap<String, (String, bool)> = binding_ids(&p)
        .into_iter()
        .map(|id| {
            let value = match actions.get(&id) {
                Some(action) => (shortcut_name(&action.name), true),
                None => (binding_name(state, &id), action_available(state, &id)),
            };
            (id, value)
        })
        .collect();
    // Every catalogue action is offered, bound or not.
    for (id, action) in &actions {
        targets
            .entry(id.clone())
            .or_insert_with(|| (shortcut_name(&action.name), true));
    }
    for a in catalog_applications().iter() {
        let id = format!("app/{}", a.id);
        if valid_binding_id(&id) && action_available(state, &id) {
            targets.insert(id, (shortcut_name(&a.title), true));
        }
    }
    for (a, _) in own_menu_applications() {
        targets.insert(format!("app/{}", a.application_id), (a.label.into(), true));
    }
    for a in program::applications().iter() {
        let id = format!("entry/{}", a.desktop_id);
        if valid_binding_id(&id) {
            targets.insert(id, (shortcut_name(&a.name), true));
        }
    }
    let resolver = Resolver::new(&state.keyboard);
    let saved = generation_state(state).desktop_shortcut_save.clone();
    let commands = &persistent_state(state).custom_commands;
    let mut rows=targets.into_iter().map(|(id,(name,available))| {
        let c=choice(&p,&id);
        let target=launch_target(&id).is_some();
        let command=commands.iter().find(|command|command.id()==id);
        let (label,kind,group)=if target {("Launch application".to_owned(),"launch","programs".to_owned())}
            else if command.is_some() {(ui_static("Custom command").to_owned(),"command","commands".to_owned())}
            else {actions.get(&id).map_or_else(||("Desktop action".to_owned(),"desktop","other".to_owned()),|a|(a.place.clone(),"desktop",a.group.clone()))};
        // Settings groups its list by `group`, whatever language the
        // labels are in.
        let mut row=serde_json::json!({"application":DESKTOP_SHORTCUT_CATEGORY,"application_label":label,"group":group,
            "id":id,"description":name,"trigger":c.trigger.as_ref().map(|t|t.display(resolver.as_ref())),
            "enabled":c.enabled,"revoked":false,"live":available,"kind":kind,
            "problem":binding_problem(state,&p,&persistent_state(state).application_shortcuts,&id,&c),
            "save_status":saved.as_ref().map(|s|s.status.as_str()),"save_error":saved.as_ref().and_then(|s|s.error.as_deref())});
        if let Some(command)=command {
            row["command"]=command.command.clone().into();
            row["terminal"]=command.terminal.into();
        }
        row
    }).collect::<Vec<_>>();
    // Fixed gesture records are read-only, but visible from the same declaration.
    for d in shortcut_declarations().iter().filter(|d| !d.editable) {
        let t = DesktopTrigger::Physical {
            code: d.code,
            modifiers: d.modifiers,
        };
        let trigger = if d.action == FixedShortcut::StartMenu {
            "Super tap".to_owned()
        } else if d.ignored == 15 {
            format!("{} (with any modifiers)", t.display(resolver.as_ref()))
        } else if d.action == FixedShortcut::Switcher {
            "Alt+Tab (Shift reverses)".to_owned()
        } else {
            t.display(resolver.as_ref())
        };
        let group = if d.action == FixedShortcut::PowerOff {
            "session"
        } else {
            "fixed"
        };
        rows.push(serde_json::json!({"application":DESKTOP_SHORTCUT_CATEGORY,"application_label":"Fixed desktop gesture","group":group,"id":d.id,
            "description":d.action.name(),"trigger":trigger,"enabled":true,"revoked":false,"live":true,"kind":"fixed","problem":null}));
    }
    rows.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    rows
}
fn desktop_reply(
    request: u64,
    state: &DesktopState,
    offset: usize,
    reason: Option<String>,
) -> DesktopAction {
    let (rows, revision) = desktop_rows(state);
    let end = offset.saturating_add(16).min(rows.len());
    let page = rows
        .iter()
        .skip(offset)
        .take(16)
        .cloned()
        .collect::<Vec<_>>();
    DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: serde_json::to_vec(
            &serde_json::json!({"version":1,"rows":page,"application":null,
        "reason":reason,"revision":revision,"next":(end<rows.len()).then_some(end)}),
        )
        .unwrap(),
    }
}

pub(super) fn handle_desktop_shortcut_management(
    state: &mut DesktopState,
    request: u64,
    operation: &str,
    id: &str,
    offset: usize,
) -> DesktopAction {
    if operation == "query" {
        return desktop_reply(request, state, offset, None);
    }
    let (rows, _) = desktop_rows(state);
    let offset = rows.iter().position(|r| r["id"] == id).unwrap_or(0) / 16 * 16;
    let refuse = |state: &DesktopState, message: &str| {
        desktop_reply(request, state, offset, Some(message.into()))
    };
    if blocked(state)
        || shortcut_prompt_pending(state)
        || generation_state(state).widget_picker.is_some()
    {
        return refuse(
            state,
            "Finish the desktop dialog before changing shortcuts.",
        );
    }
    if !valid_binding_id(id) || !rows.iter().any(|r| r["id"] == id && r["kind"] != "fixed") {
        return refuse(
            state,
            "That action is unavailable or keeps a fixed gesture.",
        );
    }
    let mut p = preferences(state);
    let mut c = choice(&p, id);
    let portal = persistent_state(state).application_shortcuts.clone();
    match operation {
        "change" => {
            if !permit_prompt(state) {
                return refuse(state, "Finish the open shortcut dialog first.");
            }
            let output = shortcut_prompt_output(state).unwrap();
            let edit = DesktopShortcutEdit {
                id: id.into(),
                request: Some(request),
                choice: c.clone(),
                base: p.clone(),
                portal_base: portal.clone(),
                staged: p,
                portal,
            };
            let resolver = Resolver::new(&state.keyboard);
            let trigger = c.trigger.as_ref().and_then(|t| match t {
                DesktopTrigger::Symbol { trigger } => Some(trigger.clone()),
                DesktopTrigger::Physical { code, modifiers } => resolver
                    .as_ref()
                    .and_then(|r| r.capture(*code, *modifiers, false)),
            });
            let output_bounds = state.outputs[output];
            let a = Assignment {
                application: DESKTOP_SHORTCUT_CATEGORY.into(),
                id: id.into(),
                description: binding_name(state, id),
                trigger,
                enabled: true,
                revoked: false,
            };
            retire_shortcut_ring(state);
            update_generation_state(state, |g| {
                g.application_shortcuts.prompt=Some(ShortcutPrompt {application:DESKTOP_SHORTCUT_CATEGORY.into(),output,output_bounds,session:None,
                assignments:vec![a],displaced:Vec::new(),selected:0,capture:false,message:"Press shortcut to choose a combination. Save applies all staged changes together.".into(),
                candidate:None,ready_micros:500_000,pressed:None,desktop:Some(edit),desktop_displaced:None})
            });
            // The dialog owns the request until it closes. Answering now
            // would give Settings the old binding with no completion to await.
            return DesktopAction::None;
        }
        "disable" => c.enabled = false,
        "enable" => {
            if c.trigger.is_none() {
                return refuse(state, "Choose a combination before enabling this binding.");
            }
            c.enabled = true;
        }
        "forget" => {
            if launch_target(id).is_some() {
                p.0.remove(id);
                c = DesktopChoice::default();
            } else {
                p.0.remove(id);
                c = choice(&p, id);
            }
        }
        "retry-save" => {}
        _ => return refuse(state, "Settings sent an unknown shortcut action."),
    }
    if operation != "forget" {
        p.0.insert(id.into(), c.clone());
    }
    if let Some((_, name)) = conflicts(state, &p, &portal, id, &c).first() {
        return refuse(state,&format!("This combination is assigned to {name}. Change it before restoring or enabling this binding."));
    }
    if p.0.len() > MAX_DESKTOP_BINDINGS {
        return refuse(state, "There is no room for more saved bindings.");
    }
    match save_choices(state, p, portal) {
        Err(reason) => refuse(state, &reason),
        Ok(action) => desktop_actions([
            action,
            settle_application_shortcuts(state, 0, false),
            desktop_reply(request, state, offset, None),
        ]),
    }
}

fn valid_desktop_shortcut_preferences(p: &DesktopShortcutPreferences) -> bool {
    p.0.len() <= MAX_DESKTOP_BINDINGS
        && p.0.iter().all(|(id, c)| {
            valid_binding_id(id) && c.trigger.as_ref().is_none_or(DesktopTrigger::valid)
        })
}

pub(super) fn validate_saved_desktop_shortcuts(persistent: &PersistentState) -> Result<()> {
    if !valid_desktop_shortcut_preferences(&persistent.desktop_shortcuts) {
        bail!("invalid desktop shortcut preferences");
    }
    if !valid_custom_commands(&persistent.custom_commands) {
        bail!("invalid custom commands");
    }
    Ok(())
}

pub(super) fn validate_desktop_shortcuts(state: &DesktopState) -> Result<()> {
    validate_saved_desktop_shortcuts(&persistent_state(state))?;
    let valid = valid_desktop_shortcut_preferences;
    let g = generation_state(state);
    if let Some(p) = &g.application_shortcuts.prompt {
        if let Some((base, staged)) = &p.desktop_displaced {
            if p.desktop.is_some() || !valid(base) || !valid(staged) {
                bail!("invalid reassigned desktop shortcuts");
            }
        }
        if let Some(edit) = &p.desktop {
            if p.session.is_some()
                || p.assignments.len() != 1
                || p.assignments[0].id != edit.id
                || !valid_binding_id(&edit.id)
                || !valid(&edit.base)
                || !valid(&edit.staged)
                || p.application != DESKTOP_SHORTCUT_CATEGORY
                || !p.displaced.is_empty()
                || !valid_saved_shortcut_assignments(&edit.portal)
                || !valid_saved_shortcut_assignments(&edit.portal_base)
                || edit.choice.trigger.as_ref().is_some_and(|t| !t.valid())
            {
                bail!("invalid desktop shortcut edit");
            }
        }
    }
    if let Some(s) = &g.desktop_shortcut_save {
        if !valid(&s.expected)
            || !valid_saved_shortcut_assignments(&s.portal)
            || !matches!(
                s.status.as_str(),
                "saving" | "saved" | "failed" | "unconfirmed"
            )
            || s.error.as_ref().is_some_and(|e| e.len() > 4096)
        {
            bail!("invalid desktop shortcut save");
        }
    }
    Ok(())
}

fn row_revision(rows: &[serde_json::Value]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut digest = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_vec(rows)
        .expect("bounded shortcut rows")
        .hash(&mut digest);
    digest.finish()
}

//! Window rules apply once when a top-level window first maps (matching `window_program`); later
//! user moves persist and rule edits do not move open windows.
//! Durable preferences edited only via Settings' Window Rules page over the `window_rules` service,
//! which sends the full list on each change.
use super::*;

pub(super) const WINDOW_RULES_SERVICE: &str = "window_rules";
const WINDOW_RULES_SERVICE_VERSION: u32 = 1;
/// How many rules one person keeps: far more programs than anyone arranges
/// by rule, and a bound that keeps the saved desktop within its size limit.
pub(super) const MAX_WINDOW_RULES: usize = 32;
/// The longest program identity a rule holds, which is longer than any
/// application identity or window class a program declares.
const MAX_RULE_PROGRAM_BYTES: usize = 255;
/// The longest display name a rule holds; connector names are short.
const MAX_RULE_DISPLAY_BYTES: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum RulePlacement {
    #[default]
    Usual,
    Floating,
    Maximized,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl RulePlacement {
    pub(super) fn is_usual(&self) -> bool {
        *self == Self::Usual
    }

    pub(super) fn slot(self) -> Option<WindowSlot> {
        let quarter = |column, row| WindowSlot { column, row };
        match self {
            Self::Usual | Self::Floating => None,
            Self::Maximized => Some(WindowSlot::MAXIMIZED),
            Self::Left => Some(WindowSlot::half(SlotBand::First)),
            Self::Right => Some(WindowSlot::half(SlotBand::Second)),
            Self::TopLeft => Some(quarter(SlotBand::First, SlotBand::First)),
            Self::TopRight => Some(quarter(SlotBand::Second, SlotBand::First)),
            Self::BottomLeft => Some(quarter(SlotBand::First, SlotBand::Second)),
            Self::BottomRight => Some(quarter(SlotBand::Second, SlotBand::Second)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WindowRule {
    pub(super) program: PinnedProgram,
    /// The desktop its windows open on, counted from 1 as the person counts
    /// them; none leaves the desktop the window would have opened on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) desktop: Option<u8>,
    /// The display its windows open on, by the broker's stable display name.
    /// A display that is not connected leaves the window where it would have
    /// opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) display: Option<String>,
    #[serde(default, skip_serializing_if = "RulePlacement::is_usual")]
    pub(super) placement: RulePlacement,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) keep_above: bool,
}

impl WindowRule {
    fn changes_something(&self) -> bool {
        self.desktop.is_some()
            || self.display.is_some()
            || !self.placement.is_usual()
            || self.keep_above
    }
}

fn usable_rule_text(text: &str, limit: usize) -> bool {
    !text.trim().is_empty()
        && text.trim() == text
        && text.len() <= limit
        && !text.chars().any(char::is_control)
}

fn window_rules_refusal(rules: &[WindowRule]) -> Option<String> {
    if rules.len() > MAX_WINDOW_RULES {
        return Some(format!(
            "At most {MAX_WINDOW_RULES} rules can be kept. Remove some, then try again."
        ));
    }
    let mut seen = Vec::new();
    for rule in rules {
        let (PinnedProgram::Declared(program) | PinnedProgram::Own(program)) = &rule.program;
        if !usable_rule_text(program, MAX_RULE_PROGRAM_BYTES) {
            return Some(
                "A program name is empty, too long or holds characters that cannot be part of \
                 a name. Correct it, then try again."
                    .to_owned(),
            );
        }
        let current = rule.program.clone();
        if seen.contains(&current) {
            return Some(format!(
                "{program} has two rules. Keep one, then try again."
            ));
        }
        seen.push(current);
        if rule
            .desktop
            .is_some_and(|desktop| desktop == 0 || usize::from(desktop) > VIRTUAL_DESKTOP_COUNT)
        {
            return Some(format!(
                "There are desktops 1 to {VIRTUAL_DESKTOP_COUNT}. Choose one of them, then try again."
            ));
        }
        if rule
            .display
            .as_deref()
            .is_some_and(|display| !usable_rule_text(display, MAX_RULE_DISPLAY_BYTES))
        {
            return Some("A display name is not one this desktop can use.".to_owned());
        }
        if !rule.changes_something() {
            return Some(format!(
                "The rule for {program} changes nothing. Choose where its windows open, then try \
                 again."
            ));
        }
    }
    None
}

pub(super) fn valid_window_rules(rules: &[WindowRule]) -> bool {
    window_rules_refusal(rules).is_none()
}

/// Must run after initial window placement and before tile settling; skips locked state.
pub(super) fn settle_window_rules(state: &mut DesktopState) {
    let generation = generation_state(state);
    let live = state
        .windows
        .iter()
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    let Some(decided) = generation.ruled_windows.clone() else {
        update_generation_state(state, |generation| generation.ruled_windows = Some(live));
        return;
    };
    if generation.locked() {
        return;
    }
    let mut settled = decided
        .intersection(&live)
        .copied()
        .collect::<BTreeSet<_>>();
    let rules = persistent_state(state);
    let dropdown = dropdown_window(state);
    let mut ruled = Vec::new();
    for window in &state.windows {
        if settled.contains(&window.id) || !window.mapped {
            continue;
        }
        settled.insert(window.id);
        // A dialog follows the window it belongs to, and the drop-down
        // terminal's and camera inset's places are their own modules' to
        // decide.
        if window.parent.is_some()
            || dropdown == Some(window.id)
            || is_camera_inset(state, window.id)
        {
            continue;
        }
        let Some(program) = window_program(window) else {
            continue;
        };
        if let Some(rule) = rules
            .window_rules
            .iter()
            .find(|rule| rule.program == program)
        {
            ruled.push((window.id, rule.clone()));
        }
    }
    if settled != decided {
        update_generation_state(state, |generation| generation.ruled_windows = Some(settled));
    }
    for (window, rule) in ruled {
        apply_window_rule(state, window, &rule);
    }
}

pub(super) fn apply_window_rule(state: &mut DesktopState, window: u64, rule: &WindowRule) {
    if let Some(desktop) = rule.desktop {
        move_window_to_desktop(state, window, usize::from(desktop) - 1);
    }
    let outputs = shell_outputs(state);
    let Some(index) = state
        .windows
        .iter()
        .position(|candidate| candidate.id == window)
    else {
        return;
    };
    // The display the rule names, unless it is not connected or only mirrors
    // another, which has no room of its own for a window.
    let named = rule.display.as_deref().and_then(|name| {
        state
            .displays
            .iter()
            .position(|display| display.name == name && display.mirror_of.is_none())
            .and_then(|position| outputs.get(position).copied())
    });
    if let Some(output) = named {
        let rectangle = state.windows[index].rectangle;
        if !output.rectangle.contains(rectangle_middle(rectangle)) {
            state.windows[index].rectangle =
                centered_in_work_area(output, rectangle.width, rectangle.height);
        }
    }
    let desktop = window_desktop(state, window);
    if rule.placement != RulePlacement::Usual
        && desktop_arrangement(state, desktop) != DesktopArrangement::Free
    {
        update_generation_state(state, |generation| {
            generation.floating.insert(window);
        });
    }
    if let Some(slot) = rule.placement.slot() {
        let middle = rectangle_middle(state.windows[index].rectangle);
        let output = outputs
            .iter()
            .copied()
            .find(|output| output.rectangle.contains(middle))
            .or_else(|| outputs.first().copied());
        if let Some(output) = output {
            place_window_in_slot(state, window, work_area(output), slot);
        }
    }
    if rule.keep_above {
        update_generation_state(state, |generation| {
            if let Some(membership) = generation.desktops.windows.get_mut(&window) {
                membership.keep_above = true;
            }
        });
        settle_reference_window_stacking(state);
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum WindowRulesRequest {
    Query {
        service: String,
        version: u32,
    },
    Set {
        service: String,
        version: u32,
        rules: Vec<WindowRule>,
    },
}

#[derive(Debug, Serialize)]
struct RuleProgram {
    program: PinnedProgram,
    name: Option<String>,
    open: bool,
}

#[derive(Debug, Serialize)]
struct RuleDisplay {
    name: String,
    /// The connector part of the name, which is what a person can find on
    /// the machine: `DP-1` for `card0-DP-1`.
    connector: String,
    primary: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum WindowRulesReply {
    WindowRules {
        version: u32,
        rules: Vec<WindowRule>,
        maximum: u32,
        programs: Vec<RuleProgram>,
        displays: Vec<RuleDisplay>,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

fn window_rules_reply(request: u64, reply: &WindowRulesReply) -> DesktopAction {
    json_service_reply(request, reply)
}

fn window_rules_unavailable(request: u64, reason: &str) -> DesktopAction {
    window_rules_reply(
        request,
        &WindowRulesReply::Unavailable {
            version: WINDOW_RULES_SERVICE_VERSION,
            reason: reason.to_owned(),
        },
    )
}

fn window_rules_standing(state: &DesktopState) -> WindowRulesReply {
    let rules = persistent_state(state).window_rules.clone();
    let mut programs: Vec<RuleProgram> = Vec::new();
    let mut offer = |program: PinnedProgram, open: bool| {
        if let Some(held) = programs.iter_mut().find(|held| held.program == program) {
            held.open |= open;
            return;
        }
        let label = pinned_program_look(&program).label;
        programs.push(RuleProgram {
            name: (&*label != UNNAMED_WINDOW_LABEL).then(|| label.to_string()),
            program,
            open,
        });
    };
    for window in &state.windows {
        if window.parent.is_none() && window.mapped {
            if let Some(program) = window_program(window) {
                offer(program, true);
            }
        }
    }
    for rule in &rules {
        offer(rule.program.clone(), false);
    }
    let displays = state
        .displays
        .iter()
        .filter(|display| display.mirror_of.is_none())
        .map(|display| RuleDisplay {
            connector: display
                .name
                .split_once('-')
                .filter(|(card, _)| card.starts_with("card"))
                .map_or(display.name.as_str(), |(_, connector)| connector)
                .to_owned(),
            name: display.name.clone(),
            primary: display.primary,
        })
        .collect();
    WindowRulesReply::WindowRules {
        version: WINDOW_RULES_SERVICE_VERSION,
        rules,
        maximum: MAX_WINDOW_RULES as u32,
        programs,
        displays,
    }
}

/// Handles Settings' Window Rules service (authenticated Settings launches only).
/// Persists the new list for future windows and replies with the list as kept.
pub(super) fn handle_window_rules_service_request(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<WindowRulesRequest>(body) else {
        return window_rules_unavailable(
            request,
            "Settings sent a request this desktop does not understand. Close and reopen \
             Settings, then try again.",
        );
    };
    let (WindowRulesRequest::Query { service, version }
    | WindowRulesRequest::Set {
        service, version, ..
    }) = &call;
    if descriptor || service != WINDOW_RULES_SERVICE || *version != WINDOW_RULES_SERVICE_VERSION {
        return window_rules_unavailable(
            request,
            "Settings and this desktop do not agree about window rules. Close and reopen \
             Settings, then try again.",
        );
    }
    if let WindowRulesRequest::Set { rules, .. } = call {
        if let Some(reason) = window_rules_refusal(&rules) {
            return window_rules_unavailable(request, &reason);
        }
        let mut kept = persistent_state(state).as_ref().clone();
        kept.window_rules = rules;
        if serde_json::to_vec(&kept).map_or(true, |encoded| {
            encoded.len() > seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES
        }) {
            return window_rules_unavailable(
                request,
                "Your desktop settings have no room for these rules. Remove some, then try again.",
            );
        }
        update_persistent_state(state, |persistent| {
            persistent.window_rules = kept.window_rules
        });
    }
    window_rules_reply(request, &window_rules_standing(state))
}

pub(super) const WINDOW_RULE_LABEL: &str = "Always open this program like this";

pub(super) fn window_rule_offered(state: &DesktopState, window: u64) -> bool {
    state.windows.iter().any(|entry| {
        entry.id == window && entry.parent.is_none() && window_program(entry).is_some()
    }) && !is_dropdown_window(state, window)
        && reference_window_settings(state, window).is_some()
}

pub(super) fn window_rule_for(state: &DesktopState, window: u64) -> Option<WindowRule> {
    let program = state
        .windows
        .iter()
        .find(|entry| entry.id == window)
        .and_then(window_program)?;
    persistent_state(state)
        .window_rules
        .iter()
        .find(|rule| rule.program == program)
        .cloned()
}

/// The rule one window, as it stands now, is an example of: its desktop, its
/// display while there is more than one, where on its screen it stands, and
/// whether it is kept above the others.
fn rule_by_example(state: &DesktopState, window: u64) -> Option<WindowRule> {
    let entry = state.windows.iter().find(|entry| entry.id == window)?;
    let program = window_program(entry)?;
    let generation = generation_state(state);
    let membership = generation.desktops.windows.get(&window).copied()?;
    // A scratchpad window wears the layer above for the scratchpad's sake;
    // what it had of its own is kept beside it.
    let keep_above = generation
        .scratchpad
        .windows
        .iter()
        .find(|held| held.window == window)
        .map_or(membership.keep_above, |held| held.keep_above);
    let displays = state
        .displays
        .iter()
        .filter(|display| display.mirror_of.is_none())
        .count();
    let display = (displays > 1)
        .then(|| generation.display_desktops.windows.get(&window).cloned())
        .flatten();
    let placement = if entry.presentation.maximized {
        RulePlacement::Maximized
    } else if generation.floating.contains(&window) {
        RulePlacement::Floating
    } else {
        window_arrangement_of(state, window, entry.rectangle)
            .and_then(|(_, slot)| {
                [
                    RulePlacement::Maximized,
                    RulePlacement::Left,
                    RulePlacement::Right,
                    RulePlacement::TopLeft,
                    RulePlacement::TopRight,
                    RulePlacement::BottomLeft,
                    RulePlacement::BottomRight,
                ]
                .into_iter()
                .find(|placement| placement.slot() == Some(slot))
            })
            .unwrap_or_default()
    };
    let rule = WindowRule {
        program,
        desktop: (!membership.all_desktops).then_some(membership.desktop + 1),
        display,
        placement,
        keep_above,
    };
    rule.changes_something().then_some(rule)
}

/// Makes `window` the example its program's windows open like, or forgets
/// the rule its program has. Windows already open stay where they are.
pub(super) fn toggle_window_rule(state: &mut DesktopState, window: u64) -> DesktopAction {
    if generation_state(state).locked() || !window_rule_offered(state, window) {
        return DesktopAction::None;
    }
    let mut rules = persistent_state(state).window_rules.clone();
    match window_rule_for(state, window) {
        Some(existing) => rules.retain(|rule| *rule != existing),
        None => {
            let Some(rule) = rule_by_example(state, window) else {
                return DesktopAction::None;
            };
            rules.push(rule);
        }
    }
    if window_rules_refusal(&rules).is_some() {
        return DesktopAction::None;
    }
    update_persistent_state(state, |persistent| persistent.window_rules = rules);
    DesktopAction::None
}

//! Startup arrangements: snapshots of windows/groups/desktops (program, desktop, multi-monitor
//! display, work-area rect, placement, keep_above, tab order) launched sequentially once per
//! session after unlock and placed once on first map after window rules.
//! Apps on SeedDesk's window shell may attach opaque bounded state via startup_state, which the
//! desktop stores unread and returns only to that window's startup launch.
use super::*;
use std::collections::VecDeque;

pub(super) const STARTUP_STATE_SERVICE: &str = "startup_state";
const STARTUP_STATE_SERVICE_VERSION: u32 = 1;
/// The desktop service Settings' Startup Applications page speaks to list
/// and remove saved arrangements, or start one now.
pub(super) const STARTUP_ARRANGEMENTS_SERVICE: &str = "startup_arrangements";
const STARTUP_ARRANGEMENTS_SERVICE_VERSION: u32 = 1;
/// How many windows all arrangements together start: more than anyone keeps
/// open, and a bound that keeps the saved desktop within its size limit.
pub(super) const MAX_STARTUP_WINDOWS: usize = 32;
/// The most data one program keeps with one saved window, as compact JSON.
/// It says which tab was open or which folder was shown, never a document.
pub(super) const MAX_WINDOW_STATE_BYTES: usize = 4096;
/// The most levels of arrays or objects one program's saved window data may
/// nest, staying well under JSON's wire decoding depth limit.
pub(super) const MAX_WINDOW_STATE_DEPTH: usize = 32;
/// The most program data all saved windows keep together, so arrangements
/// never crowd the person's other settings out of the saved desktop.
pub(super) const MAX_STARTUP_STATE_BYTES: usize = 16 * 1024;
/// The service-context key a startup launch carries its saved window's
/// identity under, so the program it starts can ask for that window's data.
const STARTUP_WINDOW_CONTEXT: &str = "startup_window";
const MAX_STATE_WATCHES: usize = 256;
const MAX_PENDING_CAPTURES: usize = 64;
/// How many wake-ups a saved window waits for its program to become known
/// at the start of a session — the catalogs are read while it begins — before
/// it is given up for this session.
const MAX_LAUNCH_WAITS: u16 = 120;
/// How long the desktop waits between two startup launches, and for a
/// program that is not known yet.
const STARTUP_LAUNCH_INTERVAL_MICROS: u64 = 250_000;

pub(super) const START_WINDOW_LABEL: &str = "Always automatically start like this";
pub(super) const START_GROUP_LABEL: &str = "Always automatically start this group like this";
pub(super) const START_DESKTOP_LABEL: &str = "Always automatically start this desktop like this";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StartupWindow {
    /// What names this saved window, unique among all arrangements.
    pub(super) id: u32,
    pub(super) program: PinnedProgram,
    /// The desktop it opens on, counted from 1 as the person counts them.
    pub(super) desktop: u8,
    /// The display it opens on, by the broker's stable display name, while
    /// more than one was connected when it was saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) display: Option<String>,
    /// The box it filled, measured from the top left of its display's work
    /// area.
    pub(super) area: Rect,
    #[serde(default, skip_serializing_if = "RulePlacement::is_usual")]
    pub(super) placement: RulePlacement,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) keep_above: bool,
    /// The tab group it was a tab of, numbered within its arrangement; the
    /// order of the arrangement's windows is the order of the tabs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) group: Option<u8>,
    /// Whether it was its group's tab in front.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) front: bool,
    /// The program's own data, which only that program reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) state: Option<serde_json::Value>,
}

/// One arrangement: a window, a tab group, or a whole desktop.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StartupArrangement {
    pub(super) id: u32,
    /// The desktop this arrangement is the whole of, counted from 1; none for
    /// one window or one group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) desktop: Option<u8>,
    /// Its windows, from the bottom of the stack to the top.
    pub(super) windows: Vec<StartupWindow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct StateWatch {
    owner: DesktopApplicationInstance,
    /// The public handle the shell exports its window under.
    window: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PendingCapture {
    owner: DesktopApplicationInstance,
    saved: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PendingStart {
    saved: u32,
    waits: u16,
}

/// What this session knows about startup arrangements. It is generation
/// state: a reload carries it, so each session starts its windows once.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct ArrangementSession {
    pending: VecDeque<PendingStart>,
    /// This session's startup launches, by launch context, until a window of
    /// theirs maps.
    launches: BTreeMap<u64, u32>,
    /// Live windows that stand for a saved window: started from it, or the
    /// window it was saved from.
    windows: BTreeMap<u64, u32>,
    /// Windows started from a saved window that are still to be put in
    /// place when they first map.
    unplaced: BTreeSet<u64>,
    watches: BTreeMap<u64, StateWatch>,
    captures: BTreeMap<u64, PendingCapture>,
    next_capture: u64,
}

fn session(state: &DesktopState) -> Option<ArrangementSession> {
    generation_state(state).startup.clone()
}

fn update_session(state: &mut DesktopState, change: impl FnOnce(&mut ArrangementSession)) {
    update_generation_state(state, |generation| {
        change(
            generation
                .startup
                .get_or_insert_with(ArrangementSession::default),
        );
    });
}

fn arrangements(state: &DesktopState) -> Vec<StartupArrangement> {
    persistent_state(state).startup_arrangements.clone()
}

fn saved_window(state: &DesktopState, saved: u32) -> Option<StartupWindow> {
    persistent_state(state)
        .startup_arrangements
        .iter()
        .flat_map(|arrangement| &arrangement.windows)
        .find(|window| window.id == saved)
        .cloned()
}

fn state_bytes(value: &serde_json::Value) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |encoded| encoded.len())
}

fn state_depth(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::Array(items) => 1 + items.iter().map(state_depth).max().unwrap_or(0),
        serde_json::Value::Object(entries) => {
            1 + entries.values().map(state_depth).max().unwrap_or(0)
        }
        _ => 0,
    }
}

/// Why `arrangements` cannot be kept, or nothing when they can.
fn arrangements_refusal(arrangements: &[StartupArrangement]) -> Option<&'static str> {
    let windows = arrangements
        .iter()
        .map(|arrangement| arrangement.windows.len())
        .sum::<usize>();
    if windows > MAX_STARTUP_WINDOWS {
        return Some("too many windows");
    }
    let mut arrangement_ids = BTreeSet::new();
    let mut window_ids = BTreeSet::new();
    let mut desktops = BTreeSet::new();
    let mut state_total = 0_usize;
    for arrangement in arrangements {
        if !arrangement_ids.insert(arrangement.id) || arrangement.windows.is_empty() {
            return Some("arrangements are malformed");
        }
        if let Some(desktop) = arrangement.desktop {
            if desktop == 0 || usize::from(desktop) > VIRTUAL_DESKTOP_COUNT {
                return Some("an arrangement names no desktop");
            }
            if !desktops.insert(desktop) {
                return Some("a desktop has two arrangements");
            }
        }
        for window in &arrangement.windows {
            if !window_ids.insert(window.id)
                || window.desktop == 0
                || usize::from(window.desktop) > VIRTUAL_DESKTOP_COUNT
                || arrangement
                    .desktop
                    .is_some_and(|desktop| desktop != window.desktop)
                || window.area.width <= 0
                || window.area.height <= 0
                || window.display.as_deref().is_some_and(|display| {
                    display.trim().is_empty()
                        || display.len() > 64
                        || display.chars().any(char::is_control)
                })
            {
                return Some("a saved window is malformed");
            }
            let (PinnedProgram::Declared(program) | PinnedProgram::Own(program)) = &window.program;
            if program.trim().is_empty()
                || program.len() > 255
                || program.chars().any(char::is_control)
            {
                return Some("a saved window names no program");
            }
            if let Some(value) = &window.state {
                let bytes = state_bytes(value);
                if bytes > MAX_WINDOW_STATE_BYTES {
                    return Some("a program keeps too much data");
                }
                state_total = state_total.saturating_add(bytes);
            }
        }
        // A group's tabs are on one desktop and one of them is in front.
        let groups = arrangement
            .windows
            .iter()
            .filter_map(|window| window.group)
            .collect::<BTreeSet<_>>();
        for group in groups {
            let members = arrangement
                .windows
                .iter()
                .filter(|window| window.group == Some(group))
                .collect::<Vec<_>>();
            if members.len() < 2
                || members.len() > MAX_TABS
                || members.iter().filter(|window| window.front).count() != 1
                || members
                    .iter()
                    .any(|window| window.desktop != members[0].desktop)
            {
                return Some("a saved tab group is malformed");
            }
        }
        if arrangement
            .windows
            .iter()
            .any(|window| window.group.is_none() && window.front)
        {
            return Some("a saved window is malformed");
        }
    }
    (state_total > MAX_STARTUP_STATE_BYTES).then_some("programs keep too much data")
}

pub(super) fn valid_startup_arrangements(arrangements: &[StartupArrangement]) -> bool {
    arrangements_refusal(arrangements).is_none()
}

fn keep_arrangements(state: &mut DesktopState, arrangements: Vec<StartupArrangement>) -> bool {
    let repositories = persistent_state(state).startup_data_repositories.clone();
    keep_arrangements_with_repositories(state, arrangements, repositories)
}

/// Keeps `arrangements` together with `repositories` (pruning entries whose id
/// no longer has any saved window with data) if everything stays within bounds
/// and the saved desktop still fits; reports whether it did.
fn keep_arrangements_with_repositories(
    state: &mut DesktopState,
    arrangements: Vec<StartupArrangement>,
    mut repositories: BTreeMap<String, String>,
) -> bool {
    if arrangements_refusal(&arrangements).is_some() {
        return false;
    }
    let with_data = startup_data_app_ids(&arrangements);
    repositories.retain(|id, _| with_data.contains(id.as_str()));
    let mut kept = owned_persistent_state(state);
    kept.startup_arrangements = arrangements;
    kept.startup_data_repositories = repositories;
    if !valid_choice_repositories(&kept) || !persistent_state_fits(&kept) {
        return false;
    }
    update_persistent_state(state, |persistent| {
        persistent.startup_arrangements = kept.startup_arrangements;
        persistent.startup_data_repositories = kept.startup_data_repositories;
    });
    true
}

fn forget_unsaved(state: &mut DesktopState) {
    let saved = arrangements(state)
        .iter()
        .flat_map(|arrangement| arrangement.windows.iter().map(|window| window.id))
        .collect::<BTreeSet<_>>();
    let Some(current) = session(state) else {
        return;
    };
    if current.windows.values().all(|id| saved.contains(id))
        && current
            .captures
            .values()
            .all(|capture| saved.contains(&capture.saved))
        && current
            .pending
            .iter()
            .all(|start| saved.contains(&start.saved))
    {
        return;
    }
    update_session(state, |session| {
        session.windows.retain(|_, id| saved.contains(id));
        session
            .captures
            .retain(|_, capture| saved.contains(&capture.saved));
        session.pending.retain(|start| saved.contains(&start.saved));
    });
}

/// Skip startup when taking over from an older generation without arrangement state.
pub(super) fn begin_startup_session(state: &mut DesktopState, session_begins: bool) {
    if session_begins {
        let pending = arrangements(state)
            .iter()
            .flat_map(|arrangement| &arrangement.windows)
            .map(|window| PendingStart {
                saved: window.id,
                waits: 0,
            })
            .collect();
        update_generation_state(state, |generation| {
            generation.startup = Some(ArrangementSession {
                pending,
                ..ArrangementSession::default()
            });
        });
    } else if session(state).is_none() {
        update_session(state, |_| {});
    }
}

pub(super) fn schedule_startup(state: &mut DesktopState) {
    if session(state).is_some_and(|session| !session.pending.is_empty())
        && !generation_state(state).locked()
    {
        request_wake(state, STARTUP_LAUNCH_INTERVAL_MICROS);
    }
}

/// The output a saved window opens on: its display while that is connected
/// and shows a picture of its own, else the primary one.
fn output_for(state: &DesktopState, display: Option<&str>) -> Option<ShellOutput> {
    let outputs = shell_outputs(state);
    display
        .and_then(|name| {
            state
                .displays
                .iter()
                .position(|display| display.name == name && display.mirror_of.is_none())
        })
        .or_else(|| primary_display(state))
        .and_then(|index| outputs.get(index).copied())
        .or_else(|| outputs.first().copied())
}

fn laid_on(area: Rect, work: Rect) -> Rect {
    let width = area.width.clamp(1, work.width.max(1));
    let height = area.height.clamp(1, work.height.max(1));
    Rect {
        x: work.x + area.x.clamp(0, (work.width - width).max(0)),
        y: work.y + area.y.clamp(0, (work.height - height).max(0)),
        width,
        height,
    }
}

/// Starts the next saved window waiting this session, one per wake-up.
pub(super) fn drive_startup(state: &mut DesktopState) -> DesktopAction {
    if generation_state(state).locked() {
        return DesktopAction::None;
    }
    let Some(next) = session(state).and_then(|session| session.pending.front().copied()) else {
        return DesktopAction::None;
    };
    update_session(state, |session| {
        session.pending.pop_front();
    });
    let Some(saved) = saved_window(state, next.saved) else {
        return DesktopAction::None;
    };
    let action = startup_launch(state, &saved);
    if matches!(action, DesktopAction::None) {
        // The program may not be known yet while the session begins and the
        // catalogs are read; it waits at the back of the queue for a while.
        if next.waits < MAX_LAUNCH_WAITS {
            update_session(state, |session| {
                session.pending.push_back(PendingStart {
                    saved: next.saved,
                    waits: next.waits + 1,
                });
            });
        }
    }
    action
}

fn startup_launch(state: &mut DesktopState, saved: &StartupWindow) -> DesktopAction {
    let Some(output) = output_for(state, saved.display.as_deref()) else {
        return DesktopAction::None;
    };
    let mut action = launch_pinned_program(state, &saved.program, output);
    if let DesktopAction::LaunchApplication {
        rectangle,
        service_context,
        ..
    } = &mut action
    {
        *rectangle = laid_on(saved.area, work_area(output));
        service_context.insert(STARTUP_WINDOW_CONTEXT.to_owned(), saved.id.to_string());
    }
    action
}

pub(super) fn startup_launch_registered(
    state: &mut DesktopState,
    service_context: &BTreeMap<String, String>,
    context: u64,
) {
    let Some(saved) = service_context
        .get(STARTUP_WINDOW_CONTEXT)
        .and_then(|id| id.parse::<u32>().ok())
    else {
        return;
    };
    if context == 0 || saved_window(state, saved).is_none() {
        return;
    }
    update_session(state, |session| {
        if session.launches.len() < MAX_STARTUP_WINDOWS * 2 {
            session.launches.insert(context, saved);
        }
    });
}

/// Must run after window rules in migration so saved placement overrides rules; no-op while locked.
pub(super) fn settle_startup_arrangements(state: &mut DesktopState) {
    let Some(current) = session(state) else {
        return;
    };
    let live = state
        .windows
        .iter()
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    let mut next = current.clone();
    next.windows.retain(|window, _| live.contains(window));
    next.unplaced.retain(|window| live.contains(window));
    if !generation_state(state).locked() {
        for window in &state.windows {
            if window.parent.is_some() || next.windows.contains_key(&window.id) {
                continue;
            }
            if let Some(saved) = next.launches.remove(&window.launch_context) {
                next.windows.insert(window.id, saved);
                next.unplaced.insert(window.id);
            }
        }
    }
    let arriving = if generation_state(state).locked() {
        Vec::new()
    } else {
        next.unplaced
            .iter()
            .copied()
            .filter(|window| {
                state
                    .windows
                    .iter()
                    .any(|entry| entry.id == *window && entry.mapped)
            })
            .collect::<Vec<_>>()
    };
    for window in &arriving {
        next.unplaced.remove(window);
    }
    if next != current {
        update_generation_state(state, |generation| generation.startup = Some(next.clone()));
    }
    let mut regroup = BTreeSet::new();
    for window in arriving {
        let Some(saved) = next
            .windows
            .get(&window)
            .and_then(|saved| saved_window(state, *saved))
        else {
            continue;
        };
        place_started_window(state, window, &saved);
        if let Some(arrangement) = arrangement_of(state, saved.id) {
            regroup.insert(arrangement);
        }
    }
    for arrangement in regroup {
        regroup_arrangement(state, arrangement);
    }
}

fn arrangement_of(state: &DesktopState, saved: u32) -> Option<u32> {
    persistent_state(state)
        .startup_arrangements
        .iter()
        .find(|arrangement| arrangement.windows.iter().any(|window| window.id == saved))
        .map(|arrangement| arrangement.id)
}

fn place_started_window(state: &mut DesktopState, window: u64, saved: &StartupWindow) {
    apply_window_rule(
        state,
        window,
        &WindowRule {
            program: saved.program.clone(),
            desktop: Some(saved.desktop),
            display: saved.display.clone(),
            placement: saved.placement,
            keep_above: saved.keep_above,
        },
    );
    // A window that stood free stands on exactly the box it filled; one in a
    // snap slot or maximized was put there by the rule above.
    if saved.placement.slot().is_none() {
        let middle = state
            .windows
            .iter()
            .find(|entry| entry.id == window)
            .map(|entry| rectangle_middle(entry.rectangle));
        let output = saved
            .display
            .as_deref()
            .and_then(|name| {
                state
                    .displays
                    .iter()
                    .position(|display| display.name == name && display.mirror_of.is_none())
            })
            .and_then(|index| shell_outputs(state).get(index).copied())
            .or_else(|| {
                middle.and_then(|middle| {
                    shell_outputs(state)
                        .into_iter()
                        .find(|output| output.rectangle.contains(middle))
                })
            })
            .or_else(|| output_for(state, None));
        if let (Some(output), Some(entry)) = (
            output,
            state.windows.iter_mut().find(|entry| entry.id == window),
        ) {
            entry.rectangle = laid_on(saved.area, work_area(output));
        }
    }
}

fn regroup_arrangement(state: &mut DesktopState, arrangement: u32) {
    let Some(saved) = persistent_state(state)
        .startup_arrangements
        .iter()
        .find(|candidate| candidate.id == arrangement)
        .cloned()
    else {
        return;
    };
    let standing = session(state)
        .map(|session| session.windows.clone())
        .unwrap_or_default();
    let unplaced = session(state)
        .map(|session| session.unplaced.clone())
        .unwrap_or_default();
    let groups = saved
        .windows
        .iter()
        .filter_map(|window| window.group)
        .collect::<BTreeSet<_>>();
    for group in groups {
        let members = saved
            .windows
            .iter()
            .filter(|window| window.group == Some(group))
            .filter_map(|window| {
                standing
                    .iter()
                    .find(|(live, id)| **id == window.id && !unplaced.contains(live))
                    .map(|(live, _)| (*live, window.front))
            })
            .collect::<Vec<_>>();
        if members.len() < 2 {
            continue;
        }
        let host = members[0].0;
        for (member, _) in &members[1..] {
            if tab_group_of(state, *member).is_none() {
                join_tab_group(state, *member, host);
            }
        }
        let Some(group_now) = tab_group_of(state, host) else {
            continue;
        };
        let order = members.iter().map(|(live, _)| *live).collect::<Vec<_>>();
        if order.iter().all(|live| group_now.windows.contains(live)) {
            let mut windows = order.clone();
            windows.extend(
                group_now
                    .windows
                    .iter()
                    .copied()
                    .filter(|live| !order.contains(live)),
            );
            update_generation_state(state, |generation| {
                if let Some(group) = generation
                    .tab_groups
                    .iter_mut()
                    .find(|group| group.windows.contains(&host))
                {
                    group.windows = windows;
                }
            });
        }
        if let Some((front, _)) = members.iter().find(|(_, front)| *front) {
            bring_tab_forward(state, *front);
        }
    }
}

/// Whether one window can be saved to start again: a mapped top-level window
/// of a program this desktop knows how to start, other than the drop-down
/// terminal and the camera inset.
fn startable(state: &DesktopState, window: u64) -> bool {
    state.windows.iter().any(|entry| {
        entry.id == window
            && entry.mapped
            && entry.parent.is_none()
            && window_program(entry)
                .is_some_and(|program| pinned_program_look(&program).launch.is_some())
    }) && !is_dropdown_window(state, window)
        && !is_camera_inset(state, window)
        && reference_window_settings(state, window).is_some()
}

pub(super) fn startup_window_offered(state: &DesktopState, window: u64) -> bool {
    !generation_state(state).locked()
        && (startup_window_checked(state, window) || startable(state, window))
}

pub(super) fn startup_window_checked(state: &DesktopState, window: u64) -> bool {
    session(state)
        .and_then(|session| session.windows.get(&window).copied())
        .is_some_and(|saved| saved_window(state, saved).is_some())
}

pub(super) fn startup_window_label(state: &DesktopState, window: u64) -> &'static str {
    if tab_group_of(state, window).is_some() {
        START_GROUP_LABEL
    } else {
        START_WINDOW_LABEL
    }
}

fn acted_on(state: &DesktopState, window: u64) -> Vec<u64> {
    tab_group_of(state, window).map_or_else(|| vec![window], |group| group.windows)
}

fn next_ids(arrangements: &[StartupArrangement]) -> (u32, u32) {
    let arrangement = arrangements
        .iter()
        .map(|arrangement| arrangement.id)
        .max()
        .map_or(1, |id| id.saturating_add(1));
    let window = arrangements
        .iter()
        .flat_map(|arrangement| arrangement.windows.iter().map(|window| window.id))
        .max()
        .map_or(1, |id| id.saturating_add(1));
    (arrangement, window)
}

fn saved_by_example(state: &DesktopState, window: u64, id: u32) -> Option<StartupWindow> {
    let entry = state.windows.iter().find(|entry| entry.id == window)?;
    let program = window_program(entry)?;
    let generation = generation_state(state);
    let membership = generation.desktops.windows.get(&window).copied()?;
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
    let middle = rectangle_middle(entry.rectangle);
    let work = shell_outputs(state)
        .into_iter()
        .find(|output| output.rectangle.contains(middle))
        .or_else(|| output_for(state, None))
        .map(work_area)?;
    Some(StartupWindow {
        id,
        program,
        desktop: membership.desktop.saturating_add(1),
        display,
        area: Rect {
            x: entry.rectangle.x - work.x,
            y: entry.rectangle.y - work.y,
            width: entry.rectangle.width.max(1),
            height: entry.rectangle.height.max(1),
        },
        placement,
        keep_above,
        group: None,
        front: false,
        state: None,
    })
}

/// Snapshot windows into a new arrangement (detaching them from any prior arrangement and numbering
/// tab groups locally); returns paired saved and live windows.
fn save_by_example(
    state: &mut DesktopState,
    windows: &[u64],
    desktop: Option<u8>,
) -> Option<Vec<(u64, u32)>> {
    let mut kept = arrangements(state);
    let standing = session(state)
        .map(|session| session.windows.clone())
        .unwrap_or_default();
    // A window is started by one arrangement: whatever held these windows
    // lets go of them.
    let taken = windows
        .iter()
        .filter_map(|window| standing.get(window).copied())
        .collect::<BTreeSet<_>>();
    let_go(&mut kept, &taken);
    if let Some(desktop) = desktop {
        kept.retain(|arrangement| arrangement.desktop != Some(desktop));
    }
    let (arrangement_id, mut window_id) = next_ids(&kept);
    let mut saved = Vec::new();
    let mut pairs = Vec::new();
    let mut groups: Vec<TabGroup> = Vec::new();
    for window in windows {
        let Some(mut example) = saved_by_example(state, *window, window_id) else {
            continue;
        };
        if let Some(group) = tab_group_of(state, *window) {
            let members = group
                .windows
                .iter()
                .filter(|member| windows.contains(member))
                .count();
            if members >= 2 {
                let number = groups
                    .iter()
                    .position(|known| known.windows == group.windows)
                    .unwrap_or_else(|| {
                        groups.push(group.clone());
                        groups.len() - 1
                    });
                example.group = u8::try_from(number).ok();
                example.front = group.front == *window;
            }
        }
        pairs.push((*window, window_id));
        saved.push(example);
        window_id = window_id.saturating_add(1);
    }
    if saved.is_empty() {
        return None;
    }
    let mut arrangement = StartupArrangement {
        id: arrangement_id,
        desktop,
        windows: saved,
    };
    dissolve_broken_groups(&mut arrangement);
    kept.push(arrangement);
    if !keep_arrangements(state, kept) {
        return None;
    }
    update_session(state, |session| {
        for (live, id) in &pairs {
            session.windows.insert(*live, *id);
        }
    });
    forget_unsaved(state);
    Some(pairs)
}

/// Takes the group from saved windows whose group lost its other tabs or
/// its front one, so what is kept is always a whole group or none.
fn dissolve_broken_groups(arrangement: &mut StartupArrangement) {
    let groups = arrangement
        .windows
        .iter()
        .filter_map(|window| window.group)
        .collect::<BTreeSet<_>>();
    for group in groups {
        let members = arrangement
            .windows
            .iter()
            .filter(|window| window.group == Some(group))
            .count();
        let fronts = arrangement
            .windows
            .iter()
            .filter(|window| window.group == Some(group) && window.front)
            .count();
        if members < 2 || fronts != 1 {
            for window in &mut arrangement.windows {
                if window.group == Some(group) {
                    if members >= 2 && fronts == 0 {
                        // The front tab went: the first remaining comes forward.
                        window.front = true;
                        break;
                    }
                    window.group = None;
                    window.front = false;
                }
            }
        }
    }
}

fn capture(state: &mut DesktopState, pairs: &[(u64, u32)]) -> DesktopAction {
    let mut events = Vec::new();
    for (live, saved) in pairs {
        let Some(entry) = state.windows.iter().find(|entry| entry.id == *live) else {
            continue;
        };
        let Some(owner) = entry.application_instance else {
            continue;
        };
        let watch = session(state).and_then(|session| {
            session
                .watches
                .iter()
                .find(|(_, watch)| {
                    watch.owner == owner && entry.external_parent_handles.contains(&watch.window)
                })
                .map(|(request, _)| *request)
        });
        let Some(request) = watch else {
            continue;
        };
        let mut token = 0;
        update_session(state, |session| {
            session.next_capture = session.next_capture.wrapping_add(1).max(1);
            token = session.next_capture;
            while session.captures.len() >= MAX_PENDING_CAPTURES {
                let oldest = *session
                    .captures
                    .keys()
                    .next()
                    .expect("captures are pending");
                session.captures.remove(&oldest);
            }
            session.captures.insert(
                token,
                PendingCapture {
                    owner,
                    saved: *saved,
                },
            );
        });
        events.push(DesktopAction::SendDesktopServiceEvent {
            request,
            body: serde_json::to_vec(&WatchEvent::Capture {
                version: STARTUP_STATE_SERVICE_VERSION,
                capture: token,
            })
            .expect("a capture event encodes"),
        });
    }
    desktop_actions(events)
}

fn let_go(arrangements: &mut Vec<StartupArrangement>, saved: &BTreeSet<u32>) {
    for arrangement in arrangements.iter_mut() {
        if arrangement
            .windows
            .iter()
            .any(|window| saved.contains(&window.id))
        {
            arrangement
                .windows
                .retain(|window| !saved.contains(&window.id));
            dissolve_broken_groups(arrangement);
        }
    }
    arrangements.retain(|arrangement| !arrangement.windows.is_empty());
}

/// Forgets the saved windows `windows` stand for, from whichever arrangement
/// holds them; the rest of that arrangement still starts.
fn forget_windows(state: &mut DesktopState, windows: &[u64]) {
    let standing = session(state)
        .map(|session| session.windows.clone())
        .unwrap_or_default();
    let forgotten = windows
        .iter()
        .filter_map(|window| standing.get(window).copied())
        .collect::<BTreeSet<_>>();
    let mut kept = arrangements(state);
    let_go(&mut kept, &forgotten);
    if keep_arrangements(state, kept) {
        forget_unsaved(state);
    }
}

pub(super) fn toggle_startup_window(state: &mut DesktopState, window: u64) -> DesktopAction {
    if !startup_window_offered(state, window) {
        return DesktopAction::None;
    }
    let windows = acted_on(state, window);
    if startup_window_checked(state, window) {
        forget_windows(state, &windows);
        return DesktopAction::None;
    }
    let windows = windows
        .into_iter()
        .filter(|member| startable(state, *member))
        .collect::<Vec<_>>();
    match save_by_example(state, &windows, None) {
        Some(pairs) => capture(state, &pairs),
        None => DesktopAction::None,
    }
}

/// Whether the menu of a bar button standing for several windows offers its
/// check row for `windows`, and whether it is ticked: it is while every one
/// of them that can be saved is already saved.
pub(super) fn startup_windows_row(state: &DesktopState, windows: &[u64]) -> Option<bool> {
    if generation_state(state).locked() {
        return None;
    }
    let offered = windows
        .iter()
        .copied()
        .filter(|window| startup_window_checked(state, *window) || startable(state, *window))
        .collect::<Vec<_>>();
    (!offered.is_empty()).then(|| {
        offered
            .iter()
            .all(|window| startup_window_checked(state, *window))
    })
}

pub(super) fn toggle_startup_windows(state: &mut DesktopState, windows: &[u64]) -> DesktopAction {
    let Some(checked) = startup_windows_row(state, windows) else {
        return DesktopAction::None;
    };
    if checked {
        forget_windows(state, windows);
        return DesktopAction::None;
    }
    let windows = windows
        .iter()
        .copied()
        .filter(|window| startable(state, *window))
        .collect::<Vec<_>>();
    match save_by_example(state, &windows, None) {
        Some(pairs) => capture(state, &pairs),
        None => DesktopAction::None,
    }
}

fn desktop_windows(state: &DesktopState, desktop: usize) -> Vec<u64> {
    let generation = generation_state(state);
    state
        .windows
        .iter()
        .filter(|entry| {
            generation
                .desktops
                .windows
                .get(&entry.id)
                .is_some_and(|membership| {
                    usize::from(membership.desktop) == desktop && !membership.all_desktops
                })
                && !in_scratchpad(state, entry.id)
                && startable(state, entry.id)
        })
        .map(|entry| entry.id)
        .collect()
}

fn desktop_number(desktop: usize) -> Option<u8> {
    u8::try_from(desktop + 1).ok()
}

pub(super) fn startup_desktop_row(state: &DesktopState, desktop: usize) -> Option<bool> {
    if generation_state(state).locked() {
        return None;
    }
    let number = desktop_number(desktop)?;
    let checked = persistent_state(state)
        .startup_arrangements
        .iter()
        .any(|arrangement| arrangement.desktop == Some(number));
    (checked || !desktop_windows(state, desktop).is_empty()).then_some(checked)
}

pub(super) fn toggle_startup_desktop(state: &mut DesktopState, desktop: usize) -> DesktopAction {
    let Some(checked) = startup_desktop_row(state, desktop) else {
        return DesktopAction::None;
    };
    let Some(number) = desktop_number(desktop) else {
        return DesktopAction::None;
    };
    if checked {
        let mut kept = arrangements(state);
        kept.retain(|arrangement| arrangement.desktop != Some(number));
        if keep_arrangements(state, kept) {
            forget_unsaved(state);
        }
        return DesktopAction::None;
    }
    let windows = desktop_windows(state, desktop);
    match save_by_example(state, &windows, Some(number)) {
        Some(pairs) => capture(state, &pairs),
        None => DesktopAction::None,
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum StartupStateRequest {
    Restore {
        service: String,
        version: u32,
    },
    Watch {
        service: String,
        version: u32,
        window: String,
    },
    Store {
        service: String,
        version: u32,
        capture: u64,
        state: serde_json::Value,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum StartupStateReply {
    Restored {
        version: u32,
        state: Option<serde_json::Value>,
    },
    Stored {
        version: u32,
    },
    Unavailable {
        version: u32,
        reason: &'static str,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum WatchEvent {
    Watching { version: u32 },
    Capture { version: u32, capture: u64 },
}

fn startup_state_unavailable(request: u64, reason: &'static str) -> DesktopAction {
    json_service_reply(
        request,
        StartupStateReply::Unavailable {
            version: STARTUP_STATE_SERVICE_VERSION,
            reason,
        },
    )
}

fn usable_window_handle(handle: &str) -> bool {
    handle.len() <= seeddesk_core::desktop_protocol::MAX_WINDOW_PARENT_HANDLE_BYTES
        && (handle.starts_with("wayland:") || handle.starts_with("x11:"))
        && !handle.chars().any(char::is_control)
}

/// Handle a window shell's startup_state request; open to any app because access is scoped strictly
/// to the caller's authenticated launch.
pub(super) fn handle_startup_state_service(
    state: &mut DesktopState,
    request: u64,
    application_id: &str,
    owner: DesktopApplicationInstance,
    origin: &DesktopServiceOrigin,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<StartupStateRequest>(body) else {
        return startup_state_unavailable(request, "The request is not one this desktop knows.");
    };
    let (StartupStateRequest::Restore { service, version }
    | StartupStateRequest::Watch {
        service, version, ..
    }
    | StartupStateRequest::Store {
        service, version, ..
    }) = &call;
    if descriptor || service != STARTUP_STATE_SERVICE || *version != STARTUP_STATE_SERVICE_VERSION {
        return startup_state_unavailable(
            request,
            "This program and the desktop do not agree about saved windows.",
        );
    }
    match call {
        StartupStateRequest::Restore { .. } => {
            let repository = requesting_repository(application_id, origin);
            let persistent = persistent_state(state);
            let state = origin
                .service_context
                .get(STARTUP_WINDOW_CONTEXT)
                .and_then(|id| id.parse::<u32>().ok())
                .and_then(|saved| saved_window(state, saved))
                .filter(|saved| match &saved.program {
                    PinnedProgram::Declared(id) => counts_for(
                        &persistent.startup_data_repositories,
                        id,
                        repository.as_deref(),
                    ),
                    _ => true,
                })
                .and_then(|saved| saved.state);
            json_service_reply(
                request,
                StartupStateReply::Restored {
                    version: STARTUP_STATE_SERVICE_VERSION,
                    state,
                },
            )
        }
        StartupStateRequest::Watch { window, .. } => {
            if request == 0 || !usable_window_handle(&window) {
                return startup_state_unavailable(
                    request,
                    "The window is not one this desktop can name.",
                );
            }
            if session(state).is_some_and(|session| session.watches.len() >= MAX_STATE_WATCHES) {
                return startup_state_unavailable(request, "Too many windows are watching.");
            }
            update_session(state, |session| {
                session
                    .watches
                    .insert(request, StateWatch { owner, window });
            });
            DesktopAction::EstablishDesktopServiceSubscription {
                request,
                body: watching_body(),
            }
        }
        StartupStateRequest::Store {
            capture,
            state: value,
            ..
        } => {
            let Some(pending) = session(state)
                .and_then(|session| session.captures.get(&capture).cloned())
                .filter(|pending| pending.owner == owner)
            else {
                return startup_state_unavailable(request, "Nothing asked for this data.");
            };
            update_session(state, |session| {
                session.captures.remove(&capture);
            });
            if state_bytes(&value) > MAX_WINDOW_STATE_BYTES
                || state_depth(&value) > MAX_WINDOW_STATE_DEPTH
            {
                return startup_state_unavailable(request, "The data is too large to keep.");
            }
            let mut kept = arrangements(state);
            let Some(saved_program) = kept
                .iter()
                .flat_map(|arrangement| &arrangement.windows)
                .find(|window| window.id == pending.saved)
                .map(|window| window.program.clone())
            else {
                return startup_state_unavailable(request, "The window is no longer saved.");
            };
            let mut repositories = persistent_state(state).startup_data_repositories.clone();
            let storing = (!value.is_null()).then_some(value);
            if storing.is_some() {
                if let PinnedProgram::Declared(id) = &saved_program {
                    if id == application_id {
                        let repository = requesting_repository(application_id, origin);
                        if !counts_for(&repositories, id, repository.as_deref()) {
                            for window in kept
                                .iter_mut()
                                .flat_map(|arrangement| &mut arrangement.windows)
                            {
                                if window.id != pending.saved && window.program == saved_program {
                                    window.state = None;
                                }
                            }
                        }
                        set_repository(&mut repositories, id, repository);
                    }
                }
            }
            let saved = kept
                .iter_mut()
                .flat_map(|arrangement| &mut arrangement.windows)
                .find(|window| window.id == pending.saved)
                .expect("the saved window was found above");
            saved.state = storing;
            if !keep_arrangements_with_repositories(state, kept, repositories) {
                return startup_state_unavailable(
                    request,
                    "The saved windows have no room for this data.",
                );
            }
            json_service_reply(
                request,
                StartupStateReply::Stored {
                    version: STARTUP_STATE_SERVICE_VERSION,
                },
            )
        }
    }
}

fn watching_body() -> Vec<u8> {
    serde_json::to_vec(&WatchEvent::Watching {
        version: STARTUP_STATE_SERVICE_VERSION,
    })
    .expect("a watching event encodes")
}

pub(super) fn startup_watch_restored(state: &mut DesktopState, request: u64) -> DesktopAction {
    if session(state).is_some_and(|session| session.watches.contains_key(&request)) {
        DesktopAction::EstablishDesktopServiceSubscription {
            request,
            body: watching_body(),
        }
    } else {
        DesktopAction::None
    }
}

pub(super) fn startup_watch_closed(state: &mut DesktopState, request: u64) {
    if session(state).is_some_and(|session| session.watches.contains_key(&request)) {
        update_session(state, |session| {
            session.watches.remove(&request);
        });
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum ArrangementsRequest {
    Query {
        service: String,
        version: u32,
    },
    Remove {
        service: String,
        version: u32,
        arrangement: u32,
    },
    Start {
        service: String,
        version: u32,
        arrangement: u32,
    },
}

#[derive(Debug, Serialize)]
struct ListedArrangement {
    id: u32,
    /// The desktop it is the whole of, counted from 1.
    desktop: Option<u8>,
    /// What each of its windows' programs is called, bottom to top.
    programs: Vec<String>,
    /// How many of its windows were part of a tab group.
    tabs: usize,
}

#[derive(Debug, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum ArrangementsReply {
    Arrangements {
        version: u32,
        arrangements: Vec<ListedArrangement>,
        maximum: u32,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

fn arrangements_unavailable(request: u64, reason: &str) -> DesktopAction {
    json_service_reply(
        request,
        ArrangementsReply::Unavailable {
            version: STARTUP_ARRANGEMENTS_SERVICE_VERSION,
            reason: reason.to_owned(),
        },
    )
}

fn arrangements_standing(state: &DesktopState) -> ArrangementsReply {
    ArrangementsReply::Arrangements {
        version: STARTUP_ARRANGEMENTS_SERVICE_VERSION,
        arrangements: persistent_state(state)
            .startup_arrangements
            .iter()
            .map(|arrangement| ListedArrangement {
                id: arrangement.id,
                desktop: arrangement.desktop,
                programs: arrangement
                    .windows
                    .iter()
                    .map(|window| pinned_program_look(&window.program).label.to_string())
                    .collect(),
                tabs: arrangement
                    .windows
                    .iter()
                    .filter(|window| window.group.is_some())
                    .count(),
            })
            .collect(),
        maximum: MAX_STARTUP_WINDOWS as u32,
    }
}

/// Handle Settings' Startup Applications requests (routed only from authenticated Settings
/// launches); removing moves no window, and starting runs as a session start.
pub(super) fn handle_startup_arrangements_service(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<ArrangementsRequest>(body) else {
        return arrangements_unavailable(
            request,
            "Settings sent a request this desktop does not understand. Close and reopen \
             Settings, then try again.",
        );
    };
    let (ArrangementsRequest::Query { service, version }
    | ArrangementsRequest::Remove {
        service, version, ..
    }
    | ArrangementsRequest::Start {
        service, version, ..
    }) = &call;
    if descriptor
        || service != STARTUP_ARRANGEMENTS_SERVICE
        || *version != STARTUP_ARRANGEMENTS_SERVICE_VERSION
    {
        return arrangements_unavailable(
            request,
            "Settings and this desktop do not agree about windows that start automatically. \
             Close and reopen Settings, then try again.",
        );
    }
    let known = |state: &DesktopState, id: u32| {
        persistent_state(state)
            .startup_arrangements
            .iter()
            .find(|arrangement| arrangement.id == id)
            .cloned()
    };
    match call {
        ArrangementsRequest::Query { .. } => {}
        ArrangementsRequest::Remove { arrangement, .. } => {
            if known(state, arrangement).is_none() {
                return arrangements_unavailable(
                    request,
                    "That arrangement is no longer saved. Refresh the page.",
                );
            }
            let mut kept = arrangements(state);
            kept.retain(|candidate| candidate.id != arrangement);
            if keep_arrangements(state, kept) {
                forget_unsaved(state);
            }
        }
        ArrangementsRequest::Start { arrangement, .. } => {
            let Some(arrangement) = known(state, arrangement) else {
                return arrangements_unavailable(
                    request,
                    "That arrangement is no longer saved. Refresh the page.",
                );
            };
            update_session(state, |session| {
                for window in &arrangement.windows {
                    if !session.pending.iter().any(|start| start.saved == window.id) {
                        session.pending.push_back(PendingStart {
                            saved: window.id,
                            waits: 0,
                        });
                    }
                }
            });
        }
    }
    json_service_reply(request, arrangements_standing(state))
}

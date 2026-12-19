//! Drop-down terminal: first launch window becomes it and keeps shell/tabs hidden across all
//! desktops (keep_above, no title bar). Only the toggle key hides it (clicking away leaves it up);
//! height is stored as a work-area share and animations aim at the top screen edge
//! (dropdown_toward).
use super::*;

/// The key a launch carries in its service context when its first window is
/// to become the drop-down. The broker never interprets it.
const DROPDOWN_LAUNCH_CONTEXT: &str = "dropdown_terminal";
pub(super) const DROPDOWN_SHARE_SCALE: u32 = 10_000;
pub(super) const DEFAULT_DROPDOWN_SHARE: u32 = 4_000;
/// The smallest share a drag may leave it at: enough for a few lines.
const MIN_DROPDOWN_SHARE: u32 = 1_500;

/// What this generation keeps about the drop-down while it lives. A
/// generation written before it existed leaves it out, which is none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct DropdownTerminal {
    /// The launch whose first window becomes the drop-down, while that
    /// window is on its way.
    pub(super) launch: Option<u64>,
    pub(super) window: Option<u64>,
    /// The window the keyboard goes back to when the drop-down is put away:
    /// the one that held it when the key brought the drop-down to it.
    pub(super) return_focus: Option<u64>,
}

pub(super) fn dropdown_window(state: &DesktopState) -> Option<u64> {
    generation_state(state)
        .dropdown_terminal
        .window
        .filter(|window| {
            state
                .windows
                .iter()
                .any(|candidate| candidate.id == *window)
        })
}

/// Whether `window` is the drop-down. Its dialogs are not: they stand in its
/// place and are reached through it.
pub(super) fn is_dropdown_window(state: &DesktopState, window: u64) -> bool {
    generation_state(state).dropdown_terminal.window == Some(window)
}

fn dropdown_share(state: &DesktopState) -> u32 {
    persistent_state(state)
        .dropdown_terminal_height
        .unwrap_or(DEFAULT_DROPDOWN_SHARE)
        .clamp(MIN_DROPDOWN_SHARE, DROPDOWN_SHARE_SCALE)
}

pub(super) fn dropdown_rectangle(output: ShellOutput, share: u32) -> Rect {
    let area = work_area(output);
    let scale = i64::from(DROPDOWN_SHARE_SCALE);
    // To the nearest pixel, as the share was taken to the nearest step, so a
    // height kept and given back is the height that was left.
    let height = (i64::from(area.height) * i64::from(share) + scale / 2) / scale;
    Rect {
        height: i32::try_from(height)
            .unwrap_or(area.height)
            .clamp(1, area.height.max(1)),
        ..area
    }
}

/// The screen a window stands on: the one holding its middle.
fn output_of(state: &DesktopState, rectangle: Rect) -> Option<ShellOutput> {
    let middle = rectangle_middle(rectangle);
    shell_outputs(state)
        .into_iter()
        .find(|output| output.rectangle.contains(middle))
}

/// Shows the drop-down, gives it the keyboard, or puts it away, as its key
/// asks: away when it holds the keyboard, otherwise brought to the keyboard,
/// and started when there is none yet.
pub(super) fn toggle_dropdown_terminal(state: &mut DesktopState) -> DesktopAction {
    if generation_state(state).locked() {
        return DesktopAction::None;
    }
    if let Some(window) = dropdown_window(state) {
        let holds_keyboard =
            window_may_hold_focus(state, window) && focused_window_place(state) == Some(window);
        return if holds_keyboard {
            put_dropdown_away(state, window)
        } else {
            bring_dropdown_out(state, window)
        };
    }
    let starting = generation_state(state).dropdown_terminal.launch;
    if starting.is_some_and(|context| {
        generation_state(state)
            .launches
            .waiting
            .iter()
            .any(|waiting| waiting.context == context)
    }) {
        // Its frame is already standing where it will open.
        return DesktopAction::None;
    }
    start_dropdown(state)
}

fn start_dropdown(state: &mut DesktopState) -> DesktopAction {
    let applications = catalog_applications();
    let Some(application) = applications
        .iter()
        .find(|application| application.id == SEEDTERM_APPLICATION_ID)
    else {
        return DesktopAction::None;
    };
    let Some((_, output)) = pointer_or_first_output(state) else {
        return DesktopAction::None;
    };
    let mut action = launch_application(
        &application.id,
        dropdown_rectangle(output, dropdown_share(state)),
        LaunchSize::Desktop,
        BTreeMap::new(),
    );
    let DesktopAction::LaunchApplication {
        service_context, ..
    } = &mut action
    else {
        return DesktopAction::None;
    };
    // The broker requires a nonempty value, even for a presence-only tag.
    service_context.insert(DROPDOWN_LAUNCH_CONTEXT.to_owned(), "true".to_owned());
    let return_focus = state.focused_window;
    update_generation_state(state, |generation| {
        generation.dropdown_terminal = DropdownTerminal {
            launch: None,
            window: None,
            return_focus,
        };
    });
    action
}

/// Records the context a drop-down launch was given, once launches have
/// been given theirs ([`register_application_launches`]).
pub(super) fn dropdown_launch_registered(
    state: &mut DesktopState,
    service_context: &BTreeMap<String, String>,
    context: u64,
) {
    if service_context.contains_key(DROPDOWN_LAUNCH_CONTEXT) {
        update_generation_state(state, |generation| {
            generation.dropdown_terminal.launch = Some(context);
        });
    }
}

/// Claims the drop-down launch's first arriving window or clears a gone one. Runs after membership
/// and before arriving window placement so it lands across the screen top instead of ordinary
/// SeedTerm placement.
pub(super) fn settle_dropdown_terminal(state: &mut DesktopState) {
    let held = generation_state(state).dropdown_terminal.clone();
    let mut settled = held.clone();
    if settled
        .window
        .is_some_and(|window| !state.windows.iter().any(|candidate| candidate.id == window))
    {
        settled.window = None;
        settled.return_focus = None;
    }
    let mut claimed = None;
    if settled.window.is_none() {
        if let Some(context) = settled.launch {
            claimed = state
                .windows
                .iter()
                .find(|window| {
                    window.launch_context == context
                        && window.arrival == WindowArrival::Launched
                        && window.parent.is_none()
                })
                .map(|window| (window.id, window.rectangle));
        }
    }
    if let Some((window, _)) = claimed {
        settled.window = Some(window);
        settled.launch = None;
    }
    if settled != held {
        update_generation_state(state, |generation| {
            generation.dropdown_terminal = settled;
            if let Some((window, _)) = claimed {
                // Its place is this module's to decide, not an ordinary
                // arrival's.
                generation.placed_windows.insert(window);
                if let Some(membership) = generation.desktops.windows.get_mut(&window) {
                    membership.keep_above = true;
                    membership.all_desktops = true;
                }
            }
        });
    }
    if let Some((window, rectangle)) = claimed {
        let share = dropdown_share(state);
        let placed = output_of(state, rectangle)
            .or_else(|| pointer_or_first_output(state).map(|(_, output)| output))
            .map(|output| dropdown_rectangle(output, share));
        if let (Some(placed), Some(index)) = (
            placed,
            state
                .windows
                .iter()
                .position(|candidate| candidate.id == window),
        ) {
            state.windows[index].rectangle = placed;
        }
        settle_reference_window_stacking(state);
    }
}

/// Brings the drop-down to the keyboard: back from out of sight onto the
/// screen under the pointer, or, standing on another screen, over to it.
fn bring_dropdown_out(state: &mut DesktopState, window: u64) -> DesktopAction {
    let saved = remember_dropdown_height(state, window);
    let Some(index) = state
        .windows
        .iter()
        .position(|candidate| candidate.id == window)
    else {
        return saved;
    };
    let shown = state.windows[index].presentation.shown;
    let here = pointer_or_first_output(state).map(|(_, output)| output);
    let there = output_of(state, state.windows[index].rectangle);
    if let Some(here) = here.filter(|here| !shown || there != Some(*here)) {
        state.windows[index].rectangle = dropdown_rectangle(here, dropdown_share(state));
    }
    let return_focus = state
        .focused_window
        .filter(|focused| window_place(state, *focused) != window);
    update_generation_state(state, |generation| {
        generation.dropdown_terminal.return_focus = return_focus;
    });
    reach_window(state, window);
    if focused_window_place(state) != Some(window) && window_may_hold_focus(state, window) {
        // A window still on its way has nothing on screen to restore, and
        // takes the keyboard all the same, as a launched one does.
        state.focused_window = Some(window);
        raise_window_stack(state, window);
    }
    saved
}

fn put_dropdown_away(state: &mut DesktopState, window: u64) -> DesktopAction {
    let saved = remember_dropdown_height(state, window);
    let back = generation_state(state).dropdown_terminal.return_focus;
    for member in window_family(state, window) {
        take_window_off_the_screen(state, member);
    }
    take_window_off_the_screen(state, window);
    if let Some(back) =
        back.filter(|back| window_is_shown(state, *back) && window_place(state, *back) != window)
    {
        focus_and_raise(state, back);
    }
    saved
}

fn remember_dropdown_height(state: &mut DesktopState, window: u64) -> DesktopAction {
    let Some(rectangle) = state
        .windows
        .iter()
        .find(|candidate| candidate.id == window && candidate.presentation.shown)
        .map(|candidate| candidate.rectangle)
    else {
        return DesktopAction::None;
    };
    let Some(output) = output_of(state, rectangle) else {
        return DesktopAction::None;
    };
    let area = work_area(output);
    if area.height <= 0 {
        return DesktopAction::None;
    }
    // A height the kept share already gives back is not a new one: the
    // share is finer than any work area's pixels, so several shares stand
    // for one height.
    if dropdown_rectangle(output, dropdown_share(state)).height == rectangle.height {
        return DesktopAction::None;
    }
    let tall = u64::try_from(area.height).unwrap_or(1);
    let share = (u64::try_from(rectangle.height.max(0)).unwrap_or(0)
        * u64::from(DROPDOWN_SHARE_SCALE)
        + tall / 2)
        / tall;
    let share = u32::try_from(share)
        .unwrap_or(DROPDOWN_SHARE_SCALE)
        .clamp(MIN_DROPDOWN_SHARE, DROPDOWN_SHARE_SCALE);
    if share == dropdown_share(state) {
        return DesktopAction::None;
    }
    update_persistent_state(state, |persistent| {
        persistent.dropdown_terminal_height = Some(share);
    });
    DesktopAction::SavePersistentState { request: None }
}

/// Where the drop-down's motion is aimed, relative to its own centre: just
/// past the top edge of its screen, so putting it away goes up and bringing
/// it back comes down. None for every other window.
pub(super) fn dropdown_toward(state: &DesktopState, window: &DesktopWindow) -> Option<[f32; 2]> {
    // A scratchpad window has no button either, and goes the same way.
    if !reached_by_its_key(state, window_family_root(state, window.id)) {
        return None;
    }
    let extent = window_extent(window);
    let top = output_of(state, window.rectangle).map_or(extent.y, |output| output.rectangle.y);
    #[allow(clippy::cast_precision_loss)]
    let rise = (extent.y + extent.height - top) as f32;
    Some([0.0, -rise])
}

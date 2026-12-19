//! Windows set aside across all desktops above normal windows (excluded from bar/window-walk, like
//! the dropdown terminal): Super+Shift+S adds/removes focus, Super+S cycles on the current display.
//! Removing a window (or assigning it to one desktop via its menu) restores its prior layers onto
//! the shown desktop.
use super::*;

/// The most windows the scratchpad holds. One sent beyond it stays where it
/// is.
pub(super) const MAX_SCRATCHPAD_WINDOWS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScratchpadWindow {
    pub(super) window: u64,
    pub(super) keep_above: bool,
    pub(super) all_desktops: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Scratchpad {
    /// The windows in it, in the order they were sent.
    pub(super) windows: Vec<ScratchpadWindow>,
    /// The window Super+S brought out last, which says whose turn is next.
    pub(super) last: Option<u64>,
    /// The window the keyboard goes back to when the scratchpad window
    /// holding it is put away.
    pub(super) return_focus: Option<u64>,
}

/// Whether `window` is in the scratchpad. Its dialogs are not: they stand in
/// its place and go with it.
pub(super) fn in_scratchpad(state: &DesktopState, window: u64) -> bool {
    generation_state(state)
        .scratchpad
        .windows
        .iter()
        .any(|entry| entry.window == window)
}

/// Whether a window is reached by a key of its own rather than by the bar or
/// the window walk: the drop-down terminal, or a window in the scratchpad.
pub(super) fn reached_by_its_key(state: &DesktopState, window: u64) -> bool {
    is_dropdown_window(state, window) || in_scratchpad(state, window)
}

/// Forgets scratchpad windows that closed, or that the person showed on one
/// desktop only, and keeps the rest on every desktop and above the others.
pub(super) fn settle_scratchpad(state: &mut DesktopState) {
    let generation = generation_state(state);
    if generation.scratchpad == Scratchpad::default() {
        return;
    }
    let mut scratchpad = generation.scratchpad.clone();
    scratchpad.windows.retain(|entry| {
        state.windows.iter().any(|window| window.id == entry.window)
            && generation
                .desktops
                .windows
                .get(&entry.window)
                .is_some_and(|membership| membership.all_desktops)
    });
    let live = |window: &Option<u64>| {
        window.filter(|window| state.windows.iter().any(|entry| entry.id == *window))
    };
    scratchpad.last = live(&scratchpad.last);
    scratchpad.return_focus = live(&scratchpad.return_focus);
    if scratchpad != generation.scratchpad {
        update_generation_state(state, |generation| generation.scratchpad = scratchpad);
    }
}

pub(super) fn toggle_focused_in_scratchpad(state: &mut DesktopState) {
    let Some(window) = focused_window_place(state) else {
        return;
    };
    let root = window_family_root(state, window);
    if in_scratchpad(state, root) {
        take_out_of_scratchpad(state, root);
    } else {
        send_to_scratchpad(state, root);
    }
}

pub(super) fn send_to_scratchpad(state: &mut DesktopState, window: u64) {
    let root = window_family_root(state, window);
    let generation = generation_state(state);
    if generation.locked()
        || is_dropdown_window(state, root)
        || in_scratchpad(state, root)
        || generation.scratchpad.windows.len() >= MAX_SCRATCHPAD_WINDOWS
    {
        return;
    }
    let Some(settings) = reference_window_settings(state, root) else {
        return;
    };
    let entry = ScratchpadWindow {
        window: root,
        keep_above: settings.keep_above,
        all_desktops: settings.all_desktops,
    };
    end_keyboard_resize(state, false);
    // Out of its tile, if it had one, so it comes back as a window of its
    // own rather than into a hole the others closed over.
    if window_is_tiled(state, root) {
        set_window_floating(state, root, true);
    }
    set_window_all_desktops(state, root, true);
    set_window_keep_above(state, root, true);
    update_generation_state(state, |generation| {
        generation.scratchpad.windows.push(entry);
    });
    if let Some(index) = state.windows.iter().position(|entry| entry.id == root) {
        if state.windows[index].presentation.maximized {
            unmaximize_window(state, root);
        }
    }
    for member in window_family(state, root) {
        take_window_off_the_screen(state, member);
    }
    take_window_off_the_screen(state, root);
}

/// Takes one window out of the scratchpad onto the desktop shown where it
/// stands, with the layers it had before it went in, and brings it out.
pub(super) fn take_out_of_scratchpad(state: &mut DesktopState, window: u64) {
    let Some(entry) = generation_state(state)
        .scratchpad
        .windows
        .iter()
        .find(|entry| entry.window == window)
        .copied()
    else {
        return;
    };
    if generation_state(state).locked() {
        return;
    }
    update_generation_state(state, |generation| {
        generation
            .scratchpad
            .windows
            .retain(|held| held.window != window);
        if generation.scratchpad.last == Some(window) {
            generation.scratchpad.last = None;
        }
    });
    set_window_keep_above(state, window, entry.keep_above);
    set_window_all_desktops(state, window, entry.all_desktops);
    reach_window(state, window);
    if window_may_hold_focus(state, window) {
        focus_and_raise(state, window);
    }
}

/// Super+S: puts away the scratchpad window holding the keyboard, gives the
/// keyboard to one standing out without it, or brings out the next one.
pub(super) fn toggle_scratchpad(state: &mut DesktopState) {
    let generation = generation_state(state);
    if generation.locked() || generation.scratchpad.windows.is_empty() {
        return;
    }
    let windows = generation
        .scratchpad
        .windows
        .iter()
        .map(|entry| entry.window)
        .collect::<Vec<_>>();
    let last = generation.scratchpad.last;
    let focused = focused_window_place(state).map(|window| window_family_root(state, window));
    if let Some(window) = focused.filter(|window| windows.contains(window)) {
        put_scratchpad_window_away(state, window);
        return;
    }
    if let Some(window) = windows
        .iter()
        .rev()
        .copied()
        .find(|window| window_is_shown(state, *window))
    {
        remember_return_focus(state, window);
        focus_and_raise(state, window);
        return;
    }
    let next = last
        .and_then(|last| windows.iter().position(|window| *window == last))
        .map_or(0, |at| (at + 1) % windows.len());
    bring_scratchpad_window_out(state, windows[next]);
}

fn remember_return_focus(state: &mut DesktopState, window: u64) {
    let return_focus = state
        .focused_window
        .filter(|focused| window_family_root(state, *focused) != window);
    update_generation_state(state, |generation| {
        generation.scratchpad.return_focus = return_focus;
    });
}

/// Brings one scratchpad window out on the display the person is working
/// on, in the middle of its work area, and gives it the keyboard.
fn bring_scratchpad_window_out(state: &mut DesktopState, window: u64) {
    remember_return_focus(state, window);
    let here = current_display(state)
        .and_then(|name| {
            state
                .displays
                .iter()
                .position(|display| display.name == name)
        })
        .and_then(|index| shell_outputs(state).get(index).copied())
        .or_else(|| pointer_or_first_output(state).map(|(_, output)| output));
    if let (Some(here), Some(index)) = (
        here,
        state.windows.iter().position(|entry| entry.id == window),
    ) {
        let area = work_area(here);
        let rectangle = state.windows[index].rectangle;
        if !area.contains(rectangle_middle(rectangle)) {
            let width = rectangle.width.min(area.width);
            let height = rectangle.height.min(area.height);
            state.windows[index].rectangle = Rect {
                x: area.x + (area.width - width) / 2,
                y: area.y + (area.height - height) / 2,
                width,
                height,
            };
        }
    }
    update_generation_state(state, |generation| {
        generation.scratchpad.last = Some(window)
    });
    reach_window(state, window);
    if window_may_hold_focus(state, window) {
        focus_and_raise(state, window);
    }
}

fn put_scratchpad_window_away(state: &mut DesktopState, window: u64) {
    let back = generation_state(state).scratchpad.return_focus;
    for member in window_family(state, window) {
        take_window_off_the_screen(state, member);
    }
    take_window_off_the_screen(state, window);
    if let Some(back) = back
        .filter(|back| window_is_shown(state, *back) && window_family_root(state, *back) != window)
    {
        focus_and_raise(state, back);
    }
}

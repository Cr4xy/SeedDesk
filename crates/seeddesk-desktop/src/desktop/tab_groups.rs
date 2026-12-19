//! Hidden tabs keep the front window's rectangle so swapping preserves placement; the strip
//! occupies a title-bar height across all grouped windows (serving as title bar when client drew
//! none), limited to ordinary top-level windows on one desktop.
use super::*;

pub(super) const MAX_TAB_GROUPS: usize = 64;
pub(super) const MAX_TABS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TabGroup {
    pub(super) windows: Vec<u64>,
    pub(super) front: u64,
}

pub(super) fn tab_group_of(state: &DesktopState, window: u64) -> Option<TabGroup> {
    generation_state(state)
        .tab_groups
        .iter()
        .find(|group| group.windows.contains(&window))
        .cloned()
}

pub(super) fn is_hidden_tab(generation: &GenerationState, window: u64) -> bool {
    generation
        .tab_groups
        .iter()
        .any(|group| group.front != window && group.windows.contains(&window))
}

fn may_be_a_tab(state: &DesktopState, window: u64) -> bool {
    let generation = generation_state(state);
    state.windows.iter().any(|entry| {
        entry.id == window
            && entry.mapped
            && entry.parent.is_none()
            && !entry.presentation.fullscreen
    }) && generation
        .desktops
        .windows
        .get(&window)
        .is_some_and(|membership| !membership.all_desktops)
        && !reached_by_its_key(state, window)
}

pub(super) fn tab_host_for(state: &DesktopState, window: u64) -> Option<u64> {
    (may_be_a_tab(state, window) && tab_group_of(state, window).is_none())
        .then(|| previous_window(state, window))
        .flatten()
}

fn previous_window(state: &DesktopState, focused: u64) -> Option<u64> {
    let generation = generation_state(state);
    let desktop = generation.desktops.windows.get(&focused)?.desktop;
    let in_front = |window: u64| {
        generation
            .tab_groups
            .iter()
            .find(|group| group.windows.contains(&window))
            .map_or(window, |group| group.front)
    };
    switcher_order(state)
        .into_iter()
        .map(in_front)
        .filter(|window| *window != focused)
        .find(|window| {
            may_be_a_tab(state, *window)
                && !tab_group_of(state, *window)
                    .is_some_and(|group| group.windows.contains(&focused))
                && window_is_shown(state, *window)
                && generation
                    .desktops
                    .windows
                    .get(window)
                    .is_some_and(|membership| membership.desktop == desktop)
        })
}

pub(super) fn toggle_focused_tab(state: &mut DesktopState) {
    let Some(focused) = focused_window_place(state).map(|window| window_family_root(state, window))
    else {
        return;
    };
    if tab_group_of(state, focused).is_some() {
        leave_tab_group(state, focused);
    } else if let Some(previous) = previous_window(state, focused) {
        join_tab_group(state, focused, previous);
    }
}

pub(super) fn join_tab_group(state: &mut DesktopState, window: u64, host: u64) {
    if window == host
        || generation_state(state).locked()
        || !may_be_a_tab(state, window)
        || !may_be_a_tab(state, host)
        || tab_group_of(state, window).is_some()
    {
        return;
    }
    let mut groups = generation_state(state).tab_groups.clone();
    match groups
        .iter()
        .position(|group| group.windows.contains(&host))
    {
        Some(index) if groups[index].windows.len() < MAX_TABS => {
            let group = &mut groups[index];
            let at = group
                .windows
                .iter()
                .position(|member| *member == group.front)
                .map_or(group.windows.len(), |at| at + 1);
            group.windows.insert(at, window);
        }
        Some(_) => return,
        None if groups.len() < MAX_TAB_GROUPS => groups.push(TabGroup {
            windows: vec![host, window],
            front: host,
        }),
        None => return,
    }
    end_keyboard_resize(state, false);
    // It leaves its own tile or column, so the group takes one place only.
    if window_is_tiled(state, window) {
        drop_from_arrangement(state, window);
    }
    let desktop = generation_state(state)
        .desktops
        .windows
        .get(&host)
        .map(|membership| membership.desktop);
    update_generation_state(state, |generation| {
        generation.tab_groups = groups;
        if let (Some(desktop), Some(membership)) =
            (desktop, generation.desktops.windows.get_mut(&window))
        {
            membership.desktop = desktop;
        }
    });
    bring_tab_forward(state, window);
}

pub(super) fn leave_tab_group(state: &mut DesktopState, window: u64) {
    let Some(group) = tab_group_of(state, window) else {
        return;
    };
    let front = group.front;
    let place = state
        .windows
        .iter()
        .find(|entry| entry.id == front)
        .map(|entry| entry.rectangle);
    if front == window {
        // Another tab comes forward first, so the group keeps its place.
        if let Some(next) = group
            .windows
            .iter()
            .copied()
            .find(|member| *member != window)
        {
            bring_tab_forward(state, next);
        }
        // The window kept its place as front; it is out of any tile now.
        drop_from_arrangement(state, window);
    }
    update_generation_state(state, |generation| {
        for group in &mut generation.tab_groups {
            group.windows.retain(|member| *member != window);
        }
        generation
            .tab_groups
            .retain(|group| group.windows.len() > 1);
    });
    // It stands a little below and beside the group rather than exactly
    // behind it, so leaving visibly leaves.
    if let (Some(place), Some(index)) = (
        place,
        state.windows.iter().position(|entry| entry.id == window),
    ) {
        let step = title_bar_height();
        state.windows[index].rectangle = Rect {
            x: place.x + step,
            y: place.y + step,
            ..place
        };
        state.windows[index].presentation.maximized = false;
    }
    if let Some(index) = state.windows.iter().position(|entry| entry.id == window) {
        state.windows[index].presentation.shown = true;
    }
    settle_window_frames(state);
    focus_and_raise(state, window);
}

fn drop_from_arrangement(state: &mut DesktopState, window: u64) {
    update_generation_state(state, |generation| {
        let mut trees = std::mem::take(&mut generation.tiles);
        trees.retain_mut(|tree| {
            if !tree.root.contains(window) {
                return true;
            }
            match tree.root.clone().without(window) {
                Some(root) => {
                    tree.root = root;
                    true
                }
                None => false,
            }
        });
        generation.tiles = trees;
        for strip in &mut generation.strips {
            strip.columns.retain(|column| column.window != window);
            strip.first = strip.first.min(strip.columns.len().saturating_sub(1));
        }
        generation.strips.retain(|strip| !strip.columns.is_empty());
        generation.tiled_from.remove(&window);
    });
}

pub(super) fn bring_tab_forward(state: &mut DesktopState, window: u64) {
    let Some(group) = tab_group_of(state, window) else {
        return;
    };
    let old = group.front;
    if old != window {
        let place = state
            .windows
            .iter()
            .find(|entry| entry.id == old)
            .map(|entry| (entry.rectangle, entry.presentation.maximized));
        if let (Some((rectangle, maximized)), Some(index)) = (
            place,
            state.windows.iter().position(|entry| entry.id == window),
        ) {
            state.windows[index].rectangle = rectangle;
            state.windows[index].presentation.maximized = maximized;
        }
        update_generation_state(state, |generation| {
            for tree in &mut generation.tiles {
                if tree.root.contains(old) {
                    tree.root.replace(old, window);
                }
            }
            for strip in &mut generation.strips {
                for column in &mut strip.columns {
                    if column.window == old {
                        column.window = window;
                    }
                }
            }
            if let Some(from) = generation.tiled_from.remove(&old) {
                generation.tiled_from.insert(window, from);
            }
            if generation.floating.remove(&old) {
                generation.floating.insert(window);
            }
            for group in &mut generation.tab_groups {
                if group.windows.contains(&window) {
                    group.front = window;
                }
            }
        });
    }
    restore_window(state, window);
    if let Some(index) = state.windows.iter().position(|entry| entry.id == old) {
        if old != window {
            state.windows[index].presentation.shown = false;
        }
    }
    if window_may_hold_focus(state, window) {
        focus_and_raise(state, window);
    }
}

pub(super) fn step_tab(state: &mut DesktopState, back: bool) {
    let Some(focused) = focused_window_place(state).map(|window| window_family_root(state, window))
    else {
        return;
    };
    let Some(group) = tab_group_of(state, focused) else {
        return;
    };
    let Some(at) = group
        .windows
        .iter()
        .position(|member| *member == group.front)
    else {
        return;
    };
    let count = group.windows.len();
    let next = if back {
        (at + count - 1) % count
    } else {
        (at + 1) % count
    };
    bring_tab_forward(state, group.windows[next]);
}

pub(super) fn settle_tab_groups(state: &mut DesktopState) {
    let generation = generation_state(state);
    if generation.tab_groups.is_empty() {
        return;
    }
    let mut groups = generation.tab_groups.clone();
    let desktop_of = |window: u64| {
        generation
            .desktops
            .windows
            .get(&window)
            .map(|membership| membership.desktop)
    };
    for group in &mut groups {
        // The group is where its front window is; a tab sent elsewhere leaves.
        let desktop = desktop_of(group.front);
        group
            .windows
            .retain(|member| may_be_a_tab(state, *member) && desktop_of(*member) == desktop);
        if !group.windows.contains(&group.front) {
            if let Some(first) = group.windows.first() {
                group.front = *first;
            }
        }
    }
    groups.retain(|group| group.windows.len() > 1);
    let focused = focused_window_place(state).map(|window| window_family_root(state, window));
    let reached = focused.filter(|focused| {
        groups
            .iter()
            .any(|group| group.front != *focused && group.windows.contains(focused))
    });
    if groups != generation.tab_groups {
        update_generation_state(state, |generation| generation.tab_groups = groups);
    }
    if let Some(window) = reached {
        bring_tab_forward(state, window);
    }
}

/// Stands every tab but its group's front one out of sight in the front
/// one's place, once tiling has given the front one its place.
pub(super) fn place_hidden_tabs(state: &mut DesktopState) {
    let generation = generation_state(state);
    for group in &generation.tab_groups {
        let place = state
            .windows
            .iter()
            .find(|entry| entry.id == group.front)
            .map(|entry| entry.rectangle);
        for member in &group.windows {
            if *member == group.front {
                continue;
            }
            if let Some(index) = state.windows.iter().position(|entry| entry.id == *member) {
                state.windows[index].presentation.shown = false;
                if let Some(place) = place {
                    state.windows[index].rectangle = place;
                }
            }
        }
    }
}

pub(super) fn tab_rects(state: &DesktopState, window: &DesktopWindow) -> Vec<(u64, Rect)> {
    let Some(group) = tab_group_of(state, window.id) else {
        return Vec::new();
    };
    let Some(bar) = window_title_bar(window) else {
        return Vec::new();
    };
    let controls = if window.decoration == WindowDecoration::Server {
        title_controls(bar)
    } else {
        Vec::new()
    };
    let Some(room) = title_bar_label(bar, &controls) else {
        return Vec::new();
    };
    let count = i32::try_from(group.windows.len()).unwrap_or(1).max(1);
    let gap = 2;
    let width = (room.width - gap * (count - 1)) / count;
    if width <= 0 {
        return Vec::new();
    }
    group
        .windows
        .iter()
        .enumerate()
        .map(|(at, member)| {
            let at = i32::try_from(at).unwrap_or(0);
            (
                *member,
                Rect {
                    x: room.x + at * (width + gap),
                    y: bar.y + 2,
                    width,
                    height: (bar.height - 4).max(1),
                },
            )
        })
        .collect()
}

pub(super) fn tab_at(state: &DesktopState) -> Option<(u64, u64)> {
    let (window, control) = title_bar_at(state)?;
    if control.is_some() {
        return None;
    }
    let entry = state.windows.iter().find(|entry| entry.id == window)?;
    tab_rects(state, entry)
        .into_iter()
        .find(|(_, rectangle)| rectangle.contains(state.pointer))
        .map(|(member, _)| (window, member))
}

pub(super) fn tab_title(state: &DesktopState, window: u64) -> String {
    state
        .windows
        .iter()
        .find(|entry| entry.id == window)
        .map(|entry| {
            if entry.title.trim().is_empty() {
                window_program(entry)
                    .map(|program| pinned_program_look(&program).label.to_string())
                    .unwrap_or_else(|| ui_text(UNNAMED_WINDOW_LABEL))
            } else {
                entry.title.clone()
            }
        })
        .unwrap_or_default()
}

pub(super) fn validate_tab_groups(generation: &GenerationState) -> Result<()> {
    if generation.tab_groups.len() > MAX_TAB_GROUPS {
        bail!("more tab groups than the desktop keeps");
    }
    let mut seen = BTreeSet::new();
    for group in &generation.tab_groups {
        if group.windows.len() < 2
            || group.windows.len() > MAX_TABS
            || !group.windows.contains(&group.front)
            || group.windows.iter().any(|window| !seen.insert(*window))
        {
            bail!("a tab group is malformed or shares a window with another");
        }
    }
    Ok(())
}

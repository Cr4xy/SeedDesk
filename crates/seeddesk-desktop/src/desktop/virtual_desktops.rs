use super::*;

impl GenerationState {
    pub(super) fn desktop_shown_on(&self, display: Option<&str>) -> usize {
        usize::from(
            display
                .and_then(|display| self.display_desktops.shown.get(display))
                .copied()
                .unwrap_or(self.desktops.active),
        )
    }

    /// The desktop shown on the display a window stands on.
    pub(super) fn desktop_shown_for(&self, window: u64) -> usize {
        self.desktop_shown_on(
            self.display_desktops
                .windows
                .get(&window)
                .map(String::as_str),
        )
    }

    /// Whether `window` belongs to the desktop shown on its own display. Every
    /// window does in a snapshot older than desktops, which is desktop 1
    /// alone; a window not given a desktop yet is in sight nowhere.
    pub(super) fn window_on_shown_desktop(&self, window: u64) -> bool {
        if !self.desktops.initialized {
            return true;
        }
        self.desktops
            .windows
            .get(&window)
            .is_some_and(|membership| membership.on_desktop(self.desktop_shown_for(window)))
    }
}

pub(super) fn desktop_count(state: &DesktopState) -> usize {
    persistent_state(state)
        .desktop_count
        .map_or(ORIGINAL_DESKTOP_COUNT, usize::from)
        .clamp(1, VIRTUAL_DESKTOP_COUNT)
}

pub(super) fn desktop_switching(state: &DesktopState) -> DesktopSwitching {
    persistent_state(state).desktop_switching
}

/// Keeps `count` desktops. The windows of a desktop taken away join the last
/// one left, and a display showing it shows that one instead.
pub(super) fn set_desktop_count(state: &mut DesktopState, count: usize) {
    if !(1..=VIRTUAL_DESKTOP_COUNT).contains(&count)
        || count == desktop_count(state)
        || generation_state(state).locked()
    {
        return;
    }
    let removed = (count..desktop_count(state)).collect::<Vec<_>>();
    update_persistent_state(state, |persistent| {
        persistent.desktop_count =
            (count != ORIGINAL_DESKTOP_COUNT).then(|| u8::try_from(count).expect("fits u8"));
        persistent
            .more_desktop_arrangements
            .truncate(count.saturating_sub(ORIGINAL_DESKTOP_COUNT));
        for arrangement in persistent
            .desktop_arrangements
            .iter_mut()
            .take(ORIGINAL_DESKTOP_COUNT)
            .skip(count)
        {
            *arrangement = DesktopArrangement::Free;
        }
    });
    if removed.is_empty() {
        return;
    }
    let last = count - 1;
    let shown_removed = desktops_in_sight(&generation_state(state))
        .into_iter()
        .any(|desktop| desktop >= count);
    update_generation_state(state, |generation| {
        store_bar_order(generation);
        let mut joined = Vec::new();
        for desktop in &removed {
            joined.extend(std::mem::take(
                &mut generation.desktops.bar_orders[*desktop],
            ));
            generation.desktops.focuses[*desktop] = None;
        }
        generation.desktops.bar_orders[last].extend(joined);
        let mut seen = BTreeSet::new();
        generation.desktops.bar_orders[last].retain(|window| seen.insert(*window));
        for membership in generation.desktops.windows.values_mut() {
            if usize::from(membership.desktop) >= count {
                membership.desktop = u8::try_from(last).expect("every desktop fits u8");
            }
        }
        let last = u8::try_from(last).expect("every desktop fits u8");
        generation.desktops.active = generation.desktops.active.min(last);
        for shown in generation.display_desktops.shown.values_mut() {
            *shown = (*shown).min(last);
        }
        mirror_bar_order(generation);
        if shown_removed {
            generation.switcher = None;
            generation.window_menu = None;
        }
    });
    settle_virtual_desktops(state);
    settle_tiling(state);
}

/// Chooses whether each display switches its own desktop. Switching together
/// again brings every display to the desktop of the one the person is on.
pub(super) fn set_desktop_switching(state: &mut DesktopState, switching: DesktopSwitching) {
    if switching == desktop_switching(state) || generation_state(state).locked() {
        return;
    }
    let active = desktop_shown_at_current(state);
    update_persistent_state(state, |persistent| persistent.desktop_switching = switching);
    update_generation_state(state, |generation| {
        store_bar_order(generation);
        generation.desktops.active = u8::try_from(active).expect("every desktop fits u8");
        generation.display_desktops.shown.clear();
        mirror_bar_order(generation);
    });
    settle_virtual_desktops(state);
}

fn desktop_shown_at_current(state: &DesktopState) -> usize {
    generation_state(state).desktop_shown_on(current_display(state).as_deref())
}

pub(super) fn display_name_at(state: &DesktopState, point: Point) -> Option<String> {
    state
        .outputs
        .iter()
        .enumerate()
        .find(|(index, output)| output.contains(point) && desktop_display(state, *index))
        .and_then(|(index, _)| state.displays.get(index))
        .map(|display| display.name.clone())
}

/// Whether the output at `index` shows desktops of its own. A mirror shows
/// the picture of the display it copies.
fn desktop_display(state: &DesktopState, index: usize) -> bool {
    state
        .displays
        .get(index)
        .is_some_and(|display| display.mirror_of.is_none())
}

/// The display a window stands on: the one holding its middle, or the one
/// it overlaps most when its middle is off every screen.
fn display_of_rectangle(state: &DesktopState, rectangle: Rect) -> Option<String> {
    display_name_at(state, rectangle_middle(rectangle)).or_else(|| {
        state
            .outputs
            .iter()
            .enumerate()
            .filter(|(index, _)| desktop_display(state, *index))
            .filter_map(|(index, output)| {
                let overlap = rectangle_intersection(rectangle, *output)?;
                Some((i64::from(overlap.width) * i64::from(overlap.height), index))
            })
            .max_by_key(|(area, index)| (*area, std::cmp::Reverse(*index)))
            .and_then(|(_, index)| state.displays.get(index))
            .map(|display| display.name.clone())
    })
}

/// The display the person is working on: the one holding the window that has
/// the keyboard, or the pointer's while no window does.
pub(super) fn current_display(state: &DesktopState) -> Option<String> {
    let generation = generation_state(state);
    let present = |name: &String| state.displays.iter().any(|display| display.name == *name);
    state
        .focused_window
        .and_then(|window| generation.display_desktops.windows.get(&window).cloned())
        .filter(present)
        .or_else(|| generation.display_desktops.current.clone().filter(present))
        .or_else(|| display_name_at(state, state.pointer))
}

pub(super) fn desktop_shown_at(state: &DesktopState, point: Point) -> usize {
    generation_state(state).desktop_shown_on(display_name_at(state, point).as_deref())
}

pub(super) fn active_virtual_desktop(state: &DesktopState) -> usize {
    usize::from(generation_state(state).desktops.active)
}

pub(super) fn windows_on_active_desktop(state: &DesktopState) -> BTreeSet<u64> {
    let generation = generation_state(state);
    let desktops = &generation.desktops;
    if !desktops.initialized {
        // A legacy snapshot is, by definition, the original first desktop.
        // This also keeps pure layout helpers truthful before migration has
        // had its one opportunity to make that adoption durable.
        return state.windows.iter().map(|window| window.id).collect();
    }
    desktops
        .windows
        .keys()
        .copied()
        .filter(|window| generation.window_on_shown_desktop(*window))
        .collect()
}

/// Protocol reserves 0 for uncorrelated launches, so desktop indices are encoded one-based.
pub(super) fn virtual_desktop_launch_context(desktop: usize) -> u64 {
    u64::try_from(desktop + 1).expect("every desktop fits a launch context")
}

pub(super) fn virtual_desktop_from_launch_context(context: u64) -> Option<usize> {
    // The desktop is the low part of a context; the rest is the serial that
    // tells one launch from another. See [`launch_context`].
    usize::try_from(launch_context_desktop_part(context).checked_sub(1)?)
        .ok()
        .filter(|desktop| *desktop < VIRTUAL_DESKTOP_COUNT)
}

/// How many desktop buttons stand side by side in a column: two, so that the
/// whole selector stays about as long as the Menu button above it, or one
/// where the largest text size leaves two no room for a number.
fn side_desktop_columns() -> i32 {
    let s = shell_spacing();
    let room = side_bar_width() - shell_px(s.desktop_button_margin) * 2;
    let widest = text_width(detail_font(), &VIRTUAL_DESKTOP_COUNT.to_string());
    if (room - shell_px(s.desktop_button_gap)) / 2 >= widest {
        2
    } else {
        1
    }
}

fn side_desktop_button_height() -> i32 {
    detail_font().line_height + shell_metric(|s| s.desktop_button_margin) * 2
}

fn side_desktop_selector(output: ShellOutput, desktops: usize) -> Option<Rect> {
    let s = shell_spacing();
    let margin = shell_px(s.desktop_button_margin);
    let bar = bar_rect(output);
    let columns = side_desktop_columns();
    let rows = (i32::try_from(desktops).expect("a desktop count fits i32") + columns - 1) / columns;
    let y = launcher_menu_button(output).bottom() + shell_px(s.desktop_selector_gap);
    let height = side_desktop_button_height() * rows + shell_px(s.desktop_button_gap) * (rows - 1);
    (y + height <= bar.bottom()).then_some(Rect {
        x: bar.x + margin,
        y,
        width: bar.width - margin * 2,
        height,
    })
}

/// The buttons of a column's selector, row by row. The last button of an odd
/// count takes its whole row, so the column keeps one straight edge.
fn side_desktop_buttons(selector: Rect, desktops: usize) -> Vec<(usize, Rect)> {
    let gap = shell_metric(|s| s.desktop_button_gap);
    let columns = side_desktop_columns();
    let height = side_desktop_button_height();
    (0..desktops)
        .map(|desktop| {
            let at = i32::try_from(desktop).expect("a desktop index fits i32");
            let y = selector.y + at / columns * (height + gap);
            let alone = columns == 1 || (at % columns == 0 && desktop + 1 == desktops);
            let half = (selector.width - gap) / 2;
            let (x, width) = if alone {
                (selector.x, selector.width)
            } else if at % columns == 0 {
                (selector.x, half)
            } else {
                (selector.right() - half, half)
            };
            (
                desktop,
                Rect {
                    x,
                    y,
                    width,
                    height,
                },
            )
        })
        .collect()
}

/// The desktop switcher beside the Menu button, moved with it wherever the theme puts the
/// launcher.
pub(super) fn virtual_desktop_selector(output: ShellOutput, desktops: usize) -> Option<Rect> {
    let by = bar_section_shift(output, BarSection::Launcher);
    canonical_desktop_selector(output, desktops)
        .map(|selector| moved_along(output.edge, selector, by))
}

/// The desktop switcher where Original's order of the bar puts it.
fn canonical_desktop_selector(output: ShellOutput, desktops: usize) -> Option<Rect> {
    let desktops = desktops.clamp(1, VIRTUAL_DESKTOP_COUNT);
    if output.edge.is_side() {
        return side_desktop_selector(output, desktops);
    }
    let s = shell_spacing();
    let margin = shell_px(s.desktop_button_margin);
    let bar = bar_rect(output);
    let x = launcher_menu_button(output).right() + shell_px(s.desktop_selector_gap);
    let width = shell_px(s.desktop_button_width) * i32::try_from(desktops).unwrap()
        + shell_px(s.desktop_button_gap) * i32::try_from(desktops - 1).unwrap();
    (x + width <= bar.right()).then_some(Rect {
        x,
        y: bar.y + margin,
        width,
        height: bar.height - margin * 2,
    })
}

pub(super) fn virtual_desktop_buttons(output: ShellOutput, desktops: usize) -> Vec<(usize, Rect)> {
    let Some(selector) = virtual_desktop_selector(output, desktops) else {
        return Vec::new();
    };
    if output.edge.is_side() {
        return side_desktop_buttons(selector, desktops.clamp(1, VIRTUAL_DESKTOP_COUNT));
    }
    let s = shell_spacing();
    let button_width = shell_px(s.desktop_button_width);
    let step = button_width + shell_px(s.desktop_button_gap);
    (0..desktops.clamp(1, VIRTUAL_DESKTOP_COUNT))
        .map(|desktop| {
            (
                desktop,
                Rect {
                    x: selector.x + i32::try_from(desktop).unwrap() * step,
                    y: selector.y,
                    width: button_width,
                    height: selector.height,
                },
            )
        })
        .collect()
}

/// Whether this desktop has a waiting window whose attention flash is lit.
/// An older snapshot without desktop membership belongs to desktop 1.
pub(super) fn virtual_desktop_attention_lit(generation: &GenerationState, desktop: usize) -> bool {
    generation.attention_windows.iter().any(|window| {
        window_virtual_desktop(generation, *window) == Some(desktop)
            && !generation.window_on_shown_desktop(*window)
            && attention_lit(generation, *window)
    })
}

fn window_virtual_desktop(generation: &GenerationState, window: u64) -> Option<usize> {
    if !generation.desktops.initialized {
        return Some(0);
    }
    generation
        .desktops
        .windows
        .get(&window)
        .filter(|membership| !membership.all_desktops)
        .map(|membership| usize::from(membership.desktop))
}

/// The picker's label carries the same lit state as the drawn button; the
/// shell inventory is built from these point-provider nodes too.
pub(super) fn virtual_desktop_button_label(generation: &GenerationState, desktop: usize) -> String {
    let label = format!("Desktop {}", desktop + 1);
    if virtual_desktop_attention_lit(generation, desktop) {
        format!("{label}: attention lit")
    } else if generation
        .attention_windows
        .iter()
        .any(|window| window_virtual_desktop(generation, *window) == Some(desktop))
    {
        format!("{label}: attention waiting")
    } else {
        label
    }
}

/// Where the launcher ends in Original's order of the bar, which the rest of it is first laid out
/// against.
pub(super) fn virtual_desktop_controls_end(output: ShellOutput) -> i32 {
    output.edge.end(
        canonical_desktop_selector(output, output.desktops)
            .unwrap_or_else(|| launcher_menu_button(output)),
    )
}

pub(super) fn virtual_desktop_button_at(state: &DesktopState) -> Option<usize> {
    let (_, output) = bar_at_pointer(state)?;
    virtual_desktop_buttons(output, output.desktops)
        .into_iter()
        .find(|(_, rectangle)| rectangle.contains(state.pointer))
        .map(|(desktop, _)| desktop)
}

/// Attaches the active desktop and a unique serial to every windowed launch and places frames for
/// foreground ones; recurses for direct batch callers even though batches are normally
/// pre-flattened.
pub(super) fn tag_application_launches(state: &mut DesktopState, action: &mut DesktopAction) {
    register_application_launches(state, action);
}

/// Only WindowArrival::Launched uses launch_context; the broker stamps the same context across the
/// process tree, so later windows use the active desktop.
pub(super) fn arrival_desktop(window: &DesktopWindow, active: u8) -> u8 {
    match window.arrival {
        WindowArrival::Launched => virtual_desktop_from_launch_context(window.launch_context)
            .and_then(|desktop| u8::try_from(desktop).ok())
            .unwrap_or(active),
        WindowArrival::Opened => active,
    }
}

fn desktops_in_sight(generation: &GenerationState) -> Vec<usize> {
    let mut in_sight = vec![usize::from(generation.desktops.active)];
    for shown in generation.display_desktops.shown.values() {
        let shown = usize::from(*shown);
        if !in_sight.contains(&shown) {
            in_sight.push(shown);
        }
    }
    in_sight
}

/// Keeps the strip's order, which runs over every window in sight, in the
/// orders of the desktops those windows belong to.
fn store_bar_order(generation: &mut GenerationState) {
    for desktop in desktops_in_sight(generation) {
        let desktops = &generation.desktops;
        let listed = generation
            .bar_order
            .iter()
            .copied()
            .filter(|window| {
                desktops
                    .windows
                    .get(window)
                    .is_some_and(|membership| membership.on_desktop(desktop))
            })
            .collect::<Vec<_>>();
        let mut order = listed.clone();
        order.extend(
            desktops.bar_orders[desktop]
                .iter()
                .copied()
                .filter(|window| !listed.contains(window)),
        );
        generation.desktops.bar_orders[desktop] = order;
    }
}

/// The strip's order over every window in sight: the active desktop's order,
/// then the order of each other desktop a display shows.
fn mirror_bar_order(generation: &mut GenerationState) {
    let mut order = Vec::new();
    for desktop in desktops_in_sight(generation) {
        for window in &generation.desktops.bar_orders[desktop] {
            if !order.contains(window) && generation.window_on_shown_desktop(*window) {
                order.push(*window);
            }
        }
    }
    generation.bar_order = order;
}

/// Reconciles display-desktop and window-display mappings; a visible window moved to another
/// display adopts that display's shown desktop so carrying it across never makes it vanish.
fn settle_display_desktops(
    state: &DesktopState,
    desktops: &mut VirtualDesktops,
    displays: &mut DisplayDesktops,
) {
    let count = desktop_count(state);
    let last = u8::try_from(count - 1).expect("every desktop fits u8");
    desktops.active = desktops.active.min(last);
    let present = (0..state.outputs.len())
        .filter(|index| desktop_display(state, *index))
        .filter_map(|index| state.displays.get(index))
        .map(|display| display.name.clone())
        .collect::<Vec<_>>();
    match desktop_switching(state) {
        DesktopSwitching::Together => displays.shown.clear(),
        DesktopSwitching::Separately => {
            displays.shown.retain(|name, _| present.contains(name));
            for name in present.iter().take(MAX_DISPLAY_DESKTOPS) {
                let shown = displays
                    .shown
                    .entry(name.clone())
                    .or_insert(desktops.active);
                *shown = (*shown).min(last);
            }
        }
    }
    if displays
        .current
        .as_ref()
        .is_some_and(|current| !present.contains(current))
    {
        displays.current = None;
    }
    displays
        .windows
        .retain(|window, _| state.windows.iter().any(|entry| entry.id == *window));
    // A window in a tile or a scrolling column stands on that arrangement's
    // display, wherever a column out of sight has been put meanwhile.
    let generation = generation_state(state);
    let arranged = |window: u64| {
        generation
            .tiles
            .iter()
            .find(|tree| tree.root.contains(window))
            .map(|tree| tree.output.clone())
            .or_else(|| {
                generation
                    .strips
                    .iter()
                    .find(|strip| strip.columns.iter().any(|column| column.window == window))
                    .map(|strip| strip.output.clone())
            })
            .filter(|output| present.contains(output))
    };
    for window in &state.windows {
        let Some(display) =
            arranged(window.id).or_else(|| display_of_rectangle(state, window.rectangle))
        else {
            continue;
        };
        let Some(previous) = displays.windows.insert(window.id, display.clone()) else {
            continue;
        };
        if previous == display || !(window.mapped && window.presentation.shown) {
            continue;
        }
        let shown = usize::from(
            displays
                .shown
                .get(&display)
                .copied()
                .unwrap_or(desktops.active),
        );
        if let Some(membership) = desktops
            .windows
            .get_mut(&window.id)
            .filter(|membership| !membership.all_desktops)
        {
            membership.desktop = u8::try_from(shown).expect("every desktop fits u8");
        }
    }
    if let Some(focused) = state.focused_window {
        if let Some(display) = displays.windows.get(&focused) {
            displays.current = Some(display.clone());
        }
    }
    if let Some(current) = displays.current.as_ref() {
        if let Some(shown) = displays.shown.get(current) {
            desktops.active = *shown;
        }
    }
}

/// The desktop a window that arrives now joins: the one its launch names, or
/// the one shown on the display it opened on.
fn arriving_desktop(
    state: &DesktopState,
    window: &DesktopWindow,
    desktops: &VirtualDesktops,
    displays: &DisplayDesktops,
) -> u8 {
    let shown = display_of_rectangle(state, window.rectangle)
        .and_then(|display| displays.shown.get(&display).copied())
        .unwrap_or(desktops.active);
    arrival_desktop(window, shown)
}

/// Restates membership, visibility, per-desktop focus, and per-desktop bar
/// order against the broker's current canonical window inventory.
pub(super) fn settle_virtual_desktops(state: &mut DesktopState) {
    let mut generation = owned_generation_state(state);
    let previous_generation = generation.clone();
    let mut desktops = generation.desktops.clone();
    let mut displays = generation.display_desktops.clone();

    if !desktops.initialized {
        desktops.initialized = true;
        desktops.active = 0;
        desktops.windows = state
            .windows
            .iter()
            .map(|window| {
                (
                    window.id,
                    VirtualDesktopWindow {
                        desktop: 0,
                        minimized: window.presentation.minimized,
                        ..VirtualDesktopWindow::default()
                    },
                )
            })
            .collect();
        desktops.focuses[0] = state.focused_window.filter(|focused| {
            state
                .windows
                .iter()
                .any(|window| window.id == *focused && window.presentation.shown)
        });
        desktops.bar_orders[0] = generation.bar_order.clone();
    } else {
        // Compatibility mirror of bar_order for older generations without per-desktop stores.
        store_bar_order(&mut generation);
        desktops.bar_orders = generation.desktops.bar_orders.clone();
    }

    let existing = state
        .windows
        .iter()
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    desktops
        .windows
        .retain(|window, _| existing.contains(window));
    for focus in &mut desktops.focuses {
        if focus.is_some_and(|window| !existing.contains(&window)) {
            *focus = None;
        }
    }
    settle_display_desktops(state, &mut desktops, &mut displays);
    let last = u8::try_from(desktop_count(state) - 1).expect("every desktop fits u8");
    for membership in desktops.windows.values_mut() {
        membership.desktop = membership.desktop.min(last);
    }

    // Resolve roots and orphans before children across passes so canonical stacking order cannot
    // affect desktop membership.
    for _ in 0..state.windows.len().max(1) {
        let assigned = state
            .windows
            .iter()
            .filter(|window| {
                let Some(membership) = desktops.windows.get(&window.id) else {
                    return true;
                };
                window
                    .parent
                    .and_then(|parent| desktops.windows.get(&parent))
                    .is_some_and(|parent| {
                        (membership.desktop != parent.desktop
                            || (parent.minimized && !membership.minimized)
                            || membership.keep_above != parent.keep_above
                            || membership.all_desktops != parent.all_desktops)
                            && window_place(state, window.id) != window.id
                    })
            })
            .filter_map(|window| {
                let desktop = match window.parent {
                    Some(parent) => match desktops.windows.get(&parent) {
                        Some(parent) => parent.desktop,
                        None if existing.contains(&parent) => return None,
                        None => arriving_desktop(state, window, &desktops, &displays),
                    },
                    None => arriving_desktop(state, window, &desktops, &displays),
                };
                let minimized = desktops
                    .windows
                    .get(&window.id)
                    .map_or(window.presentation.minimized, |membership| {
                        membership.minimized
                    })
                    || window
                        .parent
                        .and_then(|parent| desktops.windows.get(&parent))
                        .is_some_and(|parent| parent.minimized);
                let reference = window
                    .parent
                    .and_then(|parent| desktops.windows.get(&parent))
                    .filter(|_| window_place(state, window.id) != window.id)
                    .or_else(|| desktops.windows.get(&window.id))
                    .copied()
                    .unwrap_or_default();
                Some((
                    window.id,
                    VirtualDesktopWindow {
                        desktop: desktop.min(last),
                        minimized,
                        keep_above: reference.keep_above,
                        all_desktops: reference.all_desktops,
                    },
                ))
            })
            .collect::<Vec<_>>();
        if assigned.is_empty() {
            break;
        }
        for (window, membership) in assigned {
            desktops.windows.insert(window, membership);
        }
    }
    // Break client parent cycles by falling back to each unresolved window's arrival desktop.
    for window in &state.windows {
        if desktops.windows.contains_key(&window.id) {
            continue;
        }
        let desktop = arriving_desktop(state, window, &desktops, &displays).min(last);
        desktops.windows.insert(
            window.id,
            VirtualDesktopWindow {
                desktop,
                minimized: window.presentation.minimized,
                ..VirtualDesktopWindow::default()
            },
        );
    }

    for (desktop, order) in desktops.bar_orders.iter_mut().enumerate() {
        order.retain(|window| {
            existing.contains(window)
                && desktops
                    .windows
                    .get(window)
                    .is_some_and(|membership| membership.on_desktop(desktop))
        });
    }
    for (desktop, focus) in desktops.focuses.iter_mut().enumerate() {
        if focus.is_some_and(|window| {
            desktops
                .windows
                .get(&window)
                .is_some_and(|membership| !membership.on_desktop(desktop))
        }) {
            *focus = None;
        }
    }
    generation.desktops = desktops;
    generation.display_desktops = displays;
    mirror_bar_order(&mut generation);
    let active = usize::from(generation.desktops.active);

    let peeking = generation.peek.is_some();
    // A tab behind its group's front window stays out of sight, unless it
    // has just been given the keyboard: then it is coming forward.
    let reached = state
        .focused_window
        .map(|window| window_family_root(state, window));
    for index in 0..state.windows.len() {
        let window_id = state.windows[index].id;
        let Some(membership) = generation.desktops.windows.get(&window_id) else {
            continue;
        };
        // Mutable protocol access invalidates the migration and scene caches.
        if state.windows[index].presentation.minimized != membership.minimized {
            state.windows[index].presentation.minimized = membership.minimized;
        }
        let next_shown = if !generation.window_on_shown_desktop(window_id)
            || (is_hidden_tab(&generation, window_id) && reached != Some(window_id))
        {
            Some(false)
        } else if !peeking {
            Some(!membership.minimized)
        } else {
            None
        };
        if let Some(shown) = next_shown {
            if state.windows[index].presentation.shown != shown {
                state.windows[index].presentation.shown = shown;
            }
        }
    }

    if generation.locked() || generation.authentication.is_some() {
        if state.focused_window.is_some() {
            state.focused_window = None;
        }
    } else {
        let may_focus = |window: u64| {
            generation.window_on_shown_desktop(window)
                && state.windows.iter().any(|candidate| {
                    candidate.id == window
                        && candidate.presentation.shown
                        // The camera inset holds no keyboard (`is_camera_inset`).
                        && !(candidate.parent.is_none()
                            && candidate.application_id.as_deref() == Some(CAMERA_APPLICATION_ID))
                })
        };
        match state.focused_window {
            Some(window) if may_focus(window) => {
                // Ordinary focus changes belong to the desktop the window is
                // on and become what a later switch back restores.
                let desktop = generation
                    .desktops
                    .windows
                    .get(&window)
                    .filter(|membership| !membership.all_desktops)
                    .map_or(active, |membership| usize::from(membership.desktop));
                generation.desktops.focuses[desktop] = Some(window);
            }
            Some(_) => {
                // A delayed window from an inactive desktop can arrive with
                // broker focus. Refuse that focus and put the keyboard back
                // where this desktop last held it.
                state.focused_window = generation.desktops.focuses[active]
                    .filter(|window| may_focus(*window))
                    .or_else(|| {
                        state
                            .windows
                            .iter()
                            .rev()
                            .find(|window| {
                                window.mapped
                                    && window.presentation.shown
                                    && !is_camera_inset(state, window.id)
                            })
                            .map(|window| window.id)
                    });
                generation.desktops.focuses[active] = state.focused_window.filter(|window| {
                    generation
                        .desktops
                        .windows
                        .get(window)
                        .is_some_and(|membership| membership.on_desktop(active))
                });
            }
            None => {
                // A modal sheet, lock screen, or shell interaction may
                // deliberately take focus away without forgetting where to
                // restore it. Reconciliation must not undo that decision.
            }
        }
    }

    if generation != previous_generation {
        write_generation_state(state, generation);
    }
}

/// Set both shown and minimized together so previews can override visibility without changing
/// client state.
pub(super) fn set_window_minimized(state: &mut DesktopState, index: usize, minimized: bool) {
    let entry = &mut state.windows[index];
    entry.presentation.shown = !minimized;
    entry.presentation.minimized = minimized;
    let window = entry.id;
    update_generation_state(state, |generation| {
        if let Some(membership) = generation.desktops.windows.get_mut(&window) {
            membership.minimized = minimized;
        }
    });
}

/// Send one canonical family to another desktop without switching desktops,
/// resizing it, minimizing it or asking any of its clients to do anything.
/// Membership is generation policy; every application and surface stays alive.
pub(super) fn move_window_to_desktop(state: &mut DesktopState, window: u64, desktop: usize) {
    if desktop >= desktop_count(state)
        || generation_state(state).locked()
        || !state.windows.iter().any(|candidate| candidate.id == window)
    {
        return;
    }
    settle_virtual_desktops(state);
    let root = window_family_root(state, window);
    let Some(source) = generation_state(state)
        .desktops
        .windows
        .get(&root)
        .map(|membership| usize::from(membership.desktop))
    else {
        return;
    };
    if source == desktop && !generation_state(state).desktops.windows[&root].all_desktops {
        return;
    }

    if switcher_state(state).is_some() {
        close_switcher(state, SwitcherEnd::Cancel);
    }
    if let Some(peek) = generation_state(state).peek.clone() {
        end_window_peek(state, &peek, true);
    }
    let mut family = window_descendants(state, root)
        .into_iter()
        .collect::<BTreeSet<_>>();
    family.insert(root);
    if generation_state(state)
        .autoscroll
        .is_some_and(|scroll| family.contains(&scroll.window))
    {
        cancel_autoscroll(state);
    }
    let lost_focus = state
        .focused_window
        .is_some_and(|focused| family.contains(&focused));
    let mut generation = owned_generation_state(state);
    let active = usize::from(generation.desktops.active);
    store_bar_order(&mut generation);
    let mut moved_order = generation.desktops.bar_orders[source]
        .iter()
        .copied()
        .filter(|window| family.contains(window))
        .collect::<Vec<_>>();
    for window in &state.windows {
        if family.contains(&window.id)
            && window_stands_alone(state, window.id)
            && !moved_order.contains(&window.id)
        {
            moved_order.push(window.id);
        }
    }
    for member in &family {
        if let Some(membership) = generation.desktops.windows.get_mut(member) {
            membership.desktop = u8::try_from(desktop).expect("every desktop fits u8");
            membership.all_desktops = false;
        }
    }
    for order in &mut generation.desktops.bar_orders {
        order.retain(|window| !family.contains(window));
    }
    generation.desktops.bar_orders[desktop].extend(moved_order);
    for focus in &mut generation.desktops.focuses {
        if focus.is_some_and(|window| family.contains(&window)) {
            *focus = None;
        }
    }
    mirror_bar_order(&mut generation);
    if generation
        .drag
        .is_some_and(|drag| family.contains(&drag.window))
    {
        generation.drag = None;
    }
    if generation
        .pending_drag
        .is_some_and(|drag| family.contains(&drag.window))
    {
        generation.pending_drag = None;
    }
    if generation
        .resize
        .is_some_and(|resize| family.contains(&resize.window))
    {
        generation.resize = None;
    }
    // These controls refer to the window set before the move. Retire their
    // held identities instead of allowing a later release to select a new row.
    generation.window_menu = None;
    generation.switcher = None;
    generation.bar_open = None;
    generation.bar_drag = None;
    write_generation_state(state, generation);
    for member in state
        .windows
        .iter_mut()
        .filter(|window| family.contains(&window.id))
    {
        member.presentation.retain_focus = false;
    }
    settle_virtual_desktops(state);
    if lost_focus
        && !state
            .focused_window
            .is_some_and(|window| window_is_shown(state, window))
    {
        state.focused_window = topmost_shown_window(state);
        let focus = state.focused_window;
        update_generation_state(state, |generation| {
            generation.desktops.focuses[active] = focus
        });
    }
}

/// Switches the active display (or all displays when switching together) to `desktop`, closing
/// transient shell interactions bound to the previous desktop.
#[cfg(test)]
pub(super) fn switch_virtual_desktop(state: &mut DesktopState, desktop: usize) {
    let display = current_display(state);
    switch_display_desktop(state, display, desktop);
}

/// Switches one display to `desktop`, or every display while they switch
/// together. `display` names the display a press or key was aimed at.
pub(super) fn switch_display_desktop(
    state: &mut DesktopState,
    display: Option<String>,
    desktop: usize,
) {
    if desktop >= desktop_count(state) {
        return;
    }
    settle_virtual_desktops(state);
    let separately = desktop_switching(state) == DesktopSwitching::Separately;
    let display = display.filter(|display| {
        separately
            && generation_state(state)
                .display_desktops
                .shown
                .contains_key(display)
    });
    let current = generation_state(state).desktop_shown_on(display.as_deref());
    if desktop == current {
        if let Some(display) = display {
            update_generation_state(state, |generation| {
                generation.display_desktops.current = Some(display);
            });
        }
        return;
    }
    if let Some(peek) = generation_state(state).peek.clone() {
        end_window_peek(state, &peek, true);
    }

    end_desktop_rename(RenameEnd::LeftBehind);
    set_tray_menu(None);

    // Whether a window stands on the display being switched: every window
    // while the displays switch together.
    let on_switched = |state: &DesktopState, window: u64| {
        display.as_ref().is_none_or(|display| {
            generation_state(state)
                .display_desktops
                .windows
                .get(&window)
                .is_none_or(|stands| stands == display)
        })
    };
    // The windows the person sees go, and those shown after the switch
    // arrive, when the theme moves desktops; a window on every desktop stays.
    let shown_now = |state: &DesktopState| {
        let desktops = &generation_state(state).desktops;
        state
            .windows
            .iter()
            .filter(|window| {
                window.mapped
                    && window.presentation.shown
                    && on_switched(state, window.id)
                    && !desktops
                        .windows
                        .get(&window.id)
                        .is_some_and(|membership| membership.all_desktops)
            })
            .map(|window| window.id)
            .collect::<Vec<_>>()
    };
    let leaving = shown_now(state);

    let mut generation = owned_generation_state(state);
    if let Some(focused) = state.focused_window.filter(|window| {
        generation
            .desktops
            .windows
            .get(window)
            .is_some_and(|membership| membership.on_desktop(current))
    }) {
        // A shell panel may deliberately hold no client focus while the
        // shortcut is pressed. Closing that panel must not erase the window
        // this desktop was meant to return to later.
        generation.desktops.focuses[current] = Some(focused);
    }
    store_bar_order(&mut generation);
    let chosen = u8::try_from(desktop).expect("every desktop fits u8");
    generation.desktops.active = chosen;
    match display.as_ref() {
        Some(display) => {
            generation
                .display_desktops
                .shown
                .insert(display.clone(), chosen);
            generation.display_desktops.current = Some(display.clone());
        }
        None => {
            for shown in generation.display_desktops.shown.values_mut() {
                *shown = chosen;
            }
        }
    }
    mirror_bar_order(&mut generation);
    generation.drag = None;
    generation.resize = None;
    generation.menu_output = None;
    generation.settings = None;
    generation.calendar = None;
    generation.time_settings = None;
    generation.warning_window = None;
    generation.window_menu = None;
    generation.desktop_menu = None;
    generation.bar_menu = None;
    generation.switcher = None;
    generation.bar_drag = None;
    generation.bar_open = None;
    generation.peek = None;
    generation.notification_center = None;
    generation.float = None;
    write_generation_state(state, generation);
    // The keyboard goes with the switch, so the desktop it lands on is the
    // one the next key works on.
    state.focused_window = None;
    settle_virtual_desktops(state);

    // Restore remembered focus: reconciliation preserves an intentional
    // `None` while a modal surface owns the keyboard, but those closed above.
    let remembered = generation_state(state).desktops.focuses[desktop];
    let topmost_here = state
        .windows
        .iter()
        .rev()
        .find(|window| {
            window.mapped
                && window.presentation.shown
                && on_switched(state, window.id)
                && window_may_hold_focus(state, window.id)
        })
        .map(|window| window.id);
    state.focused_window = remembered
        .filter(|window| window_is_shown(state, *window) && on_switched(state, *window))
        .or(topmost_here)
        .or_else(|| {
            display
                .is_none()
                .then(|| topmost_shown_window(state))
                .flatten()
        });
    let focused = state.focused_window;
    update_generation_state(state, |generation| {
        generation.desktops.focuses[desktop] = focused;
    });
    settle_reference_window_stacking(state);
    window_bend::start_desktop_switch(
        motion_clock(),
        current,
        desktop,
        &leaving,
        &shown_now(state),
    );
}

/// The display a switch the person makes now moves, as `switch_display_desktop`
/// decides it: the one they are working on, or none while every display
/// switches together.
pub(super) fn switching_display(state: &DesktopState) -> Option<String> {
    current_display(state).filter(|display| {
        desktop_switching(state) == DesktopSwitching::Separately
            && generation_state(state)
                .display_desktops
                .shown
                .contains_key(display)
    })
}

pub(super) fn current_desktop(state: &DesktopState) -> usize {
    generation_state(state).desktop_shown_on(switching_display(state).as_deref())
}

/// Whether `window` stands on `display`, which every window does while no
/// display is named.
fn stands_on(state: &DesktopState, window: u64, display: Option<&str>) -> bool {
    display.is_none_or(|display| {
        generation_state(state)
            .display_desktops
            .windows
            .get(&window)
            .is_none_or(|stands| stands == display)
    })
}

/// The desktop beside `desktop`, the next one or the previous one, if
/// there is one: the person's desktops stand in a row with two ends.
pub(super) fn neighbouring_desktop(
    state: &DesktopState,
    desktop: usize,
    forward: bool,
) -> Option<usize> {
    if forward {
        Some(desktop + 1).filter(|next| *next < desktop_count(state))
    } else {
        desktop.checked_sub(1)
    }
}

/// The windows shown on the display a switch moves that a switch away from
/// its desktop moves, bottom to top: a window on every desktop stays where
/// it is.
pub(super) fn windows_leaving_with_switch(state: &DesktopState) -> Vec<u64> {
    let display = switching_display(state);
    let desktops = &generation_state(state).desktops;
    state
        .windows
        .iter()
        .filter(|window| {
            window.mapped
                && window.presentation.shown
                && stands_on(state, window.id, display.as_deref())
                && !desktops
                    .windows
                    .get(&window.id)
                    .is_some_and(|membership| membership.all_desktops)
        })
        .map(|window| window.id)
        .collect()
}

/// The windows a switch to `desktop` would show on the display it moves,
/// bottom to top.
pub(super) fn windows_arriving_with_switch(state: &DesktopState, desktop: usize) -> Vec<u64> {
    let display = switching_display(state);
    let desktops = &generation_state(state).desktops;
    state
        .windows
        .iter()
        .filter(|window| {
            window.mapped
                && stands_on(state, window.id, display.as_deref())
                && desktops.windows.get(&window.id).is_some_and(|membership| {
                    !membership.all_desktops
                        && !membership.minimized
                        && usize::from(membership.desktop) == desktop
                })
        })
        .map(|window| window.id)
        .collect()
}

/// Takes the focused window, with its whole family, to the desktop beside
/// this one and goes there with it, so it stays in front of the person and
/// keeps the keyboard while its old desktop slides away around it.
pub(super) fn take_window_to_neighbouring_desktop(state: &mut DesktopState, forward: bool) {
    let Some(window) = state.focused_window else {
        return;
    };
    let Some(target) = neighbouring_desktop(state, current_desktop(state), forward) else {
        return;
    };
    let root = window_family_root(state, window);
    let mut family = window_descendants(state, root);
    family.push(root);
    move_window_to_desktop(state, window, target);
    if window_virtual_desktop(&generation_state(state), root) != Some(target) {
        return;
    }
    enter_virtual_desktop(state, target);
    for member in family {
        window_bend::keep_out_of_desktop_switch(member);
    }
    if state
        .windows
        .iter()
        .any(|candidate| candidate.id == window && candidate.presentation.shown)
    {
        activate_window(state, window);
    }
}

/// Brings a window's own desktop onto the display it stands on, if that
/// display shows another one.
pub(super) fn reach_window_desktop(state: &mut DesktopState, window: u64) {
    let generation = generation_state(state);
    let Some(desktop) = generation
        .desktops
        .windows
        .get(&window)
        .filter(|membership| !membership.all_desktops)
        .map(|membership| usize::from(membership.desktop))
    else {
        return;
    };
    if generation.desktop_shown_for(window) == desktop {
        return;
    }
    let display = generation.display_desktops.windows.get(&window).cloned();
    switch_display_desktop(state, display, desktop);
}

/// Only a desktop button or keyboard switch enters the desktop for its own
/// sake. Reaching a particular application must leave other waiting windows alone.
pub(super) fn enter_virtual_desktop(state: &mut DesktopState, desktop: usize) {
    let display = current_display(state);
    enter_display_desktop(state, display, desktop);
}

pub(super) fn enter_display_desktop(
    state: &mut DesktopState,
    display: Option<String>,
    desktop: usize,
) {
    let shown = generation_state(state).desktop_shown_on(
        display
            .as_deref()
            .filter(|_| desktop_switching(state) == DesktopSwitching::Separately),
    );
    if desktop >= desktop_count(state) || desktop == shown {
        if let Some(display) = display.filter(|_| desktop < desktop_count(state)) {
            update_generation_state(state, |generation| {
                if generation.display_desktops.shown.contains_key(&display) {
                    generation.display_desktops.current = Some(display);
                }
            });
        }
        return;
    }
    switch_display_desktop(state, display, desktop);
    let generation = generation_state(state);
    let waiting = generation
        .attention_windows
        .iter()
        .rev()
        .copied()
        .find(|window| {
            window_virtual_desktop(&generation, *window) == Some(desktop)
                && generation.window_on_shown_desktop(*window)
                && state
                    .windows
                    .iter()
                    .any(|candidate| candidate.id == *window)
        });
    if let Some(window) = waiting {
        activate_window(state, window);
    }
    let focused = state.focused_window;
    update_generation_state(state, |generation| {
        generation.desktops.focuses[desktop] = focused;
    });
}

pub(super) fn validate_virtual_desktops(generation: &GenerationState) -> Result<()> {
    let desktops = &generation.desktops;
    if usize::from(desktops.active) >= VIRTUAL_DESKTOP_COUNT {
        bail!("the active desktop is outside the desktop set");
    }
    if !desktops.initialized {
        if desktops.active != 0
            || !desktops.windows.is_empty()
            || desktops.focuses.iter().any(Option::is_some)
            || desktops.bar_orders.iter().any(|order| !order.is_empty())
        {
            bail!("uninitialized desktop state carries initialized values");
        }
        return Ok(());
    }
    if desktops
        .windows
        .values()
        .any(|membership| usize::from(membership.desktop) >= VIRTUAL_DESKTOP_COUNT)
    {
        bail!("a window belongs to a desktop outside the desktop set");
    }
    for (desktop, order) in desktops.bar_orders.iter().enumerate() {
        let unique = order.iter().copied().collect::<BTreeSet<_>>();
        if unique.len() != order.len()
            || order.iter().any(|window| {
                desktops
                    .windows
                    .get(window)
                    .is_none_or(|membership| !membership.on_desktop(desktop))
            })
        {
            bail!("a desktop bar order is duplicated or crosses desktops");
        }
    }
    for (desktop, focus) in desktops.focuses.iter().enumerate() {
        if focus.is_some_and(|window| {
            desktops
                .windows
                .get(&window)
                .is_some_and(|membership| !membership.on_desktop(desktop))
        }) {
            bail!("a remembered focus crosses desktops");
        }
    }
    let displays = &generation.display_desktops;
    if displays.shown.len() > MAX_DISPLAY_DESKTOPS
        || displays
            .shown
            .values()
            .any(|shown| usize::from(*shown) >= VIRTUAL_DESKTOP_COUNT)
    {
        bail!("a display shows a desktop outside the desktop set");
    }
    Ok(())
}

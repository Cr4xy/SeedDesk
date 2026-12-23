use super::*;

mod spare;
pub(super) use spare::spare_slot;

/// Span between Menu button and status area; kept even under fullscreen so minimized windows retain
/// buttons and capacity, omitted only when output lacks a bar or status area. Moved wherever the
/// theme puts the window buttons along the bar.
pub(super) fn window_strip(output: ShellOutput) -> Option<Rect> {
    let by = bar_section_shift(output, BarSection::Windows);
    canonical_window_strip(output).map(|strip| moved_along(output.edge, strip, by))
}

/// The window strip where Original's order of the bar puts it.
fn canonical_window_strip(output: ShellOutput) -> Option<Rect> {
    if !output.bar {
        return None;
    }
    let edge = output.edge;
    let bar = bar_rect(output);
    let status = canonical_bar_status(output);
    let start = virtual_desktop_controls_end(output) + window_button_gap();
    // Stop at the leftmost active status box (recording readout, then tray and status group) so the
    // window strip never overlaps them.
    let length = edge.start(
        status
            .recording
            .or(status.tray)
            .or(status.status.map(StatusArea::rectangle))
            .or(status.frame_rate)
            .or(status.clock)?,
    ) - window_button_gap()
        - start;
    (length >= window_button_resting_length(edge))
        .then(|| edge.inset_across(edge.span(bar, start, length), window_button_margin()))
}

/// Extends a window-strip box through its outer visual margin to the edge of
/// the screen. The inner margin remains bare, while a pointer pushed against
/// the screen edge still hovers and presses the chip beside it.
pub(super) fn window_strip_hitbox(edge: BarEdge, rectangle: Rect) -> Rect {
    edge.reaching_out(rectangle, window_button_margin())
}

/// Button capacity before scrolling (at least 1 for any valid `window_strip`): full-size chips
/// narrow down to this mark width before scrolling, since narrower chips could not show a mark.
pub(super) fn strip_capacity(edge: BarEdge, strip: Rect) -> usize {
    usize::try_from(
        (edge.length(strip) + window_button_gap())
            / (window_button_resting_length(edge) + window_button_gap()),
    )
    .expect("a strip holds a non-negative button count")
}

/// One program chip on the bar: groups all windows of a program into a single strip place (showing
/// a count and popup list when >1), or holds 0 windows as a launcher for a pinned program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BarEntry {
    /// Stable program-level identity for hover, drag, and popup anchors; outlives clicks that
    /// reorder windows.
    pub(super) slot: BarTarget,
    /// Every window this chip stands for, in the order the strip lists them.
    pub(super) windows: Vec<u64>,
    /// MRU window of the program (keyboard-focused or frontmost, not `windows[0]`), or `None` for
    /// unrunning pins; kept separate from `slot` so focus changes never rearrange the strip.
    pub(super) active: Option<u64>,
    pub(super) label: Rc<str>,
    pub(super) mark: WindowMark,
}

impl BarEntry {
    pub(super) fn window(&self) -> Option<u64> {
        self.active
    }

    pub(super) fn menu_target(&self) -> BarTarget {
        match self.window() {
            Some(window) => BarTarget::Window(window),
            None => self.slot.clone(),
        }
    }

    /// Resolves panels and open chips against either the slot or any member window, keeping a menu
    /// anchored to the program chip even if another window becomes active.
    pub(super) fn stands_for(&self, target: &BarTarget) -> bool {
        match target {
            BarTarget::Window(window) => self.windows.contains(window),
            BarTarget::Pinned(_) => self.slot == *target,
        }
    }
}

/// Shared global bar list across all outputs (each scrolls independently): pinned programs first in
/// pin order, then unpinned grouped by program at first window's order (decoupled from stacking
/// order so clicks and new windows never reshuffle buttons).
pub(super) fn bar_entries(state: &DesktopState) -> Vec<BarEntry> {
    let active = windows_on_active_desktop(state);
    let by_id = state
        .windows
        .iter()
        .filter(|window| window.mapped && active.contains(&window.id))
        .map(|window| (window.id, window))
        .collect::<BTreeMap<_, _>>();
    // Each window's program is worked out once here rather than once per pin,
    // because this whole list is rebuilt on every pointer report and a window's
    // program is one answer however many programs the bar is keeping.
    let listed_windows = bar_window_order(state)
        .into_iter()
        .filter_map(|window| by_id.get(&window).copied())
        .map(|window| (window, window_program(window)))
        .collect::<Vec<_>>();
    // Where each window stands in the desktop's stacking order, which is what
    // says which window of a program the person was last using. Taken once:
    // this whole list is rebuilt on every pointer report.
    let stacking = state
        .windows
        .iter()
        .enumerate()
        .map(|(at, window)| (window.id, at))
        .collect::<BTreeMap<_, _>>();
    // The place the keyboard is in, which is the window being typed into or the
    // place of the dialog being typed into. Taken once: this whole list is
    // rebuilt on every pointer report.
    let focused = focused_window_place(state);
    let listed_place = |slot: BarTarget, windows: &[&DesktopWindow]| BarEntry {
        slot,
        windows: windows.iter().map(|window| window.id).collect(),
        active: focused
            .filter(|focused| windows.iter().any(|window| window.id == *focused))
            .or_else(|| {
                windows
                    .iter()
                    .max_by_key(|window| stacking.get(&window.id).copied().unwrap_or(0))
                    .map(|window| window.id)
            }),
        label: window_label(windows[0]),
        mark: window_mark(windows[0]),
    };
    let pinned = pinned_programs(state);
    let mut listed = Vec::with_capacity(listed_windows.len() + pinned.len());
    for program in &pinned {
        let slot = BarTarget::Pinned(program.clone());
        let gathered = listed_windows
            .iter()
            .filter(|(_, of)| of.as_ref() == Some(program))
            .map(|(window, _)| *window)
            .collect::<Vec<_>>();
        if gathered.is_empty() {
            let look = pinned_program_look(program);
            listed.push(BarEntry {
                slot,
                windows: Vec::new(),
                active: None,
                label: look.label,
                mark: look.mark,
            });
            continue;
        }
        listed.push(listed_place(slot, &gathered));
    }
    // Group unpinned windows by program at their first window's position; windows with no program
    // identity (`None`) never merge with each other.
    let mut places: Vec<(Option<PinnedProgram>, Vec<&DesktopWindow>)> = Vec::new();
    for (window, of) in &listed_windows {
        if of.as_ref().is_some_and(|program| pinned.contains(program)) {
            continue;
        }
        match of {
            Some(program) => match places
                .iter_mut()
                .find(|(place, _)| place.as_ref() == Some(program))
            {
                Some((_, gathered)) => gathered.push(window),
                None => places.push((Some(program.clone()), vec![window])),
            },
            None => places.push((None, vec![window])),
        }
    }
    for (_, gathered) in &places {
        listed.push(listed_place(BarTarget::Window(gathered[0].id), gathered));
    }
    listed
}

/// Filtered bar window order excluding child dialogs; dialogs remain in `remembered_window_order`
/// so a window that sets and later drops a parent reclaims its original strip spot.
pub(super) fn bar_window_order(state: &DesktopState) -> Vec<u64> {
    // The drop-down terminal and the scratchpad are reached by their keys,
    // not by a button. The camera inset stands on every desktop already and
    // is reached where it stands.
    remembered_window_order(state)
        .into_iter()
        .filter(|window| {
            window_stands_alone(state, *window)
                && !reached_by_its_key(state, *window)
                && !is_camera_inset(state, *window)
        })
        .collect()
}

/// Full strip memory (remembered order, then newcomers by ID), retaining unlisted and parented
/// windows so dropping a parent restores their prior position.
pub(super) fn remembered_window_order(state: &DesktopState) -> Vec<u64> {
    let active = windows_on_active_desktop(state);
    let mut mapped = state
        .windows
        .iter()
        .filter(|window| window.mapped && active.contains(&window.id))
        .map(|window| window.id)
        .collect::<Vec<_>>();
    mapped.sort_unstable();
    let mut order = generation_state(state)
        .bar_order
        .iter()
        .copied()
        .filter(|window| mapped.binary_search(window).is_ok())
        .collect::<Vec<_>>();
    for window in mapped {
        if !order.contains(&window) {
            order.push(window);
        }
    }
    order
}

/// Prunes closed windows from `bar_order` and cancels stale drags; keeps an empty `bar_order` empty
/// (only first drag materializes it) so unreordered sessions preserve broker generation encoding.
pub(super) fn settle_bar_order(state: &mut DesktopState) {
    let active = windows_on_active_desktop(state);
    let mapped = state
        .windows
        .iter()
        .filter(|window| window.mapped && active.contains(&window.id))
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    let outputs = shell_outputs(state);
    let pinned = pinned_programs(state);
    let generation = generation_state(state);
    let order = generation
        .bar_order
        .iter()
        .copied()
        .filter(|window| mapped.contains(window))
        .collect::<Vec<_>>();
    let drag_stale = generation.bar_drag.as_ref().is_some_and(|drag| {
        let gone = match &drag.slot {
            BarTarget::Window(window) => !mapped.contains(window),
            BarTarget::Pinned(program) => !pinned.contains(program),
        };
        gone || !outputs
            .get(drag.output)
            .is_some_and(|output| output.shows_bar())
    });
    if order == generation.bar_order && !drag_stale {
        return;
    }
    update_generation_state(state, |generation| {
        generation.bar_order = order;
        if drag_stale {
            generation.bar_drag = None;
        }
    });
}

/// Materializes `remembered_window_order` (including unlisted and dialog windows) into `bar_order`
/// before a drag so dragging never erases a dialog's fallback spot.
pub(super) fn materialize_bar_order(state: &mut DesktopState) {
    let order = remembered_window_order(state);
    if generation_state(state).bar_order == order {
        return;
    }
    update_generation_state(state, |generation| {
        generation.bar_order = order;
    });
}

pub(super) fn move_in_list<T>(items: &mut Vec<T>, from: usize, to: usize) {
    if from == to || from >= items.len() || to >= items.len() {
        return;
    }
    let item = items.remove(from);
    items.insert(to, item);
}

/// Moves all `carried` windows as a contiguous run relative to `landed` (`forward` places them
/// after `landed`'s last window, otherwise before its first), coalescing scattered windows of a
/// program.
pub(super) fn move_group_in_list(
    order: &mut Vec<u64>,
    carried: &[u64],
    landed: &[u64],
    forward: bool,
) {
    if carried.iter().any(|window| landed.contains(window)) {
        return;
    }
    let mut moved = order.clone();
    moved.retain(|window| !carried.contains(window));
    let places = landed
        .iter()
        .filter_map(|window| moved.iter().position(|standing| standing == window));
    let Some(at) = (if forward {
        places.max().map(|last| last + 1)
    } else {
        places.min()
    }) else {
        return;
    };
    for (offset, window) in carried.iter().enumerate() {
        moved.insert(at + offset, *window);
    }
    *order = moved;
}

/// Reorders the dragged chip under the pointer; pinned programs (persistent) and unpinned windows
/// (session-local) stay in separate partitions and clamp at their boundary.
pub(super) fn continue_bar_button_drag(state: &mut DesktopState) {
    let Some(drag) = bar_button_drag_state(state) else {
        return;
    };
    note_bar_button_pointer(state.pointer);
    if !bar_button_press_is_carrying() {
        return;
    }
    materialize_bar_order(state);
    let Some(view) = displayed_bar_projection(state, drag.output) else {
        return;
    };
    let listed = view.entries.clone();
    let Some(output) = shell_outputs(state).get(drag.output).copied() else {
        update_generation_state(state, |generation| generation.bar_drag = None);
        return;
    };
    if !listed.iter().any(|entry| entry.slot == drag.slot) {
        update_generation_state(state, |generation| generation.bar_drag = None);
        return;
    }
    let _ = output;
    let local = view
        .buttons
        .iter()
        .position(|button| button.hitbox().contains(state.pointer))
        .unwrap_or_else(|| {
            if view.edge.along(state.pointer) < f64::from(view.edge.start(view.strip)) {
                0
            } else {
                view.buttons.len().saturating_sub(1)
            }
        });
    let Some(button) = view.buttons.get(local) else {
        return;
    };
    if !button.available {
        return;
    }
    let Some(index) = listed
        .iter()
        .position(|entry| entry.slot == button.entry.slot)
    else {
        return;
    };
    let dropped = &listed[index].slot;
    match &drag.slot {
        BarTarget::Pinned(dragged) => {
            let landed = match dropped {
                BarTarget::Pinned(program) => Some(program.clone()),
                // Past the last pin, which is as far as a pinned program goes.
                BarTarget::Window(_) => listed.iter().rev().find_map(|entry| match &entry.slot {
                    BarTarget::Pinned(program) => Some(program.clone()),
                    BarTarget::Window(_) => None,
                }),
            };
            let Some(landed) = landed.filter(|landed| landed != dragged) else {
                return;
            };
            let mut moved = false;
            update_persistent_state(state, |persistent| {
                let Some(from) = persistent.pinned.iter().position(|pin| pin == dragged) else {
                    return;
                };
                let Some(to) = persistent.pinned.iter().position(|pin| *pin == landed) else {
                    return;
                };
                move_in_list(&mut persistent.pinned, from, to);
                moved = true;
            });
            if moved {
                mark_bar_button_carried();
                reset_bar_projections();
            }
        }
        BarTarget::Window(_) => {
            let Some(from) = listed.iter().position(|entry| entry.slot == drag.slot) else {
                return;
            };
            // Before the first place standing for a window of its own, which
            // is as far left as a program nothing pinned goes.
            let Some(to) = (match dropped {
                BarTarget::Window(_) => Some(index),
                BarTarget::Pinned(_) => listed
                    .iter()
                    .position(|entry| matches!(entry.slot, BarTarget::Window(_))),
            })
            .filter(|to| *to != from) else {
                return;
            };
            // Every window of the place, not just the one the place is named
            // after: what the pointer is carrying is the program's chip, and
            // the windows behind it go where it goes.
            let carried = listed[from].windows.clone();
            let landed = listed[to].windows.clone();
            update_generation_state(state, |generation| {
                move_group_in_list(&mut generation.bar_order, &carried, &landed, to > from);
            });
            mark_bar_button_carried();
            reset_bar_projections();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WindowButton {
    pub(super) entry: BarEntry,
    pub(super) rectangle: Rect,
    pub(super) open: bool,
    pub(super) available: bool,
    pub(super) edge: BarEdge,
}

impl WindowButton {
    pub(super) fn hitbox(&self) -> Rect {
        window_strip_hitbox(self.edge, self.rectangle)
    }
}

/// What one output's bar is holding a chip open for. Every bar lists the same
/// things, so which bar is asked is what decides whether any chip of it is open
/// at all.
pub(super) fn open_bar_chip(state: &DesktopState, output: usize) -> Option<BarTarget> {
    generation_state(state)
        .bar_open
        .as_ref()
        .filter(|chip| chip.output == output)
        .map(|chip| chip.target.clone())
}

/// Updates `bar_open` against the drawn (expanded) layout rather than resting positions so
/// expanding chips don't flicker under the pointer and clicks match visual bounds; gaps between
/// chips preserve the open chip.
pub(super) fn settle_bar_open(state: &mut DesktopState) {
    let stored = generation_state(state).bar_open.clone();
    let listed = stored
        .as_ref()
        .and_then(|chip| displayed_bar_projection(state, chip.output))
        .map_or_else(|| bar_entries(state), |view| view.entries);
    let open = stored
        .clone()
        .filter(|chip| listed.iter().any(|entry| entry.stands_for(&chip.target)));
    // During a drag, lock `bar_open` to the dragged slot on `drag.output` even if the pointer
    // leaves that bar.
    let next = if let Some(drag) = bar_button_drag_state(state) {
        open.filter(|_| listed.iter().any(|entry| entry.slot == drag.slot))
            .map(|_| OpenChip {
                output: drag.output,
                target: drag.slot.clone(),
            })
    } else if open
        .as_ref()
        .is_some_and(|chip| pointer_holds_window_list(state, &listed, chip))
    {
        // The list a chip opened stands above the bar, off the strip entirely,
        // so the very motion that reaches for a window in it would otherwise
        // close the chip the list belongs to and take the list with it.
        open
    } else {
        bar_chip_under_pointer(state, &listed, open)
    };
    if next != stored {
        update_generation_state(state, |generation| {
            generation.bar_open = next;
            generation.window_list_scroll = None;
            generation.window_list_selected = None;
        });
    }
}

pub(super) fn bar_chip_under_pointer(
    state: &DesktopState,
    listed: &[BarEntry],
    open: Option<OpenChip>,
) -> Option<OpenChip> {
    let (index, output) = bar_at_pointer(state)?;
    window_strip(output)
        .is_some_and(|strip| window_strip_hitbox(output.edge, strip).contains(state.pointer))
        .then_some(())?;
    // Only this bar's own chip can be the one it has open, so crossing from one
    // screen's strip to another's reads the second one closed, which is what it
    // was while the pointer was elsewhere.
    let held = open
        .filter(|chip| chip.output == index)
        .map(|chip| chip.target);
    let _ = listed;
    let chips = displayed_window_buttons(state, index);
    if let Some(chip) = chips
        .iter()
        .find(|chip| chip.hitbox().contains(state.pointer))
    {
        if !chip.available {
            return held.map(|target| OpenChip {
                output: index,
                target,
            });
        }
        return Some(OpenChip {
            output: index,
            target: chip.entry.slot.clone(),
        });
    }
    // Keep open across inter-chip gaps so crossing a gap does not close and reflow chips.
    let covered = chips.first()?.hitbox().union(chips.last()?.hitbox());
    covered.contains(state.pointer).then_some(())?;
    held.map(|target| OpenChip {
        output: index,
        target,
    })
}

/// Lays out one output's bar buttons (independent scroll viewport; scrollbar in bottom margin keeps
/// chip height fixed). An `open` chip expands only into spare strip width; `full` mode widens all
/// chips evenly down to mark width before scrolling; column bars stay mark-only (labels use
/// `status_tip_layout`).
#[cfg(test)]
pub(super) fn window_buttons(
    output: ShellOutput,
    listed: &[BarEntry],
    open: Option<&BarTarget>,
    full: bool,
) -> Vec<WindowButton> {
    window_buttons_at(output, listed, open, full, 0)
}

pub(super) fn window_buttons_at(
    output: ShellOutput,
    listed: &[BarEntry],
    open: Option<&BarTarget>,
    full: bool,
    first: usize,
) -> Vec<WindowButton> {
    let Some(strip) = window_strip(output) else {
        return Vec::new();
    };
    let edge = output.edge;
    let capacity = strip_capacity(edge, strip).max(1);
    let first = first.min(listed.len().saturating_sub(capacity));
    let listed = &listed[first..(first + capacity).min(listed.len())];
    let count = i32::try_from(listed.len()).expect("window button count fits i32");
    let full = full || edge.is_side();
    let resting_width = if edge.is_side() {
        window_button_resting_length(edge)
    } else {
        window_button_resting_width(strip, listed.len(), full)
    };
    let resting = (count * (resting_width + window_button_gap()) - window_button_gap()).max(0);
    let open_width = if full {
        resting_width
    } else {
        resting_width + (strip.width - resting).clamp(0, window_button_width() - resting_width)
    };
    let mut start = edge.start(strip);
    listed
        .iter()
        .map(|entry| {
            let opened = open.is_some_and(|target| entry.stands_for(target));
            let width = if opened { open_width } else { resting_width };
            let rectangle = edge.span(strip, start, width);
            start += width + window_button_gap();
            WindowButton {
                entry: entry.clone(),
                rectangle,
                open: opened,
                available: true,
                edge,
            }
        })
        .collect()
}

/// What a press on some bar's button lands on, and the index of the output
/// whose bar carries that button. A menu opened from the button stands on that
/// bar, so which bar was pressed travels with the answer.
pub(super) fn window_button_at(state: &DesktopState) -> Option<(usize, BarEntry)> {
    let (index, _) = bar_at_pointer(state)?;
    displayed_window_buttons(state, index)
        .into_iter()
        .find(|button| button.hitbox().contains(state.pointer))
        .map(|button| (index, button.entry))
}

/// Arm reordering for the primary press on a bar button without activating
/// that button. Ordinary activation waits for a short still release; a hold
/// or a carry through the strip is not that click.
pub(super) fn arm_bar_button_drag(state: &mut DesktopState, button: u32) {
    if button != RESIZE_BUTTON {
        return;
    }
    let Some((output, entry)) = window_button_at(state) else {
        return;
    };
    materialize_bar_order(state);
    update_generation_state(state, |generation| {
        generation.bar_drag = Some(BarButtonDrag {
            slot: entry.slot,
            button,
            output,
        });
    });
    BAR_BUTTON_PRESS.with(|press| {
        *press.borrow_mut() = Some(BarButtonPress {
            at: state.pointer,
            pressed: bar_button_now(),
            carried: false,
        });
    });
}

#[cfg(test)]
pub(super) fn hold_bar_button_past_a_click() {
    BAR_BUTTON_PRESS.with(|press| {
        let mut press = press.borrow_mut();
        let Some(press) = press.as_mut() else {
            return;
        };
        press.pressed = bar_button_now()
            .checked_sub(BAR_BUTTON_CLICK_INTERVAL + Duration::from_millis(1))
            .expect("this machine has been up longer than one bar-chip click");
    });
}

/// Super+digit handler for strip slot `place`: focuses the program's MRU window, cycles statelessly
/// via current focus if already in a multi-window program (single-window stays focused), or
/// launches an unrunning pinned program on the pointer's output.
pub(super) fn reach_bar_place(state: &mut DesktopState, place: usize) -> DesktopAction {
    reset_bar_projections();
    let Some(entry) = bar_entries(state).into_iter().nth(place) else {
        return DesktopAction::None;
    };
    if let Some((output, _)) = pointed_bar_output(state) {
        reveal_bar_target(state, output, &entry.slot);
    }
    // Stepped from the place the keyboard is in rather than from the window
    // holding it, so a program whose dialog is up still walks on to its next
    // window instead of answering the same place twice.
    let keyboard = focused_window_place(state);
    let stepped = entry
        .windows
        .iter()
        .position(|window| Some(*window) == keyboard)
        .map(|at| entry.windows[(at + 1) % entry.windows.len()]);
    let Some(window) = stepped.or(entry.active) else {
        let BarTarget::Pinned(program) = &entry.slot else {
            return DesktopAction::None;
        };
        let Some((_, output)) = pointed_bar_output(state) else {
            return DesktopAction::None;
        };
        return launch_pinned_program(state, program, output);
    };
    reach_window(state, window);
    DesktopAction::None
}

/// Width bounds for client-controlled window titles so panels neither collapse nor span the screen.
pub(super) const WINDOW_LIST_MIN_WIDTH: i32 = 200;
pub(super) const WINDOW_LIST_MAX_WIDTH: i32 = 380;
/// How far a row stands inside the panel's own edge, so the lit row never
/// paints over the border around it.
pub(super) const WINDOW_LIST_ROW_INSET: i32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WindowListRow {
    pub(super) rectangle: Rect,
    pub(super) icon: Rect,
    pub(super) mark: WindowMark,
    pub(super) window: u64,
    pub(super) title: Rc<str>,
    pub(super) available: bool,
}

/// Everything an open window list draws and answers to. Drawing, hit testing
/// and the peek share one layout, so what stands on the screen is exactly what
/// the pointer is being read against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WindowListLayout {
    pub(super) panel: Rect,
    /// The bar between the panel and the chip. A chip stands clear of the
    /// bar's own edges, so reaching the list means crossing a few pixels of bar that belong to neither — and a chip that closed while
    /// the pointer crossed them would take the list away mid-reach.
    pub(super) bridge: Rect,
    pub(super) rows: Vec<WindowListRow>,
    pub(super) logical_rows: Vec<WindowListRow>,
    pub(super) viewport: PanelViewport,
}

pub(super) fn window_list_row_height() -> i32 {
    if menu_entry_height() > window_icon_height() {
        menu_entry_height()
    } else {
        window_icon_height()
    }
}

/// Computes popup layout (`None` if <2 windows), clamped inside screen bounds; when
/// height-constrained, anchors visible rows starting from the bar edge closest to the pointer.
fn window_list_layout_titles(
    output: ShellOutput,
    button: &WindowButton,
    listed: Vec<(u64, Rc<str>, WindowMark)>,
    scroll: Option<i32>,
) -> Option<WindowListLayout> {
    if listed.len() < 2 {
        return None;
    }
    let bar = bar_rect(output);
    let area = clear_of_bar(output);
    let widest = listed
        .iter()
        .map(|(_, title, _)| text_width(body_font(), title))
        .max()
        .unwrap_or(0);
    let width = (widest
        + WINDOW_LIST_ROW_INSET * 2
        + menu_row_padding() * 2
        + window_icon_width()
        + shell_metric(|s| s.window_icon_gap))
    .clamp(WINDOW_LIST_MIN_WIDTH, WINDOW_LIST_MAX_WIDTH)
    .min(area.width);
    let rows = i32::try_from(listed.len()).expect("a strip's window count fits i32");
    let full_height = menu_padding() * 2 + rows * window_list_row_height();
    let height = full_height.min(area.height);
    if height < menu_padding() * 2 + window_list_row_height() {
        return None;
    }
    let panel = panel_on_bar(
        output,
        width,
        height,
        PanelAlong::Start(output.edge.start(button.rectangle)),
    );
    let first_shown = output.edge.panel_edge();
    let viewport = panel_viewport(
        panel,
        rows * window_list_row_height(),
        first_shown,
        Some(scroll.map_or_else(
            || {
                if first_shown == PanelEdge::Top {
                    return 0.0;
                }
                f64::from(
                    (rows * window_list_row_height() - (panel.height - menu_padding() * 2)).max(0),
                )
            },
            f64::from,
        )),
    );
    let gutter = if viewport.scrollbar.is_some() {
        PANEL_SCROLL_GUTTER
    } else {
        0
    };
    let mut logical_rows = Vec::new();
    let mut visible = Vec::new();
    let mut y = panel.y + menu_padding() - viewport.offset;
    for (window, title, mark) in listed {
        let rectangle = Rect {
            x: panel.x + WINDOW_LIST_ROW_INSET,
            y,
            width: (panel.width - WINDOW_LIST_ROW_INSET * 2 - gutter).max(1),
            height: window_list_row_height(),
        };
        y += rectangle.height;
        let icon = Rect {
            x: rectangle.x + menu_row_padding(),
            y: rectangle.y + (rectangle.height - window_icon_height()) / 2,
            width: window_icon_width(),
            height: window_icon_height(),
        };
        let row = WindowListRow {
            rectangle,
            icon,
            mark,
            window,
            title,
            available: true,
        };
        if rectangle.y >= panel.y + menu_padding()
            && rectangle.bottom() <= panel.bottom() - menu_padding()
        {
            visible.push(row.clone());
        }
        logical_rows.push(row);
    }
    Some(WindowListLayout {
        panel,
        bridge: output.edge.bridge(bar, button.rectangle),
        rows: visible,
        logical_rows,
        viewport,
    })
}

pub(super) fn open_window_list(state: &DesktopState) -> Option<(usize, WindowListLayout)> {
    let generation = generation_state(state);
    if generation.locked()
        || generation.switcher.is_some()
        || generation.window_menu.is_some()
        || generation.bar_drag.is_some()
    {
        return None;
    }
    let chip = generation.bar_open.as_ref()?;
    if !shell_outputs(state)
        .get(chip.output)
        .is_some_and(|output| output.shows_bar())
    {
        return None;
    }
    displayed_bar_projection(state, chip.output)?
        .list
        .map(|layout| (chip.output, layout))
}

pub(super) fn pointer_holds_window_list(
    state: &DesktopState,
    listed: &[BarEntry],
    chip: &OpenChip,
) -> bool {
    let _ = listed;
    open_window_list(state)
        .filter(|(output, _)| *output == chip.output)
        .is_some_and(|(_, layout)| {
            layout.panel.contains(state.pointer) || layout.bridge.contains(state.pointer)
        })
}

pub(super) fn window_list_row_at(state: &DesktopState) -> Option<u64> {
    let (_, layout) = open_window_list(state)?;
    layout
        .rows
        .iter()
        .find(|row| row.available && row.rectangle.contains(state.pointer))
        .map(|row| row.window)
}

/// Synchronizes window peek with the pointer's current list row; must run on every settle (not only
/// pointer motion) because window open/close changes rows under a stationary pointer.
pub(super) fn settle_window_peek(state: &mut DesktopState) {
    if settle_task_drag_hover(state) {
        return;
    }
    let standing = generation_state(state).peek.clone();
    let wanted = window_list_row_at(state);
    let active = windows_on_active_desktop(state);
    match (standing, wanted) {
        (None, None) => {}
        (None, Some(window)) => {
            let peek = WindowPeek {
                window,
                away: state
                    .windows
                    .iter()
                    .filter(|window| active.contains(&window.id) && !window.presentation.shown)
                    .map(|window| window.id)
                    .collect(),
                restore_focus: state.focused_window,
            };
            show_one_window(state, &peek);
            update_generation_state(state, |generation| generation.peek = Some(peek));
        }
        // One peek following the pointer from row to row rather than two: what
        // the desktop goes back to is still what it looked like before the
        // first of those rows was ever reached.
        (Some(peek), Some(window)) => {
            let peek = WindowPeek { window, ..peek };
            show_one_window(state, &peek);
            if generation_state(state).peek.as_ref() != Some(&peek) {
                update_generation_state(state, |generation| generation.peek = Some(peek));
            }
        }
        (Some(peek), None) => end_window_peek(state, &peek, true),
    }
}

/// Hides all windows except `peek.window` and clears keyboard focus if held by a hidden window;
/// called on every settle because newly mapped windows arrive auto-focused by the broker.
pub(super) fn show_one_window(state: &mut DesktopState, peek: &WindowPeek) {
    let active = windows_on_active_desktop(state);
    for window in &mut state.windows {
        window.presentation.shown = active.contains(&window.id) && window.id == peek.window;
    }
    if state.focused_window != Some(peek.window) {
        state.focused_window = None;
    }
}

/// Restores pre-peek window visibility; `restore_focus` is `false` on row-click activation so focus
/// moves directly to the chosen window without bouncing.
pub(super) fn end_window_peek(state: &mut DesktopState, peek: &WindowPeek, restore_focus: bool) {
    let active = windows_on_active_desktop(state);
    for window in &mut state.windows {
        window.presentation.shown = active.contains(&window.id) && !peek.away.contains(&window.id);
    }
    if restore_focus
        && !generation_state(state).locked()
        && generation_state(state).authentication.is_none()
    {
        state.focused_window = peek
            .restore_focus
            .filter(|window| window_may_hold_focus(state, *window));
    }
    update_generation_state(state, |generation| generation.peek = None);
}

/// Returns minimized windows for bar styling; during a peek uses `peek.away` instead of live
/// visibility so other chips don't falsely appear minimized while hovering.
pub(super) fn bar_put_away_windows(state: &DesktopState) -> BTreeSet<u64> {
    match generation_state(state).peek.as_ref() {
        Some(peek) => peek.away.iter().copied().collect(),
        None => {
            let active = windows_on_active_desktop(state);
            state
                .windows
                .iter()
                .filter(|window| active.contains(&window.id) && !window.presentation.shown)
                .map(|window| window.id)
                .collect()
        }
    }
}

pub(super) fn open_window_menu_at_pointer(state: &mut DesktopState, output: usize, window: u64) {
    let at = state.pointer;
    reset_panel_scroll();
    forget_window_menu_layout();
    update_generation_state(state, |generation| {
        generation.bar_open = None;
        generation.menu_output = None;
        generation.window_menu = Some(WindowMenu {
            output,
            target: BarTarget::Window(window),
            at: Some(at),
            whole_chip: false,
            scroll: None,
        });
    });
}

/// Handles clicks in the popup window list (secondary click opens per-window menu anchored at
/// pointer since the row disappears). Always closes the list so the stationary pointer doesn't
/// immediately re-trigger peek.
pub(super) fn handle_window_list_press(
    state: &mut DesktopState,
    output: usize,
    layout: &WindowListLayout,
    button: u32,
) -> DesktopAction {
    if layout
        .rows
        .iter()
        .any(|row| !row.available && row.rectangle.contains(state.pointer))
    {
        return DesktopAction::None;
    }
    let pressed = layout
        .rows
        .iter()
        .find(|row| row.available && row.rectangle.contains(state.pointer))
        .map(|row| row.window);
    if let (CONTEXT_MENU_BUTTON, Some(window)) = (button, pressed) {
        // End peek with focus restoration before opening the context menu; inspecting a window must
        // not leave it soloed.
        if let Some(peek) = generation_state(state).peek.clone() {
            end_window_peek(state, &peek, true);
        }
        open_window_menu_at_pointer(state, output, window);
        return DesktopAction::None;
    }
    if let Some(peek) = generation_state(state).peek.clone() {
        end_window_peek(state, &peek, pressed.is_none());
    }
    update_generation_state(state, |generation| {
        generation.bar_open = None;
        generation.menu_output = None;
    });
    if let Some(window) = pressed {
        reach_window(state, window);
    }
    DesktopAction::None
}

/// One output's complete interaction projection. Automatic observations hold
/// its actions and geometry together; live authority is checked separately.
#[derive(Clone)]
pub(super) struct BarProjection {
    pub(super) entries: Vec<BarEntry>,
    pub(super) buttons: Vec<WindowButton>,
    pub(super) list: Option<WindowListLayout>,
    pub(super) strip: Rect,
    pub(super) edge: BarEdge,
    pub(super) first: usize,
    pub(super) capacity: usize,
    pub(super) scrollbar: Option<(Rect, Rect)>,
}

#[derive(Clone, PartialEq, Eq)]
struct BarObservation {
    entries: Vec<BarEntry>,
    titles: Vec<(u64, Rc<str>, WindowMark)>,
    open: Option<BarTarget>,
    full: bool,
    first: usize,
    list_scroll: Option<i32>,
}

struct HeldBarProjection {
    identity: (String, Rect, Rect, usize),
    shown: BarProjection,
    observed: BarObservation,
    shown_observation: BarObservation,
    held: seeddesk_ui::StableList<BarProjection>,
    revoked: BTreeSet<u64>,
    revoked_entries: Vec<BarTarget>,
}

thread_local! {
    static BAR_PROJECTIONS: RefCell<Vec<HeldBarProjection>> = const { RefCell::new(Vec::new()) };
    static BAR_PROJECTION_PRESS: RefCell<Option<String>> = const { RefCell::new(None) };
    static BAR_SCROLL_DRAG: RefCell<Option<(u32, String, f64)>> = const { RefCell::new(None) };
}

pub(super) fn reset_bar_projections() {
    BAR_PROJECTIONS.with(|views| views.borrow_mut().clear());
}

pub(super) fn reset_bar_projection_input() {
    SHELL_BUTTONS.with(|buttons| {
        let buttons = &mut *buttons.borrow_mut();
        if matches!(
            buttons.armed(),
            Some(ShellButtonTarget::Bar { .. } | ShellButtonTarget::WindowList { .. })
        ) {
            buttons.cancel();
        }
    });
    BAR_PROJECTION_PRESS.with(|press| *press.borrow_mut() = None);
    BAR_SCROLL_DRAG.with(|drag| *drag.borrow_mut() = None);
    reset_bar_projections();
}

pub(super) fn bar_entry_available(state: &DesktopState, entry: &BarEntry) -> bool {
    if let Some(window) = entry.active {
        return state
            .windows
            .iter()
            .any(|live| live.id == window && live.mapped)
            && windows_on_active_desktop(state).contains(&window);
    }
    match &entry.slot {
        BarTarget::Pinned(program) if entry.windows.is_empty() => {
            pinned_programs(state).contains(program)
                && pinned_program_look(program).launch.is_some()
        }
        _ => false,
    }
}

/// Pinned chips remain menu-accessible (secondary button, Menu, Shift+F10) even when unlaunchable
/// (missing recipe or reloading catalog) so the user can always unpin them.
pub(super) fn bar_entry_keeps_its_menu(state: &DesktopState, entry: &BarEntry) -> bool {
    if bar_entry_available(state, entry) {
        return true;
    }
    match &entry.slot {
        BarTarget::Pinned(program) => {
            entry.active.is_none()
                && entry.windows.is_empty()
                && pinned_programs(state).contains(program)
        }
        BarTarget::Window(_) => false,
    }
}

fn build_bar_projection(
    output: ShellOutput,
    observation: &BarObservation,
) -> Option<BarProjection> {
    let strip = window_strip(output)?;
    let edge = output.edge;
    let capacity = strip_capacity(edge, strip).max(1);
    let count = observation.entries.len();
    let first = observation.first.min(count.saturating_sub(capacity));
    let buttons = window_buttons_at(
        output,
        &observation.entries,
        observation.open.as_ref(),
        observation.full,
        first,
    );
    let list = observation
        .open
        .as_ref()
        .and_then(|target| {
            buttons
                .iter()
                .find(|button| button.entry.stands_for(target))
        })
        .and_then(|button| {
            let titles = button
                .entry
                .windows
                .iter()
                .filter_map(|id| {
                    observation
                        .titles
                        .iter()
                        .find(|(window, _, _)| window == id)
                        .cloned()
                })
                .collect();
            window_list_layout_titles(output, button, titles, observation.list_scroll)
        });
    let scrollbar = (count > capacity).then(|| {
        let length = edge.length(strip);
        let track = edge.span(
            edge.strip(bar_rect(output), window_button_margin().clamp(1, 3)),
            edge.start(strip),
            length,
        );
        let held = ((length as usize * capacity / count) as i32)
            .max(24)
            .min(length);
        let start =
            edge.start(strip) + ((length - held) as usize * first / (count - capacity)) as i32;
        (track, edge.span(track, start, held))
    });
    Some(BarProjection {
        entries: observation.entries.clone(),
        buttons,
        list,
        strip,
        edge,
        first,
        capacity,
        scrollbar,
    })
}

fn bar_observation(state: &DesktopState, index: usize, name: &str) -> BarObservation {
    let generation = generation_state(state);
    let live = bar_entries(state);
    let open = open_bar_chip(state, index);
    let first = generation
        .bar_scroll
        .get(name)
        .map_or(0, |scroll| scroll.first);
    let titles = live
        .iter()
        .flat_map(|entry| entry.windows.iter())
        .filter_map(|id| {
            state
                .windows
                .iter()
                .find(|window| window.id == *id)
                .map(|window| (*id, switcher_title(window), window_mark(window)))
        })
        .collect();
    BarObservation {
        entries: live,
        titles,
        open,
        full: full_window_buttons(state),
        first,
        list_scroll: if open_bar_chip(state, index).is_some() {
            generation.window_list_scroll
        } else {
            None
        },
    }
}

fn synchronize_bar_projection(state: &DesktopState, index: usize) -> Option<BarProjection> {
    let output = shell_outputs(state).get(index).copied()?;
    let name = bar_output_name(state, index)?;
    let generation = generation_state(state);
    if generation.locked() || window_strip(output).is_none() {
        cancel_bar_projection_target(&name);
        BAR_PROJECTIONS.with(|views| views.borrow_mut().retain(|view| view.identity.0 != name));
        return None;
    }
    let strip = window_strip(output)?;
    let identity = (
        name.clone(),
        output.rectangle,
        strip,
        active_virtual_desktop(state),
    );
    let observation = bar_observation(state, index, &name);
    BAR_PROJECTIONS.with(|views| {
        let mut views = views.borrow_mut();
        views.retain(|view| {
            let retained = (0..state.outputs.len())
                .filter_map(|index| bar_output_name(state, index))
                .any(|name| name == view.identity.0);
            if !retained {
                cancel_bar_projection_target(&view.identity.0);
            }
            retained
        });
        let existing = views.iter().position(|view| view.identity.0 == name);
        let reset = existing.is_none_or(|at| views[at].identity != identity);
        if reset {
            if existing.is_some_and(|at| views[at].identity != identity) {
                cancel_bar_projection_target(&name);
            }
            let projection = build_bar_projection(output, &observation)?;
            if let Some(at) = existing {
                views.remove(at);
            }
            views.push(HeldBarProjection {
                identity,
                shown: projection,
                observed: observation.clone(),
                shown_observation: observation.clone(),
                held: seeddesk_ui::StableList::default(),
                revoked: BTreeSet::new(),
                revoked_entries: Vec::new(),
            });
        }
        let view = views.iter_mut().find(|view| view.identity.0 == name)?;
        let mut shown_observation = view.shown_observation.clone();
        shown_observation.open = observation.open.clone();
        shown_observation.full = observation.full;
        shown_observation.first = observation.first;
        shown_observation.list_scroll = observation.list_scroll;
        if shown_observation != view.shown_observation {
            view.shown = build_bar_projection(output, &shown_observation)?;
            view.shown_observation = shown_observation;
        }
        let over = output.shows_bar()
            && (window_strip_hitbox(view.shown.edge, view.shown.strip).contains(state.pointer)
                || view.shown.list.as_ref().is_some_and(|list| {
                    list.panel.contains(state.pointer) || list.bridge.contains(state.pointer)
                }));
        let pressed = BAR_PROJECTION_PRESS.with(|press| press.borrow().as_ref() == Some(&name))
            || generation
                .bar_drag
                .as_ref()
                .is_some_and(|drag| drag.output == index)
            || BAR_SCROLL_DRAG.with(|drag| {
                drag.borrow()
                    .as_ref()
                    .is_some_and(|(_, held, _)| *held == name)
            });
        if pressed {
            view.held.press(());
        } else {
            view.held.release();
        }
        if let Some(update) = view.held.pointer(over) {
            view.shown = update;
            view.shown_observation = view.observed.clone();
            view.revoked.clear();
            view.revoked_entries.clear();
        }
        if view.observed != observation {
            let projection = build_bar_projection(output, &observation)?;
            view.observed = observation;
            if let Some(update) = view.held.offer(projection) {
                view.shown = update;
                view.shown_observation = view.observed.clone();
                view.revoked.clear();
                view.revoked_entries.clear();
            }
        }
        let mut shown = view.shown.clone();
        for entry in &shown.entries {
            if !bar_entry_available(state, entry) && !view.revoked_entries.contains(&entry.slot) {
                view.revoked_entries.push(entry.slot.clone());
            }
        }
        for button in &mut shown.buttons {
            button.available = bar_entry_available(state, &button.entry)
                && !view.revoked_entries.contains(&button.entry.slot);
        }
        if let Some(list) = shown.list.as_mut() {
            let live = windows_on_active_desktop(state);
            for row in list.rows.iter_mut().chain(list.logical_rows.iter_mut()) {
                if !live.contains(&row.window)
                    || !state
                        .windows
                        .iter()
                        .any(|window| window.id == row.window && window.mapped)
                {
                    view.revoked.insert(row.window);
                }
                row.available = !view.revoked.contains(&row.window);
            }
        }
        Some(shown)
    })
}

/// Only explicit real-pointer synchronization changes hover protection.
pub(super) fn synchronize_bar_projections(state: &DesktopState) {
    for index in 0..state.outputs.len() {
        let _ = synchronize_bar_projection(state, index);
    }
}

pub(super) fn displayed_bar_projection(
    state: &DesktopState,
    index: usize,
) -> Option<BarProjection> {
    let output = shell_outputs(state).get(index).copied()?;
    let name = bar_output_name(state, index)?;
    let generation = generation_state(state);
    if generation.locked() || !output.bar {
        return None;
    }
    let strip = window_strip(output)?;
    let identity = (
        name.clone(),
        output.rectangle,
        strip,
        active_virtual_desktop(state),
    );
    BAR_PROJECTIONS.with(|views| {
        let views = views.borrow();
        let Some(view) = views.iter().find(|view| view.identity == identity) else {
            return build_bar_projection(output, &bar_observation(state, index, &name));
        };
        let mut observation = view.shown_observation.clone();
        observation.open = open_bar_chip(state, index);
        observation.full = full_window_buttons(state);
        observation.first = generation
            .bar_scroll
            .get(&name)
            .map_or(0, |scroll| scroll.first);
        observation.list_scroll = observation.open.as_ref().and(generation.window_list_scroll);
        let mut shown = if observation == view.shown_observation {
            view.shown.clone()
        } else {
            build_bar_projection(output, &observation)?
        };
        for button in &mut shown.buttons {
            button.available = bar_entry_available(state, &button.entry)
                && !view.revoked_entries.contains(&button.entry.slot);
        }
        if let Some(list) = &mut shown.list {
            for row in list.rows.iter_mut().chain(list.logical_rows.iter_mut()) {
                row.available = !view.revoked.contains(&row.window)
                    && state
                        .windows
                        .iter()
                        .any(|window| window.id == row.window && window.mapped)
                    && windows_on_active_desktop(state).contains(&row.window);
            }
        }
        Some(shown)
    })
}

pub(super) fn displayed_window_buttons(state: &DesktopState, index: usize) -> Vec<WindowButton> {
    displayed_bar_projection(state, index).map_or_else(Vec::new, |view| view.buttons)
}

pub(super) fn bar_projection_button(state: &DesktopState, pressed: bool) {
    if !pressed {
        BAR_PROJECTION_PRESS.with(|press| *press.borrow_mut() = None);
        synchronize_bar_projections(state);
        return;
    }
    for index in 0..state.outputs.len() {
        if let Some(view) = displayed_bar_projection(state, index) {
            if window_strip_hitbox(view.edge, view.strip).contains(state.pointer)
                || view.list.as_ref().is_some_and(|list| {
                    list.panel.contains(state.pointer) || list.bridge.contains(state.pointer)
                })
            {
                BAR_PROJECTION_PRESS
                    .with(|press| *press.borrow_mut() = bar_output_name(state, index));
                return;
            }
        }
    }
}

pub(super) fn set_bar_first(state: &mut DesktopState, index: usize, first: usize) {
    let Some(view) = displayed_bar_projection(state, index) else {
        return;
    };
    let Some(name) = bar_output_name(state, index) else {
        return;
    };
    let first = first.min(view.entries.len().saturating_sub(view.capacity));
    update_generation_state(state, |generation| {
        generation.bar_scroll.entry(name).or_default().first = first
    });
}

pub(super) fn reveal_bar_target(state: &mut DesktopState, index: usize, target: &BarTarget) {
    let Some(view) = displayed_bar_projection(state, index) else {
        return;
    };
    let Some(at) = view
        .entries
        .iter()
        .position(|entry| entry.stands_for(target))
    else {
        return;
    };
    let first = if at < view.first {
        at
    } else if at >= view.first + view.capacity {
        at + 1 - view.capacity
    } else {
        view.first
    };
    set_bar_first(state, index, first);
}

pub(super) fn scroll_window_bar(state: &mut DesktopState, vertical: f64) -> bool {
    let Some((index, _)) = bar_at_pointer(state) else {
        return false;
    };
    let Some(view) = displayed_bar_projection(state, index) else {
        return false;
    };
    if !window_strip_hitbox(view.edge, view.strip).contains(state.pointer) {
        return false;
    }
    if !vertical.is_finite() || view.scrollbar.is_none() {
        return true;
    }
    let name = bar_output_name(state, index).expect("a displayed bar has an output");
    let remainder = generation_state(state)
        .bar_scroll
        .get(&name)
        .map_or(0.0, |scroll| scroll.remainder);
    let travel = remainder + vertical * 3.0;
    let steps = travel.trunc();
    update_generation_state(state, |generation| {
        generation.bar_scroll.entry(name).or_default().remainder = travel - steps
    });
    let first = (view.first as f64 + steps)
        .clamp(0.0, view.entries.len().saturating_sub(view.capacity) as f64)
        as usize;
    set_bar_first(state, index, first);
    true
}

pub(super) fn bar_scroll_button(state: &mut DesktopState, button: u32) -> bool {
    let Some((index, _)) = bar_at_pointer(state) else {
        return false;
    };
    let Some(view) = displayed_bar_projection(state, index) else {
        return false;
    };
    let Some((_, thumb)) = view.scrollbar else {
        return false;
    };
    let edge = view.edge;
    // The margin between the chips and the screen edge the track stands in.
    let reach = edge.strip(
        edge.reaching_out(view.strip, window_button_margin().max(1)),
        window_button_margin().max(1),
    );
    if !reach.contains(state.pointer) {
        return false;
    }
    if button == PRIMARY_POINTER_BUTTON {
        if thumb.contains(state.pointer) {
            BAR_SCROLL_DRAG.with(|drag| {
                *drag.borrow_mut() = Some((
                    button,
                    bar_output_name(state, index).expect("a displayed bar has an output"),
                    edge.along(state.pointer) - f64::from(edge.start(thumb)),
                ))
            });
        } else {
            let first = if edge.along(state.pointer) < f64::from(edge.start(thumb)) {
                view.first.saturating_sub(view.capacity)
            } else {
                view.first.saturating_add(view.capacity)
            };
            set_bar_first(state, index, first);
        }
    }
    true
}

pub(super) fn continue_bar_scroll_drag(state: &mut DesktopState) -> bool {
    let Some((_, name, grip)) = BAR_SCROLL_DRAG.with(|drag| drag.borrow().clone()) else {
        return false;
    };
    let Some(index) = (0..state.outputs.len())
        .find(|index| bar_output_name(state, *index).as_ref() == Some(&name))
    else {
        BAR_SCROLL_DRAG.with(|drag| *drag.borrow_mut() = None);
        return false;
    };
    let Some(view) = displayed_bar_projection(state, index) else {
        return false;
    };
    let Some((track, thumb)) = view.scrollbar else {
        return true;
    };
    let edge = view.edge;
    let fraction = (edge.along(state.pointer) - grip - f64::from(edge.start(track)))
        / f64::from((edge.length(track) - edge.length(thumb)).max(1));
    let first = (fraction * view.entries.len().saturating_sub(view.capacity) as f64)
        .max(0.0)
        .round() as usize;
    set_bar_first(state, index, first);
    true
}

pub(super) fn end_bar_scroll_drag(button: u32) {
    BAR_SCROLL_DRAG.with(|drag| {
        let mut drag = drag.borrow_mut();
        if drag.as_ref().is_some_and(|(held, _, _)| *held == button) {
            *drag = None;
        }
    });
}

pub(super) fn bar_output_name(state: &DesktopState, index: usize) -> Option<String> {
    let rectangle = state.outputs.get(index)?;
    Some(state.displays.get(index).map_or_else(
        || {
            format!(
                "output:{}:{}:{}:{}",
                rectangle.x, rectangle.y, rectangle.width, rectangle.height
            )
        },
        |display| display.name.clone(),
    ))
}

pub(super) fn bar_identity(state: &DesktopState, entry: &BarEntry) -> String {
    let program = match &entry.slot {
        BarTarget::Pinned(program) => Some(program.clone()),
        _ => entry.windows.iter().find_map(|id| {
            state
                .windows
                .iter()
                .find(|window| window.id == *id)
                .and_then(window_program)
        }),
    };
    match program {
        Some(program) => format!(
            "bar-program:{}",
            serde_json::to_string(&program).expect("a bar identity serializes")
        ),
        None => format!(
            "bar-window:{}",
            entry
                .active
                .or_else(|| entry.windows.first().copied())
                .unwrap_or(0)
        ),
    }
}

pub(super) fn settle_bar_scroll_state(state: &mut DesktopState) {
    let names = (0..state.outputs.len())
        .filter_map(|index| bar_output_name(state, index))
        .collect::<BTreeSet<_>>();
    BAR_PROJECTIONS.with(|views| {
        views.borrow_mut().retain(|view| {
            let keep = names.contains(&view.identity.0);
            if !keep {
                cancel_bar_projection_target(&view.identity.0);
            }
            keep
        })
    });
    let entries = bar_entries(state);
    let mut generation = owned_generation_state(state);
    let before = generation.bar_scroll.clone();
    generation.bar_scroll.retain(|name, _| names.contains(name));
    for (index, output) in shell_outputs(state).into_iter().enumerate() {
        let Some(name) = bar_output_name(state, index) else {
            continue;
        };
        if let Some(scroll) = generation.bar_scroll.get_mut(&name) {
            let capacity =
                window_strip(output).map_or(0, |strip| strip_capacity(output.edge, strip));
            let shown_count = BAR_PROJECTIONS.with(|views| {
                views
                    .borrow()
                    .iter()
                    .find(|view| view.identity.0 == name)
                    .map_or(entries.len(), |view| view.shown.entries.len())
            });
            scroll.first = scroll.first.min(shown_count.saturating_sub(capacity));
            if !scroll.remainder.is_finite() || scroll.remainder.abs() >= 1.0 {
                scroll.remainder = 0.0;
            }
            if scroll
                .target
                .as_ref()
                .is_some_and(|target| !entries.iter().any(|entry| entry.stands_for(target)))
            {
                scroll.target = None;
            }
        }
    }
    let bad_list = generation
        .window_list_scroll
        .is_some_and(|offset| offset < 0);
    if bad_list {
        generation.window_list_scroll = None;
    }
    if before != generation.bar_scroll || bad_list {
        write_generation_state(state, generation);
    }
}

pub(super) fn bar_keyboard_entries(
    state: &DesktopState,
) -> Vec<(usize, BarTarget, WidgetInventoryNode)> {
    let mut entries = Vec::new();
    for output in 0..state.outputs.len() {
        let Some(view) = displayed_bar_projection(state, output) else {
            continue;
        };
        for (index, entry) in view.entries.iter().enumerate() {
            let name = bar_output_name(state, output).expect("a projection names its output");
            let revoked = BAR_PROJECTIONS.with(|views| {
                views
                    .borrow()
                    .iter()
                    .find(|view| view.identity.0 == name)
                    .is_some_and(|view| view.revoked_entries.contains(&entry.slot))
            });
            // A pinned program the desktop cannot start stays on the ring,
            // drawn and named as unavailable, because its menu is the way to
            // unpin it; Enter on it presses nothing.
            let launches = !revoked && bar_entry_available(state, entry);
            if !launches && !bar_entry_keeps_its_menu(state, entry) {
                continue;
            }
            let rectangle = view
                .buttons
                .iter()
                .find(|button| button.entry.slot == entry.slot)
                .map_or(
                    {
                        let length = window_button_resting_length(view.edge);
                        view.edge.span(
                            view.strip,
                            view.edge.start(view.strip)
                                + index as i32 * (length + window_button_gap()),
                            length,
                        )
                    },
                    |button| button.hitbox(),
                );
            let (label, role) = if entry.active.is_some() {
                (format!("{} window", entry.label), "window_button")
            } else {
                (format!("{} program", entry.label), "pinned_program_button")
            };
            let identity = format!("bar:{name}:{}", bar_identity(state, entry));
            let mut node = keyboard_inventory_node(
                widget_node(
                    label,
                    role,
                    launches,
                    rectangle,
                    vec![BAR_CHIP_DRAW.source()],
                ),
                Some(identity),
            );
            node.interaction.enabled = launches;
            entries.push((output, entry.slot.clone(), node));
        }
    }
    entries
}

pub(super) fn reveal_bar_ring_node(state: &mut DesktopState, node: &WidgetInventoryNode) {
    if let Some((output, target, _)) =
        bar_keyboard_entries(state)
            .into_iter()
            .find(|(_, _, offered)| {
                offered.control_id.is_some() && offered.control_id == node.control_id
            })
    {
        reveal_bar_target(state, output, &target);
        let Some(name) = bar_output_name(state, output) else {
            return;
        };
        update_generation_state(state, |generation| {
            generation.bar_scroll.entry(name).or_default().target = Some(target)
        });
    }
}

pub(super) fn window_list_keyboard_entries(
    state: &DesktopState,
) -> Option<Vec<WidgetInventoryNode>> {
    let (_, layout) = open_window_list(state)?;
    Some(
        layout
            .logical_rows
            .iter()
            .filter(|row| row.available)
            .map(|row| {
                keyboard_inventory_node(
                    widget_node(
                        row.title.to_string(),
                        "list_item",
                        true,
                        row.rectangle,
                        vec![WINDOW_LIST_DRAW.source()],
                    ),
                    Some(format!("window-list:{}", row.window)),
                )
            })
            .collect(),
    )
}

pub(super) fn reveal_window_list_ring_node(state: &mut DesktopState, node: &WidgetInventoryNode) {
    let Some((_, layout)) = open_window_list(state) else {
        return;
    };
    let Some(row) = layout.logical_rows.iter().find(|row| {
        row.available
            && node.control_id.as_deref() == Some(format!("window-list:{}", row.window).as_str())
    }) else {
        return;
    };
    let window = row.window;
    reveal_panel_rectangle(state, layout.panel, &layout.viewport, row.rectangle);
    update_generation_state(state, |generation| {
        generation.window_list_selected = Some(window)
    });
}

fn cancel_bar_projection_target(name: &str) {
    BAR_PROJECTION_PRESS.with(|press| {
        if press.borrow().as_deref() == Some(name) {
            *press.borrow_mut() = None;
        }
    });
    BAR_SCROLL_DRAG.with(|drag| {
        if drag
            .borrow()
            .as_ref()
            .is_some_and(|(_, owner, _)| owner == name)
        {
            *drag.borrow_mut() = None;
        }
    });
    SHELL_BUTTONS.with(|buttons| {
        let buttons = &mut *buttons.borrow_mut();
        if matches!(buttons.armed(), Some(ShellButtonTarget::Bar { name: owner, .. } | ShellButtonTarget::WindowList { name: owner, .. }) if owner == name) {
            buttons.cancel();
            let _ = take_bar_button_press();
        }
    });
}

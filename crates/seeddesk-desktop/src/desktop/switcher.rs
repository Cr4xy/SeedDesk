use super::*;

// Alt+Tab switcher policy lives wholly in the generation over key transitions forwarded by the
// broker (which tracks no switcher, modifier-hold, or MRU state).
// MRU order comes from the generation's window stack (focus raises), and keyboard and pointer
// manipulate one shared selection.

/// Captured art and identity; a departed window retains this slot until the
/// panel is no longer in use. Nothing here survives generation replacement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SwitcherSlot {
    pub(super) window: u64,
    pub(super) title: Rc<str>,
    pub(super) mark: WindowMark,
}

#[derive(Default)]
struct SwitcherPresentation {
    shown: Rc<Vec<SwitcherSlot>>,
    observed: Rc<Vec<SwitcherSlot>>,
    output: Option<String>,
    held: seeddesk_ui::stable_list::StableList<Rc<Vec<SwitcherSlot>>>,
}

thread_local! {
    static SWITCHER_PRESENTATION: RefCell<SwitcherPresentation> = RefCell::new(SwitcherPresentation::default());
}

pub(super) fn reset_switcher_presentation() {
    SHELL_BUTTONS.with(|buttons| {
        let buttons = &mut *buttons.borrow_mut();
        if matches!(buttons.armed(), Some(ShellButtonTarget::Switcher { .. })) {
            buttons.cancel();
        }
    });
    SWITCHER_PRESENTATION.with(|shown| {
        let shown = &mut *shown.borrow_mut();
        if shown.output.is_some()
            || !shown.shown.is_empty()
            || shown.held.protected()
            || shown.held.pending().is_some()
        {
            *shown = SwitcherPresentation::default();
        }
    });
}

#[cfg(test)]
pub(super) fn switcher_presentation_protected() -> bool {
    SWITCHER_PRESENTATION.with(|shown| shown.borrow().held.protected())
}

fn capture_switcher_slots(state: &DesktopState, order: &[u64]) -> Rc<Vec<SwitcherSlot>> {
    let windows = state
        .windows
        .iter()
        .map(|window| (window.id, window))
        .collect::<std::collections::HashMap<_, _>>();
    let previous = SWITCHER_PRESENTATION.with(|shown| shown.borrow().observed.clone());
    let previous = previous
        .iter()
        .map(|slot| (slot.window, slot))
        .collect::<std::collections::HashMap<_, _>>();
    Rc::new(
        order
            .iter()
            .map(|id| {
                windows.get(id).map_or_else(
                    || SwitcherSlot {
                        window: *id,
                        title: Rc::from(UNNAMED_WINDOW_LABEL),
                        mark: WindowMark::Art(WindowIcon::Plain),
                    },
                    |window| SwitcherSlot {
                        window: *id,
                        title: previous
                            .get(id)
                            .filter(|slot| {
                                !window.title.trim().is_empty()
                                    && slot.title.as_ref() == window.title.trim()
                            })
                            .map_or_else(|| switcher_title(window), |slot| slot.title.clone()),
                        mark: window_mark(window),
                    },
                )
            })
            .collect(),
    )
}

pub(super) fn hold_switcher_press(state: &DesktopState) {
    if switcher_panel(state).is_some_and(|panel| panel.contains(state.pointer)) {
        SWITCHER_PRESENTATION.with(|shown| shown.borrow_mut().held.press(()));
    }
}

pub(super) fn release_switcher_press(state: &mut DesktopState) {
    SWITCHER_PRESENTATION.with(|shown| {
        let _ = shown.borrow_mut().held.release();
    });
    let generation = generation_state(state);
    settle_switcher(state, &generation);
}

/// Motion owned by another shell surface still ends rectangular protection.
/// The ordinary switcher motion path has already settled this observation.
pub(super) fn switcher_snapshot_pending() -> bool {
    SWITCHER_PRESENTATION.with(|shown| shown.borrow().held.pending().is_some())
}

pub(super) fn apply_ready_switcher_snapshot(state: &mut DesktopState) {
    if SWITCHER_PRESENTATION.with(|shown| shown.borrow().held.pending().is_some()) {
        let generation = generation_state(state);
        settle_switcher(state, &generation);
    }
}

pub(super) fn switcher_state(state: &DesktopState) -> Option<Switcher> {
    generation_state(state).switcher.clone()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SwitcherEnd {
    Switch,
    Cancel,
}

/// Switcher walk order: focused window first, then front-to-back, including withheld windows
/// (restored by [`reach_window`]).
/// Excludes unpainted windows and child dialogs (reached via their parent window).
pub(super) fn switcher_order(state: &DesktopState) -> Vec<u64> {
    let active = windows_on_active_desktop(state);
    let mut order = state
        .windows
        .iter()
        .rev()
        .filter(|window| {
            // The drop-down terminal and the scratchpad are reached by their
            // keys, not by the walk, and the camera inset never holds the
            // keyboard the walk hands on.
            window.mapped
                && active.contains(&window.id)
                && window_stands_alone(state, window.id)
                && !reached_by_its_key(state, window.id)
                && !is_camera_inset(state, window.id)
        })
        .map(|window| window.id)
        .collect::<Vec<_>>();
    if let Some(focused) =
        focused_window_place(state).and_then(|focused| order.iter().position(|id| *id == focused))
    {
        let window = order.remove(focused);
        order.insert(0, window);
    }
    order
}

/// Places the switcher on the pointer's output (matching the snipping tool), not the
/// keyboard-focused output.
/// Falls back to output 0 only if the pointer is outside all outputs (normally prevented by the
/// broker clamp), or `None` if no outputs exist.
pub(super) fn switcher_output(state: &DesktopState) -> Option<usize> {
    state
        .outputs
        .iter()
        .position(|output| output.contains(state.pointer))
        .or_else(|| (!state.outputs.is_empty()).then_some(0))
}

/// Opens the switcher one step forward or backward.
/// No-op for <=1 window or locked, auth, or snipping-tool sessions so the key falls through to
/// other handlers.
pub(super) fn open_switcher(state: &mut DesktopState, backward: bool) {
    let generation = generation_state(state);
    if generation.locked()
        || generation.authentication.is_some()
        || generation.snip.is_some()
        || generation.widget_picker.is_some()
    {
        return;
    }
    let Some(output) = switcher_output(state) else {
        return;
    };
    let order = switcher_order(state);
    let Some(last) = order.len().checked_sub(1).filter(|last| *last > 0) else {
        return;
    };
    let index = if backward { last } else { 1 };
    let first = switcher_run(
        0,
        index,
        switcher_listed_on(state, output, order.len()),
        order.len(),
    );
    let slots = capture_switcher_slots(state, &order);
    SWITCHER_PRESENTATION.with(|shown| {
        *shown.borrow_mut() = SwitcherPresentation {
            shown: slots.clone(),
            observed: slots,
            output: state
                .displays
                .get(output)
                .map(|display| display.name.clone()),
            ..SwitcherPresentation::default()
        }
    });
    update_generation_state(state, |generation| {
        generation.switcher = Some(Switcher {
            retain_window: None,
            output,
            order,
            index,
            first,
        });
        generation.notification_center = None;
    });
}

pub(super) fn step_switcher(state: &mut DesktopState, backward: bool) {
    let Some(mut switcher) = switcher_state(state) else {
        open_switcher(state, backward);
        return;
    };
    let count = switcher.order.len();
    if count == 0 {
        return;
    }
    switcher.index = switcher.index.min(count - 1);
    let live = switcher_order(state)
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    let Some(index) = (1..=count)
        .map(|step| {
            if backward {
                (switcher.index + count - step % count) % count
            } else {
                (switcher.index + step) % count
            }
        })
        .find(|index| live.contains(&switcher.order[*index]))
    else {
        return;
    };
    switcher.index = index;
    switcher.first = switcher_run(
        switcher.first,
        switcher.index,
        switcher_listed_on(state, switcher.output, count),
        count,
    );
    update_generation_state(state, |generation| generation.switcher = Some(switcher));
}

/// Moves selection to `window` without scrolling `first`, so the list does not shift under the
/// pointer.
pub(super) fn aim_switcher(state: &mut DesktopState, switcher: &Switcher, window: u64) {
    let Some(index) = switcher.order.iter().position(|id| *id == window) else {
        return;
    };
    if index == switcher.index || !switcher_order(state).contains(&window) {
        return;
    }
    update_generation_state(state, |generation| {
        if let Some(switcher) = generation.switcher.as_mut() {
            switcher.index = index;
        }
    });
}

pub(super) fn close_switcher(state: &mut DesktopState, end: SwitcherEnd) {
    let Some(switcher) = switcher_state(state) else {
        return;
    };
    update_generation_state(state, |generation| generation.switcher = None);
    reset_switcher_presentation();
    if end == SwitcherEnd::Cancel {
        return;
    }
    if let Some(target) = switcher
        .order
        .get(switcher.index)
        .copied()
        .filter(|id| switcher_order(state).contains(id))
    {
        let outgoing = state.focused_window;
        // A window the desktop was withholding is what switching to it brings
        // back, and a dialog it opened is what switching to it lands on, so
        // this is `reach_window` rather than a bare raise.
        reach_window(state, target);
        if switcher.retain_window == outgoing && outgoing != state.focused_window {
            let destination = state
                .windows
                .iter()
                .find(|window| Some(window.id) == state.focused_window);
            let connection = destination.map(|window| window.client_connection);
            if let Some(window) = state
                .windows
                .iter_mut()
                .find(|window| Some(window.id) == outgoing)
            {
                window.presentation.retain_focus = window.client_connection != 0
                    && connection.is_some_and(|connection| {
                        connection != 0 && connection != window.client_connection
                    });
            }
        }
    }
}

/// Offer the newest live order without moving displayed slots during use.
/// Departed windows lose authority immediately; selection skips them in the
/// displayed Tab order. A one-window remainder stays until protection ends.
pub(super) fn settle_switcher(state: &mut DesktopState, generation: &GenerationState) {
    let Some(switcher) = generation.switcher.as_ref() else {
        reset_switcher_presentation();
        return;
    };
    let active = windows_on_active_desktop(state);
    let live_order = switcher
        .order
        .iter()
        .copied()
        .filter(|id| {
            active.contains(id)
                && window_stands_alone(state, *id)
                && state
                    .windows
                    .iter()
                    .any(|window| window.id == *id && window.mapped)
        })
        .collect::<Vec<_>>();
    let live = live_order
        .iter()
        .copied()
        .collect::<std::collections::HashSet<_>>();
    let output = state
        .displays
        .get(switcher.output)
        .map(|display| display.name.as_str());
    let output_changed = SWITCHER_PRESENTATION.with(|shown| {
        shown
            .borrow()
            .output
            .as_deref()
            .is_some_and(|was| Some(was) != output)
    });
    if generation.locked()
        || switcher.output >= state.outputs.len()
        || output_changed
        || live.is_empty()
    {
        close_switcher(state, SwitcherEnd::Cancel);
        return;
    }
    let original_index = switcher.index.min(switcher.order.len().saturating_sub(1));
    let selected = switcher
        .order
        .get(original_index)
        .copied()
        .filter(|id| live.contains(id))
        .or_else(|| {
            (1..=switcher.order.len())
                .filter_map(|step| {
                    switcher
                        .order
                        .get((original_index + step) % switcher.order.len())
                        .copied()
                })
                .find(|id| live.contains(id))
        });
    let observed = capture_switcher_slots(state, &live_order);
    let initial = SWITCHER_PRESENTATION
        .with(|shown| shown.borrow().shown.is_empty())
        .then(|| capture_switcher_slots(state, &switcher.order));
    let shell = shell_outputs(state).get(switcher.output).copied();
    let (slots, protected) = SWITCHER_PRESENTATION.with(|shown| {
        let shown = &mut *shown.borrow_mut();
        if shown.shown.is_empty() {
            shown.shown = initial.expect("an uninitialized presentation has its initial slots");
            shown.observed = shown.shown.clone();
            shown.output = output.map(str::to_owned);
        }
        let over = shell
            .and_then(|shell| {
                switcher_layout(shell, shown.shown.len(), switcher.index, switcher.first)
            })
            .is_some_and(|layout| layout.panel.contains(state.pointer));
        if let Some(ready) = shown.held.pointer(over) {
            shown.shown = ready;
        }
        if *shown.observed != *observed {
            shown.observed = observed.clone();
            if let Some(ready) = shown.held.offer(observed) {
                shown.shown = ready;
            }
        }
        (shown.shown.clone(), shown.held.protected())
    });
    if live.len() == 1 && !protected {
        close_switcher(state, SwitcherEnd::Cancel);
        return;
    }
    let order = slots.iter().map(|slot| slot.window).collect::<Vec<_>>();
    let index = selected
        .and_then(|id| order.iter().position(|shown| *shown == id))
        .unwrap_or(0);
    let settled = Switcher {
        retain_window: switcher.retain_window,
        output: switcher.output,
        first: if protected {
            switcher.first
        } else {
            switcher_run(
                switcher.first,
                index,
                switcher_listed_on(state, switcher.output, order.len()),
                order.len(),
            )
        },
        index,
        order,
    };
    if settled != *switcher {
        update_generation_state(state, |generation| generation.switcher = Some(settled));
    }
}

/// Retention belongs to an absence, never to a second real input recipient.
pub(super) fn settle_retained_focus(state: &mut DesktopState) {
    let protected = generation_state(state).locked()
        || generation_state(state).authentication.is_some()
        || generation_state(state).portal_picker.is_some();
    let connection = state
        .windows
        .iter()
        .find(|window| Some(window.id) == state.focused_window)
        .map(|window| window.client_connection);
    let armed = switcher_state(state).and_then(|switcher| switcher.retain_window);
    let focused = state.focused_window;
    for window in &mut state.windows {
        // Keep retention on the armed window only while it still holds focus; a new sibling
        // toplevel takes focus and one connection cannot report two keyboard targets.
        let latched_and_still_typing = armed == Some(window.id) && focused == Some(window.id);
        if protected
            || !window.mapped
            || !window.presentation.shown
            || (connection == Some(window.client_connection) && !latched_and_still_typing)
        {
            window.presentation.retain_focus = false;
        }
    }
}

/// One displayed projection shared by painting, hit testing and inspection.
/// Availability is live even while the captured titles and marks hold still.
pub(super) struct SwitcherView {
    /// Index into `DesktopState::outputs` of the screen carrying the panel,
    /// which is the grid its art is rasterized on.
    pub(super) output: usize,
    pub(super) shell: ShellOutput,
    pub(super) slots: Rc<Vec<SwitcherSlot>>,
    pub(super) available: Vec<bool>,
    pub(super) index: usize,
    /// First row index in the displayed run; [`switcher_layout`] clamps stale values if windows
    /// departed between settles.
    pub(super) first: usize,
}

/// Resolve the displayed slots without dropping unavailable rows.
pub(super) fn switcher_view(state: &DesktopState, switcher: &Switcher) -> Option<SwitcherView> {
    let shell = shell_outputs(state).get(switcher.output).copied()?;
    let slots = SWITCHER_PRESENTATION.with(|shown| shown.borrow().shown.clone());
    let slots = if slots
        .iter()
        .map(|slot| slot.window)
        .eq(switcher.order.iter().copied())
    {
        slots
    } else {
        capture_switcher_slots(state, &switcher.order)
    };
    if slots.is_empty() {
        return None;
    }
    let live = switcher_order(state)
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    let available = slots
        .iter()
        .map(|slot| live.contains(&slot.window))
        .collect();
    Some(SwitcherView {
        output: switcher.output,
        shell,
        slots,
        available,
        index: switcher.index.min(switcher.order.len().saturating_sub(1)),
        first: switcher.first,
    })
}

/// Returns the active switcher panel rect, or `None` when closed or the output lacks room.
/// [`InteractionRoute`] uses this to place the switcher on the modal plane above all client
/// windows, menus, and splashes.
pub(super) fn switcher_panel(state: &DesktopState) -> Option<Rect> {
    let generation = generation_state(state);
    let switcher = generation.switcher.as_ref()?;
    let view = switcher_view(state, switcher)?;
    switcher_layout(view.shell, view.slots.len(), view.index, view.first).map(|layout| layout.panel)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SwitcherTarget {
    Window(u64),
    /// The plate itself, beside every row drawn on it.
    Plate,
}

pub(super) fn switcher_target_at(
    state: &DesktopState,
    switcher: &Switcher,
) -> Option<SwitcherTarget> {
    let view = switcher_view(state, switcher)?;
    let layout = switcher_layout(view.shell, view.slots.len(), view.index, view.first)?;
    if !layout.panel.contains(state.pointer) {
        return None;
    }
    let window = layout
        .rows
        .iter()
        .zip(view.slots.iter().zip(&view.available).skip(layout.first))
        .find(|(row, _)| row.row.contains(state.pointer))
        .and_then(|(_, (slot, available))| available.then_some(slot.window));
    Some(window.map_or(SwitcherTarget::Plate, SwitcherTarget::Window))
}

/// Updates selection when the pointer hovers a row (ignoring plate/padding hovers) and returns
/// whether the pointer is over the panel.
/// Returning `true` even on the plate prevents underlying shell surfaces from handling covered
/// pointer events.
pub(super) fn note_switcher_pointer(state: &mut DesktopState) -> bool {
    let generation = generation_state(state);
    settle_switcher(state, &generation);
    let Some(switcher) = switcher_state(state) else {
        return false;
    };
    let Some(target) = switcher_target_at(state, &switcher) else {
        return false;
    };
    if let SwitcherTarget::Window(window) = target {
        aim_switcher(state, &switcher, window);
    }
    true
}

pub(super) fn switcher_row_height() -> i32 {
    let s = shell_spacing();
    shell_px(s.switcher_row_padding) * 2
        + body_font()
            .line_height
            .max(shell_px(s.switcher_icon_height))
}

pub(super) struct SwitcherRow {
    pub(super) row: Rect,
    pub(super) icon: Rect,
    pub(super) title: Rect,
}

pub(super) struct SwitcherLayout {
    pub(super) panel: Rect,
    /// Index into the walk's windows of the window the first row names.
    pub(super) first: usize,
    pub(super) rows: Vec<SwitcherRow>,
}

pub(super) fn switcher_listed(output: ShellOutput, count: usize) -> usize {
    let s = shell_spacing();
    let margin = shell_px(s.switcher_margin);
    let width = shell_px(s.switcher_width).min(output.rectangle.width - margin * 2);
    if width < shell_px(s.switcher_min_width) {
        return 0;
    }
    let row_gap = shell_px(s.switcher_row_gap);
    let step = switcher_row_height() + row_gap;
    let room = output.rectangle.height - margin * 2 - shell_px(s.switcher_padding) * 2;
    usize::try_from((room + row_gap) / step)
        .unwrap_or(0)
        .min(count)
}

pub(super) fn switcher_listed_on(state: &DesktopState, output: usize, count: usize) -> usize {
    shell_outputs(state)
        .get(output)
        .copied()
        .map_or(0, |shell| switcher_listed(shell, count))
}

/// Computes the starting row index for `listed` of `count` windows: holds `first` still while
/// `index` is visible (so pointer hover doesn't scroll) and otherwise scrolls minimally.
/// Clamps `first` back onto the list first if departed windows shortened `count`.
pub(super) fn switcher_run(first: usize, index: usize, listed: usize, count: usize) -> usize {
    if listed == 0 {
        return 0;
    }
    let first = first.min(count.saturating_sub(listed));
    if index < first {
        index
    } else if index >= first + listed {
        index + 1 - listed
    } else {
        first
    }
}

/// Centers the switcher panel on `output` starting at `first`, clamping stale runs that exceed
/// `count` or omit the selected window.
/// Run scrolling itself is owned by [`switcher_run`].
pub(super) fn switcher_layout(
    output: ShellOutput,
    count: usize,
    _index: usize,
    first: usize,
) -> Option<SwitcherLayout> {
    let s = shell_spacing();
    let width =
        shell_px(s.switcher_width).min(output.rectangle.width - shell_px(s.switcher_margin) * 2);
    let listed = switcher_listed(output, count);
    if listed == 0 {
        return None;
    }
    // `listed` counts rows that fit one screen, so it is far below the range
    // every arithmetic below is done in.
    let rows = i32::try_from(listed).unwrap_or(i32::MAX);
    let row_height = switcher_row_height();
    let row_gap = shell_px(s.switcher_row_gap);
    let padding = shell_px(s.switcher_padding);
    let row_inset = shell_px(s.switcher_row_inset);
    let gap = shell_px(s.switcher_gap);
    let icon_w = shell_px(s.switcher_icon_width);
    let icon_h = shell_px(s.switcher_icon_height);
    let step = row_height + row_gap;
    let first = first.min(count.saturating_sub(listed));
    let height = padding * 2 + rows * row_height + (rows - 1) * row_gap;
    let panel = Rect {
        x: output.rectangle.x + (output.rectangle.width - width) / 2,
        y: output.rectangle.y + (output.rectangle.height - height) / 2,
        width,
        height,
    };
    let rows = (0..rows)
        .map(|row| {
            let top = panel.y + padding + row * step;
            let icon = Rect {
                x: panel.x + padding,
                y: top + (row_height - icon_h) / 2,
                width: icon_w,
                height: icon_h,
            };
            SwitcherRow {
                row: Rect {
                    x: panel.x + row_inset,
                    y: top,
                    width: panel.width - row_inset * 2,
                    height: row_height,
                },
                icon,
                title: Rect {
                    x: icon.right() + gap,
                    y: top + (row_height - body_font().line_height) / 2,
                    width: panel.right() - padding - (icon.right() + gap),
                    height: body_font().line_height,
                },
            }
        })
        .collect();
    Some(SwitcherLayout { panel, first, rows })
}

pub(super) struct VolumeLayout {
    pub(super) panel: Rect,
    pub(super) icon: Rect,
    pub(super) track: Rect,
    pub(super) fill: Rect,
    pub(super) value: Rect,
}

/// Places the volume OSD bottom-center of the work area, clear of the bar, app corners, and center
/// media.
pub(super) fn volume_notice_layout(
    output: ShellOutput,
    notice: VolumeNotice,
) -> Option<VolumeLayout> {
    notice_layout(output, notice.percent)
}

/// Shared bottom-center layout used by all key-action OSDs so they appear in one consistent place.
pub(super) fn notice_layout(output: ShellOutput, percent: u32) -> Option<VolumeLayout> {
    let s = shell_spacing();
    let padding = shell_px(s.volume_padding);
    let height = shell_px(s.volume_height);
    let gap = shell_px(s.volume_gap);
    let value_width = shell_px(s.volume_value_width);
    let track_height = shell_px(s.volume_track_height);
    let area = work_area(output);
    let width = shell_px(s.volume_width).min(area.width - padding * 2);
    let panel = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.bottom() - shell_px(s.volume_margin) - height,
        width,
        height,
    };
    if panel.y < area.y || panel.width <= 0 {
        return None;
    }
    let icon = Rect {
        x: panel.x + padding,
        y: panel.y + (panel.height - VOLUME_ICON_SIZE) / 2,
        width: VOLUME_ICON_SIZE,
        height: VOLUME_ICON_SIZE,
    };
    let value = Rect {
        x: panel.right() - padding - value_width,
        y: panel.y + (panel.height - body_font().line_height) / 2,
        width: value_width,
        height: body_font().line_height,
    };
    let track = Rect {
        x: icon.right() + gap,
        y: panel.y + (panel.height - track_height) / 2,
        width: value.x - gap - (icon.right() + gap),
        height: track_height,
    };
    if track.width < shell_px(VOLUME_MIN_TRACK) {
        return None;
    }
    Some(VolumeLayout {
        panel,
        icon,
        track,
        fill: Rect {
            width: filled_track(track.width, percent),
            ..track
        },
        value,
    })
}

/// A notice with no level, widened so that `text` wide of words fits beside
/// its mark instead of being cut short, as far as the screen's working area
/// allows. A notice that already fits keeps the common width.
pub(super) fn text_notice_layout(output: ShellOutput, text: i32) -> Option<VolumeLayout> {
    let mut layout = notice_layout(output, 0)?;
    let area = work_area(output);
    let wanted = volume_padding() * 2 + VOLUME_ICON_SIZE + volume_gap() + text.max(0);
    let width = wanted.min(area.width - volume_padding() * 2);
    if width <= layout.panel.width {
        return Some(layout);
    }
    let grow = width - layout.panel.width;
    let x = area.x + (area.width - width) / 2;
    let shift = x - layout.panel.x;
    layout.panel.x = x;
    layout.panel.width = width;
    layout.icon.x += shift;
    layout.value.x += shift + grow;
    layout.track.x += shift;
    layout.track.width += grow;
    layout.fill = Rect {
        width: 0,
        ..layout.track
    };
    Some(layout)
}

/// Any `percent > 0` produces a non-zero fill so very low levels remain visually distinct from
/// silence (0%).
pub(super) fn filled_track(width: i32, percent: u32) -> i32 {
    if percent == 0 {
        return 0;
    }
    let shown = i64::from(width) * i64::from(percent.min(MAX_VOLUME_PERCENT))
        / i64::from(MAX_VOLUME_PERCENT);
    i32::try_from(shown)
        .unwrap_or(width)
        .clamp(VOLUME_FILL_MINIMUM.min(width), width)
}

/// Uses the window's title or falls back to `window_label` when empty.
/// X11 windows normally arrive untitled before being named, so the fallback is the ordinary
/// first-frame path rather than an error.
pub(super) fn switcher_title(window: &DesktopWindow) -> Rc<str> {
    let title = window.title.trim();
    if title.is_empty() {
        window_label(window)
    } else {
        Rc::from(title)
    }
}

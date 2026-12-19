//! Keyboard window navigation and sizing: Super+Alt+Arrows focus nearest neighbor,
//! Super+Ctrl+Arrows swap places, Super+R enters edge-resize mode (snapped windows resize their
//! shared divider together).

use super::*;
use seeddesk_ui::appearance::skin;

/// The step the arrows take in resize mode, as a share of the work area: the
/// common splits — halves, thirds, quarters and their complements — all lie
/// on it, so a few presses reach any of them exactly.
const RESIZE_STEPS: i32 = 12;
/// The finer step Shift gives, for the last few pixels.
const FINE_RESIZE_STEPS: i32 = 96;
const RESIZE_EDGE_MARK: i32 = 6;
const RESIZE_LABEL_PADDING: i32 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KeyboardResize {
    pub(super) window: u64,
    /// Where the window stood when the mode began. Escape gives it back.
    pub(super) start: Rect,
    /// How the work area a snapped window fills was divided when the mode
    /// began. Escape divides it that way again.
    pub(super) start_divided: Option<DividedArea>,
    /// The edges the arrows move on a window standing free. Tab turns them to
    /// the opposite sides. A snapped window always moves its inner edges.
    pub(super) edges: ResizeEdges,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DividerAxis {
    Column,
    Row,
}

impl DividerAxis {
    fn band(self, slot: WindowSlot) -> SlotBand {
        match self {
            Self::Column => slot.column,
            Self::Row => slot.row,
        }
    }

    fn length(self, area: Rect) -> i32 {
        match self {
            Self::Column => area.width,
            Self::Row => area.height,
        }
    }

    fn of(self, divided: DividedArea) -> i32 {
        match self {
            Self::Column => divided.column,
            Self::Row => divided.row,
        }
    }

    fn with(self, divided: DividedArea, first: i32) -> DividedArea {
        match self {
            Self::Column => DividedArea {
                column: first,
                ..divided
            },
            Self::Row => DividedArea {
                row: first,
                ..divided
            },
        }
    }

    fn minimum(self) -> i32 {
        match self {
            Self::Column => RESIZE_MIN_WIDTH,
            Self::Row => RESIZE_MIN_HEIGHT,
        }
    }
}

/// Prunes divider records with no snapped windows (resetting empty screens to 50/50 splits) and
/// removes records whose work area vanished or changed due to display changes.
pub(super) fn settle_slot_dividers(state: &mut DesktopState) {
    let dividers = generation_state(state).dividers.clone();
    if dividers.is_empty() {
        return;
    }
    let areas = work_areas(state);
    let kept = dividers
        .iter()
        .filter(|record| areas.contains(&record.area))
        .map(|record| {
            // While the desktop's windows are tiled nothing is snapped, but
            // the windows that were come back to the very same slots.
            if desktop_arrangement(state, usize::from(record.desktop)) != DesktopArrangement::Free {
                return *record;
            }
            let divided = divided_area(state, usize::from(record.desktop), record.area);
            let snapped = |axis: DividerAxis| {
                state.windows.iter().any(|window| {
                    !window.presentation.fullscreen
                        && window_desktop(state, window.id) == usize::from(record.desktop)
                        && window_arrangement(&[divided], window.rectangle)
                            .is_some_and(|(_, slot)| axis.band(slot) != SlotBand::Whole)
                })
            };
            SlotDividers {
                column: record.column.filter(|_| snapped(DividerAxis::Column)),
                row: record.row.filter(|_| snapped(DividerAxis::Row)),
                ..*record
            }
        })
        .filter(|record| record.column.is_some() || record.row.is_some())
        .collect::<Vec<_>>();
    if kept != dividers {
        update_generation_state(state, |generation| generation.dividers = kept);
    }
}

/// Clamps divider movement to `wanted` within each snapped window's client min/max bounds and
/// manual minimum window size, resizing affected windows. Returns whether it moved.
fn move_divider(
    state: &mut DesktopState,
    desktop: usize,
    area: Rect,
    axis: DividerAxis,
    wanted: i32,
) -> bool {
    let old = divided_area(state, desktop, area);
    let length = axis.length(area);
    let affected = state
        .windows
        .iter()
        .filter(|window| {
            !window.presentation.fullscreen && window_desktop(state, window.id) == desktop
        })
        .filter_map(|window| {
            window_arrangement(&[old], window.rectangle)
                .filter(|(_, slot)| axis.band(*slot) != SlotBand::Whole)
                .map(|(_, slot)| {
                    (
                        window.id,
                        slot,
                        window.size_limits,
                        window.presentation.frame,
                    )
                })
        })
        .collect::<Vec<_>>();
    let mut low = axis.minimum();
    let mut high = length - axis.minimum();
    for (_, slot, limits, frame) in &affected {
        let rectangle = old.slot(*slot).unwrap_or(area);
        let (horizontal, vertical) = window_size_bounds(*limits, *frame, rectangle);
        let (minimum, maximum) = match axis {
            DividerAxis::Column => horizontal,
            DividerAxis::Row => vertical,
        };
        match axis.band(*slot) {
            SlotBand::First => {
                low = low.max(minimum);
                high = high.min(maximum);
            }
            SlotBand::Second => {
                low = low.max(length.saturating_sub(maximum));
                high = high.min(length - minimum);
            }
            SlotBand::Whole => {}
        }
    }
    if low > high {
        return false;
    }
    let first = wanted.clamp(low, high);
    if first == axis.of(old) {
        return false;
    }
    let new = axis.with(old, first);
    for (window, slot, _, _) in affected {
        let Some(rectangle) = new.slot(slot) else {
            continue;
        };
        if let Some(index) = state.windows.iter().position(|entry| entry.id == window) {
            state.windows[index].rectangle = rectangle;
        }
    }
    let even = DividedArea::even(area);
    let desktop = u8::try_from(desktop).expect("a desktop index fits u8");
    update_generation_state(state, |generation| {
        let record = SlotDividers {
            desktop,
            area,
            column: (new.column != even.column).then_some(new.column),
            row: (new.row != even.row).then_some(new.row),
        };
        generation
            .dividers
            .retain(|existing| existing.desktop != desktop || existing.area != area);
        if record.column.is_some() || record.row.is_some() {
            generation.dividers.push(record);
        }
    });
    true
}

/// The next place a divider steps to: the next twelfth of the axis that way,
/// so a divider moved by hand comes back onto the shared grid, or one
/// ninety-sixth of it from where it stands when the step is fine.
fn next_divider(current: i32, length: i32, forward: bool, fine: bool) -> i32 {
    if fine {
        let step = (length / FINE_RESIZE_STEPS).max(1);
        return if forward {
            current + step
        } else {
            current - step
        };
    }
    let grid = (1..RESIZE_STEPS).map(|step| length * step / RESIZE_STEPS);
    if forward {
        grid.filter(|place| *place > current)
            .min()
            .unwrap_or(length)
    } else {
        grid.filter(|place| *place < current).max().unwrap_or(0)
    }
}

/// Handles pointer resizing of a snapped window's inner edges by moving shared dividers, returning
/// whether handled. Grabbing an outer screen-border edge detaches the window to free resize.
pub(super) fn drag_snapped_divider(state: &mut DesktopState, resize: WindowResize) -> bool {
    if window_is_tiled(state, resize.window) {
        drag_tile_border(state, resize);
        return true;
    }
    let Some(window) = state
        .windows
        .iter()
        .find(|window| window.id == resize.window)
    else {
        return false;
    };
    let Some((area, slot)) = window_arrangement_of(state, resize.window, window.rectangle) else {
        return false;
    };
    let inner = inner_edges(slot);
    let grabbed = resize.edges;
    if (grabbed.horizontal.is_none() && grabbed.vertical.is_none())
        || grabbed
            .horizontal
            .is_some_and(|edge| Some(edge) != inner.horizontal)
        || grabbed
            .vertical
            .is_some_and(|edge| Some(edge) != inner.vertical)
    {
        return false;
    }
    let desktop = window_desktop(state, resize.window);
    let start = resize.start_rectangle;
    let delta_x = (state.pointer.x - resize.start_pointer.x).round() as i32;
    let delta_y = (state.pointer.y - resize.start_pointer.y).round() as i32;
    if let Some(edge) = grabbed.horizontal {
        let edge_at = match edge {
            HorizontalResizeEdge::Right => start.right(),
            HorizontalResizeEdge::Left => start.x,
        };
        move_divider(
            state,
            desktop,
            area,
            DividerAxis::Column,
            edge_at + delta_x - area.x,
        );
    }
    if let Some(edge) = grabbed.vertical {
        let edge_at = match edge {
            VerticalResizeEdge::Bottom => start.bottom(),
            VerticalResizeEdge::Top => start.y,
        };
        move_divider(
            state,
            desktop,
            area,
            DividerAxis::Row,
            edge_at + delta_y - area.y,
        );
    }
    true
}

/// Moves the borders a pointer resize of a tiled window has hold of. An edge
/// at the screen's own border has no neighbour to share it with, so grabbing
/// one moves nothing: the tile is the window's size.
fn drag_tile_border(state: &mut DesktopState, resize: WindowResize) {
    let Some(edges) = tiled_edges(state, resize.window) else {
        return;
    };
    let start = resize.start_rectangle;
    let delta_x = (state.pointer.x - resize.start_pointer.x).round() as i32;
    let delta_y = (state.pointer.y - resize.start_pointer.y).round() as i32;
    if let Some(edge) = resize
        .edges
        .horizontal
        .filter(|edge| Some(*edge) == edges.horizontal)
    {
        let at = match edge {
            HorizontalResizeEdge::Right => start.right(),
            HorizontalResizeEdge::Left => start.x,
        };
        move_tile_border(state, resize.window, true, at + delta_x);
    }
    if let Some(edge) = resize
        .edges
        .vertical
        .filter(|edge| Some(*edge) == edges.vertical)
    {
        let at = match edge {
            VerticalResizeEdge::Bottom => start.bottom(),
            VerticalResizeEdge::Top => start.y,
        };
        move_tile_border(state, resize.window, false, at + delta_y);
    }
}

/// Finds the nearest window in `direction`, prioritizing axis-overlapping windows, then center
/// distance along/across the axis, then z-order. Includes occluded windows since focusing raises
/// them.
pub(super) fn window_in_direction(state: &DesktopState, direction: ArrowDirection) -> Option<u64> {
    let from = focused_window_place(state)?;
    let origin = state
        .windows
        .iter()
        .find(|window| window.id == from && window.mapped && window.presentation.shown)?
        .rectangle;
    let doubled_centre = |rectangle: Rect| {
        (
            2 * i64::from(rectangle.x) + i64::from(rectangle.width),
            2 * i64::from(rectangle.y) + i64::from(rectangle.height),
        )
    };
    let (origin_x, origin_y) = doubled_centre(origin);
    switcher_order(state)
        .into_iter()
        .enumerate()
        .filter(|(_, window)| *window != from && window_is_shown(state, *window))
        .filter_map(|(rank, window)| {
            let rectangle = state
                .windows
                .iter()
                .find(|entry| entry.id == window)?
                .rectangle;
            let (x, y) = doubled_centre(rectangle);
            let (along, across, beside) = match direction {
                ArrowDirection::Left => (
                    origin_x - x,
                    (y - origin_y).abs(),
                    spans_overlap(origin.y, origin.height, rectangle.y, rectangle.height),
                ),
                ArrowDirection::Right => (
                    x - origin_x,
                    (y - origin_y).abs(),
                    spans_overlap(origin.y, origin.height, rectangle.y, rectangle.height),
                ),
                ArrowDirection::Up => (
                    origin_y - y,
                    (x - origin_x).abs(),
                    spans_overlap(origin.x, origin.width, rectangle.x, rectangle.width),
                ),
                ArrowDirection::Down => (
                    y - origin_y,
                    (x - origin_x).abs(),
                    spans_overlap(origin.x, origin.width, rectangle.x, rectangle.width),
                ),
            };
            (along > 0).then_some(((!beside, along, across, rank), window))
        })
        .min_by_key(|(key, _)| *key)
        .map(|(_, window)| window)
}

fn spans_overlap(start: i32, length: i32, other_start: i32, other_length: i32) -> bool {
    start < other_start.saturating_add(other_length) && other_start < start.saturating_add(length)
}

fn window_commands_available(state: &DesktopState, window: u64) -> bool {
    let generation = generation_state(state);
    !generation.locked()
        && generation.drag.is_none_or(|drag| drag.window != window)
        && generation
            .pending_drag
            .is_none_or(|drag| drag.window != window)
        && generation
            .resize
            .is_none_or(|resize| resize.window != window)
}

/// Super+Alt with an arrow: the keyboard goes to the nearest window that way,
/// which comes to the front together with any dialog it is waiting on.
pub(super) fn focus_in_direction(state: &mut DesktopState, direction: ArrowDirection) {
    let Some(from) = state.focused_window else {
        return;
    };
    if !window_commands_available(state, from) {
        return;
    }
    // Along a scrolling strip the next column is the neighbour, even out of
    // sight; past its end, the nearest window that way is.
    if let Some(target) =
        focused_window_place(state).and_then(|window| scroll_neighbour(state, window, direction))
    {
        reach_column(state, target);
        return;
    }
    if let Some(target) = window_in_direction(state, direction) {
        reach_window(state, target);
    }
}

/// Where a window will stand in a swap: in the slot the other window filled,
/// or free at its own size, centred where the other window's centre was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwapPlace {
    Slot(Rect, WindowSlot),
    Free(Rect),
}

fn swap_place(state: &DesktopState, window: u64, other: u64) -> Option<SwapPlace> {
    let entry = |id: u64| state.windows.iter().find(|window| window.id == id);
    let other_entry = entry(other)?;
    let other_rectangle = other_entry.rectangle;
    if other_entry.presentation.maximized {
        return window_work_area(state, other_rectangle)
            .map(|area| SwapPlace::Slot(area, WindowSlot::MAXIMIZED));
    }
    if let Some((area, slot)) = window_arrangement_of(state, other, other_rectangle) {
        return Some(SwapPlace::Slot(area, slot));
    }
    let own = entry(window)?;
    // A window leaving a slot stands free at the size it stood free at before.
    let size = if own.presentation.maximized
        || window_arrangement_of(state, window, own.rectangle).is_some()
    {
        generation_state(state)
            .restored
            .get(&window)
            .copied()
            .unwrap_or(own.rectangle)
    } else {
        own.rectangle
    };
    let area = window_work_area(state, other_rectangle)?;
    let width = size.width.min(area.width);
    let height = size.height.min(area.height);
    let x = other_rectangle.x + (other_rectangle.width - width) / 2;
    let y = other_rectangle.y + (other_rectangle.height - height) / 2;
    Some(SwapPlace::Free(Rect {
        x: x.clamp(area.x, area.right() - width),
        y: y.clamp(area.y, area.bottom() - height),
        width,
        height,
    }))
}

fn take_swap_place(state: &mut DesktopState, window: u64, place: SwapPlace) {
    match place {
        SwapPlace::Slot(area, slot) => place_window_in_slot(state, window, area, slot),
        SwapPlace::Free(rectangle) => {
            release_window(state, window);
            if let Some(index) = state.windows.iter().position(|entry| entry.id == window) {
                state.windows[index].rectangle = rectangle;
            }
        }
    }
}

/// Super+Ctrl+Arrow: swaps the focused window with its nearest neighbor (snapped windows trade
/// slots; free windows trade centers while preserving saved sizes). Focus stays on the original
/// window.
pub(super) fn swap_in_direction(state: &mut DesktopState, direction: ArrowDirection) {
    let Some(window) = focused_window_place(state) else {
        return;
    };
    if !window_commands_available(state, window) {
        return;
    }
    let Some(other) = scroll_neighbour(state, window, direction)
        .or_else(|| window_in_direction(state, direction))
    else {
        return;
    };
    // Tiled windows trade tiles; a tiled window and one standing free over
    // the tiles have no places that could be traded.
    let tiled = (
        window_is_tiled(state, window),
        window_is_tiled(state, other),
    );
    if tiled != (false, false) {
        if tiled == (true, true) {
            swap_tiles(state, window, other);
            let focused = state.focused_window.unwrap_or(window);
            focus_and_raise(state, focused);
        }
        return;
    }
    let fullscreen = |id: u64| {
        state
            .windows
            .iter()
            .any(|entry| entry.id == id && entry.presentation.fullscreen)
    };
    // A program holding a whole screen keeps it until it is asked back.
    if fullscreen(window) || fullscreen(other) {
        return;
    }
    let (Some(to_other), Some(to_window)) = (
        swap_place(state, window, other),
        swap_place(state, other, window),
    ) else {
        return;
    };
    take_swap_place(state, window, to_other);
    take_swap_place(state, other, to_window);
    raise_window_stack(state, other);
    let focused = state.focused_window.unwrap_or(window);
    focus_and_raise(state, focused);
}

pub(super) fn keyboard_resize_state(state: &DesktopState) -> Option<KeyboardResize> {
    generation_state(state).keyboard_resize
}

fn inner_edges(slot: WindowSlot) -> ResizeEdges {
    ResizeEdges {
        horizontal: match slot.column {
            SlotBand::First => Some(HorizontalResizeEdge::Right),
            SlotBand::Second => Some(HorizontalResizeEdge::Left),
            SlotBand::Whole => None,
        },
        vertical: match slot.row {
            SlotBand::First => Some(VerticalResizeEdge::Bottom),
            SlotBand::Second => Some(VerticalResizeEdge::Top),
            SlotBand::Whole => None,
        },
    }
}

/// The edges the arrows move right now, and the work area a snapped window
/// fills: a window snapped since the mode began moves its inner edges, and
/// one that left its slot moves the edges the mode chose for it.
fn resize_edges_now(
    state: &DesktopState,
    resize: KeyboardResize,
) -> Option<(ResizeEdges, Option<(Rect, WindowSlot)>)> {
    let window = state
        .windows
        .iter()
        .find(|window| window.id == resize.window)?;
    if window_in_strip(state, resize.window) {
        return Some((
            ResizeEdges {
                horizontal: Some(HorizontalResizeEdge::Right),
                vertical: None,
            },
            None,
        ));
    }
    if window_is_tiled(state, resize.window) {
        return Some((tiled_edges(state, resize.window)?, None));
    }
    match window_arrangement_of(state, resize.window, window.rectangle) {
        Some((area, slot)) => Some((inner_edges(slot), Some((area, slot)))),
        None => Some((resize.edges, None)),
    }
}

/// Super+R: the focused window's edges start following the arrows. A window
/// filling its screen or work area has no edge to move and starts nothing.
pub(super) fn begin_keyboard_resize(state: &mut DesktopState) {
    let Some(window) = state.focused_window else {
        return;
    };
    if !window_commands_available(state, window) || !window_is_shown(state, window) {
        return;
    }
    let Some(entry) = state.windows.iter().find(|entry| entry.id == window) else {
        return;
    };
    if entry.presentation.maximized || entry.presentation.fullscreen {
        return;
    }
    let start = entry.rectangle;
    if let Some(width) = column_share(state, window) {
        update_generation_state(state, |generation| {
            generation.keyboard_resize = Some(KeyboardResize {
                window,
                start,
                start_divided: None,
                edges: ResizeEdges {
                    horizontal: Some(HorizontalResizeEdge::Right),
                    vertical: None,
                },
            });
            generation.keyboard_resize_width = Some(width);
        });
        focus_and_raise(state, window);
        return;
    }
    if window_is_tiled(state, window) {
        let Some(edges) = tiled_edges(state, window)
            .filter(|edges| edges.horizontal.is_some() || edges.vertical.is_some())
        else {
            return;
        };
        let tiles = tile_tree_of(state, window);
        update_generation_state(state, |generation| {
            generation.keyboard_resize = Some(KeyboardResize {
                window,
                start,
                start_divided: None,
                edges,
            });
            generation.keyboard_resize_tiles = tiles;
        });
        focus_and_raise(state, window);
        return;
    }
    let (edges, start_divided) = match window_arrangement_of(state, window, start) {
        Some((area, slot)) => {
            let edges = inner_edges(slot);
            if edges.horizontal.is_none() && edges.vertical.is_none() {
                return;
            }
            (
                edges,
                Some(divided_area(state, window_desktop(state, window), area)),
            )
        }
        None => (
            ResizeEdges {
                horizontal: Some(HorizontalResizeEdge::Right),
                vertical: Some(VerticalResizeEdge::Bottom),
            },
            None,
        ),
    };
    update_generation_state(state, |generation| {
        generation.keyboard_resize = Some(KeyboardResize {
            window,
            start,
            start_divided,
            edges,
        });
    });
    focus_and_raise(state, window);
}

/// Ends resize mode, keeping the size the window has now, or giving back the
/// size and dividers it had when the mode began.
pub(super) fn end_keyboard_resize(state: &mut DesktopState, revert: bool) {
    let Some(resize) = keyboard_resize_state(state) else {
        return;
    };
    let tiles = generation_state(state).keyboard_resize_tiles.clone();
    let width = generation_state(state).keyboard_resize_width;
    update_generation_state(state, |generation| {
        generation.keyboard_resize = None;
        generation.keyboard_resize_tiles = None;
        generation.keyboard_resize_width = None;
    });
    if !revert {
        return;
    }
    if let Some(width) = width {
        set_column_share(state, resize.window, width);
        return;
    }
    if let Some(tiles) = tiles {
        restore_tile_tree(state, tiles);
        return;
    }
    match resize.start_divided {
        Some(start) => {
            let desktop = window_desktop(state, resize.window);
            for axis in [DividerAxis::Column, DividerAxis::Row] {
                move_divider(state, desktop, start.area, axis, axis.of(start));
            }
        }
        None => {
            if let Some(index) = state
                .windows
                .iter()
                .position(|window| window.id == resize.window)
            {
                state.windows[index].rectangle = resize.start;
            }
        }
    }
}

/// Ends resize mode, keeping the size reached, once its window is no longer
/// the one it can act on: the keyboard went elsewhere, the window went away,
/// filled its screen, was taken hold of by the pointer, or the desktop locked.
pub(super) fn settle_keyboard_resize(state: &mut DesktopState) {
    let Some(resize) = keyboard_resize_state(state) else {
        return;
    };
    let usable = state.focused_window == Some(resize.window)
        && window_is_shown(state, resize.window)
        && window_commands_available(state, resize.window)
        && switcher_state(state).is_none()
        // A menu walked with the arrows owns them while it stands.
        && open_menu_output(state).is_none()
        && open_bar_menu(state).is_none()
        && open_desktop_menu(state).is_none()
        && open_status_menu(state).is_none()
        && open_window_menu(state).is_none()
        && open_tray_menu(state).is_none()
        && open_window_list(state).is_none()
        && state.windows.iter().any(|window| {
            window.id == resize.window
                && !window.presentation.maximized
                && !window.presentation.fullscreen
        });
    if !usable {
        end_keyboard_resize(state, false);
    }
}

fn step_free_edge(
    state: &mut DesktopState,
    resize: KeyboardResize,
    direction: ArrowDirection,
    fine: bool,
) {
    let Some(index) = state
        .windows
        .iter()
        .position(|window| window.id == resize.window)
    else {
        return;
    };
    let window = &state.windows[index];
    let rectangle = window.rectangle;
    let Some(area) = window_work_area(state, rectangle) else {
        return;
    };
    let ((min_width, max_width), (min_height, max_height)) =
        window_size_bounds(window.size_limits, window.presentation.frame, rectangle);
    let steps = if fine {
        FINE_RESIZE_STEPS
    } else {
        RESIZE_STEPS
    };
    let mut resized = rectangle;
    match direction {
        ArrowDirection::Left | ArrowDirection::Right => {
            let step = (area.width / steps).max(1);
            let delta = if direction == ArrowDirection::Right {
                step
            } else {
                -step
            };
            match resize.edges.horizontal {
                Some(HorizontalResizeEdge::Left) => {
                    let mut left = rectangle.x + delta;
                    if delta < 0 {
                        left = left.max(area.x.min(rectangle.x));
                    }
                    let width = (rectangle.right() - left).clamp(min_width, max_width);
                    resized.x = rectangle.right() - width;
                    resized.width = width;
                }
                Some(HorizontalResizeEdge::Right) => {
                    let mut right = rectangle.right() + delta;
                    if delta > 0 {
                        right = right.min(area.right().max(rectangle.right()));
                    }
                    resized.width = (right - rectangle.x).clamp(min_width, max_width);
                }
                None => {}
            }
        }
        ArrowDirection::Up | ArrowDirection::Down => {
            let step = (area.height / steps).max(1);
            let delta = if direction == ArrowDirection::Down {
                step
            } else {
                -step
            };
            match resize.edges.vertical {
                Some(VerticalResizeEdge::Top) => {
                    let mut top = rectangle.y + delta;
                    if delta < 0 {
                        top = top.max(area.y.min(rectangle.y));
                    }
                    let height = (rectangle.bottom() - top).clamp(min_height, max_height);
                    resized.y = rectangle.bottom() - height;
                    resized.height = height;
                }
                Some(VerticalResizeEdge::Bottom) => {
                    let mut bottom = rectangle.bottom() + delta;
                    if delta > 0 {
                        bottom = bottom.min(area.bottom().max(rectangle.bottom()));
                    }
                    resized.height = (bottom - rectangle.y).clamp(min_height, max_height);
                }
                None => {}
            }
        }
    }
    if window_is_reachable(resized, &work_areas(state)) {
        state.windows[index].rectangle = resized;
    }
}

fn step_tile_border(
    state: &mut DesktopState,
    window: u64,
    edges: ResizeEdges,
    direction: ArrowDirection,
    fine: bool,
) {
    let Some(rectangle) = state
        .windows
        .iter()
        .find(|entry| entry.id == window)
        .map(|entry| entry.rectangle)
    else {
        return;
    };
    let Some(area) = window_work_area(state, rectangle) else {
        return;
    };
    let steps = if fine {
        FINE_RESIZE_STEPS
    } else {
        RESIZE_STEPS
    };
    match direction {
        ArrowDirection::Left | ArrowDirection::Right => {
            let Some(edge) = edges.horizontal else {
                return;
            };
            let at = match edge {
                HorizontalResizeEdge::Right => rectangle.right(),
                HorizontalResizeEdge::Left => rectangle.x,
            };
            let step = (area.width / steps).max(1);
            let wanted = if direction == ArrowDirection::Right {
                at + step
            } else {
                at - step
            };
            move_tile_border(state, window, true, wanted);
        }
        ArrowDirection::Up | ArrowDirection::Down => {
            let Some(edge) = edges.vertical else {
                return;
            };
            let at = match edge {
                VerticalResizeEdge::Bottom => rectangle.bottom(),
                VerticalResizeEdge::Top => rectangle.y,
            };
            let step = (area.height / steps).max(1);
            let wanted = if direction == ArrowDirection::Down {
                at + step
            } else {
                at - step
            };
            move_tile_border(state, window, false, wanted);
        }
    }
}

fn step_keyboard_resize(
    state: &mut DesktopState,
    resize: KeyboardResize,
    direction: ArrowDirection,
    fine: bool,
) {
    let Some((edges, arranged)) = resize_edges_now(state, resize) else {
        return;
    };
    if let Some(width) = column_share(state, resize.window) {
        // Left and Right step through the column widths; Shift moves by the
        // fine step instead.
        let wider = match direction {
            ArrowDirection::Right => true,
            ArrowDirection::Left => false,
            ArrowDirection::Up | ArrowDirection::Down => return,
        };
        let next = if fine {
            let step = TILE_SHARE_SCALE / FINE_RESIZE_STEPS.unsigned_abs();
            if wider {
                width.saturating_add(step)
            } else {
                width.saturating_sub(step).max(step)
            }
        } else {
            step_column_share(width, wider)
        };
        set_column_share(state, resize.window, next);
        return;
    }
    if window_is_tiled(state, resize.window) {
        step_tile_border(state, resize.window, edges, direction, fine);
        return;
    }
    let Some((area, slot)) = arranged else {
        step_free_edge(state, resize, direction, fine);
        return;
    };
    let (axis, forward) = match direction {
        ArrowDirection::Left => (DividerAxis::Column, false),
        ArrowDirection::Right => (DividerAxis::Column, true),
        ArrowDirection::Up => (DividerAxis::Row, false),
        ArrowDirection::Down => (DividerAxis::Row, true),
    };
    if axis.band(slot) == SlotBand::Whole {
        return;
    }
    let desktop = window_desktop(state, resize.window);
    let current = axis.of(divided_area(state, desktop, area));
    let wanted = next_divider(current, axis.length(area), forward, fine);
    move_divider(state, desktop, area, axis, wanted);
}

/// Handles keys in resize mode: Arrows step edges (Shift = fine), Tab flips free edges, Return
/// commits, Escape reverts. Bare modifiers are ignored (for Shift+Arrow); any other key commits and
/// passes through.
pub(super) fn handle_keyboard_resize_key(
    state: &mut DesktopState,
    key: KeyPress,
    repeat: Option<KeyRepeatSchedule>,
    fixed: Option<FixedShortcut>,
) -> Option<(DesktopAction, bool)> {
    let resize = keyboard_resize_state(state)?;
    if key.state != ShortcutKeyState::Pressed || MODIFIER_EVDEV_CODES.contains(&key.evdev_code) {
        return None;
    }
    if fixed == Some(FixedShortcut::Resize) {
        end_keyboard_resize(state, false);
        return Some((DesktopAction::None, true));
    }
    let modifiers = key.modifiers;
    let plain = !modifiers.ctrl && !modifiers.alt;
    if let Some(direction) = arrow_direction(key.evdev_code).filter(|_| plain) {
        step_keyboard_resize(state, resize, direction, modifiers.shift);
        hold_key_for_repeat(RepeatPlace::WindowResize, key, repeat);
        return Some((DesktopAction::None, true));
    }
    match key.evdev_code {
        TAB_EVDEV_CODE if plain && !modifiers.shift => {
            if resize_edges_now(state, resize).is_some_and(|(_, arranged)| arranged.is_none()) {
                update_generation_state(state, |generation| {
                    if let Some(resize) = generation.keyboard_resize.as_mut() {
                        resize.edges = ResizeEdges {
                            horizontal: Some(match resize.edges.horizontal {
                                Some(HorizontalResizeEdge::Right) => HorizontalResizeEdge::Left,
                                _ => HorizontalResizeEdge::Right,
                            }),
                            vertical: Some(match resize.edges.vertical {
                                Some(VerticalResizeEdge::Bottom) => VerticalResizeEdge::Top,
                                _ => VerticalResizeEdge::Bottom,
                            }),
                        };
                    }
                });
            }
            Some((DesktopAction::None, true))
        }
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE => {
            end_keyboard_resize(state, false);
            Some((DesktopAction::None, true))
        }
        ESCAPE_EVDEV_CODE => {
            end_keyboard_resize(state, true);
            Some((DesktopAction::None, true))
        }
        _ => {
            end_keyboard_resize(state, false);
            None
        }
    }
}

pub(super) fn repeat_keyboard_resize_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<DesktopAction> {
    let resize = keyboard_resize_state(state)?;
    let direction = arrow_direction(key.evdev_code)?;
    step_keyboard_resize(state, resize, direction, key.modifiers.shift);
    Some(DesktopAction::None)
}

pub(super) fn push_keyboard_resize_overlay(scene: &mut SceneLayers<'_>, state: &DesktopState) {
    let Some(resize) = keyboard_resize_state(state) else {
        return;
    };
    if state.focused_window != Some(resize.window) || !window_is_shown(state, resize.window) {
        return;
    }
    let Some(window) = state
        .windows
        .iter()
        .find(|window| window.id == resize.window)
    else {
        return;
    };
    let Some((edges, _)) = resize_edges_now(state, resize) else {
        return;
    };
    let rectangle = window.rectangle;
    let centre = Point {
        x: f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0,
        y: f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0,
    };
    let Some(output) = state
        .outputs
        .iter()
        .position(|output| output.contains(centre))
    else {
        return;
    };
    let grid = OutputGrid::of(state, output);
    let mark = RESIZE_EDGE_MARK.min(rectangle.width).min(rectangle.height);
    let bands = [
        match edges.horizontal {
            Some(HorizontalResizeEdge::Left) => Some(Rect {
                width: mark,
                ..rectangle
            }),
            Some(HorizontalResizeEdge::Right) => Some(Rect {
                x: rectangle.right() - mark,
                width: mark,
                ..rectangle
            }),
            None => None,
        },
        match edges.vertical {
            Some(VerticalResizeEdge::Top) => Some(Rect {
                height: mark,
                ..rectangle
            }),
            Some(VerticalResizeEdge::Bottom) => Some(Rect {
                y: rectangle.bottom() - mark,
                height: mark,
                ..rectangle
            }),
            None => None,
        },
    ];
    // The window may stand across displays, each of which shows its own part
    // of a mark.
    for band in bands.into_iter().flatten() {
        for (index, output) in distinct_outputs(state) {
            if rectangle_intersection(band, output).is_some() {
                push_window_snap_preview_on(scene.solids, OutputGrid::of(state, index), band);
            }
        }
    }
    let content = window.presentation.frame.inset(rectangle);
    let text = format!("{} × {}", content.width, content.height);
    let font = body_font();
    let width = text_width(font, &text) + 2 * RESIZE_LABEL_PADDING;
    let height = font.line_height + 2 * RESIZE_LABEL_PADDING;
    // The label stands on one display, in the middle of what it shows of the
    // window.
    let Some(shown) = rectangle_intersection(rectangle, state.outputs[output]) else {
        return;
    };
    if width > shown.width || height > shown.height {
        return;
    }
    let panel = Rect {
        x: shown.x + (shown.width - width) / 2,
        y: shown.y + (shown.height - height) / 2,
        width,
        height,
    };
    skin::popup(
        &mut ScenePainter::layers(scene, grid),
        &shell_theme(),
        area(panel),
        &tooltip_look(),
    );
    push_centered_label(
        scene,
        grid,
        font,
        &text,
        panel,
        panel.y + RESIZE_LABEL_PADDING,
        text_rgba(),
    );
}

/// Refuses a desktop state carrying more divider records than displays could
/// explain, two for one work area, or a divider outside its area.
pub(super) fn validate_slot_dividers(generation: &GenerationState) -> Result<()> {
    if generation.dividers.len() > MAX_SLOT_DIVIDERS {
        bail!("window dividers exceed their bound");
    }
    for (index, record) in generation.dividers.iter().enumerate() {
        if usize::from(record.desktop) >= VIRTUAL_DESKTOP_COUNT
            || record
                .column
                .is_some_and(|column| column <= 0 || column >= record.area.width)
            || record
                .row
                .is_some_and(|row| row <= 0 || row >= record.area.height)
            || generation.dividers[..index]
                .iter()
                .any(|other| other.desktop == record.desktop && other.area == record.area)
        {
            bail!("a window divider is outside its work area or recorded twice");
        }
    }
    Ok(())
}

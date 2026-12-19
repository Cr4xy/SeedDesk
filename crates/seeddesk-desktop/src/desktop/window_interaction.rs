use super::*;
use seeddesk_core::desktop_protocol::WindowSizeLimits;

pub(super) fn drag_state(state: &DesktopState) -> Option<WindowDrag> {
    generation_state(state).drag
}

pub(super) fn resize_state(state: &DesktopState) -> Option<WindowResize> {
    generation_state(state).resize
}

pub(super) fn bar_button_drag_state(state: &DesktopState) -> Option<BarButtonDrag> {
    generation_state(state).bar_drag.clone()
}

/// The edge slot the pointer is offering to the window currently being
/// carried. A target exists only over the same mapped, shown window the live
/// drag names; a stale drag therefore draws and applies nothing.
pub(super) fn window_snap_target(
    state: &DesktopState,
    drag: WindowDrag,
) -> Option<WindowSnapTarget> {
    state
        .windows
        .iter()
        .any(|window| window.id == drag.window && window.mapped && window.presentation.shown)
        .then_some(())?;
    // A tiled window goes back to a tile, never to a half of the screen, and
    // the camera inset goes to a corner of its own ([`drop_camera_inset`]).
    if window_is_tiled(state, drag.window) || is_camera_inset(state, drag.window) {
        return None;
    }
    let position = direct_control_position(state);
    let output = shell_outputs(state)
        .into_iter()
        .find(|output| output.rectangle.contains(position))?;
    let slot = window_snap_slot(output.rectangle, position)?;
    let area = work_area(output);
    let rectangle = divided_area(state, window_desktop(state, drag.window), area).slot(slot)?;
    Some(WindowSnapTarget {
        area,
        slot,
        rectangle,
    })
}

/// Maps a pointer near an output edge to keyboard-equivalent snap slots: top maximizes, sides snap
/// to halves, corners to quarters. Bottom edge alone deliberately offers nothing.
pub(super) fn window_snap_slot(output: Rect, pointer: Point) -> Option<WindowSlot> {
    if !output.contains(pointer) {
        return None;
    }
    let column = if pointer.x - f64::from(output.x) <= WINDOW_SNAP_EDGE {
        Some(SlotBand::First)
    } else if f64::from(output.right()) - pointer.x <= WINDOW_SNAP_EDGE {
        Some(SlotBand::Second)
    } else {
        None
    };
    let row = if pointer.y - f64::from(output.y) <= WINDOW_SNAP_EDGE {
        Some(SlotBand::First)
    } else if f64::from(output.bottom()) - pointer.y <= WINDOW_SNAP_EDGE {
        Some(SlotBand::Second)
    } else {
        None
    };
    match (column, row) {
        (Some(SlotBand::Whole), _) | (_, Some(SlotBand::Whole)) => None,
        (None, Some(SlotBand::First)) => Some(WindowSlot::MAXIMIZED),
        (Some(column), None) => Some(WindowSlot::half(column)),
        (Some(column), Some(row)) => Some(WindowSlot { column, row }),
        (None, None | Some(SlotBand::Second)) => None,
    }
}

/// The output the menu stands on, with its own index: shell art is rasterized
/// on the grid of the display that draws it, so the index the scene needs to
/// find that display travels with the output.
pub(super) fn open_menu_output(state: &DesktopState) -> Option<(usize, ShellOutput)> {
    generation_state(state)
        .menu_output
        .and_then(|index| Some((index, shell_outputs(state).get(index).copied()?)))
        .filter(|(_, output)| output.shows_bar())
}

pub(super) fn continue_window_drag(state: &mut DesktopState) {
    let Some(drag) = drag_state(state) else {
        return;
    };
    let Some(index) = state
        .windows
        .iter()
        .position(|window| window.id == drag.window && window.mapped)
    else {
        update_generation_state(state, |generation| generation.drag = None);
        return;
    };
    let outputs = shell_outputs(state);
    if let Some(moved) = dragged_rectangle(
        state.windows[index].rectangle,
        held_below_top_bars(state.pointer, &outputs),
        drag,
        &outputs,
    ) {
        state.windows[index].rectangle = moved;
        super::window_physics::note_carried(
            drag.window,
            Point {
                x: f64::from(moved.x),
                y: f64::from(moved.y),
            },
        );
    }
}

/// Clamps a dragged pointer below any visible top bar so a dropped window's title bar cannot become
/// unreachable underneath it.
fn held_below_top_bars(pointer: Point, outputs: &[ShellOutput]) -> Point {
    outputs
        .iter()
        .filter(|output| output.edge == BarEdge::Top && output.shows_bar())
        .map(|output| bar_rect(*output))
        .find(|bar| bar.contains(pointer))
        .map_or(pointer, |bar| Point {
            y: f64::from(bar.bottom()),
            ..pointer
        })
}

/// Places a dragged window at the pointer anchor, allowing seam crossing and overhang, bounded only
/// by `placed_within_reach` (covers edge grabs, outside-window client grabs, and unplugged
/// displays). No-op with no outputs.
pub(super) fn dragged_rectangle(
    rectangle: Rect,
    pointer: Point,
    drag: WindowDrag,
    outputs: &[ShellOutput],
) -> Option<Rect> {
    if outputs.is_empty() {
        return None;
    }
    let areas = outputs.iter().copied().map(work_area).collect::<Vec<_>>();
    let x = (pointer.x - drag.offset_x).round() as i32;
    let y = (pointer.y - drag.offset_y).round() as i32;
    Some(placed_within_reach(Rect { x, y, ..rectangle }, &areas))
}

/// Continues an active edge resize, or cancels it if the window unmaps or becomes maximized
/// mid-grab (maximized windows cannot be hand-resized).
pub(super) fn continue_window_resize(state: &mut DesktopState) {
    let Some(resize) = resize_state(state) else {
        return;
    };
    let Some(index) = state.windows.iter().position(|window| {
        window.id == resize.window
            && window.mapped
            && !window.presentation.maximized
            && !window.presentation.fullscreen
    }) else {
        update_generation_state(state, |generation| generation.resize = None);
        return;
    };
    // The inner edge of a snapped window is the divider it shares with the
    // windows snapped beside it, and dragging it moves them all.
    if drag_snapped_divider(state, resize) {
        return;
    }
    if let Some(resized) = resized_rectangle(
        state.pointer,
        resize,
        &shell_outputs(state),
        state.windows[index].size_limits,
        state.windows[index].presentation.frame,
    ) {
        state.windows[index].rectangle = resized;
    }
}

/// Resizes grabbed edges freely across display seams while keeping opposite edges fixed and
/// enforcing minimum size. Reach check freezes size if a display is unplugged mid-grab so the
/// window stays reachable.
pub(super) fn resized_rectangle(
    pointer: Point,
    resize: WindowResize,
    outputs: &[ShellOutput],
    limits: WindowSizeLimits,
    frame: WindowFrame,
) -> Option<Rect> {
    let areas = outputs.iter().copied().map(work_area).collect::<Vec<_>>();
    let start = resize.start_rectangle;
    let delta_x = (pointer.x - resize.start_pointer.x).round() as i32;
    let delta_y = (pointer.y - resize.start_pointer.y).round() as i32;
    let ((min_width, max_width), (min_height, max_height)) =
        window_size_bounds(limits, frame, start);
    let mut left = start.x;
    let mut right = start.right();
    let mut top = start.y;
    let mut bottom = start.bottom();
    match resize.edges.horizontal {
        Some(HorizontalResizeEdge::Left) => {
            left = right.saturating_sub(
                start
                    .width
                    .saturating_sub(delta_x)
                    .clamp(min_width, max_width),
            );
        }
        Some(HorizontalResizeEdge::Right) => {
            right = left.saturating_add(
                start
                    .width
                    .saturating_add(delta_x)
                    .clamp(min_width, max_width),
            );
        }
        None => {}
    }
    match resize.edges.vertical {
        Some(VerticalResizeEdge::Top) => {
            top = bottom.saturating_sub(
                start
                    .height
                    .saturating_sub(delta_y)
                    .clamp(min_height, max_height),
            );
        }
        Some(VerticalResizeEdge::Bottom) => {
            bottom = top.saturating_add(
                start
                    .height
                    .saturating_add(delta_y)
                    .clamp(min_height, max_height),
            );
        }
        None => {}
    }
    let resized = Rect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    };
    window_is_reachable(resized, &areas).then_some(resized)
}

/// Convert client content bounds to outer frame bounds; inconsistent limits keep the minimum to
/// avoid invalid clamp ranges.
pub(super) fn window_size_bounds(
    limits: WindowSizeLimits,
    frame: WindowFrame,
    current: Rect,
) -> ((i32, i32), (i32, i32)) {
    let bounds =
        |minimum: Option<i32>, maximum: Option<i32>, chrome: i32, fallback: i32, current: i32| {
            let min = minimum.map(|value| value.saturating_add(chrome));
            let max = maximum.map(|value| value.saturating_add(chrome));
            let lower = min.unwrap_or_else(|| fallback.min(current).min(max.unwrap_or(i32::MAX)));
            (lower, max.unwrap_or(i32::MAX).max(lower))
        };
    (
        bounds(
            limits.min.map(|size| size.width),
            limits.max.map(|size| size.width),
            frame.left + frame.right,
            RESIZE_MIN_WIDTH,
            current.width,
        ),
        bounds(
            limits.min.map(|size| size.height),
            limits.max.map(|size| size.height),
            frame.top + frame.bottom,
            RESIZE_MIN_HEIGHT,
            current.height,
        ),
    )
}

/// Finds the topmost window resize zone under the pointer, or `None` on shell UI, maximized
/// windows, window bodies, or background. Window bodies occlude resize borders of windows beneath
/// them.
pub(super) fn resize_zone_at(state: &DesktopState) -> Option<(u64, ResizeEdges)> {
    let generation = generation_state(state);
    // A curtained desktop offers no window edge, and neither does one the
    // snipping tool is standing over: both own the pointer outright.
    if generation.locked()
        || generation.authentication.is_some()
        || generation.snip.is_some()
        || generation.widget_picker.is_some()
        // A frame standing in for a window covers the edges under it.
        || launch_placeholder_at(state).is_some()
    {
        return None;
    }
    if shell_outputs(state)
        .into_iter()
        .any(|output| output.shows_bar() && bar_rect(output).contains(state.pointer))
    {
        return None;
    }
    if open_menu_output(state)
        .is_some_and(|(_, output)| menu_panel_rect(output).contains(state.pointer))
    {
        return None;
    }
    if settings_output(state)
        .and_then(|(_, output)| settings_layout(output))
        .is_some_and(|layout| layout.panel.contains(state.pointer))
    {
        return None;
    }
    if time_settings_layout(state).is_some_and(|(_, panel, _)| panel.contains(state.pointer)) {
        return None;
    }
    if calendar_output(state)
        .and_then(|(_, output)| calendar_layout(output))
        .is_some_and(|layout| layout.panel.contains(state.pointer))
    {
        return None;
    }
    if open_warning_window(state).is_some_and(|(_, layout)| layout.panel.contains(state.pointer)) {
        return None;
    }
    for window in state
        .windows
        .iter()
        .rev()
        .filter(|window| window.mapped && window.presentation.shown)
    {
        let rectangle = window.rectangle;
        // The camera inset is sized by its three steps, never by an edge, and
        // like any window body it shadows the borders beneath it.
        if is_camera_inset(state, window.id) {
            if rectangle.contains(state.pointer) {
                return None;
            }
            continue;
        }
        // Maximized and fullscreen windows are sized by the desktop/output, not by hand, but their
        // bodies still occlude resize borders of windows beneath them.
        if window.presentation.maximized || window.presentation.fullscreen {
            if rectangle.contains(state.pointer) {
                return None;
            }
            continue;
        }
        let band = Rect {
            x: rectangle.x - RESIZE_BAND_OUTSIDE,
            y: rectangle.y - RESIZE_BAND_OUTSIDE,
            width: rectangle.width + 2 * RESIZE_BAND_OUTSIDE,
            height: rectangle.height + 2 * RESIZE_BAND_OUTSIDE,
        };
        if !band.contains(state.pointer) {
            continue;
        }
        let edges = resize_edges(rectangle, state.pointer);
        if edges.horizontal.is_none() && edges.vertical.is_none() {
            return None;
        }
        return Some((window.id, edges));
    }
    None
}

/// Classifies a pointer known to be inside the window's resize band: which
/// edges a grab there would move. On an edge band, closeness to a perpendicular
/// end within `RESIZE_CORNER` turns the zone into the adjacent corner.
pub(super) fn resize_edges(rectangle: Rect, pointer: Point) -> ResizeEdges {
    let near_left = pointer.x < f64::from(rectangle.x + RESIZE_BAND_INSIDE);
    let near_right = pointer.x >= f64::from(rectangle.right() - RESIZE_BAND_INSIDE);
    let near_top = pointer.y < f64::from(rectangle.y + RESIZE_BAND_INSIDE);
    let near_bottom = pointer.y >= f64::from(rectangle.bottom() - RESIZE_BAND_INSIDE);
    let horizontal = if near_left {
        Some(HorizontalResizeEdge::Left)
    } else if near_right {
        Some(HorizontalResizeEdge::Right)
    } else if near_top || near_bottom {
        if pointer.x < f64::from(rectangle.x + RESIZE_CORNER) {
            Some(HorizontalResizeEdge::Left)
        } else if pointer.x >= f64::from(rectangle.right() - RESIZE_CORNER) {
            Some(HorizontalResizeEdge::Right)
        } else {
            None
        }
    } else {
        None
    };
    let vertical = if near_top {
        Some(VerticalResizeEdge::Top)
    } else if near_bottom {
        Some(VerticalResizeEdge::Bottom)
    } else if near_left || near_right {
        if pointer.y < f64::from(rectangle.y + RESIZE_CORNER) {
            Some(VerticalResizeEdge::Top)
        } else if pointer.y >= f64::from(rectangle.bottom() - RESIZE_CORNER) {
            Some(VerticalResizeEdge::Bottom)
        } else {
            None
        }
    } else {
        None
    };
    ResizeEdges {
        horizontal,
        vertical,
    }
}

/// Returns the active resize edges while resizing, or the hovered zone otherwise. Suppresses resize
/// affordances during an active window drag.
pub(super) fn active_resize_zone(state: &DesktopState) -> Option<ResizeEdges> {
    let generation = generation_state(state);
    if let Some(resize) = generation.resize {
        return Some(resize.edges);
    }
    if generation.drag.is_some() || generation.pending_drag.is_some() {
        return None;
    }
    resize_zone_at(state).map(|(_, edges)| edges)
}

/// Report "Metacity" via EWMH so X11 clients like Chromium draw their own CSD without triggering
/// GNOME/KDE/Cinnamon DE-specific behaviors.
pub(super) const X_WINDOW_MANAGER_NAME: &str = "Metacity";

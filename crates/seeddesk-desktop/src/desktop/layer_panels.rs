//! Places layer-shell panels (reserving panels first so launchers clear bars) and hides top-layer
//! panels over fullscreen windows while keeping their reserved edges.
//! Newest shown top/overlay panels requesting focus take it, on-demand panels take it on press, and
//! none hold it while locked or under a protected prompt.
use super::*;
use seeddesk_core::desktop_protocol::{DesktopLayerSurface, LayerKeyboard, LayerLevel};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ReservedEdges {
    pub(super) top: i32,
    pub(super) bottom: i32,
    pub(super) left: i32,
    pub(super) right: i32,
}

impl ReservedEdges {
    pub(super) fn shrink(self, area: Rect) -> Rect {
        let width = (area.width - self.left.max(0) - self.right.max(0)).max(1);
        let height = (area.height - self.top.max(0) - self.bottom.max(0)).max(1);
        Rect {
            x: area.x + self.left.max(0).min(area.width - 1),
            y: area.y + self.top.max(0).min(area.height - 1),
            width,
            height,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct LayerPanelState {
    pub(super) pressed: Option<u64>,
}

/// The edge a panel's reserved space is taken from: the one edge it is held
/// against alone, or with both edges beside it.
fn reserving_edge(surface: &DesktopLayerSurface) -> Option<fn(&mut ReservedEdges) -> &mut i32> {
    let anchor = surface.anchor;
    let horizontal = anchor.left == anchor.right;
    let vertical = anchor.top == anchor.bottom;
    match (anchor.top, anchor.bottom, anchor.left, anchor.right) {
        (true, false, _, _) if horizontal => Some(|edges| &mut edges.top),
        (false, true, _, _) if horizontal => Some(|edges| &mut edges.bottom),
        (_, _, true, false) if vertical => Some(|edges| &mut edges.left),
        (_, _, false, true) if vertical => Some(|edges| &mut edges.right),
        _ => None,
    }
}

fn reserving_margin(surface: &DesktopLayerSurface) -> i32 {
    let anchor = surface.anchor;
    let margin = surface.margin;
    if anchor.top && !anchor.bottom {
        margin.top
    } else if anchor.bottom && !anchor.top {
        margin.bottom
    } else if anchor.left && !anchor.right {
        margin.left
    } else if anchor.right && !anchor.left {
        margin.right
    } else {
        0
    }
}

fn panel_output(state: &DesktopState, surface: &DesktopLayerSurface) -> Option<usize> {
    surface
        .display
        .as_ref()
        .and_then(|name| {
            state
                .displays
                .iter()
                .position(|display| &display.name == name)
        })
        .or_else(|| state.displays.iter().position(|display| display.primary))
        .or_else(|| (!state.outputs.is_empty()).then_some(0))
        .filter(|index| *index < state.outputs.len())
}

fn place_axis(
    start: i32,
    length: i32,
    asked: u32,
    anchored: (bool, bool),
    margins: (i32, i32),
) -> (i32, i32) {
    let room = (length - margins.0 - margins.1).max(1);
    let size = match i32::try_from(asked) {
        Ok(asked) if asked > 0 => asked.min(length.max(1)),
        _ => room,
    };
    let position = match anchored {
        (true, false) => start + margins.0,
        (false, true) => start + length - size - margins.1,
        _ => start + margins.0 + (room - size) / 2,
    };
    (position, size)
}

/// Where every panel stands, by identity, and what each display reserves
/// for them. `outputs` are the desktop's shell outputs; their own reserved
/// edges are not read.
pub(super) fn layer_layout(
    state: &DesktopState,
    outputs: &[ShellOutput],
) -> (Vec<(u64, Option<Rect>)>, Vec<ReservedEdges>) {
    let mut reserved = vec![ReservedEdges::default(); outputs.len()];
    if state.layer_surfaces.is_empty() {
        return (Vec::new(), reserved);
    }
    let mut order = state.layer_surfaces.iter().collect::<Vec<_>>();
    order.sort_by_key(|surface| surface.exclusive_zone <= 0);
    let mut placements = Vec::new();
    for surface in order {
        let Some(index) = panel_output(state, surface).filter(|index| *index < outputs.len())
        else {
            placements.push((surface.id, None));
            continue;
        };
        let output = outputs[index];
        let full = output.rectangle;
        let area = if surface.exclusive_zone < 0 {
            full
        } else {
            let base = if output.bar {
                let clear = clear_of_bar(output);
                Rect {
                    width: clear.width.max(1),
                    height: clear.height.max(1),
                    ..clear
                }
            } else {
                full
            };
            reserved[index].shrink(base)
        };
        let (x, width) = place_axis(
            area.x,
            area.width,
            surface.width,
            (surface.anchor.left, surface.anchor.right),
            (surface.margin.left, surface.margin.right),
        );
        let (y, height) = place_axis(
            area.y,
            area.height,
            surface.height,
            (surface.anchor.top, surface.anchor.bottom),
            (surface.margin.top, surface.margin.bottom),
        );
        // A margin can push a panel past its display; it is held inside it,
        // because nothing of a panel off every display can be seen or used.
        let width = width.clamp(1, full.width.max(1));
        let height = height.clamp(1, full.height.max(1));
        let placement = Rect {
            x: x.clamp(full.x, full.right() - width),
            y: y.clamp(full.y, full.bottom() - height),
            width,
            height,
        };
        if surface.exclusive_zone > 0 {
            if let Some(edge) = reserving_edge(surface) {
                let edges = &mut reserved[index];
                let held = edge(edges);
                *held = held.saturating_add(surface.exclusive_zone + reserving_margin(surface));
            }
        }
        let hidden = surface.level == LayerLevel::Top && output.covered;
        placements.push((surface.id, (!hidden).then_some(placement)));
    }
    (placements, reserved)
}

pub(super) fn place_layer_surfaces(state: &mut DesktopState) {
    if state.layer_surfaces.is_empty() {
        return;
    }
    let (placements, _) = layer_layout(state, &shell_outputs(state));
    for surface in &mut state.layer_surfaces {
        surface.placement = placements
            .iter()
            .find(|(id, _)| *id == surface.id)
            .and_then(|(_, placement)| *placement);
    }
}

fn shown(surface: &DesktopLayerSurface) -> bool {
    surface.mapped && surface.placement.is_some()
}

/// The panel under `position` that would take the keyboard when pressed,
/// in the order panels are drawn: overlay, top, and — where no window is
/// under the pointer — bottom and background.
fn pressed_panel(state: &DesktopState, position: Point, over_window: bool) -> Option<u64> {
    let levels: &[LayerLevel] = if over_window {
        &[LayerLevel::Overlay, LayerLevel::Top]
    } else {
        &[
            LayerLevel::Overlay,
            LayerLevel::Top,
            LayerLevel::Bottom,
            LayerLevel::Background,
        ]
    };
    levels.iter().find_map(|level| {
        state
            .layer_surfaces
            .iter()
            .rev()
            .filter(|surface| surface.level == *level && shown(surface))
            .find(|surface| {
                surface
                    .placement
                    .is_some_and(|placement| placement.contains(position))
            })
            .map(|surface| (surface.keyboard != LayerKeyboard::None).then_some(surface.id))
    })?
}

/// A press of the person's own: one on a panel that takes the keyboard on
/// demand gives it the keyboard, and one anywhere else takes it back.
pub(super) fn note_layer_press(
    state: &mut DesktopState,
    position: Point,
    target_window: Option<u64>,
) {
    if state.layer_surfaces.is_empty() && generation_state(state).layer_panels.pressed.is_none() {
        return;
    }
    let pressed = pressed_panel(state, position, target_window.is_some());
    if generation_state(state).layer_panels.pressed != pressed {
        update_generation_state(state, |generation| {
            generation.layer_panels.pressed = pressed
        });
    }
}

pub(super) fn settle_layer_focus(state: &mut DesktopState) {
    let protected = state.appearance.scene_plane == ScenePlane::Exclusive
        || state.appearance.lock_screen
        || state.power.lock_required
        || generation_state(state).locked();
    let focused = if protected {
        None
    } else {
        state
            .layer_surfaces
            .iter()
            .rev()
            .find(|surface| {
                surface.keyboard == LayerKeyboard::Exclusive
                    && matches!(surface.level, LayerLevel::Top | LayerLevel::Overlay)
                    && shown(surface)
            })
            .or_else(|| {
                let pressed = generation_state(state).layer_panels.pressed?;
                state.layer_surfaces.iter().find(|surface| {
                    surface.id == pressed
                        && surface.keyboard != LayerKeyboard::None
                        && shown(surface)
                })
            })
            .map(|surface| surface.id)
    };
    if state.focused_layer_surface != focused {
        state.focused_layer_surface = focused;
    }
}

#[cfg(test)]
#[path = "layer_panels_tests.rs"]
mod tests;

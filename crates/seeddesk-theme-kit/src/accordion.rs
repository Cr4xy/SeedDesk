//! A window pressed against a wall, folding up like an accordion from the edge
//! that touches it.
//!
//! The panels next to the wall close first, each pair as far as it goes before
//! the next begins, and what lies beyond the place the window is held at stays
//! flat. Nothing here depends on time: the same press gives the same folds.

use seeddesk_theme_sdk::MAX_WINDOW_LATTICE_EXTENT;

use crate::deform_curves::Edge;
use crate::lattice_curves::{Axis, Bend};
use crate::math::{clamp, clamp01, floor, lerp, smoothstep, sqrt};

/// How an accordion folds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Accordion {
    /// Equal strips over the whole window, its flat part included: 2 to 16.
    /// Let them divide the grid's cells
    /// ([`panels_on`](crate::deform_curves::panels_on)), or creases fall
    /// between its lines.
    pub panels: u32,
    /// The most of a panel's width a fold takes up: 0.05 to 0.9.
    pub compression: f32,
    /// The farthest the edge is pressed in, in pixels: 1 to 1024.
    pub reach: f32,
    pub shade: f32,
}

impl Default for Accordion {
    fn default() -> Self {
        Self {
            panels: 8,
            compression: 0.5,
            reach: 96.0,
            shade: 0.3,
        }
    }
}

/// How a window is pressed against a wall.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Press {
    /// The edge that touches the wall.
    pub edge: Edge,
    /// How far the window, were it flat, would stand in the wall, in pixels.
    pub penetration: f32,
    /// Where the window is held, as a share of the way from its left or upper
    /// edge.
    pub grip: f32,
    /// How much of the edge touches, from 0 to 1: the folds open again as it
    /// slides off the wall's end.
    pub contact: f32,
}

/// The folds of a window of `size` pressed as `press` says, or none while it
/// stands flat: it does not touch, or is held too near the edge to fold.
///
/// The edge stays at the wall for as long as the folds can close, then slips
/// free smoothly.
#[must_use]
pub fn contact_accordion(
    size: [f32; 2],
    press: Press,
    shape: Accordion,
) -> Option<impl Fn(f32, f32) -> Bend + Copy> {
    let size = size.map(|side| clamp(side, 1.0, MAX_WINDOW_LATTICE_EXTENT));
    let axis = press.edge.axis();
    let [length, breadth] = match axis {
        Axis::Across => size,
        Axis::Down => [size[1], size[0]],
    };
    let from_start = matches!(press.edge, Edge::Left | Edge::Top);
    let panels = shape.panels.clamp(2, 16) as f32;
    let span = length / panels;
    let grip = clamp01(press.grip);
    let held = length * if from_start { grip } else { 1.0 - grip };
    // The panel that is held, its shade too, stays as it is.
    let pairs = floor((held - 4.0) / (2.0 * span));
    if pairs < 1.0 {
        return None;
    }
    let capacity = 2.0 * span * clamp(shape.compression, 0.05, 0.9);
    let limit = clamp(shape.reach, 1.0, 1024.0).min(pairs * capacity);
    let penetration = clamp(press.penetration, 0.0, 65_536.0);
    let slipping = smoothstep(0.0, 1.0, (penetration - limit) / limit.min(96.0));
    let travel = penetration.min(limit) * (1.0 - slipping) * clamp01(press.contact);
    if travel <= 0.0 {
        return None;
    }
    let shade = clamp(shape.shade, -1.0, 1.0);
    // How far a crease moves in, how far it lifts off, and its shade.
    let crease = move |index: f32| -> [f32; 3] {
        let pair = floor(index * 0.5);
        let ridge = index - pair * 2.0 > 0.5;
        let left = (travel - pair * capacity).max(0.0);
        let shortening = left.min(capacity) * 0.5;
        // Two equal stiff faces meet at the ridge between them.
        let cosine = 1.0 - shortening / span;
        let sine = sqrt(1.0 - cosine * cosine);
        if ridge {
            let rise = sine * (0.26 * span).min(breadth * 0.04).min(14.0);
            [left - shortening, rise, shade * sine * -0.48]
        } else {
            [left, 0.0, shade * sine]
        }
    };
    let inward = if from_start { 1.0 } else { -1.0 };
    Some(move |u: f32, v: f32| {
        let [along, aside] = match axis {
            Axis::Across => [u, v],
            Axis::Down => [v, u],
        };
        let place = if from_start { along } else { 1.0 - along } * panels;
        let index = floor(place);
        let [near, far] = [crease(index), crease(index + 1.0)];
        let share = place - index;
        let [travelled, rise, shade] =
            core::array::from_fn(|which| lerp(near[which], far[which], share));
        // Seen from the middle, a ridge that lifts looks longer.
        let spread = rise * (aside * 2.0 - 1.0);
        Bend {
            offset: match axis {
                Axis::Across => [inward * travelled, spread],
                Axis::Down => [spread, inward * travelled],
            },
            shade,
        }
    })
}

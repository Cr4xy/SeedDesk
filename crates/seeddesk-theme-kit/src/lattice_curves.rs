//! Warps for the SDK's [`LatticeWriter`].
//!
//! A warp is a function from a place on the window, `u` across and `v` down,
//! both from 0 to 1, to a [`Bend`] there. The functions here prepare what is
//! the same for every control point once, and answer such a function; warps
//! add up, so a theme combines and scales them freely:
//!
//! ```
//! use seeddesk_theme_kit::lattice_curves::{bend, sag, wave, Axis};
//! use seeddesk_theme_sdk::LatticeWriter;
//!
//! let mut lattice = LatticeWriter::<289>::new();
//! lattice.begin(9, 9);
//! let hanging = sag(24.0);
//! let rippling = wave(Axis::Down, 6.0, 2.0, 0.4);
//! bend(&mut lattice, |u, v| hanging(u, v) + rippling(u, v) * v);
//! ```
//!
//! One `eval_window_lattice` call has
//! [`MAX_WINDOW_LATTICE_FUEL`](seeddesk_theme_sdk::MAX_WINDOW_LATTICE_FUEL),
//! and one that needs more ends the theme's world. On the finest grid of 17 by
//! 17 points every warp here stays below a quarter of it. [`pinch`],
//! [`drag_lag`] and [`curl`] come near that, so add up at most three of them;
//! the others take less than a sixth.

use core::ops::{Add, Mul};

use seeddesk_theme_sdk::{
    LatticeWriter, MAX_WINDOW_LATTICE_DISPLACEMENT, MAX_WINDOW_LATTICE_EXTENT,
};

use crate::math::{clamp, clamp01, finite, sin, sin_cos, sqrt, PI, TAU};

/// How one place on a window moves, in logical pixels, and how much darker
/// (above 0, to black at 1) or lighter (below 0, to white at -1) it looks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bend {
    pub offset: [f32; 2],
    pub shade: f32,
}

impl Bend {
    #[must_use]
    pub const fn shifted(offset: [f32; 2]) -> Self {
        Self { offset, shade: 0.0 }
    }
}

impl Add for Bend {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            offset: [
                self.offset[0] + other.offset[0],
                self.offset[1] + other.offset[1],
            ],
            shade: self.shade + other.shade,
        }
    }
}

/// Scales the offset and the shade.
impl Mul<f32> for Bend {
    type Output = Self;

    fn mul(self, by: f32) -> Self {
        Self {
            offset: self.offset.map(|along| along * by),
            shade: self.shade * by,
        }
    }
}

/// Bends the grid `lattice` was given with
/// [`begin`](LatticeWriter::begin), on top of how it is bent already. Whatever
/// `warp` answers, every point stays within what the host accepts; an offset
/// that is not a number counts as 0. A warp without shades leaves the lattice
/// unshaded, which is less for the host to draw.
#[inline]
pub fn bend<const N: usize>(lattice: &mut LatticeWriter<N>, warp: impl Fn(f32, f32) -> Bend) {
    let step = |points: u32| 1.0 / points.saturating_sub(1).max(1) as f32;
    let (across, down) = (step(lattice.cols()), step(lattice.rows()));
    lattice.add_each(|col, row| {
        let Bend { offset, shade } = warp(col as f32 * across, row as f32 * down);
        (offset, shade)
    });
}

/// A distance no longer than the host lets a point move.
const fn pixels(distance: f32) -> f32 {
    clamp(
        distance,
        -MAX_WINDOW_LATTICE_DISPLACEMENT,
        MAX_WINDOW_LATTICE_DISPLACEMENT,
    )
}

/// A window's size, no larger than the host asks about.
fn extent(size: [f32; 2]) -> [f32; 2] {
    size.map(|side| clamp(side, 0.0, MAX_WINDOW_LATTICE_EXTENT))
}

/// Which way something runs over a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Across,
    Down,
}

impl Axis {
    /// The place along the axis and the one across it.
    const fn split(self, u: f32, v: f32) -> [f32; 2] {
        match self {
            Self::Across => [u, v],
            Self::Down => [v, u],
        }
    }

    const fn join(self, along: f32, aside: f32) -> [f32; 2] {
        match self {
            Self::Across => [along, aside],
            Self::Down => [aside, along],
        }
    }
}

/// A wave running along `axis` that swings `amplitude` pixels to either side
/// of it. `phase`, in radians, moves it.
#[inline]
pub fn wave(
    axis: Axis,
    amplitude: f32,
    cycles: f32,
    phase: f32,
) -> impl Fn(f32, f32) -> Bend + Copy {
    let (amplitude, turn, phase) = (
        pixels(amplitude),
        clamp(cycles, -1.0e3, 1.0e3) * TAU,
        finite(phase),
    );
    move |u, v| {
        let [along, _] = axis.split(u, v);
        Bend::shifted(axis.join(0.0, amplitude * sin(phase + turn * along)))
    }
}

/// Leans the window: its far end along `axis` moves `amount` pixels sideways
/// and its near end as many the other way.
#[inline]
pub fn shear(axis: Axis, amount: f32) -> impl Fn(f32, f32) -> Bend + Copy {
    let amount = pixels(amount);
    move |u, v| {
        let [along, _] = axis.split(u, v);
        Bend::shifted(axis.join(0.0, amount * (along * 2.0 - 1.0)))
    }
}

/// Draws the window together around `focus`, a place on it: not at all at
/// `strength` 0, and at 1 so much that the places around it meet there. What
/// lies `reach` or more away, as a share of the window, stays.
#[inline]
pub fn pinch(
    size: [f32; 2],
    focus: [f32; 2],
    reach: f32,
    strength: f32,
) -> impl Fn(f32, f32) -> Bend + Copy {
    let (size, focus) = (extent(size), focus.map(clamp01));
    let (reach, strength) = (clamp(reach, 1.0e-3, 1.0e3), clamp01(strength));
    let nearness = 1.0 / (reach * reach);
    move |u, v| {
        let away = [u - focus[0], v - focus[1]];
        let squared = (away[0] * away[0] + away[1] * away[1]) * nearness;
        if squared >= 1.0 {
            return Bend::default();
        }
        let t = sqrt(squared);
        let pull = strength * (1.0 - t * t * (3.0 - 2.0 * t));
        Bend::shifted([-away[0] * size[0] * pull, -away[1] * size[1] * pull])
    }
}

/// Hangs the window from its upper corners like cloth: the middle of its lower
/// edge drops by `depth` pixels.
#[inline]
pub fn sag(depth: f32) -> impl Fn(f32, f32) -> Bend + Copy {
    let depth = pixels(depth);
    move |u, v| Bend::shifted([0.0, depth * 4.0 * u * (1.0 - u) * v])
}

/// Lets the window trail behind a drag: the place under `grip` stays with the
/// pointer, and the farther a place is from it the closer it comes to lagging
/// by `lag` pixels. `stiffness` above 1 keeps more of the window near the grip
/// in place.
#[inline]
pub fn drag_lag(lag: [f32; 2], grip: [f32; 2], stiffness: f32) -> impl Fn(f32, f32) -> Bend + Copy {
    let (lag, grip) = (lag.map(pixels), grip.map(clamp01));
    let stiffness = clamp(stiffness, 0.1, 10.0);
    move |u, v| {
        let away = [u - grip[0], v - grip[1]];
        // The farthest any place can be from any grip is the diagonal.
        let share = sqrt((away[0] * away[0] + away[1] * away[1]) * 0.5);
        // Straight at a stiffness of 1, and bent as a power would be, at a
        // small part of its fuel.
        let trailing = share / (share + stiffness * (1.0 - share));
        Bend::shifted([lag[0] * trailing, lag[1] * trailing])
    }
}

/// Folds the window over a crease across `axis` at `hinge`: what lies beyond
/// it lifts at `progress` 0, stands upright at one half and lies flat on the
/// rest at 1. `size` is the window's.
#[inline]
pub fn fold(
    axis: Axis,
    size: [f32; 2],
    hinge: f32,
    progress: f32,
) -> impl Fn(f32, f32) -> Bend + Copy {
    let [width, height] = extent(size);
    let [length, _] = axis.split(width, height);
    let hinge = clamp01(hinge);
    let (sin, cos) = sin_cos(clamp01(progress) * PI);
    // Half a turn, rounded, is a hair more than one.
    let sin = sin.max(0.0);
    move |u, v| {
        let [along, _] = axis.split(u, v);
        let beyond = (along - hinge).max(0.0);
        // A smooth crease: the shade grows over the first tenth of the flap.
        let on_flap = (beyond * 10.0).min(1.0);
        Bend {
            offset: axis.join(beyond * length * (cos - 1.0), 0.0),
            shade: 0.6 * sin * on_flap,
        }
    }
}

/// Rolls the window up along `axis` around a cylinder of `radius` pixels, from
/// its far end at `progress` 0 to its near end at 1.
#[inline]
pub fn curl(
    axis: Axis,
    size: [f32; 2],
    radius: f32,
    progress: f32,
) -> impl Fn(f32, f32) -> Bend + Copy {
    let [width, height] = extent(size);
    let [length, _] = axis.split(width, height);
    let radius = clamp(radius, 1.0, MAX_WINDOW_LATTICE_DISPLACEMENT);
    let lifted_from = 1.0 - clamp01(progress);
    move |u, v| {
        let [along, _] = axis.split(u, v);
        let beyond = (along - lifted_from) * length;
        if beyond <= 0.0 {
            return Bend::default();
        }
        let (sin, cos) = sin_cos(beyond / radius);
        Bend {
            offset: axis.join(radius * sin - beyond, 0.0),
            // Light from the front fades as the sheet turns away.
            shade: 0.35 * (1.0 - cos),
        }
    }
}

/// Turns the window in space about its centre, by `angles` radians around x
/// and y, seen from `distance` pixels away. A quarter turn is edge on.
#[inline]
pub fn tilt(size: [f32; 2], angles: [f32; 2], distance: f32) -> impl Fn(f32, f32) -> Bend + Copy {
    let size = extent(size);
    let reach = (size[0] + size[1]) * 0.5;
    // The eye stays in front of the nearest corner.
    let distance = clamp(distance, reach + 1.0, f32::MAX);
    let quarter = PI * 0.5;
    let (sin_x, cos_x) = sin_cos(clamp(angles[0], -quarter, quarter));
    let (sin_y, cos_y) = sin_cos(clamp(angles[1], -quarter, quarter));
    let shade = 0.5 * (1.0 - cos_x * cos_y);
    move |u, v| {
        let (x, y) = ((u - 0.5) * size[0], (v - 0.5) * size[1]);
        let turned = [x * cos_y, y * cos_x + x * sin_y * sin_x];
        let depth = y * sin_x - x * sin_y * cos_x;
        let nearer = distance / (distance - depth);
        Bend {
            offset: [turned[0] * nearer - x, turned[1] * nearer - y],
            shade,
        }
    }
}

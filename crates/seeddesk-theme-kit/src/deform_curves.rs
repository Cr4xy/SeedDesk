//! Warps that take a whole window away, for a window that opens, closes or
//! shrinks to its button.
//!
//! Each takes `away`, how far the window stands from being itself: at 0 every
//! warp leaves it exactly flat, and at 1 it is as far gone as the warp takes
//! it. A window that opens runs from 1 to 0, one that closes from 0 to 1. The
//! warp each function answers is a function of a place on the window like those
//! of [`lattice_curves`](crate::lattice_curves), which adds them up and writes
//! them:
//!
//! ```
//! use seeddesk_theme_kit::deform_curves::{funnel, Funnel};
//! use seeddesk_theme_kit::lattice_curves::bend;
//! use seeddesk_theme_sdk::{lattice_target, LatticeWriter};
//!
//! let mut lattice = LatticeWriter::<289>::new();
//! lattice.begin(9, 9);
//! let size = [800.0, 600.0];
//! // To the window's button, or straight down where it has none.
//! let toward = lattice_target().unwrap_or([0.0, size[1]]);
//! bend(&mut lattice, funnel(size, toward, 0.4, Funnel::default()));
//! ```
//!
//! Distances are logical pixels, angles radians, and shares go from 0 to 1.
//! Every parameter is held to the range its type names. A sharp fold is only as
//! sharp as the grid has a line where it runs, so have the lattice drawn in
//! straight pieces
//! ([`set_smooth(false)`](seeddesk_theme_sdk::LatticeWriter::set_smooth)) and
//! let the panels divide the grid's cells ([`panels_on`]).
//!
//! On the grid of 9 by 9 points the host asks for, each takes less than a quarter of
//! [`MAX_WINDOW_LATTICE_FUEL`](seeddesk_theme_sdk::MAX_WINDOW_LATTICE_FUEL).

use seeddesk_theme_sdk::MAX_WINDOW_LATTICE_EXTENT;

use crate::lattice_curves::{Axis, Bend};
use crate::math::{clamp, clamp01, floor, lerp, powf, sin, sin_cos, smoothstep, sqrt, PI, TAU};
use crate::rand::{hash_cell, hash_f32, hash_u32};

/// One side of a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

impl Edge {
    /// The axis that leads away from the edge.
    #[must_use]
    pub const fn axis(self) -> Axis {
        match self {
            Self::Top | Self::Bottom => Axis::Down,
            Self::Left | Self::Right => Axis::Across,
        }
    }

    /// Whether the axis starts at the edge rather than ending there.
    const fn starts(self) -> bool {
        matches!(self, Self::Top | Self::Left)
    }

    /// How far a place lies from the edge, 1 at the opposite one.
    const fn from(self, u: f32, v: f32) -> f32 {
        match self {
            Self::Top => v,
            Self::Bottom => 1.0 - v,
            Self::Left => u,
            Self::Right => 1.0 - u,
        }
    }
}

fn side(length: f32) -> f32 {
    clamp(length, 1.0, MAX_WINDOW_LATTICE_EXTENT)
}

fn shading(shade: f32) -> f32 {
    clamp(shade, -1.0, 1.0)
}

/// How a place that now lies at `at` bends, `flat` leaving it alone.
#[inline]
fn moved(flat: bool, size: [f32; 2], [u, v]: [f32; 2], at: [f32; 2], shade: f32) -> Bend {
    if flat {
        return Bend::default();
    }
    Bend {
        offset: [at[0] - u * size[0], at[1] - v * size[1]],
        shade,
    }
}

/// An eye in front of the middle of a window.
#[derive(Clone, Copy)]
struct Eye {
    middle: [f32; 2],
    distance: f32,
}

impl Eye {
    /// `depth` times the window's longer side away, from 0.8 to 6.
    fn before(size: [f32; 2], depth: f32) -> Self {
        Self {
            middle: size.map(|side| side * 0.5),
            distance: clamp(depth, 0.8, 6.0) * size[0].max(size[1]),
        }
    }

    /// Where the eye sees a place `z` behind the window's plane.
    #[inline]
    fn sees(self, x: f32, y: f32, z: f32) -> [f32; 2] {
        let nearer = self.distance / (self.distance + z).max(self.distance * 0.05);
        [
            self.middle[0] + (x - self.middle[0]) * nearer,
            self.middle[1] + (y - self.middle[1]) * nearer,
        ]
    }
}

/// How [`funnel`] pours a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Funnel {
    /// How far the far side trails behind the near one, as a share of the
    /// whole way: 0 to 2.
    pub lag: f32,
    /// The window's width as it arrives, as a share of its own: 0.02 to 0.5.
    pub pinch: f32,
    pub shade: f32,
}

impl Default for Funnel {
    fn default() -> Self {
        Self {
            lag: 0.8,
            pinch: 0.08,
            shade: 0.15,
        }
    }
}

/// The way a window takes to a place: along the axis that leads there, the
/// nearer side first.
#[derive(Clone, Copy)]
struct Pour {
    axis: Axis,
    ahead: bool,
    length: f32,
    breadth: f32,
    aim: [f32; 2],
}

impl Pour {
    fn toward(size: [f32; 2], toward: [f32; 2]) -> Self {
        let reach = MAX_WINDOW_LATTICE_EXTENT;
        let toward = toward.map(|along| clamp(along, -reach, reach));
        let target = [size[0] * 0.5 + toward[0], size[1] * 0.5 + toward[1]];
        if toward[1].abs() >= toward[0].abs() {
            Self {
                axis: Axis::Down,
                ahead: toward[1] > 0.0,
                length: size[1],
                breadth: size[0],
                aim: [target[1], target[0]],
            }
        } else {
            Self {
                axis: Axis::Across,
                ahead: toward[0] > 0.0,
                length: size[0],
                breadth: size[1],
                aim: target,
            }
        }
    }

    /// Along the way, and across it.
    const fn split(self, u: f32, v: f32) -> [f32; 2] {
        match self.axis {
            Axis::Across => [u, v],
            Axis::Down => [v, u],
        }
    }

    const fn join(self, along: f32, aside: f32) -> [f32; 2] {
        match self.axis {
            Axis::Across => [along, aside],
            Axis::Down => [aside, along],
        }
    }

    const fn behind(self, along: f32) -> f32 {
        if self.ahead {
            1.0 - along
        } else {
            along
        }
    }
}

/// Pours the window into a point `toward` its middle: the side nearest to it
/// goes first and the rest narrows after it.
#[inline]
pub fn funnel(
    size: [f32; 2],
    toward: [f32; 2],
    away: f32,
    shape: Funnel,
) -> impl Fn(f32, f32) -> Bend + Copy {
    let (size, away) = (size.map(side), clamp01(away));
    let lag = clamp(shape.lag, 0.0, 2.0);
    let pinch = clamp(shape.pinch, 0.02, 0.5);
    let shade = shading(shape.shade);
    let pour = Pour::toward(size, toward);
    move |u, v| {
        let [along, aside] = pour.split(u, v);
        let phase = clamp01(away * (1.0 + lag) - pour.behind(along) * lag);
        let narrow = smoothstep(0.0, 1.0, phase * 1.4);
        let at = pour.join(
            lerp(
                along * pour.length,
                pour.aim[0],
                smoothstep(0.0, 1.0, phase),
            ),
            lerp(
                aside * pour.breadth,
                pour.aim[1] + (aside - 0.5) * pour.breadth * pinch,
                narrow,
            ),
        );
        moved(away == 0.0, size, [u, v], at, shade * narrow)
    }
}

/// How [`tapered_funnel`] pours a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TaperedFunnel {
    /// As [`Funnel::lag`].
    pub lag: f32,
    /// As [`Funnel::pinch`].
    pub pinch: f32,
    /// How far the middle runs ahead of the sides, as a share of the way: 0 to
    /// 0.6.
    pub point: f32,
    /// How many of its longer sides away the window is seen from: 0.8 to 6.
    pub depth: f32,
    pub shade: f32,
}

impl Default for TaperedFunnel {
    fn default() -> Self {
        Self {
            lag: 0.78,
            pinch: 0.08,
            point: 0.28,
            depth: 2.5,
            shade: 0.4,
        }
    }
}

/// [`funnel`] whose middle runs ahead to a point, its sides bowed back.
#[inline]
pub fn tapered_funnel(
    size: [f32; 2],
    toward: [f32; 2],
    away: f32,
    shape: TaperedFunnel,
) -> impl Fn(f32, f32) -> Bend + Copy {
    let (size, away) = (size.map(side), clamp01(away));
    let lag = clamp(shape.lag, 0.0, 2.0);
    let pinch = clamp(shape.pinch, 0.02, 0.5);
    let point = clamp(shape.point, 0.0, 0.6);
    let shade = shading(shape.shade);
    let (pour, eye) = (Pour::toward(size, toward), Eye::before(size, shape.depth));
    let sent = away * (1.0 + (1.0 + point * 0.55) * lag);
    move |u, v| {
        let [along, aside] = pour.split(u, v);
        let from_middle = (aside - 0.5) * 2.0;
        let bowed = from_middle * from_middle;
        let behind = pour.behind(along) + point * bowed * 0.55;
        let phase = clamp01(sent - behind * lag);
        let reach = smoothstep(0.0, 1.0, phase);
        let narrow = smoothstep(0.0, 1.0, phase * 1.45);
        let [x, y] = pour.join(
            lerp(along * pour.length, pour.aim[0], reach),
            lerp(
                aside * pour.breadth,
                pour.aim[1] + (aside - 0.5) * pour.breadth * pinch,
                narrow,
            ),
        );
        let z = (bowed - 0.35) * pour.breadth * 0.24 * narrow * (1.0 - reach);
        let darker = shade * narrow * (bowed * 0.75 - (1.0 - from_middle.abs()) * 0.30);
        moved(away == 0.0, size, [u, v], eye.sees(x, y, z), darker)
    }
}

/// The number of panels nearest to `wanted` whose creases all run along lines
/// of a grid of `points` control points, so that each stays sharp.
#[must_use]
pub fn panels_on(points: u32, wanted: u32) -> u32 {
    let cells = points.saturating_sub(1).max(1);
    let wanted = wanted.clamp(1, cells);
    // The nearer divisor, the finer one of two as near.
    (0..cells)
        .flat_map(|apart| [wanted.checked_add(apart), wanted.checked_sub(apart)])
        .flatten()
        .find(|panels| *panels > 0 && cells.is_multiple_of(*panels))
        .unwrap_or(1)
}

/// How [`panel_fold`] folds a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelFold {
    /// 2 to 16; see [`panels_on`].
    pub panels: u32,
    /// The edge the panels close onto.
    pub onto: Edge,
    /// How many of its longer sides away the window is seen from: 0.8 to 6.
    pub depth: f32,
    pub shade: f32,
}

impl Default for PanelFold {
    fn default() -> Self {
        Self {
            panels: 4,
            onto: Edge::Top,
            depth: 2.5,
            shade: 0.4,
        }
    }
}

/// Folds the window up in even panels, one to and one fro, onto one edge.
#[inline]
pub fn panel_fold(size: [f32; 2], away: f32, shape: PanelFold) -> impl Fn(f32, f32) -> Bend + Copy {
    let (size, away) = (size.map(side), clamp01(away));
    let panels = shape.panels.clamp(2, 16) as f32;
    let (onto, shade) = (shape.onto, shading(shape.shade));
    let eye = Eye::before(size, shape.depth);
    let length = match onto.axis() {
        Axis::Across => size[0],
        Axis::Down => size[1],
    };
    // Never quite shut, so that no panel turns its back.
    let (sin, cos) = sin_cos(smoothstep(0.0, 1.0, away) * PI * 0.5 * 0.97);
    let (rise, shortened) = (length / panels * sin, length * cos);
    move |u, v| {
        let from = onto.from(u, v);
        let place = from * panels;
        let half = place * 0.5;
        // 0 on every second crease, 1 on those between.
        let ridge = 1.0 - ((half - floor(half)) * 2.0 - 1.0).abs();
        let folded = from * shortened;
        let along = if onto.starts() {
            folded
        } else {
            length - folded
        };
        let z = ridge * rise;
        let at = match onto.axis() {
            Axis::Across => eye.sees(along, v * size[1], z),
            Axis::Down => eye.sees(u * size[0], along, z),
        };
        let darker = lerp(shade * -0.35, shade, ridge) * sin;
        moved(away == 0.0, size, [u, v], at, darker)
    }
}

/// How [`folded_plane`] folds and flies a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FoldedPlane {
    /// The share of the way it flies itself, 0 to 1: less where the window is
    /// carried along that way as well.
    pub flight: f32,
    /// How high it arcs, as a share of how far it flies: 0 to 1.
    pub lift: f32,
    /// Its size as it arrives, as a share of the window: 0.02 to 1.
    pub arrive: f32,
    pub shade: f32,
}

impl Default for FoldedPlane {
    fn default() -> Self {
        Self {
            flight: 1.0,
            lift: 0.35,
            arrive: 0.08,
            shade: 0.4,
        }
    }
}

/// Folds the window into a dart in the first part of the way, which then flies
/// in an arc to a point `toward` the window's middle, nose first.
#[inline]
pub fn folded_plane(
    size: [f32; 2],
    toward: [f32; 2],
    away: f32,
    shape: FoldedPlane,
) -> impl Fn(f32, f32) -> Bend + Copy {
    const FOLDED: f32 = 0.45;
    let (size, away) = (size.map(side), clamp01(away));
    let reach = MAX_WINDOW_LATTICE_EXTENT;
    let toward = toward.map(|along| clamp(along, -reach, reach));
    let shade = shading(shape.shade);
    let folded = smoothstep(0.0, FOLDED, away);
    let flown = smoothstep(FOLDED, 1.0, away);
    let middle = size.map(|side| side * 0.5);
    let flight = clamp01(shape.flight);
    let far = toward.map(|along| along * flight);
    let high = clamp01(shape.lift) * sqrt(far[0] * far[0] + far[1] * far[1]);
    // A quadratic curve whose control point stands over the middle of the way.
    let rest = 1.0 - flown;
    let (early, late) = (2.0 * rest * flown, flown * flown);
    let centre = [
        middle[0] + far[0] * (early * 0.5 + late),
        middle[1] + far[1] * (early * 0.5 + late) - high * early,
    ];
    let heading = crate::math::atan2(toward[0], -toward[1]);
    let (sin, cos) = sin_cos(heading * smoothstep(0.0, 1.0, flown * 1.6));
    let shrink = lerp(1.0, clamp(shape.arrive, 0.02, 1.0), flown);
    move |u, v| {
        let (x, y) = ((u - 0.5) * size[0], (v - 0.5) * size[1]);
        let wing = 0.12 + 0.55 * v;
        let x_folded = lerp(x, x * wing, folded) * shrink;
        let y_folded = lerp(y, y * 0.85, folded) * shrink;
        let at = [
            centre[0] + x_folded * cos - y_folded * sin,
            centre[1] + x_folded * sin + y_folded * cos,
        ];
        let keel = if u < 0.5 {
            shade
        } else if u > 0.5 {
            shade * -0.5
        } else {
            0.0
        };
        moved(away == 0.0, size, [u, v], at, keel * folded)
    }
}

/// How [`crease_crumple`] crushes a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crumple {
    /// Its size once crushed, as a share of the window: 0.05 to 0.8.
    pub ball: f32,
    /// How far its creases jut out: 0 to 1.
    pub creases: f32,
    pub shade: f32,
    /// Tells one window's creases from another's.
    pub seed: u32,
}

impl Default for Crumple {
    fn default() -> Self {
        Self {
            ball: 0.22,
            creases: 0.6,
            shade: 0.4,
            seed: 0,
        }
    }
}

/// Crushes the window to a ball, each control point of the grid of `cols` by
/// `rows` jutting out its own way.
#[inline]
pub fn crease_crumple(
    size: [f32; 2],
    [cols, rows]: [u32; 2],
    away: f32,
    shape: Crumple,
) -> impl Fn(f32, f32) -> Bend + Copy {
    let (size, away) = (size.map(side), clamp01(away));
    let cells = [cols, rows].map(|points| points.clamp(2, 64) as f32 - 1.0);
    let crushed = smoothstep(0.0, 1.0, away);
    let squeeze = lerp(1.0, clamp(shape.ball, 0.05, 0.8), crushed);
    let reach = clamp01(shape.creases) * size[0].min(size[1]) * 0.09 * crushed;
    let (shade, seed) = (shading(shape.shade) * crushed, shape.seed);
    move |u, v| {
        let cell = [u * cells[0] + 0.5, v * cells[1] + 0.5].map(|place| place as i32);
        let first = hash_cell(seed, cell);
        let second = hash_u32(first);
        // The rim creases less than the inside, so the ball stays round.
        let rim = u <= 0.0 || u >= 1.0 || v <= 0.0 || v >= 1.0;
        let jolt = reach * (0.4 + 0.6 * hash_f32(second)) * if rim { 0.5 } else { 1.0 };
        let (sin, cos) = sin_cos(hash_f32(first) * TAU);
        let at = [
            size[0] * (0.5 + (u - 0.5) * squeeze) + cos * jolt,
            size[1] * (0.5 + (v - 0.5) * squeeze) + sin * jolt,
        ];
        let facet = (hash_f32(hash_u32(second)) * 2.0 - 1.0) * shade;
        moved(away == 0.0, size, [u, v], at, facet)
    }
}

/// Where [`peel`] takes hold of a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeelFrom {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Edge(Edge),
}

/// How [`peel`] curls a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Peel {
    pub from: PeelFrom,
    /// The roll's radius, as a share of the window's diagonal: 0.02 to 0.3.
    pub radius: f32,
    /// How many of its longer sides away the window is seen from: 0.8 to 6.
    pub depth: f32,
    pub shade: f32,
}

impl Default for Peel {
    fn default() -> Self {
        Self {
            from: PeelFrom::BottomRight,
            radius: 0.1, // theme-ratchet: content
            depth: 2.5,
            shade: 0.4,
        }
    }
}

/// Peels the window off like a page, from a corner or a whole edge: what the
/// roll has passed lies upside down over the rest.
#[inline]
pub fn peel(size: [f32; 2], away: f32, shape: Peel) -> impl Fn(f32, f32) -> Bend + Copy {
    let (size, away) = (size.map(side), clamp01(away));
    let [width, height] = size;
    let diagonal = sqrt(width * width + height * height);
    let radius = clamp(shape.radius, 0.02, 0.3) * diagonal;
    let (shade, eye) = (shading(shape.shade), Eye::before(size, shape.depth));
    let (slant, rise) = (width / diagonal, height / diagonal);
    let (start, direction, span) = match shape.from {
        PeelFrom::BottomRight => (size, [-slant, -rise], diagonal),
        PeelFrom::BottomLeft => ([0.0, height], [slant, -rise], diagonal),
        PeelFrom::TopRight => ([width, 0.0], [-slant, rise], diagonal),
        PeelFrom::TopLeft => ([0.0, 0.0], [slant, rise], diagonal),
        PeelFrom::Edge(Edge::Bottom) => ([0.0, height], [0.0, -1.0], height),
        PeelFrom::Edge(Edge::Top) => ([0.0, 0.0], [0.0, 1.0], height),
        PeelFrom::Edge(Edge::Left) => ([0.0, 0.0], [1.0, 0.0], width),
        PeelFrom::Edge(Edge::Right) => ([width, 0.0], [-1.0, 0.0], width),
    };
    let half_turn = PI * radius;
    let line = smoothstep(0.0, 1.0, away) * (span + half_turn);
    move |u, v| {
        let (x, y) = (u * width, v * height);
        let along = (x - start[0]) * direction[0] + (y - start[1]) * direction[1];
        let behind = line - along;
        if behind <= 0.0 {
            return Bend::default();
        }
        let (rolled, z, darker) = if behind < half_turn {
            let (sin, cos) = sin_cos(behind / radius);
            let darker = if cos > 0.0 { 0.6 * sin } else { -0.5 };
            (line - radius * sin, -radius * (1.0 - cos), darker)
        } else {
            (line + (behind - half_turn), -2.0 * radius, -0.4)
        };
        let shift = rolled - along;
        let at = eye.sees(x + direction[0] * shift, y + direction[1] * shift, z);
        moved(away == 0.0, size, [u, v], at, darker * shade)
    }
}

/// Turns the window by `angle` about the line `pivot` pixels along `axis`,
/// which runs across it.
#[inline]
fn turned(
    size: [f32; 2],
    axis: Axis,
    pivot: f32,
    angle: f32,
    depth: f32,
    shade: f32,
) -> impl Fn(f32, f32) -> Bend + Copy {
    let eye = Eye::before(size, depth);
    let (sin, cos) = sin_cos(clamp(angle, -PI, PI));
    let darker = shading(shade) * (1.0 - cos.abs());
    let flat = angle == 0.0;
    move |u, v| {
        let (x, y) = (u * size[0], v * size[1]);
        let at = match axis {
            Axis::Across => eye.sees(pivot + (x - pivot) * cos, y, (x - pivot) * sin),
            Axis::Down => eye.sees(x, pivot + (y - pivot) * cos, (y - pivot) * sin),
        };
        moved(flat, size, [u, v], at, darker)
    }
}

/// How [`flip`] and [`edge_swing`] turn a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    /// How far it has turned in the end, in radians: at most half a turn
    /// either way.
    pub angle: f32,
    /// How many of its longer sides away the window is seen from: 0.8 to 6.
    pub depth: f32,
    pub shade: f32,
}

impl Default for Turn {
    fn default() -> Self {
        Self {
            angle: PI * 0.5,
            depth: 2.5,
            shade: 0.4,
        }
    }
}

/// Turns the window in space about its middle: side to side along
/// [`Axis::Across`], top over bottom along [`Axis::Down`].
#[inline]
pub fn flip(
    size: [f32; 2],
    axis: Axis,
    away: f32,
    shape: Turn,
) -> impl Fn(f32, f32) -> Bend + Copy {
    let size = size.map(side);
    let middle = match axis {
        Axis::Across => size[0] * 0.5,
        Axis::Down => size[1] * 0.5,
    };
    let angle = shape.angle * smoothstep(0.0, 1.0, away);
    turned(size, axis, middle, angle, shape.depth, shape.shade)
}

/// Swings the window on one edge, like a door or a flap.
#[inline]
pub fn edge_swing(
    size: [f32; 2],
    hinge: Edge,
    away: f32,
    shape: Turn,
) -> impl Fn(f32, f32) -> Bend + Copy {
    let size = size.map(side);
    let angle = shape.angle * smoothstep(0.0, 1.0, away);
    let (pivot, angle) = match hinge {
        Edge::Top | Edge::Left => (0.0, angle),
        Edge::Bottom => (size[1], -angle),
        Edge::Right => (size[0], -angle),
    };
    turned(size, hinge.axis(), pivot, angle, shape.depth, shape.shade)
}

/// What of a window [`squash_jelly`] stays put.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    Bottom,
    Top,
    Middle,
}

/// How [`squash_jelly`] squashes a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Squash {
    /// How far it is squashed, as a share of its height: 0 to 0.6.
    pub squash: f32,
    /// How far its middle bulges meanwhile, as a share of its width: 0 to 0.6.
    pub bulge: f32,
    /// How often it swings on the way, in half swings: 0.5 to 6.
    pub wobbles: f32,
    pub anchor: Anchor,
}

impl Default for Squash {
    fn default() -> Self {
        Self {
            squash: 0.3,
            bulge: 0.2,
            wobbles: 2.5,
            anchor: Anchor::Bottom,
        }
    }
}

/// Squashes the window and lets it swing like jelly. `away` may fall to -0.5,
/// for a curve that shoots past: the window then stretches.
#[inline]
pub fn squash_jelly(size: [f32; 2], away: f32, shape: Squash) -> impl Fn(f32, f32) -> Bend + Copy {
    let (size, away) = (size.map(side), clamp(away, -0.5, 1.0));
    let turn = clamp(shape.wobbles, 0.5, 6.0) * PI * (1.0 - away);
    let swing = away.max(0.0) * sin_cos(turn).1 + away.min(0.0);
    let squash = clamp(shape.squash, 0.0, 0.6) * size[1] * swing;
    let bulge = clamp(shape.bulge, 0.0, 0.6) * size[0] * swing;
    let anchor = shape.anchor;
    move |u, v| {
        let down = match anchor {
            Anchor::Bottom => 1.0 - v,
            Anchor::Top => -v,
            Anchor::Middle => (v - 0.5) * 2.0,
        };
        Bend::shifted([(u - 0.5) * bulge * sin(PI * v), down * squash])
    }
}

/// How [`radial_ripple`] and [`pole_flag`] make waves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Waves {
    /// How many run over the window at once: 0.5 to 8.
    pub waves: f32,
    /// How far they move it, in pixels: 0 to 64.
    pub amplitude: f32,
    pub shade: f32,
}

impl Default for Waves {
    fn default() -> Self {
        Self {
            waves: 2.0,
            amplitude: 16.0,
            shade: 0.4,
        }
    }
}

impl Waves {
    fn held(self) -> Self {
        Self {
            waves: clamp(self.waves, 0.5, 8.0),
            amplitude: clamp(self.amplitude, 0.0, 64.0),
            shade: shading(self.shade),
        }
    }
}

/// Rings run out over the window from its middle, as from a drop in water.
#[inline]
pub fn radial_ripple(size: [f32; 2], away: f32, shape: Waves) -> impl Fn(f32, f32) -> Bend + Copy {
    let (size, away) = (size.map(side), clamp01(away));
    let Waves {
        waves,
        amplitude,
        shade,
    } = shape.held();
    let reach = sqrt(size[0] * size[0] + size[1] * size[1]) * 0.5;
    let (push, darker) = (amplitude * away, shade * away * 0.6);
    let run = (1.0 - away) * 2.0;
    move |u, v| {
        let from = [(u - 0.5) * size[0], (v - 0.5) * size[1]];
        let distance = sqrt(from[0] * from[0] + from[1] * from[1]);
        let share = distance / reach;
        let (sin, cos) = sin_cos(TAU * (waves * share - run));
        // The middle has no outward to go.
        let out = push * sin * (1.0 - 0.5 * share) / distance.max(1.0e-3);
        Bend {
            offset: [from[0] * out, from[1] * out],
            shade: darker * cos,
        }
    }
}

/// How [`swirl_twist`] winds a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Swirl {
    /// Whole turns its middle makes: 2 either way.
    pub turns: f32,
    /// How much smaller it gets meanwhile: 0 to 1.
    pub shrink: f32,
}

impl Default for Swirl {
    fn default() -> Self {
        Self {
            turns: 0.75,
            shrink: 0.6,
        }
    }
}

/// Winds the window up around its middle, which turns farther than its rim.
#[inline]
pub fn swirl_twist(size: [f32; 2], away: f32, shape: Swirl) -> impl Fn(f32, f32) -> Bend + Copy {
    let (size, away) = (size.map(side), clamp01(away));
    let wound = smoothstep(0.0, 1.0, away);
    let turn = clamp(shape.turns, -2.0, 2.0) * TAU * wound;
    let smaller = 1.0 - clamp01(shape.shrink) * wound;
    let reach = sqrt(size[0] * size[0] + size[1] * size[1]) * 0.5;
    move |u, v| {
        let from = [(u - 0.5) * size[0], (v - 0.5) * size[1]];
        let distance = sqrt(from[0] * from[0] + from[1] * from[1]);
        let inner = (1.0 - distance / reach).max(0.0);
        let (sin, cos) = sin_cos(turn * (0.25 + 0.75 * inner * inner));
        let at = [
            (from[0] * cos - from[1] * sin) * smaller,
            (from[0] * sin + from[1] * cos) * smaller,
        ];
        if away == 0.0 {
            return Bend::default();
        }
        Bend::shifted([at[0] - from[0], at[1] - from[1]])
    }
}

/// Lets the window fly like a flag from a pole along one edge, which holds
/// still.
#[inline]
pub fn pole_flag(
    size: [f32; 2],
    pole: Edge,
    away: f32,
    shape: Waves,
) -> impl Fn(f32, f32) -> Bend + Copy {
    let away = clamp01(away);
    let Waves {
        waves,
        amplitude,
        shade,
    } = shape.held();
    // Waves longer than the window is wide only lean it.
    let across = match pole.axis() {
        Axis::Across => size[1],
        Axis::Down => size[0],
    };
    let push = amplitude.min(side(across)) * away;
    let (darker, run) = (shade * away * 0.6, (1.0 - away) * 1.5);
    move |u, v| {
        let along = pole.from(u, v);
        let (sin, cos) = sin_cos(TAU * (waves * along - run));
        let lift = push * sin * along;
        Bend {
            offset: match pole.axis() {
                Axis::Across => [0.0, lift],
                Axis::Down => [lift, 0.0],
            },
            shade: darker * cos * along,
        }
    }
}

/// How [`pointed_arch`] raises a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointedArch {
    /// How high its top runs up to a point, as a share of its height: 0 to
    /// 0.45.
    pub crown: f32,
    /// How much narrower it gets toward the top: 0 to 0.65.
    pub taper: f32,
    /// How far its sides turn away, as a share of its shorter side: 0 to 0.6.
    pub vault: f32,
    /// How many of its longer sides away the window is seen from: 0.8 to 6.
    pub depth: f32,
    pub shade: f32,
}

impl Default for PointedArch {
    fn default() -> Self {
        Self {
            crown: 0.24,
            taper: 0.36,
            vault: 0.24,
            depth: 2.5,
            shade: 0.4,
        }
    }
}

/// Draws the window's top up into a pointed arch, its sides turning away.
#[inline]
pub fn pointed_arch(
    size: [f32; 2],
    away: f32,
    shape: PointedArch,
) -> impl Fn(f32, f32) -> Bend + Copy {
    let (size, away) = (size.map(side), clamp01(away));
    let bent = smoothstep(0.0, 1.0, away);
    let crown = clamp(shape.crown, 0.0, 0.45) * size[1] * bent;
    let taper = clamp(shape.taper, 0.0, 0.65) * bent;
    let vault = clamp(shape.vault, 0.0, 0.6) * size[0].min(size[1]) * bent;
    let (shade, eye) = (shading(shape.shade) * bent, Eye::before(size, shape.depth));
    move |u, v| {
        let aside = ((u - 0.5) * 2.0).abs();
        let bowed = aside * aside;
        let high = powf(1.0 - v, 1.35);
        let lift = crown * high * (0.32 * bowed - powf(1.0 - aside, 1.45));
        let narrower = 1.0 - taper * high * (0.35 + 0.65 * aside);
        let at = eye.sees(
            size[0] * (0.5 + (u - 0.5) * narrower),
            v * size[1] + lift,
            vault * (bowed - 0.35) * (0.45 + 0.55 * high),
        );
        let darker = shade * (bowed * 0.85 - (1.0 - aside) * 0.38 * high);
        moved(away == 0.0, size, [u, v], at, darker)
    }
}

/// How [`ribbed_dome`] swells a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RibbedDome {
    /// How far its middle comes forward, as a share of its shorter side: 0 to
    /// 0.55.
    pub dome: f32,
    /// How far its corners draw in: 0 to 0.65.
    pub pinch: f32,
    /// How deep the four ribs between them run: 0 to 0.4.
    pub ribs: f32,
    /// How many of its longer sides away the window is seen from: 0.8 to 6.
    pub depth: f32,
    pub shade: f32,
}

impl Default for RibbedDome {
    fn default() -> Self {
        Self {
            dome: 0.26,
            pinch: 0.34,
            ribs: 0.16,
            depth: 2.5,
            shade: 0.4,
        }
    }
}

/// Swells the window into a dome with four ribs, its corners drawn in.
#[inline]
pub fn ribbed_dome(
    size: [f32; 2],
    away: f32,
    shape: RibbedDome,
) -> impl Fn(f32, f32) -> Bend + Copy {
    let (size, away) = (size.map(side), clamp01(away));
    let bent = smoothstep(0.0, 1.0, away);
    let dome = clamp(shape.dome, 0.0, 0.55) * size[0].min(size[1]) * bent;
    let pinch = clamp(shape.pinch, 0.0, 0.65) * bent;
    let ribs = clamp(shape.ribs, 0.0, 0.4);
    let (shade, eye) = (shading(shape.shade) * bent, Eye::before(size, shape.depth));
    move |u, v| {
        let (x, y) = ((u - 0.5) * 2.0, (v - 0.5) * 2.0);
        let (xx, yy) = (x * x, y * y);
        let squared = xx + yy;
        // The cosine of four times the angle, without the angle.
        let rib = if squared > 1.0e-10 {
            1.0 - 8.0 * xx * yy / (squared * squared)
        } else {
            1.0
        };
        let out = sqrt(squared * 0.5);
        let ribbed = ribs * rib * out;
        let radial = 1.0 - pinch * (0.25 * out + 0.75 * xx * yy) + ribbed * 0.14 * bent;
        let at = eye.sees(
            size[0] * (0.5 + (u - 0.5) * radial),
            size[1] * (0.5 + (v - 0.5) * radial),
            dome * (squared * 0.5 - 0.55 - ribbed * 0.35),
        );
        let darker = shade * (squared * 0.45 - (1.0 - out) * 0.42 - ribbed * 0.55);
        moved(away == 0.0, size, [u, v], at, darker)
    }
}

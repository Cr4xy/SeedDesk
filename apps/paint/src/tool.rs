//! Module boundary: `crate::app` handles drag input and pre-drag snapshots; this module defines
//! tools and image mutations (`Stroke` for freehand curves, pre-drag re-application for interactive
//! shapes).

use crate::art::Icon;
use crate::geom::Rect;
use crate::image::{path_bounds, Coverage, Image, Paint, TRANSPARENT};
use crate::inspect::WidgetSource;
use crate::smooth::{self, Path};
use seeddesk_app_drawing::widget_source;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// The colour the drag is drawing in, which is the primary colour for the
    /// left button and the secondary one for the right.
    pub colour: u32,
    /// How wide a stroke is, in picture pixels.
    pub size: i32,
    pub filled: bool,
    pub tolerance: u32,
    /// How much of the colour is laid down, in percent: what is underneath
    /// shows through the rest.
    pub opacity: u32,
    pub star_points: u32,
    /// How thickly the spray scatters its dots, as how many fall on every
    /// hundred-by-hundred square of picture one sweep passes over.
    pub spray_amount: u32,
    /// How far the box, the oval and the glow are turned about their middle,
    /// in degrees clockwise.
    pub tilt: i32,
    pub dashes: Dashes,
    /// How tall the text tool's letters are, in picture pixels.
    pub text_size: u32,
    pub edge: Edge,
    pub selecting: Selecting,
    /// Whether the text tool's letters are bold.
    #[serde(default)]
    pub bold: bool,
    /// Whether the words stand on a rounded box of the other colour, which keeps them readable
    /// over a busy picture.
    #[serde(default)]
    pub backed: bool,
    #[serde(default)]
    pub corners: Corners,
    /// How far across a callout's circle is, in picture pixels.
    #[serde(default = "usual_callout")]
    pub callout_size: i32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            colour: 0xff00_0000, // theme-ratchet: content
            size: 4,
            filled: false,
            tolerance: TOLERANCES[1],
            opacity: 100,
            star_points: 5,
            spray_amount: SPRAY_AMOUNTS[1],
            tilt: 0,
            dashes: Dashes::Solid,
            text_size: TEXT_SIZES[2],
            edge: Edge::Hard,
            selecting: Selecting::Box,
            bold: false,
            backed: false,
            corners: Corners::Sharp,
            callout_size: usual_callout(),
        }
    }
}

const fn usual_callout() -> i32 {
    CALLOUT_SIZES[1]
}

impl Settings {
    pub const fn ink(self) -> u32 {
        with_opacity(self.colour, self.opacity)
    }
}

pub const fn with_opacity(colour: u32, percent: u32) -> u32 {
    let percent = if percent > 100 { 100 } else { percent };
    let alpha = (colour >> 24) * percent / 100;
    alpha << 24 | (colour & 0x00ff_ffff)
}

pub const OPACITIES: [u32; 5] = [100, 75, 50, 25, 10];

pub const STAR_POINTS: [u32; 4] = [4, 5, 6, 8]; // theme-ratchet: content

pub const SPRAY_AMOUNTS: [u32; 4] = [3, 10, 30, 100]; // theme-ratchet: content

pub fn spray_amount_name(amount: u32) -> &'static str {
    match amount {
        0..=3 => crate::messages::text("Few"),
        4..=10 => crate::messages::text("Some"),
        11..=30 => crate::messages::text("Many"),
        _ => crate::messages::text("Lots"),
    }
}

pub const TILTS: [i32; 7] = [-15, 15, -30, 30, -45, 45, 0];

pub fn tilt_name(tilt: i32) -> String {
    if tilt == 0 {
        "0°".to_owned()
    } else {
        format!("{tilt}°")
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Dashes {
    #[default]
    Solid,
    /// Runs three widths long with gaps two widths wide, round at both ends.
    Dashed,
    /// Round dots as wide as the line, a dot's width apart.
    Dotted,
    /// In one piece that fades evenly from the whole colour where it begins
    /// to nothing where it ends; filled, from the whole colour at its first
    /// corner to nothing at its farthest point.
    Fading,
    /// Solid stroke ending in a pointed head scaled to line width; closed shapes have no endpoint
    /// so they draw solid.
    Arrow,
}

impl Dashes {
    pub fn caption(self) -> &'static str {
        crate::messages::text(match self {
            Self::Solid => "Solid lines",
            Self::Dashed => "Dashed lines",
            Self::Dotted => "Dotted lines",
            Self::Fading => "Fading lines",
            Self::Arrow => "Arrows",
        })
    }
    pub fn drawing_notice(self) -> crate::messages::Notice {
        crate::messages::notice(
            match self {
                Self::Solid => "Drawing solid lines",
                Self::Dashed => "Drawing dashed lines",
                Self::Dotted => "Drawing dotted lines",
                Self::Fading => "Drawing fading lines",
                Self::Arrow => "Drawing arrows",
            },
            &[],
        )
    }

    /// Every way a line may be laid, in the order they are offered beside the
    /// tools.
    pub const ALL: [Self; 5] = [
        Self::Solid,
        Self::Dashed,
        Self::Dotted,
        Self::Fading,
        Self::Arrow,
    ];

    /// The ways a line with no ends may be laid: nothing of it fades away or points anywhere.
    pub const ENDLESS: [Self; 3] = [Self::Solid, Self::Dashed, Self::Dotted];
}

/// How a dragged box's corners are rounded.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Corners {
    #[default]
    Sharp,
    Slight,
    Round,
}

impl Corners {
    #[cfg(test)]
    pub const ALL: [Self; 3] = [Self::Sharp, Self::Slight, Self::Round];

    /// How far from the corner its rounding begins, in picture pixels. A box too small for that
    /// is rounded as far as it goes.
    pub const fn rounding(self) -> f64 {
        match self {
            Self::Sharp => 0.0,
            Self::Slight => 8.0,
            Self::Round => 20.0,
        }
    }

    /// The corners the button beside the tools goes on to.
    pub const fn next(self) -> Self {
        match self {
            Self::Sharp => Self::Slight,
            Self::Slight => Self::Round,
            Self::Round => Self::Sharp,
        }
    }

    pub fn caption(self) -> &'static str {
        crate::messages::text(match self {
            Self::Sharp => "Sharp corners",
            Self::Slight => "Slightly rounded corners",
            Self::Round => "Round corners",
        })
    }

    pub fn drawing_notice(self) -> crate::messages::Notice {
        crate::messages::plain(match self {
            Self::Sharp => "Drawing boxes with sharp corners",
            Self::Slight => "Drawing boxes with slightly rounded corners",
            Self::Round => "Drawing boxes with round corners",
        })
    }
}

/// Selects either a dragged box or the contiguous region of the clicked colour (including soft
/// anti-aliased edges).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Selecting {
    #[default]
    Box,
    Shape,
}

impl Selecting {
    pub fn caption(self) -> &'static str {
        crate::messages::text(match self {
            Self::Box => "Select a box",
            Self::Shape => "Select a shape",
        })
    }

    /// Every way of choosing, in the order they are offered beside the tools.
    pub const ALL: [Self; 2] = [Self::Box, Self::Shape];

    pub fn name(self) -> &'static str {
        match self {
            Self::Box => crate::messages::text("Box"),
            Self::Shape => crate::messages::text("Shape"),
        }
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Edge {
    /// Sharp, softened over only the one pixel every mark here is.
    #[default]
    Hard,
    /// Solid through the middle, fading over the outer half of each side.
    Soft,
    /// Fading all the way from its middle line to nothing at its sides.
    Hazy,
    /// A highlighter's: hard-edged, and tinting what it crosses rather than
    /// covering it ([`Paint::Highlight`]), so writing marked with it stays
    /// as readable as it was, and a stroke crossing itself is no darker.
    Highlight,
}

impl Edge {
    pub fn caption(self) -> &'static str {
        crate::messages::text(match self {
            Self::Hard => "Hard edges",
            Self::Soft => "Soft edges",
            Self::Hazy => "Hazy edges",
            Self::Highlight => "Highlighter",
        })
    }
    /// What choosing this edge for `tool` says it now does.
    pub fn drawing_notice(self, tool: Tool) -> crate::messages::Notice {
        crate::messages::notice(
            match (self, matches!(tool, Tool::Line)) {
                (Self::Hard, _) if matches!(tool, Tool::Eraser) => "Rubbing out with hard edges",
                (Self::Soft, _) if matches!(tool, Tool::Eraser) => "Rubbing out with soft edges",
                (Self::Hazy, _) if matches!(tool, Tool::Eraser) => "Rubbing out with hazy edges",
                (Self::Hard, true) => "Drawing lines with hard edges",
                (Self::Soft, true) => "Drawing lines with soft edges",
                (Self::Hazy, true) => "Drawing lines with hazy edges",
                (Self::Highlight, true) => "Highlighting along lines",
                (Self::Hard, false) => "Brushing with hard edges",
                (Self::Soft, false) => "Brushing with soft edges",
                (Self::Hazy, false) => "Brushing with hazy edges",
                (Self::Highlight, false) => "Highlighting freehand",
            },
            &[],
        )
    }

    /// Every edge a stroke may have, in the order they are offered beside the
    /// tools.
    pub const ALL: [Self; 4] = [Self::Hard, Self::Soft, Self::Hazy, Self::Highlight];

    pub fn feather(self, radius: f64) -> f64 {
        match self {
            Self::Hard | Self::Highlight => 0.0,
            Self::Soft => radius / 2.0,
            Self::Hazy => radius,
        }
    }
}

/// Fits dash/dot layout to the whole path so culled pieces match unculled ones. Round caps add 1
/// width per dash (so centerlines 2w long at 3w period yield 3w dashes / 2w gaps; dots at 2w step
/// yield 1w gaps), scaled so open paths start/end on a mark and closed paths wrap seamlessly.
struct Pattern {
    /// The path, with its first point again at its end when it is closed.
    path: Vec<(f64, f64)>,
    along: Vec<f64>,
    fit: Fit,
}

#[derive(Clone, Copy)]
enum Fit {
    Whole,
    Dots {
        count: usize,
        step: f64,
    },
    /// `count` dashes `dash` long, one beginning every `period` along the
    /// path from its start, both stretched by `scale` to fit the path.
    Dashes {
        count: usize,
        dash: f64,
        period: f64,
        scale: f64,
    },
}

impl Pattern {
    fn new(points: &[(f64, f64)], closed: bool, width: f64, dashes: Dashes) -> Self {
        let mut path = points.to_vec();
        if closed && points.len() > 1 {
            path.push(points[0]);
        }
        let mut along = Vec::with_capacity(path.len());
        let mut total = 0.0;
        along.push(total);
        for pair in path.windows(2) {
            total += (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1);
            along.push(total);
        }
        let width = width.max(1.0);
        let fit = match dashes {
            _ if total <= f64::EPSILON => Fit::Whole,
            Dashes::Solid | Dashes::Fading | Dashes::Arrow => Fit::Whole,
            Dashes::Dotted => {
                let count = ((total / (2.0 * width)).round() as usize).max(1);
                Fit::Dots {
                    count: if closed { count } else { count + 1 },
                    step: total / count as f64,
                }
            }
            Dashes::Dashed => {
                let (dash, period) = (2.0 * width, 5.0 * width);
                let (count, scale) = if closed {
                    let count = ((total / period).round() as usize).max(1);
                    (count, total / (count as f64 * period))
                } else {
                    let gaps = ((total - dash) / period).round().max(0.0) as usize;
                    (gaps + 1, total / (gaps as f64).mul_add(period, dash))
                };
                Fit::Dashes {
                    count,
                    dash,
                    period,
                    scale,
                }
            }
        };
        Self { path, along, fit }
    }

    const fn count(&self) -> usize {
        match self.fit {
            Fit::Whole => 1,
            Fit::Dots { count, .. } | Fit::Dashes { count, .. } => count,
        }
    }

    fn piece(&self, index: usize, piece: &mut Vec<(f64, f64)>) {
        #[cfg(test)]
        made::PIECES.with(|made| made.set(made.get() + 1));
        piece.clear();
        match self.fit {
            Fit::Whole => piece.extend_from_slice(&self.path),
            Fit::Dots { step, .. } => {
                piece.push(point_along(&self.path, &self.along, step * index as f64));
            }
            Fit::Dashes {
                dash,
                period,
                scale,
                ..
            } => {
                let start = index as f64 * period * scale;
                stretch_along(
                    &self.path,
                    &self.along,
                    start,
                    dash.mul_add(scale, start),
                    piece,
                );
            }
        }
    }

    /// The pieces that fall anywhere between `from` and `to` along the
    /// path, and perhaps one either side.
    fn pieces_between(&self, from: f64, to: f64) -> std::ops::RangeInclusive<usize> {
        let (first, last) = match self.fit {
            Fit::Whole => (0.0, 0.0),
            Fit::Dots { step, .. } => ((from / step).floor(), (to / step).ceil()),
            Fit::Dashes {
                dash,
                period,
                scale,
                ..
            } => (
                ((from - dash * scale) / (period * scale)).floor(),
                (to / (period * scale)).ceil(),
            ),
        };
        let most = self.count() - 1;
        (first.max(0.0) as usize).min(most)..=(last.max(0.0) as usize).min(most)
    }

    /// Hand `each` the stretches of the path, as distances along it from its
    /// start, that pass within `reach` of `area`, in order along the path.
    /// Nothing laid anywhere else along the path comes near `area`.
    fn near(&self, area: Rect, reach: f64, mut each: impl FnMut(f64, f64)) {
        let bounds = (
            f64::from(area.x) - reach,
            f64::from(area.y) - reach,
            f64::from(area.right()) + reach,
            f64::from(area.bottom()) + reach,
        );
        if self.path.len() == 1 {
            if crossing(self.path[0], self.path[0], bounds).is_some() {
                each(0.0, 0.0);
            }
            return;
        }
        for (pair, reached) in self.path.windows(2).zip(self.along.windows(2)) {
            if let Some((enter, leave)) = crossing(pair[0], pair[1], bounds) {
                let span = reached[1] - reached[0];
                each(
                    enter.mul_add(span, reached[0]),
                    leave.mul_add(span, reached[0]),
                );
            }
        }
    }
}

/// The part of the straight run from `from` to `to` inside `bounds` — left,
/// top, right and bottom — as how far along the run it enters and leaves,
/// from nought at `from` to one at `to`; nothing when it never enters.
fn crossing(
    from: (f64, f64),
    to: (f64, f64),
    (left, top, right, bottom): (f64, f64, f64, f64),
) -> Option<(f64, f64)> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let (mut enter, mut leave) = (0.0_f64, 1.0_f64);
    for (towards, room) in [
        (-dx, from.0 - left),
        (dx, right - from.0),
        (-dy, from.1 - top),
        (dy, bottom - from.1),
    ] {
        if towards == 0.0 {
            if room < 0.0 {
                return None;
            }
        } else if towards < 0.0 {
            enter = enter.max(room / towards);
        } else {
            leave = leave.min(room / towards);
        }
    }
    (enter <= leave).then_some((enter, leave))
}

#[cfg(test)]
pub fn dashed(
    points: &[(f64, f64)],
    closed: bool,
    width: f64,
    dashes: Dashes,
) -> Vec<Vec<(f64, f64)>> {
    let pattern = Pattern::new(points, closed, width, dashes);
    (0..pattern.count())
        .map(|index| {
            let mut piece = Vec::new();
            pattern.piece(index, &mut piece);
            piece
        })
        .collect()
}

/// Rasterizes `points` within `clip` (whole fading stroke or `Pattern`-broken pieces). Fits
/// `Pattern` to the full path before culling off-clip pieces so visible dash/dot positions never
/// shift.
fn laid(
    points: &[(f64, f64)],
    closed: bool,
    width: f64,
    feather: f64,
    dashes: Dashes,
    clip: Rect,
) -> Result<Coverage, crate::messages::Notice> {
    let radius = width / 2.0;
    if dashes == Dashes::Arrow {
        return arrow(points, closed, width, feather, clip);
    }
    if dashes == Dashes::Fading {
        let mut path = points.to_vec();
        if closed && points.len() > 1 {
            path.push(points[0]);
        }
        return Coverage::of_fading_path(&path, radius, feather, clip);
    }
    let pattern = Pattern::new(points, closed, width, dashes);
    let mut mask = Coverage::over(path_bounds(&pattern.path, radius).intersect(clip))?;
    if mask.area().is_empty() {
        return Ok(mask);
    }
    // Farther than this from the mask, a piece covers nothing in it: the
    // radius it is laid with, the softened pixel round its edge and the
    // feather, with a pixel to spare.
    let reach = radius.max(0.5) + feather.max(0.0) + 2.0;
    let mut piece = Vec::new();
    let mut next = 0;
    let mut laid = Ok(());
    pattern.near(mask.area(), reach, |from, to| {
        let pieces = pattern.pieces_between(from, to);
        for index in next.max(*pieces.start())..=*pieces.end() {
            if laid.is_err() {
                return;
            }
            pattern.piece(index, &mut piece);
            laid = mask.lay_feathered(&piece, radius, feather).map(drop);
        }
        next = next.max(pieces.end() + 1);
    });
    laid.map(|()| mask)
}

/// Arrowhead length before clamping to path length: `3 * width` (floored at `ARROW_HEAD_LEAST`) so
/// thick strokes stay proportional and thin ones remain visible.
fn arrow_head_length(width: f64) -> f64 {
    (3.0 * width.max(1.0)).max(ARROW_HEAD_LEAST)
}

/// The shortest an arrow's head is, in picture pixels, unless the line is
/// shorter still.
const ARROW_HEAD_LEAST: f64 = 9.0;

/// Returns `(head_triangle, stop_distance)` for `path`, or `None` if zero-length: tip is at the
/// endpoint oriented over the head's length, and `stop_distance` pulls the stroke back so its round
/// cap stays inside the head.
pub fn arrow_head(path: &[(f64, f64)], width: f64) -> Option<([(f64, f64); 3], f64)> {
    let (along, total) = lengths_along(path);
    if total <= f64::EPSILON {
        return None;
    }
    let length = arrow_head_length(width).min(total);
    let tip = path[path.len() - 1];
    // The way it points is the way the path came over the head's length, so
    // a curve's last wobble does not turn it.
    let from = point_along(path, &along, total - length);
    let (way_x, way_y) = (tip.0 - from.0, tip.1 - from.1);
    let reach = way_x.hypot(way_y);
    if reach <= f64::EPSILON {
        return None;
    }
    let (way_x, way_y) = (way_x / reach, way_y / reach);
    let base = (tip.0 - way_x * length, tip.1 - way_y * length);
    // As wide across its base as it is long: a head that reads as pointing
    // without becoming a spike.
    let half = length / 2.0;
    let head = [
        tip,
        (base.0 - way_y * half, base.1 + way_x * half),
        (base.0 + way_y * half, base.1 - way_x * half),
    ];
    Some((head, (length / 2.0).min(total)))
}

/// Strokes `points` as `Dashes::Arrow`: stops the line halfway into the head (where the head is
/// wider than the stroke so round caps don't poke out), falling back to a plain solid line if
/// closed or too short.
fn arrow(
    points: &[(f64, f64)],
    closed: bool,
    width: f64,
    feather: f64,
    clip: Rect,
) -> Result<Coverage, crate::messages::Notice> {
    let radius = width / 2.0;
    let head = if closed {
        None
    } else {
        arrow_head(points, width)
    };
    let Some((corners, short)) = head else {
        return laid(points, closed, width, feather, Dashes::Solid, clip);
    };
    let (along, total) = lengths_along(points);
    let mut line = Vec::new();
    stretch_along(points, &along, 0.0, total - short, &mut line);
    let bounds = path_bounds(points, radius).union(path_bounds(&corners, 0.5));
    let mut mask = Coverage::over(bounds.intersect(clip))?;
    if mask.area().is_empty() {
        return Ok(mask);
    }
    if total - short > f64::EPSILON {
        mask.lay_feathered(&line, radius, feather)?;
    }
    mask.lay_convex(&corners, feather)?;
    Ok(mask)
}

pub fn lengths_along(path: &[(f64, f64)]) -> (Vec<f64>, f64) {
    let mut along = Vec::with_capacity(path.len());
    let mut total = 0.0;
    along.push(total);
    for pair in path.windows(2) {
        total += (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1);
        along.push(total);
    }
    (along, total)
}

fn point_along(path: &[(f64, f64)], along: &[f64], distance: f64) -> (f64, f64) {
    let after = along
        .partition_point(|reached| *reached <= distance)
        .clamp(1, path.len() - 1);
    let (from, to) = (path[after - 1], path[after]);
    let span = along[after] - along[after - 1];
    let share = if span > 0.0 {
        ((distance - along[after - 1]) / span).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (
        (to.0 - from.0).mul_add(share, from.0),
        (to.1 - from.1).mul_add(share, from.1),
    )
}

pub fn stretch_along(
    path: &[(f64, f64)],
    along: &[f64],
    start: f64,
    end: f64,
    piece: &mut Vec<(f64, f64)>,
) {
    piece.push(point_along(path, along, start));
    let first = along.partition_point(|reached| *reached <= start);
    let last = along.partition_point(|reached| *reached < end).max(first);
    piece.extend_from_slice(&path[first..last]);
    piece.push(point_along(path, along, end));
}

/// How many dash pieces and spray dots this thread has made, so a test can
/// see that what could never be seen is never made.
#[cfg(test)]
mod made {
    use std::cell::Cell;

    thread_local! {
        pub static PIECES: Cell<u64> = const { Cell::new(0) };
        pub static DOTS: Cell<u64> = const { Cell::new(0) };
    }
}

pub const TEXT_SIZES: [u32; 6] = [12, 16, 24, 32, 48, 72];

/// How far across a callout's circle may be, in picture pixels.
pub const CALLOUT_SIZES: [i32; 4] = [24, 32, 44, 60];

/// Brush/stroke widths in picture pixels, from 1px up to 128px (~1/5 of a default canvas height,
/// for single-sweep hazy washes).
pub const SIZES: [i32; 8] = [1, 2, 4, 8, 16, 32, 64, 128];

/// Flood-fill max per-channel colour delta (0..=255). 0 and 13 suit drawings (anti-aliased borders
/// are handled by the fill itself); 32..=128 suit noisy photographs.
pub const TOLERANCES: [u32; 5] = [0, 13, 32, 64, 128];

pub fn tolerance_percent(tolerance: u32) -> u32 {
    (tolerance * 100 + 127) / 255
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tool {
    #[default]
    Select,
    /// Freehand stroke at `size`; at 1px this replaces a separate pencil tool.
    Brush,
    Eraser,
    Fill,
    Picker,
    Line,
    Rectangle,
    Ellipse,
    Star,
    /// Soft round radial glow filling its drag box, fading from full colour at the centre to
    /// transparent at the edge.
    Glow,
    /// Multi-click closed polygon or open polyline; holds in-progress vertices in
    /// `crate::app::PolygonDraft` until finished.
    Polygon,
    /// Uses the same multi-click workflow as `Polygon`, fitting a smooth open or closed curve
    /// through every clicked point.
    Curve,
    /// A fill that changes from the first colour to the second along the
    /// way it is pulled.
    Gradient,
    Spray,
    /// Places typed text at the click point; buffers in-progress input in
    /// `crate::app::lettering::Lettering` until Enter commits it.
    Text,
    /// Stamps the next number in a circle, with an arrow from it when the press is dragged on.
    Callout,
}

impl Tool {
    /// Where the tools themselves are defined, for **Point at...**.
    pub const DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);

    /// Every tool, in the order they stand in the window.
    pub const ALL: [Self; 16] = [
        Self::Select,
        Self::Brush,
        Self::Eraser,
        Self::Fill,
        Self::Picker,
        Self::Line,
        Self::Rectangle,
        Self::Ellipse,
        Self::Star,
        Self::Glow,
        Self::Polygon,
        Self::Curve,
        Self::Gradient,
        Self::Spray,
        Self::Text,
        Self::Callout,
    ];

    const fn spec(
        self,
    ) -> (
        &'static str,
        Icon,
        seeddesk_app_drawing::icon::CommandIcon,
        char,
        &'static str,
    ) {
        use seeddesk_app_drawing::icon::CommandIcon;
        match self {
            Self::Select => ("Select", Icon::Select, CommandIcon::Select, 's', "Drag a box, or click a shape, as chosen below, to choose part of the picture; then drag inside it to move it"),
            Self::Brush => ("Brush", Icon::Brush, CommandIcon::Brush, 'b', "Draw freehand at the chosen size, its edges as hard or as soft as chosen below"),
            Self::Eraser => ("Eraser", Icon::Eraser, CommandIcon::Eraser, 'e', "Rub the picture back to nothing"),
            Self::Fill => ("Fill", Icon::Fill, CommandIcon::Fill, 'f', "Fill everything of one colour under the pointer, soft edges and all"),
            Self::Picker => ("Pick", Icon::Picker, CommandIcon::Picker, 'i', "Take the colour under the pointer"),
            Self::Line => ("Line", Icon::Line, CommandIcon::Line, 'l', "Drag a straight line, laid and edged as chosen below"),
            Self::Rectangle => ("Box", Icon::Rectangle, CommandIcon::Rectangle, 'r', "Drag a rectangle, turned as far as the tilt chosen below"),
            Self::Ellipse => ("Oval", Icon::Ellipse, CommandIcon::Ellipse, 'o', "Drag an ellipse, turned as far as the tilt chosen below"),
            Self::Star => ("Star", Icon::Star(5), CommandIcon::Star(5), 't', "Drag a star across the box it should fill, with as many points as are chosen below"),
            Self::Glow => ("Glow", Icon::Glow, CommandIcon::Glow, 'h', "Drag a soft glow across the box it should fill, fading from the colour at its middle to nothing, turned as far as the tilt chosen below"),
            Self::Polygon => ("Polygon", Icon::Polygon, CommandIcon::Polygon, 'p', "Click each corner; click the first again to close it, or press Enter to stop, which leaves an outline open"),
            Self::Curve => ("Curve", Icon::Curve, CommandIcon::Curve, 'c', "Click points for a smooth curve through them; close it on the first, or press Enter to leave an outline open"),
            Self::Gradient => ("Gradient", Icon::Gradient, CommandIcon::Gradient, 'g', "Drag across an area to fill it from the first colour to the second, the way you drag"),
            Self::Spray => ("Spray", Icon::Spray, CommandIcon::Spray, 'a', "Drag to scatter dots round the pointer, twice as far as the size and as thickly as chosen below: stars, snow, dust or freckles"),
            Self::Text => ("Text", Icon::Text, CommandIcon::Text, 'y', "Click where the words should go and type them, as tall as chosen below; Enter puts them down and Escape takes them back"),
            Self::Callout => ("Callout", Icon::Callout, CommandIcon::Flag, 'n', "Click to stamp the next number in a circle; drag on from it to point an arrow at something"),
        }
    }

    /// Tool display name for hover tooltips and **Point at...** (tool buttons show icons only).
    pub fn label(self) -> &'static str {
        crate::messages::text(self.spec().0)
    }

    pub const fn icon(self) -> Icon {
        self.spec().1
    }

    pub const fn common_icon(self) -> seeddesk_app_drawing::icon::Common {
        seeddesk_app_drawing::icon::Common::Command(self.spec().2)
    }

    pub const fn shortcut(self) -> char {
        self.spec().3
    }

    pub fn hint(self) -> &'static str {
        crate::messages::text(self.hint_key())
    }
    pub const fn hint_key(self) -> &'static str {
        self.spec().4
    }

    pub const fn reads_size(self) -> bool {
        matches!(
            self,
            Self::Brush
                | Self::Eraser
                | Self::Line
                | Self::Rectangle
                | Self::Ellipse
                | Self::Star
                | Self::Polygon
                | Self::Curve
                | Self::Spray
        )
    }

    /// Whether shapes drawn with this tool may be filled in.
    pub const fn reads_filled(self) -> bool {
        matches!(
            self,
            Self::Rectangle | Self::Ellipse | Self::Star | Self::Polygon | Self::Curve
        )
    }

    /// Whether this tool lays down only the chosen share of a colour. The eraser lays none: it
    /// always rubs out whole.
    pub const fn reads_opacity(self) -> bool {
        !matches!(self, Self::Select | Self::Eraser | Self::Picker)
    }

    /// Whether the window outlines how far this tool marks round the pointer.
    pub const fn shows_reach(self) -> bool {
        matches!(
            self,
            Self::Brush | Self::Eraser | Self::Spray | Self::Callout
        )
    }

    /// How far round the pointer this tool marks, in picture pixels.
    pub fn reach(self, settings: Settings) -> f64 {
        if self.reads_callout_size() {
            return f64::from(settings.callout_size) / 2.0;
        }
        let size = f64::from(self.thickness(settings));
        if self.scatters() {
            Spray::reach(size)
        } else {
            size / 2.0
        }
    }

    /// Whether Shift and a click carry this tool's last stroke straight on to the click.
    pub const fn joins_strokes(self) -> bool {
        matches!(self, Self::Brush | Self::Eraser)
    }

    pub const fn scatters(self) -> bool {
        matches!(self, Self::Spray)
    }

    pub const fn reads_tolerance(self) -> bool {
        matches!(self, Self::Fill | Self::Gradient | Self::Select)
    }

    pub const fn reads_tilt(self) -> bool {
        matches!(self, Self::Rectangle | Self::Ellipse | Self::Glow)
    }

    /// The ways this tool's line may be laid, and none where it draws none. Filled polygons and
    /// curves still read them for fading.
    pub const fn dash_styles(self) -> &'static [Dashes] {
        match self {
            Self::Line | Self::Polygon | Self::Curve => &Dashes::ALL,
            Self::Rectangle | Self::Ellipse => &Dashes::ENDLESS,
            _ => &[],
        }
    }

    pub const fn reads_dashes(self) -> bool {
        !self.dash_styles().is_empty()
    }

    /// How this tool really lays its line under `settings`: the outline of a box or an oval is
    /// solid while a way only a line with ends can be laid is the one chosen.
    pub const fn dashes(self, settings: Settings) -> Dashes {
        match settings.dashes {
            _ if !self.reads_dashes() => Dashes::Solid,
            Dashes::Fading | Dashes::Arrow if self.is_shape() && !matches!(self, Self::Line) => {
                Dashes::Solid
            }
            dashes => dashes,
        }
    }

    pub const fn reads_edge(self) -> bool {
        matches!(self, Self::Brush | Self::Eraser | Self::Line)
    }

    /// The edges this tool can draw with: rubbing out has nothing to tint, so a highlighter's is
    /// no edge of the eraser's.
    pub const fn edges(self) -> &'static [Edge] {
        match self {
            Self::Eraser => &[Edge::Hard, Edge::Soft, Edge::Hazy],
            _ if self.reads_edge() => &Edge::ALL,
            _ => &[],
        }
    }

    /// The edge this tool really draws with under `settings`: hard where it reads none, and hard
    /// for an eraser while a highlighter's edge is the one chosen.
    pub const fn edge(self, settings: Settings) -> Edge {
        match settings.edge {
            _ if !self.reads_edge() => Edge::Hard,
            Edge::Highlight if matches!(self, Self::Eraser) => Edge::Hard,
            edge => edge,
        }
    }

    pub const fn reads_text_size(self) -> bool {
        matches!(self, Self::Text)
    }

    pub const fn reads_callout_size(self) -> bool {
        matches!(self, Self::Callout)
    }

    /// Whether this tool draws between where a drag started and where it is
    /// now, rather than between each pair of steps along the way.
    pub const fn is_shape(self) -> bool {
        matches!(
            self,
            Self::Line | Self::Rectangle | Self::Ellipse | Self::Star | Self::Glow
        )
    }

    fn thickness(self, settings: Settings) -> i32 {
        if self.reads_size() {
            settings.size.max(1)
        } else {
            1
        }
    }

    /// Draws one shape from drag start to current position; caller must restore the pre-drag image
    /// beforehand to avoid smearing.
    /// Answers the area it may have changed; on allocation failure, returns an error leaving the
    /// image unchanged.
    pub fn shape(
        self,
        image: &mut Image,
        start: (i32, i32),
        end: (i32, i32),
        settings: Settings,
    ) -> Result<Rect, crate::messages::Notice> {
        let thickness = f64::from(self.thickness(settings));
        let (colour, paint) = self.ink(settings);
        let area = Rect::covering(start, end);
        let tilt = f64::from(settings.tilt);
        let rounding = settings.corners.rounding();
        let dashes = self.dashes(settings);
        if matches!(self, Self::Rectangle | Self::Ellipse)
            && !settings.filled
            && dashes != Dashes::Solid
        {
            let outline = if matches!(self, Self::Rectangle) {
                crate::image::box_outline(area, tilt, rounding)
            } else {
                crate::image::oval_outline(area, tilt)
            };
            let mask = laid(&outline, true, thickness, 0.0, dashes, image.bounds())?;
            return image.cover(&mask, colour, paint);
        }
        match self {
            Self::Line => image.cover(
                &laid(
                    &[centre(start), centre(end)],
                    false,
                    thickness,
                    settings.edge.feather(thickness / 2.0),
                    settings.dashes,
                    image.bounds(),
                )?,
                colour,
                paint,
            ),
            Self::Rectangle => image.rectangle(
                area,
                tilt,
                rounding,
                if settings.filled { 0.0 } else { thickness },
                colour,
                paint,
            ),
            Self::Ellipse => image.ellipse(
                area,
                tilt,
                if settings.filled { 0.0 } else { thickness },
                colour,
                paint,
            ),
            Self::Star => image.polygon(
                &star_corners(
                    settings.star_points,
                    (
                        f64::from(area.x),
                        f64::from(area.y),
                        f64::from(area.right()),
                        f64::from(area.bottom()),
                    ),
                ),
                if settings.filled { 0.0 } else { thickness },
                colour,
                paint,
            ),
            Self::Glow => image.glow(area, tilt, colour, paint),
            _ => Ok(Rect::EMPTY),
        }
    }

    pub const fn takes_points(self) -> bool {
        matches!(self, Self::Polygon | Self::Curve)
    }

    pub const fn closes(settings: Settings, corners: usize, closed: bool) -> bool {
        closed || (settings.filled && corners >= 3)
    }

    /// Draws a polygon or smooth curve; caller must restore the pre-drag image first, and filled
    /// fading shapes fade from the first corner (Image::fading_polygon).
    /// Answers the area it may have changed; on allocation failure, returns an error leaving the
    /// image unchanged.
    pub fn polygon(
        image: &mut Image,
        corners: &[(i32, i32)],
        settings: Settings,
        smooth: bool,
        closed: bool,
    ) -> Result<Rect, crate::messages::Notice> {
        let points: Vec<(f64, f64)> = corners.iter().map(|corner| centre(*corner)).collect();
        let thickness = f64::from(Self::Polygon.thickness(settings));
        if !Self::closes(settings, points.len(), closed) {
            // An open line is laid as one path, the way a stroke is, so its
            // round joins are no darker than the rest of it.
            let line = if smooth {
                smooth::through(&points)
            } else {
                points
            };
            return image.cover(
                &laid(
                    &line,
                    false,
                    thickness,
                    0.0,
                    settings.dashes,
                    image.bounds(),
                )?,
                settings.ink(),
                Paint::Over,
            );
        }
        let points = if smooth {
            smooth::closed(&points)
        } else {
            points
        };
        let filled = settings.filled && points.len() >= 3;
        if !filled && settings.dashes != Dashes::Solid {
            return image.cover(
                &laid(
                    &points,
                    true,
                    thickness,
                    0.0,
                    settings.dashes,
                    image.bounds(),
                )?,
                settings.ink(),
                Paint::Over,
            );
        }
        if filled && settings.dashes == Dashes::Fading {
            return image.fading_polygon(&points, centre(corners[0]), settings.ink(), Paint::Over);
        }
        image.polygon(
            &points,
            if filled { 0.0 } else { thickness },
            settings.ink(),
            Paint::Over,
        )
    }

    /// Handles single-click tools (Fill, colour picker); on fill allocation failure, returns an
    /// error leaving the image unchanged.
    #[cfg(test)]
    pub fn click(
        self,
        image: &mut Image,
        at: (i32, i32),
        settings: Settings,
    ) -> Result<Option<u32>, crate::messages::Notice> {
        match self {
            Self::Fill => {
                image.flood(at.0, at.1, settings.ink(), settings.tolerance)?;
                Ok(None)
            }
            Self::Picker => Ok(Some(image.pixel(at.0, at.1))),
            _ => Ok(None),
        }
    }

    /// Whether drawing in these settings would leave every pixel as it is: a
    /// clear colour laid over the picture, which only the eraser writes in.
    pub const fn draws_nothing(self, settings: Settings) -> bool {
        let (colour, paint) = self.ink(settings);
        !matches!(paint, Paint::Erase) && colour >> 24 == 0
    }

    /// Returns (colour, blend_mode); only the eraser uses Paint::Erase, at its whole strength
    /// whatever share of a colour the brush lays, so rubbing out never leaves a faint remnant.
    pub const fn ink(self, settings: Settings) -> (u32, Paint) {
        match (self, self.edge(settings)) {
            (Self::Eraser, _) => (TRANSPARENT, Paint::Erase),
            (_, Edge::Highlight) => (settings.ink(), Paint::Highlight),
            _ => (settings.ink(), Paint::Over),
        }
    }
}

/// Returns clockwise star corners filling `within` (left, top, right, bottom) tip-to-tip from top.
/// Uses a 0.4 notch ratio for <=5 points (sparkle/star) and 0.55 above 5 to avoid looking like a
/// ring of spikes.
pub fn star_corners(points: u32, within: (f64, f64, f64, f64)) -> Vec<(f64, f64)> {
    let points = points.max(3);
    let notch = if points <= 5 { 0.4 } else { 0.55 };
    let turns = points * 2;
    let unit: Vec<(f64, f64)> = (0..turns)
        .map(|corner| {
            let angle = std::f64::consts::PI.mul_add(
                f64::from(corner) / f64::from(points),
                -std::f64::consts::FRAC_PI_2,
            );
            let reach = if corner % 2 == 0 { 1.0 } else { notch };
            (reach * angle.cos(), reach * angle.sin())
        })
        .collect();
    let (mut left, mut top, mut right, mut bottom) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for (x, y) in &unit {
        left = left.min(*x);
        top = top.min(*y);
        right = right.max(*x);
        bottom = bottom.max(*y);
    }
    let (to_left, to_top, to_right, to_bottom) = within;
    let scale_x = (to_right - to_left) / (right - left);
    let scale_y = (to_bottom - to_top) / (bottom - top);
    unit.into_iter()
        .map(|(x, y)| {
            (
                (x - left).mul_add(scale_x, to_left),
                (y - top).mul_add(scale_y, to_top),
            )
        })
        .collect()
}

/// Pixel-centre offset (+0.5) so 1-px marks land on the targeted pixel instead of splitting across
/// neighbours.
pub fn centre(point: (i32, i32)) -> (f64, f64) {
    (f64::from(point.0) + 0.5, f64::from(point.1) + 0.5)
}

/// Freehand stroke fitting a smooth curve through raw pointer positions and accumulating into one
/// coverage mask over `base`.
/// Single-mask compositing prevents hardening feathered edges and double-darkening self-crossings
/// (Spray scatters dots the same way).
#[derive(Clone, Debug)]
pub struct Stroke {
    tool: Tool,
    settings: Settings,
    radius: f64,
    /// How far in from its sides the stroke fades, which is nothing past the
    /// usual pixel unless it is a brush stroke with a soft edge.
    feather: f64,
    /// The picture as it stood before the drag: what the stroke is laid over
    /// every time it grows, and what one undo takes the drag back to.
    base: Image,
    mask: Coverage,
    path: Path,
    /// What the last step drew ahead of the settled curve, which the next
    /// step takes back and draws again knowing where the stroke went.
    tip: Rect,
    /// Everywhere it may have changed the picture so far.
    drawn: Rect,
    spray: Option<Spray>,
}

impl Stroke {
    /// Starts a drag on one pixel, with a straight run up to it from `from` where an earlier stroke
    /// is being carried on; on allocation failure, returns an error with nothing drawn and no
    /// stroke created.
    pub fn begin(
        image: &mut Image,
        from: Option<(f64, f64)>,
        at: (i32, i32),
        tool: Tool,
        settings: Settings,
    ) -> Result<Self, crate::messages::Notice> {
        let radius = f64::from(tool.thickness(settings)) / 2.0;
        let mut stroke = Self {
            tool,
            settings,
            radius,
            feather: tool.edge(settings).feather(radius),
            base: image.clone(),
            mask: Coverage::over(image.bounds())?,
            path: Path::new(centre(at)).drawn_at(radius),
            tip: Rect::default(),
            drawn: Rect::default(),
            spray: tool.scatters().then(|| Spray::new(at, settings)),
        };
        let area = match stroke.spray.as_mut() {
            Some(spray) => spray.burst(&mut stroke.mask)?,
            // The run is laid by itself, so that going on from the click bends nothing of it.
            None => stroke.mask.lay_feathered(
                &[from.unwrap_or_else(|| centre(at)), centre(at)],
                stroke.radius,
                stroke.feather,
            )?,
        };
        stroke.compose(image, area, None)?;
        Ok(stroke)
    }

    /// Extends the stroke to `at` and answers the area this may have changed; on allocation
    /// failure, keeps the last completed step, stops taking steps, and `into_base` undoes the drag.
    pub fn moved_to(
        &mut self,
        image: &mut Image,
        at: (i32, i32),
    ) -> Result<Rect, crate::messages::Notice> {
        if let Some(spray) = self.spray.as_mut() {
            let area = spray.along(&mut self.mask, centre(at))?;
            return self.compose(image, area, None);
        }
        let Some(step) = self.path.extend(centre(at)) else {
            return Ok(Rect::EMPTY);
        };
        let tip = Coverage::of_paths(&[step.tip], self.radius, self.feather, self.mask.area())?;
        let settled = self
            .mask
            .lay_feathered(&step.settled, self.radius, self.feather)?;
        // What has to be made again: whatever the last step drew ahead of the
        // curve and is now taking back, and everything this step draws.
        let area = self.tip.union(settled).union(tip.area());
        self.tip = tip.area();
        self.compose(image, area, Some(&tip))
    }

    /// Finalizes the trailing curve span using the true endpoint and answers the area this may have
    /// changed; on allocation failure, leaves the image at the last completed step.
    pub fn end(&mut self, image: &mut Image) -> Result<Rect, crate::messages::Notice> {
        if self.spray.is_some() {
            // Every dot was laid where the pointer passed; nothing of the
            // spray waits on where it stopped.
            return Ok(Rect::EMPTY);
        }
        let settled = self
            .mask
            .lay_feathered(&self.path.finish(), self.radius, self.feather)?;
        let area = self.tip.union(settled);
        self.tip = Rect::default();
        self.compose(image, area, None)
    }

    /// Everywhere the stroke may have changed the picture so far.
    pub const fn drawn(&self) -> Rect {
        self.drawn
    }

    /// Where the stroke has come to.
    pub const fn reached(&self) -> (f64, f64) {
        self.path.reached()
    }

    pub const fn base(&self) -> &Image {
        &self.base
    }

    pub fn into_base(self) -> Image {
        self.base
    }

    fn compose(
        &mut self,
        image: &mut Image,
        area: Rect,
        tip: Option<&Coverage>,
    ) -> Result<Rect, crate::messages::Notice> {
        let (colour, paint) = self.tool.ink(self.settings);
        let area = match tip {
            Some(tip) => image.compose(&self.base, area, &[&self.mask, tip], colour, paint),
            None => image.compose(&self.base, area, &[&self.mask], colour, paint),
        }?;
        self.drawn = self.drawn.union(area);
        Ok(area)
    }
}

/// Scatters discs at constant area density (per 100x100 px swept, plus press burst) so visual
/// thickness stays uniform across sizes.
/// Seeded deterministically from press coordinates and dot count (no clock/RNG) so drag speed never
/// alters the pattern while distinct clicks differ.
#[derive(Clone, Debug)]
struct Spray {
    reach: f64,
    /// How much wider than the smallest dot the largest may be.
    spread: f64,
    spacing: f64,
    last: (f64, f64),
    walked: f64,
    /// How many dots have fallen along the way, not counting the press.
    along: u64,
    seed: u64,
    laid: u64,
}

impl Spray {
    /// How far from the pointer a spray of `size` throws its dots.
    fn reach(size: f64) -> f64 {
        (2.0 * size).max(3.0)
    }

    fn new(at: (i32, i32), settings: Settings) -> Self {
        let size = f64::from(settings.size.max(1));
        let reach = Self::reach(size);
        // So many dots for every hundred-by-hundred square, over a band as
        // wide as the cloud: how many fall for each pixel the pointer goes.
        let per_pixel = 2.0 * reach * f64::from(settings.spray_amount.max(1)) / 10_000.0;
        Self {
            reach,
            spread: size / 8.0,
            spacing: 1.0 / per_pixel,
            last: centre(at),
            walked: 0.0,
            along: 0,
            seed: mix((u64::from(at.0 as u32) << 32) | u64::from(at.1 as u32)),
            laid: 0,
        }
    }

    /// The dots a press lays where it is, before the pointer has gone
    /// anywhere: the cloud's own share of the amount, and at least one.
    fn burst(&mut self, mask: &mut Coverage) -> Result<Rect, crate::messages::Notice> {
        let cloud = std::f64::consts::PI * self.reach * self.reach;
        let count = (cloud / (2.0 * self.reach * self.spacing)).round().max(1.0) as u32;
        let around = self.last;
        let mut area = Rect::default();
        for _ in 0..count {
            area = area.union(self.dot(mask, around)?);
        }
        Ok(area)
    }

    /// Places dots at integer multiples of `spacing` from drag start so step granularity never
    /// shifts dot positions.
    /// Off-canvas segments skip rendering in O(1) while advancing the dot counter so later visible
    /// dots stay identical.
    fn along(
        &mut self,
        mask: &mut Coverage,
        to: (f64, f64),
    ) -> Result<Rect, crate::messages::Notice> {
        let from = self.last;
        let length = (to.0 - from.0).hypot(to.1 - from.1);
        self.last = to;
        let mut area = Rect::default();
        if length == 0.0 {
            return Ok(area);
        }
        let end = self.walked + length;
        // How far from the mask a dot's middle can still reach it: the
        // cloud, the largest dot and its softened edge, with a pixel to spare.
        let reach = self.reach + self.spread + 3.0;
        let room = mask.area();
        let seen = crossing(
            from,
            to,
            (
                f64::from(room.x) - reach,
                f64::from(room.y) - reach,
                f64::from(room.right()) + reach,
                f64::from(room.bottom()) + reach,
            ),
        )
        .map(|(first, last)| {
            // A step that begins or ends in sight is in sight to its very
            // end, however a share there rounds.
            (
                if first <= 0.0 {
                    f64::NEG_INFINITY
                } else {
                    first
                },
                if last >= 1.0 { f64::INFINITY } else { last },
            )
        });
        loop {
            let next = self.spacing * (self.along + 1) as f64;
            if next > end {
                break;
            }
            let share = (next - self.walked) / length;
            match seen {
                Some((first, last)) if (first..=last).contains(&share) => {
                    let around = (
                        (to.0 - from.0).mul_add(share, from.0),
                        (to.1 - from.1).mul_add(share, from.1),
                    );
                    area = area.union(self.dot(mask, around)?);
                    self.along += 1;
                }
                Some((first, _)) if share < first => {
                    // Every dot short of the one before the first that could
                    // be seen falls out of sight.
                    let seen_from = first.mul_add(length, self.walked) / self.spacing;
                    let mut unseen = (seen_from.floor() as u64)
                        .saturating_sub(1)
                        .max(self.along + 1);
                    // None of them may fall beyond this step, where the next
                    // step lays them.
                    while unseen > self.along + 1 && self.spacing * unseen as f64 > end {
                        unseen -= 1;
                    }
                    self.skip(unseen);
                }
                _ => {
                    // Nothing more of this step can be seen.
                    let mut last = ((end / self.spacing).floor() as u64).max(self.along + 1);
                    while self.spacing * (last + 1) as f64 <= end {
                        last += 1;
                    }
                    while last > self.along + 1 && self.spacing * last as f64 > end {
                        last -= 1;
                    }
                    self.skip(last);
                    break;
                }
            }
        }
        self.walked = end;
        Ok(area)
    }

    fn skip(&mut self, last: u64) {
        let skipped = last - self.along;
        self.along = last;
        // Each dot takes its numbers of the run whether it is made or not.
        self.laid += skipped;
    }

    fn dot(
        &mut self,
        mask: &mut Coverage,
        around: (f64, f64),
    ) -> Result<Rect, crate::messages::Notice> {
        #[cfg(test)]
        made::DOTS.with(|made| made.set(made.get() + 1));
        // Each dot takes three numbers of the run: which way it falls from
        // the pointer, how far, and how big it is.
        let index = self.seed.wrapping_add(self.laid.wrapping_mul(3));
        self.laid += 1;
        let angle = std::f64::consts::TAU * unit(index);
        // The square root spreads the dots evenly over the cloud rather than
        // crowding them at its middle, and the cube keeps most of them small.
        let distance = self.reach * unit(index.wrapping_add(1)).sqrt();
        let at = (
            distance.mul_add(angle.cos(), around.0),
            distance.mul_add(angle.sin(), around.1),
        );
        let radius = unit(index.wrapping_add(2))
            .powi(3)
            .mul_add(self.spread, 0.5);
        mask.lay(&[at], radius)
    }
}

/// Scramble a number so that numbers next to each other come out nothing
/// alike (the finish of the SplitMix64 generator).
const fn mix(value: u64) -> u64 {
    let mut value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

fn unit(index: u64) -> f64 {
    (mix(index) >> 11) as f64 / (1_u64 << 53) as f64
}

pub fn spray_caption(amount: u32) -> &'static str {
    crate::messages::text(match amount {
        0..=3 => "Few dots",
        4..=10 => "Some dots",
        11..=30 => "Many dots",
        _ => "Lots of dots",
    })
}
pub fn spray_notice(amount: u32) -> crate::messages::Notice {
    crate::messages::notice(
        match amount {
            0..=3 => "Spraying few dots",
            4..=10 => "Spraying some dots",
            11..=30 => "Spraying many dots",
            _ => "Spraying lots of dots",
        },
        &[],
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn freehand_tips_stay_inside_the_picture_during_off_picture_drags() {
        for edge in Edge::ALL {
            let mut image = picture();
            let bounds = image.bounds();
            let mut settings = settings();
            settings.edge = edge;
            let mut stroke =
                Stroke::begin(&mut image, None, (10, 10), Tool::Brush, settings).unwrap();
            for at in [(200, 200), (-200, 200), (-200, -200), (20, 20)] {
                stroke.moved_to(&mut image, at).unwrap();
                assert_eq!(stroke.tip.intersect(bounds), stroke.tip, "{at:?}, {edge:?}");
            }
            stroke.end(&mut image).unwrap();
            assert_ne!(image, stroke.base);
        }
    }

    use super::*;
    use crate::app::lettering::{letter, Block};
    use crate::image::WHITE;
    use crate::text::Text;

    const RED: u32 = 0xffff_0000;

    fn settings() -> Settings {
        Settings {
            colour: RED,
            size: 4,
            filled: false,
            tolerance: 0,
            opacity: 100,
            star_points: 5,
            spray_amount: 10,
            tilt: 0,
            dashes: Dashes::Solid,
            text_size: 24,
            edge: Edge::Hard,
            selecting: Selecting::Box,
            bold: false,
            backed: false,
            corners: Corners::Sharp,
            callout_size: 32,
        }
    }

    fn picture() -> Image {
        Image::new(40, 40, WHITE).expect("a picture")
    }

    #[test]
    fn far_line_endpoints_keep_the_mask_inside_the_picture() {
        let bounds = picture().bounds();
        for dashes in Dashes::ALL {
            let mask = laid(
                &[centre((5, 5)), centre((4096, 4096))],
                false,
                4.0,
                1.0,
                dashes,
                bounds,
            )
            .unwrap();
            assert_eq!(mask.area().intersect(bounds), mask.area(), "{dashes:?}");
            assert!(mask.area().width <= bounds.width && mask.area().height <= bounds.height);
            assert!(mask.at(5, 5) > 0, "the visible start was lost: {dashes:?}");
        }
        for edge in Edge::ALL {
            let settings = Settings {
                edge,
                opacity: 50,
                ..settings()
            };
            let mut far = picture();
            Tool::Line
                .shape(&mut far, (5, 5), (4096, 4096), settings)
                .unwrap();
            let mut near = picture();
            Tool::Line
                .shape(&mut near, (5, 5), (80, 80), settings)
                .unwrap();
            assert_eq!(far, near, "{edge:?}");
        }
    }

    #[test]
    fn clipping_keeps_each_dash_and_fade_at_its_original_place_along_the_path() {
        let clip = picture().bounds();
        let whole = Rect::new(-200, -200, 400, 400);
        let points = [(-80.5, -80.5), (-60.5, -50.5), (20.5, 20.5), (90.5, 20.5)];
        for dashes in Dashes::ALL {
            for edge in Edge::ALL {
                for closed in [false, true] {
                    let feather = edge.feather(2.0);
                    let clipped = laid(&points, closed, 4.0, feather, dashes, clip).unwrap();
                    let full = laid(&points, closed, 4.0, feather, dashes, whole).unwrap();
                    for y in 0..clip.height {
                        for x in 0..clip.width {
                            assert_eq!(
                                clipped.at(x, y),
                                full.at(x, y),
                                "{dashes:?}, {edge:?}, closed {closed} at {x},{y}"
                            );
                        }
                    }
                }
            }
        }
    }

    fn drag(image: &mut Image, tool: Tool, settings: Settings, through: &[(i32, i32)]) {
        let mut stroke = Stroke::begin(image, None, through[0], tool, settings).unwrap();
        for point in &through[1..] {
            stroke.moved_to(image, *point).unwrap();
        }
        stroke.end(image).unwrap();
    }

    #[test]
    fn every_tool_is_named_once_and_answers_to_one_letter() {
        let labels: std::collections::BTreeSet<&str> =
            Tool::ALL.iter().map(|tool| tool.label()).collect();
        assert_eq!(labels.len(), Tool::ALL.len(), "two tools share a name");
        let letters: std::collections::BTreeSet<char> =
            Tool::ALL.iter().map(|tool| tool.shortcut()).collect();
        assert_eq!(letters.len(), Tool::ALL.len(), "two tools share a letter");
        for tool in Tool::ALL {
            assert!(!tool.hint().is_empty(), "{:?} says nothing", tool);
        }
        assert_eq!(Tool::default(), Tool::Select);
        // The brush at its smallest is the one-pixel tool, so there is no
        // separate pencil to keep beside it.
        assert!(SIZES.contains(&1));
        assert!(Tool::ALL.contains(&Tool::Brush));
    }

    #[test]
    fn a_brush_is_as_wide_as_the_size_beside_it_and_one_pixel_at_its_smallest() {
        let width = |size: i32| {
            let mut image = picture();
            drag(
                &mut image,
                Tool::Brush,
                Settings { size, ..settings() },
                &[(20, 20)],
            );
            (0..40).filter(|x| image.pixel(*x, 20) != WHITE).count()
        };
        assert_eq!(width(1), 1, "the smallest brush marks one pixel");
        assert!(width(8) > width(4) && width(4) > width(2));
        assert!(Tool::Brush.reads_size());
        let mut image = picture();
        drag(
            &mut image,
            Tool::Brush,
            Settings {
                size: 1,
                ..settings()
            },
            &[(10, 10)],
        );
        assert_eq!(image.pixel(10, 10), RED);
        assert_eq!(image.pixel(11, 10), WHITE, "and nothing beside it");
        assert_eq!(image.pixel(10, 11), WHITE);
    }

    #[test]
    fn an_eraser_takes_the_picture_back_to_nothing() {
        let mut image = picture();
        drag(
            &mut image,
            Tool::Eraser,
            Settings {
                size: 6,
                ..settings()
            },
            &[(5, 5), (30, 5)],
        );
        assert_eq!(image.pixel(20, 5), crate::image::TRANSPARENT);
        assert_eq!(image.pixel(20, 30), WHITE, "and only where it was rubbed");
    }

    fn sprayed(
        (width, height): (i32, i32),
        size: i32,
        spray_amount: u32,
        through: &[(i32, i32)],
    ) -> Image {
        let mut image = Image::new(width, height, WHITE).expect("a picture");
        drag(
            &mut image,
            Tool::Spray,
            Settings {
                size,
                spray_amount,
                ..settings()
            },
            through,
        );
        image
    }

    fn inked(image: &Image) -> Vec<(i32, i32)> {
        (0..image.height())
            .flat_map(|y| (0..image.width()).map(move |x| (x, y)))
            .filter(|(x, y)| image.pixel(*x, *y) != WHITE)
            .collect()
    }

    const LOTS: u32 = SPRAY_AMOUNTS[3];

    #[test]
    fn a_spray_scatters_dots_all_along_a_drag_no_further_than_twice_the_size_from_it() {
        let dots = inked(&sprayed((100, 100), 8, LOTS, &[(20, 50), (80, 50)]));
        // Twice the size from where the pointer went, and the largest dot's
        // own reach and softened rim round that.
        let reach = 2 * 8 + 3;
        for (x, y) in &dots {
            assert!(
                (y - 50).abs() <= reach && (20 - reach..=80 + reach).contains(x),
                "a dot fell outside the cloud, at {x},{y}"
            );
        }
        assert!(
            dots.iter().any(|(_, y)| (y - 50).abs() >= 8),
            "every dot hugs the line the pointer took"
        );
        let cloud = (60 + 2 * 16) * (2 * 16 + 1);
        assert!(
            dots.len() * 3 < cloud as usize,
            "the cloud is painted solid: {} of {cloud} pixels",
            dots.len()
        );
        assert!(dots.iter().any(|(x, _)| *x < 35));
        assert!(dots.iter().any(|(x, _)| *x > 65));
        assert!(Tool::Spray.reads_size());
        for amount in SPRAY_AMOUNTS {
            assert!(
                !inked(&sprayed((40, 40), 8, amount, &[(20, 20)])).is_empty(),
                "a press of {amount} left nothing"
            );
        }
    }

    #[test]
    fn a_wider_spray_spreads_its_dots_further() {
        let spread = |size: i32| {
            inked(&sprayed((200, 200), size, LOTS, &[(40, 100), (160, 100)]))
                .into_iter()
                .map(|(_, y)| (y - 100).abs())
                .max()
                .unwrap_or_default()
        };
        assert!(spread(32) > spread(8) && spread(8) > spread(2));
    }

    #[test]
    fn more_of_the_spray_lays_more_dots_over_the_same_ground() {
        let count =
            |amount: u32| inked(&sprayed((300, 200), 32, amount, &[(40, 100), (260, 100)])).len();
        let counts: Vec<usize> = SPRAY_AMOUNTS.iter().map(|amount| count(*amount)).collect();
        for pair in counts.windows(2) {
            assert!(
                pair[1] > pair[0],
                "more of the spray laid no more: {counts:?}"
            );
        }
        // The fewest leaves the ground nearly bare — a sky of separate stars
        // rather than a band of them.
        let ground = 220 * 128;
        assert!(counts[0] * 20 < ground, "{counts:?}");
    }

    #[test]
    fn the_same_spray_drag_leaves_the_same_dots_and_one_pressed_elsewhere_others() {
        assert_eq!(
            sprayed((100, 100), 8, LOTS, &[(20, 30), (80, 30)]),
            sprayed((100, 100), 8, LOTS, &[(20, 30), (80, 30)]),
            "one drag sprayed two different scatters"
        );
        // The same drag forty pixels lower is not the same scatter moved
        // down, or clicking a few times would stamp one pattern.
        let upper = sprayed((100, 100), 8, LOTS, &[(20, 30), (80, 30)]);
        let lower = sprayed((100, 100), 8, LOTS, &[(20, 70), (80, 70)]);
        let alike = (0..100)
            .flat_map(|x| (0..50).map(move |y| (x, y)))
            .all(|(x, y)| upper.pixel(x, y) == lower.pixel(x, y + 40));
        assert!(!alike, "a drag pressed elsewhere stamped the same dots");
    }

    #[test]
    fn a_spray_drag_lays_the_same_dots_however_many_steps_the_pointer_took() {
        // Fast 2-point and slow 1-px-stepped drags produce the same scatter within float rounding
        // of dot centres.
        let quick = sprayed((100, 40), 4, LOTS, &[(10, 20), (90, 20)]);
        let steps: Vec<(i32, i32)> = (10..=90).map(|x| (x, 20)).collect();
        let slow = sprayed((100, 40), 4, LOTS, &steps);
        assert!(!inked(&quick).is_empty());
        for y in 0..40 {
            for x in 0..100 {
                let (one, other) = (quick.pixel(x, y), slow.pixel(x, y));
                let apart = (0..4)
                    .map(|byte| ((one >> (8 * byte)) & 0xff).abs_diff((other >> (8 * byte)) & 0xff))
                    .max()
                    .unwrap_or_default();
                assert!(
                    apart <= 1,
                    "the speed of the drag changed what it sprayed at {x},{y}: {one:08x} {other:08x}"
                );
            }
        }
    }

    #[test]
    fn the_widest_brush_lays_a_stroke_a_hundred_and_twenty_eight_pixels_wide() {
        let widest = *SIZES.last().expect("a size");
        assert_eq!(widest, 128);
        let mut image = Image::new(300, 300, WHITE).expect("a picture");
        drag(
            &mut image,
            Tool::Brush,
            Settings {
                size: widest,
                ..settings()
            },
            &[(40, 150), (260, 150)],
        );
        assert_eq!(image.pixel(150, 150 - 63), RED);
        assert_eq!(image.pixel(150, 150 + 63), RED);
        assert_eq!(image.pixel(150, 150 - 66), WHITE);
        assert_eq!(image.pixel(150, 150 + 66), WHITE);
    }

    #[test]
    fn a_soft_brush_fades_from_its_middle_line_to_nothing_at_its_sides() {
        let across = |edge: Edge| {
            let mut image = Image::new(60, 41, WHITE).expect("a picture");
            drag(
                &mut image,
                Tool::Brush,
                Settings {
                    size: 16,
                    edge,
                    ..settings()
                },
                &[(10, 20), (50, 20)],
            );
            (0..=10)
                .map(|out| 255 - ((image.pixel(30, 20 + out) >> 8) & 0xff))
                .collect::<Vec<u32>>()
        };
        let (hard, soft, hazy) = (across(Edge::Hard), across(Edge::Soft), across(Edge::Hazy));
        for strip in [&hard, &soft, &hazy] {
            assert!(strip[0] >= 250, "{strip:?}");
            assert_eq!(strip[9..], [0, 0], "{strip:?}");
            assert!(strip.windows(2).all(|pair| pair[1] <= pair[0]), "{strip:?}");
        }
        // A hard edge is solid to its last pixel, a soft one to halfway out,
        // and a hazy one starts fading straight away.
        assert_eq!(hard[6], 255, "{hard:?}");
        assert!(soft[3] >= 250 && soft[6] < 200, "{soft:?}");
        assert!(hazy[3] < 230 && hazy[6] < soft[6], "{hazy:?}");
        // Only the brush and the line have an edge to choose; every other
        // mark keeps its one softened pixel.
        assert!(Tool::Brush.reads_edge() && Tool::Line.reads_edge());
        assert!(Tool::Eraser.reads_edge() && !Tool::Polygon.reads_edge());
    }

    #[test]
    fn a_freehand_drag_joins_the_points_it_passed_through() {
        let mut image = picture();
        drag(&mut image, Tool::Brush, settings(), &[(5, 5), (35, 35)]);
        assert_ne!(
            image.pixel(20, 20),
            WHITE,
            "the middle of the drag is drawn"
        );
        for step in 6..34 {
            assert_ne!(image.pixel(step, step), WHITE, "a hole at {step}");
        }
    }

    #[test]
    fn a_drag_that_turns_is_drawn_as_a_curve_rather_than_two_straight_runs() {
        let through = [(6, 20), (20, 20), (20, 34)];
        let ink = Settings {
            size: 1,
            ..settings()
        };
        let mut curved = picture();
        drag(&mut curved, Tool::Brush, ink, &through);
        // Baseline of two separate straight drags (the pre-curve stroke behaviour).
        let mut straight = picture();
        drag(&mut straight, Tool::Brush, ink, &through[..2]);
        drag(&mut straight, Tool::Brush, ink, &through[1..]);
        assert_ne!(curved, straight, "the turn came out as the same two runs");

        for point in through {
            assert_eq!(curved.pixel(point.0, point.1), RED, "missed {point:?}");
        }
        // And it rounds the turn rather than wandering: nothing it marked is
        // more than a pixel or two off the way it was pulled.
        let off_the_way = |x: i32, y: i32| {
            through
                .windows(2)
                .map(|pair| {
                    let (from, to) = (pair[0], pair[1]);
                    let on_arm = (
                        f64::from(x)
                            .clamp(f64::from(from.0.min(to.0)), f64::from(from.0.max(to.0))),
                        f64::from(y)
                            .clamp(f64::from(from.1.min(to.1)), f64::from(from.1.max(to.1))),
                    );
                    (f64::from(x) - on_arm.0).hypot(f64::from(y) - on_arm.1)
                })
                .fold(f64::MAX, f64::min)
        };
        for y in 0..40 {
            for x in 0..40 {
                if curved.pixel(x, y) == WHITE {
                    continue;
                }
                let off = off_the_way(x, y);
                assert!(off <= 2.5, "the curve reached {x},{y}, {off} off the way");
            }
        }
    }

    #[test]
    fn a_stroke_that_crosses_itself_is_no_darker_where_it_crossed() {
        // Half-transparent ink shows what compositing twice would do: a
        // crossing drawn piece by piece comes out darker than the stroke
        // around it.
        let ink = Settings {
            colour: 0x80ff_0000,
            size: 6,
            ..settings()
        };
        let mut image = picture();
        drag(
            &mut image,
            Tool::Brush,
            ink,
            &[(5, 20), (35, 20), (20, 5), (20, 35)],
        );
        let crossing = image.pixel(20, 20);
        let plain = image.pixel(8, 20);
        assert_eq!(
            crossing, plain,
            "the crossing came out {crossing:08x} against {plain:08x}"
        );
    }

    #[test]
    fn a_star_has_the_points_chosen_and_fills_the_box_it_was_dragged_across() {
        for points in STAR_POINTS {
            let mut image = Image::new(100, 100, WHITE).expect("a picture");
            let star = Settings {
                filled: true,
                star_points: points,
                ..settings()
            };
            Tool::Star
                .shape(&mut image, (10, 10), (89, 89), star)
                .unwrap();
            let corners = star_corners(points, (10.0, 10.0, 90.0, 90.0));
            assert_eq!(corners.len(), points as usize * 2);
            let centre = corners.iter().fold((0.0, 0.0), |sum, corner| {
                (sum.0 + corner.0, sum.1 + corner.1)
            });
            let centre = (
                centre.0 / corners.len() as f64,
                centre.1 / corners.len() as f64,
            );
            assert_eq!(
                image.pixel(centre.0 as i32, centre.1 as i32),
                RED,
                "{points} points: solid in the middle"
            );
            let along = |corner: (f64, f64), share: f64| {
                let x = (corner.0 - centre.0).mul_add(share, centre.0);
                let y = (corner.1 - centre.1).mul_add(share, centre.1);
                image.pixel(x as i32, y as i32)
            };
            for (index, corner) in corners.iter().enumerate() {
                if index % 2 == 0 {
                    assert_eq!(along(*corner, 0.7), RED, "{points} points: tip {index}");
                } else {
                    assert_eq!(along(*corner, 1.5), WHITE, "{points} points: notch {index}");
                }
            }
            let inked_row = |y: i32| (0..100).any(|x| image.pixel(x, y) != WHITE);
            let inked_column = |x: i32| (0..100).any(|y| image.pixel(x, y) != WHITE);
            assert!(inked_row(10) && inked_row(89), "{points} points");
            assert!(inked_column(10) && inked_column(89), "{points} points");
            assert!(!inked_row(8) && !inked_row(91), "{points} points");
            assert!(!inked_column(8) && !inked_column(91), "{points} points");
        }
        let mut outline = Image::new(100, 100, WHITE).expect("a picture");
        Tool::Star
            .shape(&mut outline, (10, 10), (89, 89), settings())
            .unwrap();
        assert_eq!(outline.pixel(50, 52), WHITE);
        assert!((0..100).any(|x| outline.pixel(x, 10) != WHITE));
    }

    #[test]
    fn a_dragged_box_covers_every_pixel_between_its_corners() {
        let mut image = picture();
        Tool::Rectangle
            .shape(
                &mut image,
                (5, 5),
                (25, 15),
                Settings {
                    size: 1,
                    filled: true,
                    ..settings()
                },
            )
            .unwrap();
        assert_eq!(image.pixel(5, 5), RED, "the corner it started on");
        assert_eq!(image.pixel(25, 15), RED, "the corner it ended on");
        assert_eq!(image.pixel(26, 15), WHITE, "and no further");
        let mut backward = picture();
        Tool::Rectangle
            .shape(
                &mut backward,
                (25, 15),
                (5, 5),
                Settings {
                    size: 1,
                    filled: true,
                    ..settings()
                },
            )
            .unwrap();
        assert_eq!(backward.pixel(5, 5), RED);
        assert_eq!(backward.pixel(25, 15), RED);
    }

    #[test]
    fn a_shape_is_outlined_unless_it_was_asked_to_be_filled() {
        let mut outlined = picture();
        Tool::Ellipse
            .shape(&mut outlined, (5, 5), (35, 35), settings())
            .unwrap();
        assert_eq!(outlined.pixel(20, 20), WHITE, "an outline is hollow");
        assert_ne!(outlined.pixel(20, 6), WHITE, "and drawn on its curve");

        let mut filled = picture();
        Tool::Ellipse
            .shape(
                &mut filled,
                (5, 5),
                (35, 35),
                Settings {
                    filled: true,
                    ..settings()
                },
            )
            .unwrap();
        assert_eq!(filled.pixel(20, 20), RED);
    }

    #[test]
    fn a_click_fills_one_area_or_reads_one_colour() {
        let mut image = picture();
        image
            .fill(Rect::new(0, 0, 40, 10), 0xff00_00ff, Paint::Replace)
            .unwrap();
        assert_eq!(
            Tool::Fill.click(&mut image, (20, 20), settings()).unwrap(),
            None
        );
        assert_eq!(image.pixel(39, 39), RED, "the white area became red");
        assert_eq!(image.pixel(20, 5), 0xff00_00ff, "and the blue one did not");
        assert_eq!(
            Tool::Picker.click(&mut image, (20, 5), settings()).unwrap(),
            Some(0xff00_00ff),
            "picking hands a colour back rather than drawing"
        );
    }

    #[test]
    fn a_smooth_curve_passes_through_every_point_without_corners() {
        let square = [(10.0, 10.0), (50.0, 10.0), (50.0, 50.0), (10.0, 50.0)];
        let curve = smooth::closed(&square);
        assert!(curve.len() > 40, "only {} pieces", curve.len());
        for point in square {
            assert!(
                curve
                    .iter()
                    .any(|on| (on.0 - point.0).abs() < 1e-9 && (on.1 - point.1).abs() < 1e-9),
                "the curve misses {point:?}"
            );
        }
        // Allows 1.25x CURVE_PIECE_LENGTH per segment because equal-parameter subdivisions vary
        // slightly in arc length.
        for (index, from) in curve.iter().enumerate() {
            let to = curve[(index + 1) % curve.len()];
            let piece = (to.0 - from.0).hypot(to.1 - from.1);
            assert!(
                piece <= smooth::CURVE_PIECE_LENGTH * 1.25,
                "a piece {piece} long"
            );
        }
        // Round a square it bulges past the straight sides, which is what
        // makes it round.
        assert!(curve.iter().any(|point| point.1 < 10.0));
        assert_eq!(smooth::closed(&square[..2]), square[..2].to_vec());

        let mut image = picture();
        Tool::polygon(
            &mut image,
            &[(10, 10), (30, 10), (30, 30), (10, 30)],
            Settings {
                filled: true,
                ..settings()
            },
            true,
            false,
        )
        .unwrap();
        assert_eq!(image.pixel(20, 20), RED, "filled inside");
        assert_eq!(
            image.pixel(20, 9),
            RED,
            "and bulging past the straight side"
        );
    }

    #[test]
    fn an_outline_is_closed_only_when_it_was_closed_and_a_fill_always_is() {
        let corners = [(5, 5), (35, 5), (35, 35)];
        // On the side back from the last corner to the first, and well off
        // the other two.
        let closing_side = (20, 20);
        let mut open = picture();
        Tool::polygon(&mut open, &corners, settings(), false, false).unwrap();
        assert_eq!(open.pixel(20, 5), RED, "the first side is drawn");
        assert_eq!(open.pixel(35, 20), RED, "and the second");
        assert_eq!(open.pixel(closing_side.0, closing_side.1), WHITE);
        let mut closed = picture();
        Tool::polygon(&mut closed, &corners, settings(), false, true).unwrap();
        assert_eq!(closed.pixel(closing_side.0, closing_side.1), RED);
        let mut filled = picture();
        let fill = Settings {
            filled: true,
            ..settings()
        };
        Tool::polygon(&mut filled, &corners, fill, false, false).unwrap();
        assert_eq!(filled.pixel(30, 15), RED, "filled inside");
        assert!(Tool::closes(fill, 3, false));
        assert!(!Tool::closes(fill, 2, false), "two corners are a line");

        let mut curve = picture();
        Tool::polygon(&mut curve, &corners, settings(), true, false).unwrap();
        for (x, y) in corners {
            assert_eq!(curve.pixel(x, y), RED, "it misses {x},{y}");
        }
        assert_eq!(curve.pixel(closing_side.0, closing_side.1), WHITE);
        assert_eq!(curve.pixel(5, 20), WHITE, "and it does not loop back");
    }

    #[test]
    fn an_open_line_of_see_through_ink_is_no_darker_where_it_turns_back_over_itself() {
        let ink = Settings {
            colour: 0x80ff_0000,
            size: 6,
            ..settings()
        };
        let mut image = picture();
        // Back and forth across itself: every join and the crossing are
        // where a line drawn piece by piece would come out darker.
        Tool::polygon(
            &mut image,
            &[(5, 20), (35, 20), (20, 5), (20, 35)],
            ink,
            false,
            false,
        )
        .unwrap();
        let plain = image.pixel(8, 20);
        assert_ne!(plain, WHITE);
        for (x, y) in [(20, 20), (35, 20)] {
            assert_eq!(
                image.pixel(x, y),
                plain,
                "{x},{y} came out {:08x} against {plain:08x}",
                image.pixel(x, y)
            );
        }
    }

    fn runs(image: &Image, y: i32) -> Vec<(i32, i32)> {
        let mut runs: Vec<(i32, i32)> = Vec::new();
        for x in 0..image.width() {
            if image.pixel(x, y) == WHITE {
                continue;
            }
            match runs.last_mut() {
                Some(run) if run.1 == x - 1 => run.1 = x,
                _ => runs.push((x, x)),
            }
        }
        runs
    }

    #[test]
    fn an_arrow_head_points_where_the_path_ends_and_grows_with_its_width() {
        // Three widths long, never shorter than the least, as wide across its
        // base as it is long, and the line stopping halfway into it.
        let (head, short) = arrow_head(&[(0.0, 0.0), (100.0, 0.0)], 8.0).unwrap();
        assert_eq!(head, [(100.0, 0.0), (76.0, 12.0), (76.0, -12.0)]);
        assert_eq!(short, 12.0);
        let (thin, _) = arrow_head(&[(0.0, 0.0), (100.0, 0.0)], 1.0).unwrap();
        assert_eq!(thin[1].0, 100.0 - ARROW_HEAD_LEAST);
        // A line shorter than its head gets a head as long as the line.
        let (short_head, _) = arrow_head(&[(0.0, 0.0), (5.0, 0.0)], 4.0).unwrap();
        assert_eq!(short_head[1].0, 0.0);
        // Round a corner, it points the way the path came over its own
        // length: straight down here, not along the diagonal from the start.
        let (turned, _) = arrow_head(&[(0.0, 0.0), (50.0, 0.0), (50.0, 50.0)], 2.0).unwrap();
        assert_eq!(turned[0], (50.0, 50.0));
        assert_eq!(
            turned[1].1, turned[2].1,
            "its base lies across the way down"
        );
        assert!(turned[1].1 < 50.0);
        assert!(arrow_head(&[(3.0, 3.0), (3.0, 3.0)], 4.0).is_none());
    }

    #[test]
    fn an_arrow_is_a_line_ending_in_a_head_no_darker_where_the_two_meet() {
        let image = line(Dashes::Arrow, 2, (5, 20), (35, 20));
        assert_eq!(image.pixel(10, 20), RED, "the line");
        assert_eq!(image.pixel(10, 17), WHITE, "only as wide as itself");
        assert_eq!(image.pixel(32, 20), RED, "the head near its tip");
        assert_eq!(image.pixel(28, 18), RED, "the head, wider than the line");
        assert_eq!(image.pixel(28, 22), RED);
        assert_eq!(image.pixel(28, 25), WHITE, "and no wider than its base");
        assert_eq!(image.pixel(37, 20), WHITE, "nothing past the tip");
        // Laid in a see-through colour, the end of the line inside the head is
        // one mark with it.
        let mut faint = picture();
        Tool::Line
            .shape(
                &mut faint,
                (5, 20),
                (35, 20),
                Settings {
                    size: 2,
                    opacity: 50,
                    dashes: Dashes::Arrow,
                    ..settings()
                },
            )
            .unwrap();
        assert_ne!(faint.pixel(30, 20), WHITE);
        assert_eq!(faint.pixel(30, 20), faint.pixel(29, 22));
        // A shape closed on itself has no end to point with: it is laid whole.
        let square = [(5.5, 5.5), (30.5, 5.5), (30.5, 30.5), (5.5, 30.5)];
        let arrow = laid(&square, true, 2.0, 0.0, Dashes::Arrow, picture().bounds()).unwrap();
        let solid = laid(&square, true, 2.0, 0.0, Dashes::Solid, picture().bounds()).unwrap();
        for y in 0..40 {
            for x in 0..40 {
                assert_eq!(arrow.at(x, y), solid.at(x, y), "({x}, {y})");
            }
        }
    }

    #[test]
    fn an_arrows_head_is_as_soft_as_its_line() {
        let strengths = |edge| {
            let mut image = Image::new(200, 120, WHITE).unwrap();
            let settings = Settings {
                size: 16,
                dashes: Dashes::Arrow,
                edge,
                ..settings()
            };
            Tool::Line
                .shape(&mut image, (20, 60), (180, 60), settings)
                .unwrap();
            // Down through the head, half way along it.
            let column = |y| 255 - ((image.pixel(156, y) >> 8) & 0xff);
            (20..60).map(column).collect::<Vec<u32>>()
        };
        let partly = |column: &[u32]| column.iter().filter(|a| (1..255).contains(*a)).count();
        assert!(partly(&strengths(Edge::Hard)) <= 2);
        for (edge, least) in [(Edge::Soft, 3), (Edge::Hazy, 7)] {
            let column = strengths(edge);
            assert!(partly(&column) >= least, "{edge:?}: {column:?}");
            assert!(column.windows(2).all(|two| two[0] <= two[1]), "{column:?}");
            assert_eq!(column.last(), Some(&255), "and whole along its middle");
        }
    }

    #[test]
    fn a_highlighter_stroke_tints_without_hiding_writing_or_darkening_where_it_crosses_itself() {
        const YELLOW: u32 = 0xffff_ff00;
        const BLACK: u32 = 0xff00_0000;
        let mut image = picture();
        image
            .fill(Rect::new(0, 20, 40, 1), BLACK, Paint::Replace)
            .unwrap();
        let highlighter = Settings {
            colour: YELLOW,
            size: 8,
            edge: Edge::Highlight,
            ..settings()
        };
        let mut stroke =
            Stroke::begin(&mut image, None, (4, 20), Tool::Brush, highlighter).unwrap();
        for at in [(20, 20), (34, 21), (20, 19), (6, 20), (30, 20)] {
            stroke.moved_to(&mut image, at).unwrap();
        }
        stroke.end(&mut image).unwrap();
        assert_eq!(
            image.pixel(15, 20),
            BLACK,
            "the writing is as dark as it was"
        );
        assert_eq!(
            image.pixel(15, 18),
            YELLOW,
            "the paper round it takes the tint"
        );
        assert_eq!(
            image.pixel(25, 18),
            YELLOW,
            "where the stroke crossed itself it is no darker"
        );
        assert_eq!(
            image.pixel(15, 30),
            WHITE,
            "and nothing past the stroke changes"
        );
        let mut marked = picture();
        marked
            .fill(Rect::new(0, 20, 40, 1), BLACK, Paint::Replace)
            .unwrap();
        Tool::Line
            .shape(&mut marked, (2, 20), (37, 20), highlighter)
            .unwrap();
        assert_eq!(marked.pixel(15, 20), BLACK);
        assert_eq!(marked.pixel(15, 18), YELLOW);
        // Only the tools that read the edge highlight: a box stays paint.
        assert_eq!(Tool::Rectangle.ink(highlighter).1, Paint::Over);
        assert_eq!(Tool::Brush.ink(highlighter).1, Paint::Highlight);
    }

    fn line(dashes: Dashes, size: i32, from: (i32, i32), to: (i32, i32)) -> Image {
        let mut image = picture();
        Tool::Line
            .shape(
                &mut image,
                from,
                to,
                Settings {
                    size,
                    dashes,
                    ..settings()
                },
            )
            .unwrap();
        image
    }

    #[test]
    fn a_dotted_line_is_a_row_of_round_dots_a_dot_apart_from_one_end_to_the_other() {
        // Thirty pixels at four wide: dots every seven and a half, which is
        // the eight a dot's width apart would be, squeezed to fit exactly.
        let image = line(Dashes::Dotted, 4, (5, 20), (35, 20));
        let dots = runs(&image, 20);
        assert_eq!(dots.len(), 5, "{dots:?}");
        assert_eq!(image.pixel(5, 20), RED, "a dot on the end it started");
        assert_eq!(image.pixel(35, 20), RED, "and one on the end it stopped");
        assert_eq!(image.pixel(20, 20), RED, "and every one evenly between");
        for pair in dots.windows(2) {
            assert!(
                pair[1].0 - pair[0].1 >= 3,
                "dots that run together: {dots:?}"
            );
        }
        assert_eq!(image.pixel(20, 19), RED);
        assert_eq!(image.pixel(20, 17), WHITE);
    }

    fn strengths(image: &Image, row: i32, from: i32, to: i32) -> Vec<u32> {
        (from..=to)
            .map(|x| 255 - ((image.pixel(x, row) >> 8) & 0xff))
            .collect()
    }

    #[test]
    fn a_fading_line_fades_evenly_from_where_it_was_pressed_to_nothing_where_it_was_let_go() {
        let fading = |from: (i32, i32), to: (i32, i32)| {
            let mut image = Image::new(100, 40, WHITE).expect("a picture");
            Tool::Line
                .shape(
                    &mut image,
                    from,
                    to,
                    Settings {
                        dashes: Dashes::Fading,
                        ..settings()
                    },
                )
                .unwrap();
            image
        };
        let image = fading((5, 20), (85, 20));
        let along = strengths(&image, 20, 5, 85);
        assert!(along[0] >= 250, "{along:?}");
        assert!((110..=145).contains(&along[40]), "{along:?}");
        assert!(along[79] <= 10, "{along:?}");
        assert!(along.windows(2).all(|pair| pair[1] <= pair[0]), "{along:?}");
        // Its round end is gone with the rest of it, while the end it
        // started from is as wide and as whole as a solid line's.
        assert_eq!(image.pixel(87, 20), WHITE);
        assert_eq!(image.pixel(5, 19), RED);
        assert_eq!(image.pixel(4, 20), RED);
        let back = fading((85, 20), (5, 20));
        let along = strengths(&back, 20, 5, 85);
        assert!(along[80] >= 250 && along[1] <= 10, "{along:?}");
        // A click has no length to fade along, so it leaves a whole dot.
        assert_eq!(fading((30, 20), (30, 20)).pixel(30, 20), RED);
    }

    #[test]
    fn a_fading_outline_fades_along_its_way_round_its_corners() {
        // Two sides of a square, forty pixels each: the fade follows the
        // path round the corner rather than running straight across.
        let mut image = Image::new(60, 60, WHITE).expect("a picture");
        let settings = Settings {
            dashes: Dashes::Fading,
            ..settings()
        };
        Tool::polygon(
            &mut image,
            &[(10, 10), (50, 10), (50, 50)],
            settings,
            false,
            false,
        )
        .unwrap();
        let top = strengths(&image, 10, 10, 50);
        assert!(top[0] >= 250, "{top:?}");
        assert!((110..=145).contains(&top[40]), "{top:?}");
        let side: Vec<u32> = (10..=50)
            .map(|y| 255 - ((image.pixel(50, y) >> 8) & 0xff))
            .collect();
        assert!((50..=80).contains(&side[20]), "{side:?}");
        assert!(side[39] <= 10, "{side:?}");
        // The end of the path is as near the start as the corner is, but
        // twice as far along it, so it is laid far fainter.
        assert!(side[39] * 4 < top[40], "{side:?} {top:?}");
    }

    #[test]
    fn a_filled_shape_laid_fading_spreads_from_its_first_corner_like_light_from_a_lamp() {
        let shaded = |corners: &[(i32, i32)], dashes: Dashes| {
            let mut image = Image::new(100, 80, WHITE).expect("a picture");
            let settings = Settings {
                filled: true,
                dashes,
                ..settings()
            };
            Tool::polygon(&mut image, corners, settings, false, true).unwrap();
            image
        };
        let lamp_first = [(10, 40), (90, 10), (90, 70)];
        let along = strengths(&shaded(&lamp_first, Dashes::Fading), 40, 12, 89);
        assert!(along[0] >= 240, "{along:?}");
        assert!(along[77] <= 30, "{along:?}");
        assert!(along.windows(2).all(|pair| pair[1] <= pair[0]), "{along:?}");
        let image = shaded(&[(90, 70), (10, 40), (90, 10)], Dashes::Fading);
        let near = strengths(&image, 66, 88, 88)[0];
        let far = strengths(&image, 40, 12, 12)[0];
        assert!(near >= 230 && far <= 30, "{near} {far}");
        assert_eq!(shaded(&lamp_first, Dashes::Solid).pixel(88, 40), RED);
    }

    #[test]
    fn a_line_has_the_edge_chosen_for_it_as_the_brush_does() {
        let edged = |edge: Edge| {
            let mut image = Image::new(80, 40, WHITE).expect("a picture");
            Tool::Line
                .shape(
                    &mut image,
                    (10, 20),
                    (70, 20),
                    Settings {
                        size: 8,
                        edge,
                        ..settings()
                    },
                )
                .unwrap();
            image
        };
        let across = |image: &Image| -> Vec<u32> {
            (20..=26)
                .map(|y| 255 - ((image.pixel(40, y) >> 8) & 0xff))
                .collect()
        };
        let hard = across(&edged(Edge::Hard));
        let hazy = across(&edged(Edge::Hazy));
        assert_eq!(hard[0], 255, "{hard:?}");
        assert!(hazy[0] >= 250, "{hazy:?}");
        assert_eq!(hard[3], 255, "{hard:?}");
        assert!(hazy[3] < 100, "{hazy:?}");
        assert_eq!(hard[5..], [0, 0], "{hard:?}");
        assert_eq!(hazy[5..], [0, 0], "{hazy:?}");
        assert!(hazy.windows(2).all(|pair| pair[1] <= pair[0]), "{hazy:?}");
    }

    #[test]
    fn a_dashed_line_is_broken_into_dashes_that_begin_and_end_on_its_ends() {
        let image = line(Dashes::Dashed, 2, (2, 20), (38, 20));
        let dashes = runs(&image, 20);
        assert_eq!(dashes.len(), 4, "{dashes:?}");
        assert_eq!(dashes.first().map(|dash| dash.0), Some(1), "{dashes:?}");
        assert_eq!(dashes.last().map(|dash| dash.1), Some(39), "{dashes:?}");
        for dash in &dashes {
            // A dash shows about three widths long and each gap about two.
            assert!((5..=8).contains(&(dash.1 - dash.0 + 1)), "{dashes:?}");
        }
        for pair in dashes.windows(2) {
            assert!((2..=5).contains(&(pair[1].0 - pair[0].1 - 1)), "{dashes:?}");
        }
        let solid = line(Dashes::Solid, 2, (2, 20), (38, 20));
        assert_eq!(runs(&solid, 20), vec![(1, 39)]);
    }

    #[test]
    fn a_dashed_outline_comes_back_round_to_where_it_began_without_a_seam() {
        // Eighty pixels round, in dashes of four every ten: the pattern
        // already fits, so every dash and every gap is the same, the last
        // gap back round to the start included.
        let square = [(10.0, 10.0), (30.0, 10.0), (30.0, 30.0), (10.0, 30.0)];
        let pieces = dashed(&square, true, 2.0, Dashes::Dashed);
        assert_eq!(pieces.len(), 8);
        assert_eq!(pieces[0][0], square[0]);
        let length = |piece: &Vec<(f64, f64)>| -> f64 {
            piece
                .windows(2)
                .map(|pair| (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1))
                .sum()
        };
        for piece in &pieces {
            assert!((length(piece) - 4.0).abs() < 1e-9, "{piece:?}");
        }
        let last = pieces[7].last().copied().expect("a dash");
        assert!((last.0 - 10.0).abs() < 1e-9 && (last.1 - 16.0).abs() < 1e-9);
        assert_eq!(dashed(&square, true, 2.0, Dashes::Dotted).len(), 20);
        assert_eq!(dashed(&square, true, 2.0, Dashes::Solid).len(), 1);
        // A dash that reaches a corner turns with the path rather than
        // cutting across it.
        let corner = [(0.0, 0.0), (3.0, 0.0), (3.0, 10.0)];
        let pieces = dashed(&corner, false, 2.0, Dashes::Dashed);
        assert_eq!(pieces.len(), 2);
        assert!(pieces[0].contains(&corner[1]), "{:?}", pieces[0]);
        let end = pieces[1].last().copied().expect("a dash");
        assert!((end.0 - 3.0).abs() < 1e-9 && (end.1 - 10.0).abs() < 1e-9);
    }

    #[test]
    fn a_polygon_and_a_curve_lay_their_outline_in_the_dashes_chosen_but_not_their_fill() {
        let corners = [(10, 10), (30, 10), (30, 30), (10, 30)];
        let dotted = Settings {
            size: 2,
            dashes: Dashes::Dotted,
            ..settings()
        };
        let solid = Settings {
            dashes: Dashes::Solid,
            ..dotted
        };
        for smooth in [false, true] {
            for closed in [false, true] {
                let mut dots = picture();
                Tool::polygon(&mut dots, &corners, dotted, smooth, closed).unwrap();
                let mut line = picture();
                Tool::polygon(&mut line, &corners, solid, smooth, closed).unwrap();
                let (dots, line) = (inked(&dots).len(), inked(&line).len());
                assert!(
                    dots > 0 && dots < line,
                    "smooth: {smooth}, closed: {closed}: {dots} against {line}"
                );
            }
            // A filled shape has no outline to break, so it is filled the
            // same whichever way its lines would be laid.
            let filled = Settings {
                filled: true,
                ..dotted
            };
            let mut dotted_fill = picture();
            Tool::polygon(&mut dotted_fill, &corners, filled, smooth, true).unwrap();
            let mut solid_fill = picture();
            Tool::polygon(
                &mut solid_fill,
                &corners,
                Settings {
                    dashes: Dashes::Solid,
                    ..filled
                },
                smooth,
                true,
            )
            .unwrap();
            assert!(dotted_fill == solid_fill, "smooth: {smooth}");
        }
        // Twenty pixels along the top of the square, a dot every two widths
        // from one corner to the other.
        let mut straight = picture();
        Tool::polygon(&mut straight, &corners, dotted, false, true).unwrap();
        assert_eq!(runs(&straight, 10).len(), 6, "{:?}", runs(&straight, 10));
        assert!(Tool::Line.reads_dashes() && Tool::Polygon.reads_dashes());
        assert!(Tool::Curve.reads_dashes() && !Tool::Brush.reads_dashes());
    }

    #[test]
    fn words_are_lettered_standing_on_their_line_as_tall_as_the_size_chosen() {
        let text = Text::new().expect("a font");
        let lettered = |size: u32, opacity: u32, words: &str| {
            let mut image = Image::new(240, 120, WHITE).expect("a picture");
            // Where a click has to be for the letters to stand on the ninetieth line.
            let click = (20, 90 - (size as i32 * 3 + 4) / 8);
            let block = Block::of(&text, words, click, size, false);
            let settings = Settings {
                text_size: size,
                opacity,
                ..settings()
            };
            letter(&mut image, &text, &block, words, settings, WHITE).unwrap();
            image
        };
        // How far the ink reaches: left, top, right and bottom.
        let reach = |image: &Image| {
            let ink = inked(image);
            assert!(!ink.is_empty(), "nothing was lettered");
            (
                ink.iter().map(|point| point.0).min().unwrap_or_default(),
                ink.iter().map(|point| point.1).min().unwrap_or_default(),
                ink.iter().map(|point| point.0).max().unwrap_or_default(),
                ink.iter().map(|point| point.1).max().unwrap_or_default(),
            )
        };
        let small = lettered(24, 100, "Hello");
        let (left, top, _, bottom) = reach(&small);
        assert!(
            (20..24).contains(&left),
            "they begin where the line does: {left}"
        );
        // A round letter dips the faintest part of a pixel below its line, as
        // every face's do so as not to look as if they float above it.
        assert!(bottom <= 90, "nothing stands below the line: {bottom}");
        assert!(top >= 90 - 24, "nothing is taller than the size: {top}");
        assert!(inked(&small)
            .iter()
            .any(|(x, y)| small.pixel(*x, *y) == RED));
        let large = lettered(48, 100, "Hello");
        let (_, large_top, large_right, large_bottom) = reach(&large);
        let (_, _, right, _) = reach(&small);
        let taller = f64::from(large_bottom - large_top) / f64::from(bottom - top);
        let wider = f64::from(large_right - 20) / f64::from(right - 20);
        assert!((1.8..2.2).contains(&taller), "{taller}");
        assert!((1.8..2.2).contains(&wider), "{wider}");
        assert!(reach(&lettered(24, 100, "gy")).3 >= 94);
        let faint = lettered(24, 50, "Hello");
        assert!(!inked(&faint).is_empty());
        assert!(inked(&faint)
            .iter()
            .all(|(x, y)| faint.pixel(*x, *y) != RED));
        assert!(inked(&lettered(24, 100, "")).is_empty());
        assert!(Tool::Text.reads_text_size() && !Tool::Brush.reads_text_size());
    }

    #[test]
    fn every_tool_that_lays_colour_down_lays_only_the_chosen_share_of_it() {
        let half = Settings {
            opacity: 50,
            size: 8,
            filled: true,
            ..settings()
        };
        let tinted = |image: &Image, x: i32, y: i32| {
            let [alpha, red, green, blue] = image.pixel(x, y).to_be_bytes();
            // Half of red over white: red stays whole, the rest halve.
            alpha == 255 && red == 255 && (110..=145).contains(&green) && green == blue
        };
        let mut brushed = picture();
        drag(&mut brushed, Tool::Brush, half, &[(5, 20), (35, 20)]);
        assert!(tinted(&brushed, 20, 20), "{:08x}", brushed.pixel(20, 20));
        let mut boxed = picture();
        Tool::Rectangle
            .shape(&mut boxed, (5, 5), (30, 30), half)
            .unwrap();
        assert!(tinted(&boxed, 20, 20), "{:08x}", boxed.pixel(20, 20));
        let mut shaped = picture();
        Tool::polygon(
            &mut shaped,
            &[(5, 5), (35, 5), (20, 35)],
            half,
            false,
            false,
        )
        .unwrap();
        assert!(tinted(&shaped, 20, 15), "{:08x}", shaped.pixel(20, 15));
        // A glow's middle is its whole colour, so the share is all it lays.
        let mut glowing = picture();
        Tool::Glow
            .shape(&mut glowing, (0, 0), (39, 39), half)
            .unwrap();
        assert!(tinted(&glowing, 19, 19), "{:08x}", glowing.pixel(19, 19));
        let mut filled = picture();
        Tool::Fill.click(&mut filled, (20, 20), half).unwrap();
        assert!(tinted(&filled, 20, 20), "{:08x}", filled.pixel(20, 20));
        // All of it, by default, and every share offered is one a window can
        // mark as the one in use.
        assert_eq!(settings().ink(), RED);
        assert!(OPACITIES.contains(&Settings::default().opacity));
        assert_eq!(with_opacity(RED, 10) >> 24, 25);
        assert_eq!(with_opacity(0x80ff_0000, 50) >> 24, 64);
    }

    #[test]
    fn a_selection_tool_leaves_the_picture_exactly_as_it_was() {
        let mut image = picture();
        let before = image.clone();
        Tool::Select
            .shape(&mut image, (2, 2), (30, 30), settings())
            .unwrap();
        assert_eq!(image, before);
    }

    #[test]
    fn a_tolerance_is_offered_as_a_share_of_the_whole_range() {
        assert_eq!(tolerance_percent(0), 0);
        assert_eq!(tolerance_percent(255), 100);
        assert_eq!(tolerance_percent(128), 50);
        let offered: Vec<u32> = TOLERANCES.iter().map(|it| tolerance_percent(*it)).collect();
        assert_eq!(offered, vec![0, 5, 13, 25, 50]);
        // What a new window starts on is one of the ones it offers, so the
        // window can mark the one in use.
        assert!(TOLERANCES.contains(&Settings::default().tolerance));
        assert!(SIZES.contains(&Settings::default().size));
    }

    #[test]
    fn a_drag_keeps_the_picture_it_started_on_for_one_undo() {
        let mut image = picture();
        let before = image.clone();
        let mut stroke =
            Stroke::begin(&mut image, None, (10, 10), Tool::Brush, settings()).unwrap();
        stroke.moved_to(&mut image, (20, 14)).unwrap();
        stroke.moved_to(&mut image, (30, 10)).unwrap();
        stroke.end(&mut image).unwrap();
        assert_ne!(image, before, "the drag drew nothing");
        assert_eq!(
            stroke.into_base(),
            before,
            "one undo would not take it back"
        );
    }

    fn same_mask(one: &Coverage, other: &Coverage, clip: Rect, case: &str) {
        for y in clip.y..clip.bottom() {
            for x in clip.x..clip.right() {
                assert_eq!(one.at(x, y), other.at(x, y), "{case} at {x},{y}");
            }
        }
        let mut laid = picture();
        laid.cover(one, 0x80ff_0000, Paint::Over).unwrap();
        let mut whole = picture();
        whole.cover(other, 0x80ff_0000, Paint::Over).unwrap();
        assert_eq!(laid, whole, "{case}");
    }

    #[test]
    fn only_dashes_and_dots_near_the_picture_are_laid_each_where_the_whole_line_puts_it() {
        let clip = picture().bounds();
        let lines: [&[(f64, f64)]; 6] = [
            &[(5.5, 5.5), (4096.5, 4096.5)],
            &[(-3000.5, 20.5), (3000.5, 21.5)],
            &[(-3000.5, -3000.5), (-2000.5, 4000.5)],
            &[(-80.5, -80.5), (-60.5, -50.5), (20.5, 20.5), (90.5, 20.5)],
            &[(-500.5, 10.5), (20.5, 10.5), (20.5, 900.5), (-500.5, 900.5)],
            &[(20.5, 20.5)],
        ];
        for (line, points) in lines.iter().enumerate() {
            for dashes in [Dashes::Solid, Dashes::Dashed, Dashes::Dotted] {
                for width in [1.0, 2.0, 4.0, 16.0] {
                    for feather in [0.0, 1.0, width / 2.0, width] {
                        for closed in [false, true] {
                            let streamed =
                                laid(points, closed, width, feather, dashes, clip).unwrap();
                            let whole = Coverage::of_paths(
                                &dashed(points, closed, width, dashes),
                                width / 2.0,
                                feather,
                                clip,
                            )
                            .unwrap();
                            let case = format!(
                                "line {line}, {dashes:?}, width {width}, feather {feather}, \
                                 closed {closed}"
                            );
                            same_mask(&streamed, &whole, clip, &case);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_broken_line_dragged_far_past_the_picture_makes_only_the_pieces_that_reach_it() {
        let far = [(5.5, 5.5), (1_000_000.5, 1_000_000.5)];
        for dashes in [Dashes::Dotted, Dashes::Dashed] {
            let all = dashed(&far, false, 1.0, dashes).len();
            let before = made::PIECES.with(std::cell::Cell::get);
            let mask = laid(&far, false, 1.0, 0.0, dashes, picture().bounds()).unwrap();
            let made = made::PIECES.with(std::cell::Cell::get) - before;
            assert!(all > 100_000, "{dashes:?}: {all}");
            // The part of the line on the picture and a few pixels round it
            // is under sixty pixels long.
            assert!(made < 40, "{dashes:?}: {made} of {all} pieces were made");
            assert!(mask.at(5, 5) > 0, "{dashes:?}");
        }
        let gone = [(-5000.5, 5.5), (-4000.5, 9000.5)];
        let before = made::PIECES.with(std::cell::Cell::get);
        let mask = laid(&gone, true, 1.0, 0.0, Dashes::Dotted, picture().bounds()).unwrap();
        assert_eq!(made::PIECES.with(std::cell::Cell::get), before);
        assert!(mask.area().is_empty());
    }

    #[test]
    fn a_spray_dragged_far_past_the_picture_makes_only_dots_that_can_land_and_each_where_it_would()
    {
        let settings = Settings {
            size: 8,
            spray_amount: LOTS,
            ..settings()
        };
        let clip = picture().bounds();
        // Big enough that no dot of the drag falls outside it, so nothing
        // is ever skipped there: every dot is made, as it always was.
        let room = Rect::new(-700, -700, 1400, 1400);
        let path = [
            (20, 20),
            (600, 20),
            (600, 600),
            // A whole turn adds 4,800 pixels of wholly invisible travel
            // inside the same reference mask.
            (-600, 600),
            (-600, -600),
            (600, -600),
            (600, 600),
            (-600, 30),
            (25, 25),
            (30, 500),
            (39, 39),
            (10, 10),
        ];
        let mut skipping = Spray::new(path[0], settings);
        let mut every = Spray::new(path[0], settings);
        let mut seen = Coverage::over(clip).unwrap();
        let mut all = Coverage::over(room).unwrap();
        skipping.burst(&mut seen).unwrap();
        every.burst(&mut all).unwrap();
        let (mut made_skipping, mut made_every) = (0, 0);
        for at in &path[1..] {
            let before = made::DOTS.with(std::cell::Cell::get);
            skipping.along(&mut seen, centre(*at)).unwrap();
            let between = made::DOTS.with(std::cell::Cell::get);
            every.along(&mut all, centre(*at)).unwrap();
            made_skipping += between - before;
            made_every += made::DOTS.with(std::cell::Cell::get) - between;
            assert_eq!(
                (skipping.along, skipping.laid, skipping.walked.to_bits()),
                (every.along, every.laid, every.walked.to_bits()),
                "after {at:?}"
            );
        }
        same_mask(&seen, &all, clip, "spray");
        assert!(made_every > 2_000, "{made_every}");
        assert!(
            made_skipping * 5 < made_every,
            "{made_skipping} of {made_every} dots were made"
        );
    }

    #[test]
    fn a_stroke_refused_its_memory_draws_nothing_or_stops_as_its_last_step_left_it() {
        use crate::image::{refusal, Storage};
        for tool in [Tool::Brush, Tool::Spray] {
            for storage in [Storage::Mask, Storage::Pixels] {
                let mut image = picture();
                let before = image.clone();
                refusal::refuse(storage, 0);
                assert!(Stroke::begin(&mut image, None, (10, 10), tool, settings()).is_err());
                assert!(!refusal::pending(), "{tool:?} never asked for {storage:?}");
                assert_eq!(image, before);
                assert_eq!(image.storage_identity(), before.storage_identity());
            }
        }
        let refused_step = |tool: Tool, storage: Storage| {
            let mut image = picture();
            // These short steps must lay spray dots: the sparse setting
            // travels farther than the whole path between dots, so it would
            // need no pixels to draw on and could not be refused them.
            let settings = Settings {
                spray_amount: LOTS,
                ..settings()
            };
            let mut stroke = Stroke::begin(&mut image, None, (10, 10), tool, settings).unwrap();
            stroke.moved_to(&mut image, (20, 14)).unwrap();
            stroke.moved_to(&mut image, (25, 12)).unwrap();
            // Held as the history or a recovery copy would hold it.
            let drawn = image.clone();
            refusal::refuse(storage, 0);
            assert!(stroke.moved_to(&mut image, (30, 20)).is_err());
            assert!(!refusal::pending(), "{tool:?} never asked for {storage:?}");
            assert_eq!(image, drawn, "{tool:?}, {storage:?}");
            assert_ne!(image, picture(), "{tool:?}, {storage:?}");
            assert_eq!(stroke.into_base(), picture(), "{tool:?}, {storage:?}");
        };
        refused_step(Tool::Brush, Storage::Mask);
        refused_step(Tool::Brush, Storage::Pixels);
        refused_step(Tool::Spray, Storage::Pixels);
    }

    #[test]
    fn a_shape_refused_its_memory_leaves_the_picture_as_it_was() {
        use crate::image::{refusal, Storage};
        for tool in [
            Tool::Line,
            Tool::Rectangle,
            Tool::Ellipse,
            Tool::Star,
            Tool::Glow,
        ] {
            let mut image = picture();
            // Held as the drag's own picture before it is, so drawing needs a
            // copy.
            let before = image.clone();
            refusal::refuse(Storage::Pixels, 0);
            assert!(tool
                .shape(&mut image, (5, 5), (30, 30), settings())
                .is_err());
            assert!(!refusal::pending(), "{tool:?}");
            assert_eq!(image, before, "{tool:?}");
        }
        let mut image = picture();
        refusal::refuse(Storage::Mask, 0);
        assert!(Tool::Line
            .shape(&mut image, (5, 5), (30, 30), settings())
            .is_err());
        assert_eq!(image, picture());
        // Held as the history would hold it, so drawing needs a copy.
        let _held = image.clone();
        let corners = [(5, 5), (30, 8), (20, 30)];
        refusal::refuse(Storage::Pixels, 0);
        assert!(Tool::polygon(&mut image, &corners, settings(), false, true).is_err());
        assert_eq!(image, picture());
        refusal::refuse(Storage::Pixels, 0);
        assert!(Tool::Fill.click(&mut image, (1, 1), settings()).is_err());
        assert_eq!(image, picture());
    }
}

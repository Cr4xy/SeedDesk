//! Chart data series (Line, Bars, Steps, Marks): non-finite points create gaps rather than zero
//! crossings, Bars/Steps keep a minimum height when above the floor, and regions/inspect report
//! drawn hit boxes for Point at....

use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::widget::{Hierarchy, WidgetRegion, WidgetSource};
use crate::widget_source;

use super::{stroke, Chart};

pub const DRAW: WidgetSource = widget_source!(Draw);

/// The role a **Point at...** answer gives a series, and one of its values.
pub const ROLE: &str = "series";
pub const POINT_ROLE: &str = "data-point";

/// How far either side of a drawn line, in logical pixels, a point still
/// counts as on it.
pub const REACH: f64 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Look {
    /// A line `width` logical pixels thick through every unbroken run of
    /// points, with a dot `dots` logical pixels across at each point when
    /// that is more than nothing.
    Line { width: f64, dots: f64 },
    /// Bars width bottom-axis units wide, at least least logical px tall when above floor, with
    /// optional top cap (colour, thickness) and optional mirroring about the plot middle.
    Bars {
        width: f64,
        cap: Option<(u32, i32)>,
        least: i32,
        mirrored: bool,
    },
    /// Stepped trace `thickness` logical pixels thick (width in bottom-axis units, at least least px
    /// off floor when > floor); adjacent zero values stay on the floor undrawn.
    Steps {
        width: f64,
        thickness: i32,
        least: i32,
    },
    /// A level mark `thickness` logical pixels thick at each value's height,
    /// `width` of the bottom axis's units wide, at least `least` pixels off
    /// the floor while its value is above it.
    Marks {
        width: f64,
        thickness: i32,
        least: i32,
    },
}

impl Look {
    #[must_use]
    pub const fn line(width: f64) -> Self {
        Self::Line { width, dots: 0.0 }
    }

    #[must_use]
    pub const fn bars(width: f64) -> Self {
        Self::Bars {
            width,
            cap: None,
            least: 1,
            mirrored: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Series<'a> {
    pub name: &'a str,
    pub colour: u32,
    pub look: Look,
    /// Its value pairs, left to right. One whose value is not a number is a
    /// gap.
    pub points: &'a [(f64, f64)],
}

impl<'a> Series<'a> {
    #[must_use]
    pub const fn new(name: &'a str, colour: u32, look: Look, points: &'a [(f64, f64)]) -> Self {
        Self {
            name,
            colour,
            look,
            points,
        }
    }

    /// The value it holds at `x`, when one of its points stands exactly
    /// there.
    #[must_use]
    pub fn at(&self, x: f64) -> Option<f64> {
        self.points
            .iter()
            .find(|(at, value)| *at == x && value.is_finite())
            .map(|(_, value)| *value)
    }

    pub fn runs(&self) -> impl Iterator<Item = &'a [(f64, f64)]> {
        self.points
            .split(|(x, y)| !(x.is_finite() && y.is_finite()))
            .filter(|run| !run.is_empty())
    }
}

/// How tall a bar for `value` stands in a plot `height` pixels tall: its
/// share of the axis up the side, at least `least` while it is above the
/// floor, and never taller than the plot.
#[must_use]
pub fn bar_height(chart: &Chart, value: f64, height: i32, least: i32) -> i32 {
    if !value.is_finite() || height <= 0 {
        return 0;
    }
    let share = chart.y.span.share(value);
    if share <= 0.0 {
        return 0;
    }
    let tall = (share.min(1.0) * f64::from(height)).round() as i32;
    tall.max(least).clamp(0, height)
}

/// The columns a series of bars, steps or marks stands in, left to right: the
/// whole pixels from each point to the next step along, at least one wide.
fn columns<'b>(
    chart: &'b Chart,
    points: &'b [(f64, f64)],
    width: f64,
) -> impl Iterator<Item = (Rect, f64)> + 'b {
    let plot = chart.plot;
    points
        .iter()
        .filter(|(x, _)| x.is_finite())
        .map(move |(x, y)| {
            let left = chart.x.place(*x).round() as i32;
            let right = (chart.x.place(x + width).round() as i32).max(left + 1);
            (Rect::new(left, plot.y, right - left, plot.height), *y)
        })
}

/// Draw `series` on `chart`. [`Chart::paint_series`] clips it to the plot.
pub fn paint(chart: &Chart, canvas: &mut Canvas, series: &Series<'_>) {
    let plot = chart.plot;
    if plot.is_empty() {
        return;
    }
    match series.look {
        Look::Line { width, dots } => {
            for run in series.runs() {
                let placed: Vec<(f64, f64)> =
                    run.iter().map(|(x, y)| chart.place(*x, *y)).collect();
                stroke::polyline(canvas, &placed, width, series.colour, 1.0);
                if dots > 0.0 {
                    for point in &placed {
                        canvas.dot(*point, dots, series.colour);
                    }
                }
            }
        }
        Look::Bars {
            width,
            cap,
            least,
            mirrored,
        } => {
            for (column, value) in columns(chart, series.points, width) {
                for bar in bar_boxes(chart, column, value, least, mirrored) {
                    canvas.fill(bar, series.colour);
                    if let Some((lit, thickness)) = cap {
                        canvas.fill(
                            Rect::new(bar.x, bar.y, bar.width, thickness.min(bar.height)),
                            lit,
                        );
                    }
                }
            }
        }
        Look::Steps {
            width,
            thickness,
            least,
        } => {
            for piece in step_boxes(chart, series.points, width, thickness, least) {
                canvas.fill(piece, series.colour);
            }
        }
        Look::Marks {
            width,
            thickness,
            least,
        } => {
            for (column, value) in columns(chart, series.points, width) {
                let height = bar_height(chart, value, plot.height, least);
                if height > 0 {
                    canvas.fill(mark_box(plot, column, height, thickness), series.colour);
                }
            }
        }
    }
}

fn bar_boxes(chart: &Chart, column: Rect, value: f64, least: i32, mirrored: bool) -> Vec<Rect> {
    let plot = chart.plot;
    if mirrored {
        let half = plot.height / 2;
        let height = bar_height(chart, value, half, least);
        if height <= 0 {
            return Vec::new();
        }
        let middle = plot.y + plot.height / 2;
        return vec![Rect::new(
            column.x,
            middle - height,
            column.width,
            height * 2,
        )];
    }
    let height = bar_height(chart, value, plot.height, least);
    if height <= 0 {
        return Vec::new();
    }
    vec![Rect::new(
        column.x,
        plot.bottom() - height,
        column.width,
        height,
    )]
}

fn mark_box(plot: Rect, column: Rect, height: i32, thickness: i32) -> Rect {
    Rect::new(
        column.x,
        (plot.bottom() - height).max(plot.y),
        column.width,
        thickness.min(plot.height).max(1),
    )
}

/// The pieces a stepped trace is drawn as: in each column, a run from its own
/// height to the height of the column after it. A thicker trace grows up and to
/// the right, so its floor stays the plot's.
fn step_boxes(
    chart: &Chart,
    points: &[(f64, f64)],
    width: f64,
    thickness: i32,
    least: i32,
) -> Vec<Rect> {
    let plot = chart.plot;
    let extra = thickness.max(1) - 1;
    let placed: Vec<(Rect, Option<i32>)> = columns(chart, points, width)
        .map(|(column, value)| {
            let height = value.is_finite().then(|| {
                let share = chart.y.span.share(value).clamp(0.0, 1.0);
                (share * f64::from(plot.height)).round() as i32
            });
            (column, height)
        })
        .collect();
    let mut pieces = Vec::new();
    for (index, (column, height)) in placed.iter().enumerate() {
        let Some(current) = *height else {
            continue;
        };
        let after = placed.get(index + 1).and_then(|(_, height)| *height);
        if current == 0 && after.is_none_or(|after| after == 0) {
            continue;
        }
        let y = plot.bottom() - current.max(least);
        let other = after.map_or(y, |after| plot.bottom() - after.max(least));
        let top = y.min(other);
        let tall = (y - other).abs() + 1;
        pieces.push(Rect::new(
            column.x,
            top - extra,
            column.width + extra,
            tall + extra,
        ));
    }
    pieces
}

/// The boxes `series` was drawn through on `chart`, `reach` logical pixels
/// round a line, merged pairwise until there are no more than `most`: what
/// **Point at...** reports a series as.
#[must_use]
pub fn regions(chart: &Chart, series: &Series<'_>, reach: f64, most: usize) -> Vec<Rect> {
    let plot = chart.plot;
    let mut boxes = match series.look {
        Look::Line { width, dots } => {
            let half = (width / 2.0).max(dots) + reach;
            let mut boxes = Vec::new();
            for run in series.runs() {
                let placed: Vec<(f64, f64)> =
                    run.iter().map(|(x, y)| chart.place(*x, *y)).collect();
                if placed.len() == 1 {
                    let (x, y) = placed[0];
                    boxes.push(around(x, y, half));
                }
                for pair in placed.windows(2) {
                    line_columns(pair[0], pair[1], half, &mut boxes);
                }
            }
            boxes
        }
        Look::Bars {
            width,
            least,
            mirrored,
            ..
        } => columns(chart, series.points, width)
            .flat_map(|(column, value)| bar_boxes(chart, column, value, least, mirrored))
            .collect(),
        Look::Steps {
            width,
            thickness,
            least,
        } => step_boxes(chart, series.points, width, thickness, least),
        Look::Marks {
            width,
            thickness,
            least,
        } => columns(chart, series.points, width)
            .filter_map(|(column, value)| {
                let height = bar_height(chart, value, plot.height, least);
                (height > 0).then(|| mark_box(plot, column, height, thickness))
            })
            .collect(),
    };
    boxes = boxes
        .into_iter()
        .map(|piece| piece.intersect(plot))
        .filter(|piece| !piece.is_empty())
        .collect();
    boxes.sort_by_key(|piece| (piece.x, piece.y));
    merged(boxes, most)
}

fn around(x: f64, y: f64, half: f64) -> Rect {
    let left = (x - half).floor() as i32;
    let top = (y - half).floor() as i32;
    let right = (x + half).ceil() as i32;
    let bottom = (y + half).ceil() as i32;
    Rect::new(left, top, (right - left).max(1), (bottom - top).max(1))
}

/// One box for every whole column a segment reaches, its round ends
/// included, from the lowest to the highest it reaches inside that column,
/// `half` pixels round it.
fn line_columns(from: (f64, f64), to: (f64, f64), half: f64, boxes: &mut Vec<Rect>) {
    let (left, right) = if from.0 <= to.0 {
        (from, to)
    } else {
        (to, from)
    };
    // A line ends in a round cap half its width past either end, so the
    // columns it reaches run that far beyond them: an end standing on a whole
    // pixel is still on the line.
    let first = (left.0 - half).floor() as i32;
    let last = (right.0 + half).ceil() as i32;
    if last - first > 100_000 {
        return;
    }
    let across = right.0 - left.0;
    let height_at = |x: f64| {
        if across <= f64::EPSILON {
            left.1
        } else {
            let share = ((x - left.0) / across).clamp(0.0, 1.0);
            share.mul_add(right.1 - left.1, left.1)
        }
    };
    if across <= f64::EPSILON {
        let (top, bottom) = (left.1.min(right.1), left.1.max(right.1));
        let rect = Rect::new(
            (left.0 - half).floor() as i32,
            (top - half).floor() as i32,
            (half * 2.0).ceil().max(1.0) as i32,
            (bottom - top + half * 2.0).ceil().max(1.0) as i32,
        );
        boxes.push(rect);
        return;
    }
    for column in first..last.max(first + 1) {
        let (a, b) = (
            height_at(f64::from(column).max(left.0)),
            height_at(f64::from(column + 1).min(right.0)),
        );
        let (top, bottom) = (a.min(b) - half, a.max(b) + half);
        boxes.push(Rect::new(
            column,
            top.floor() as i32,
            1,
            ((bottom.ceil() - top.floor()) as i32).max(1),
        ));
    }
}

/// `boxes`, neighbours joined pairwise until there are no more than `most`.
/// Each join keeps everything both boxes covered, so nothing drawn falls out
/// of the answer; it only grows coarser.
fn merged(mut boxes: Vec<Rect>, most: usize) -> Vec<Rect> {
    let most = most.max(1);
    while boxes.len() > most {
        boxes = boxes
            .chunks(2)
            .map(|pair| match pair {
                [one, two] => one.union(*two),
                [one] => *one,
                _ => Rect::EMPTY,
            })
            .collect();
    }
    boxes
}

/// The point of `series` nearest `(x, y)` in the window, and how far from it
/// that is in logical pixels.
#[must_use]
pub fn nearest(chart: &Chart, series: &Series<'_>, x: f64, y: f64) -> Option<((f64, f64), f64)> {
    series
        .points
        .iter()
        .filter(|(at, value)| at.is_finite() && value.is_finite())
        .map(|point| {
            let (px, py) = chart.place(point.0, point.1);
            (*point, (px - x).hypot(py - y))
        })
        .min_by(|one, two| one.1.total_cmp(&two.1))
}

/// The value nearest the pointer standing at `x` across the plot — its
/// distance along the bottom only, whatever its height — among every
/// series: what a readout reads.
#[must_use]
pub fn nearest_along(chart: &Chart, series: &[Series<'_>], x: f64) -> Option<f64> {
    series
        .iter()
        .flat_map(|series| series.points.iter())
        .filter(|(at, value)| at.is_finite() && value.is_finite())
        .map(|(at, _)| (*at, (chart.x.place(*at) - x).abs()))
        .min_by(|one, two| one.1.total_cmp(&two.1))
        .map(|(at, _)| at)
}

/// Answers Point at... topmost-first (reverse draw order) for series via sources and DRAW,
/// reporting hit boxes and the nearest value within reach formatted via Chart::describe; returns
/// whether hit.
pub fn inspect(
    chart: &Chart,
    nodes: &mut Hierarchy,
    point: (f64, f64),
    series: &[Series<'_>],
    most: usize,
    sources: &[WidgetSource],
) -> bool {
    inspect_with(chart, nodes, point, series, most, sources, &|x, y| {
        let (along, up) = chart.describe(x, y);
        Some(format!("{up} at {along}"))
    })
}

/// [`inspect`], with the value nearest the point said by `describe` — in the
/// window's own words, its own units — from the value pair it stands at, or
/// left out when `describe` has nothing to say about it.
pub fn inspect_with(
    chart: &Chart,
    nodes: &mut Hierarchy,
    (x, y): (f64, f64),
    series: &[Series<'_>],
    most: usize,
    sources: &[WidgetSource],
    describe: &dyn Fn(f64, f64) -> Option<String>,
) -> bool {
    if !chart.plot.holds(x, y) {
        return false;
    }
    let mut reported: Vec<WidgetSource> = sources.to_vec();
    reported.push(DRAW);
    for one in series.iter().rev() {
        let boxes = regions(chart, one, REACH, most);
        if !boxes.iter().any(|piece| piece.holds(x, y)) {
            continue;
        }
        nodes.push(
            one.name,
            ROLE,
            false,
            WidgetRegion::logical_spans(boxes),
            &reported,
        );
        let reach = match one.look {
            Look::Line { width, dots } => (width / 2.0).max(dots) + REACH * 2.0,
            _ => REACH * 2.0,
        };
        if let Some(((at, value), distance)) = nearest(chart, one, x, y) {
            if distance <= reach {
                let (px, py) = chart.place(at, value);
                let point = around(px, py, reach).intersect(chart.plot);
                if point.holds(x, y) {
                    if let Some(label) = describe(at, value) {
                        nodes.push_rect(label, POINT_ROLE, false, point, &reported);
                    }
                }
            }
        }
        return true;
    }
    false
}

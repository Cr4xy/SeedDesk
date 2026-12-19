//! Projects precomputed Spatial curves per frame without recomputing geometry, decimating segments
//! under SEGMENT px (MOVING while dragging) to bound frame cost by screen length and shading by
//! depth.

use seeddesk_app_drawing::text::Align;
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;

use crate::analysis::Spatial;
use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::orbit::{Orbit, Seen};
use crate::text::Text;
use crate::theme;

pub const DRAW: WidgetSource = widget_source!(Draw);

pub const HINT: &str =
    "drag to turn \u{b7} right-drag to move \u{b7} wheel to zoom \u{b7} ctrl+9 to fit";

/// How thick a curve through space is drawn, in logical pixels.
const CURVE_WIDTH: f64 = 1.4;

/// How far apart on the screen, in logical pixels, two points of a curve
/// may be and still be drawn as one stroke with the ones around them.
const SEGMENT: f64 = 1.5;

/// The same, while what is drawn moves under the pointer.
const MOVING: f64 = 3.0;

/// How strong the furthest part of a curve is drawn, against the nearest.
const FURTHEST: f64 = 0.4;

/// How large the dot is that stands where a curve has got to at the time
/// the slider shows.
const HEAD: f64 = 3.5;

/// GPU vertex-buffer stretches packed at STRETCH_BYTES stride: pairs of neighbouring points
/// relative to centre, end time, and colour.
#[derive(Debug)]
pub struct Curves {
    pub bytes: Vec<u8>,
    pub count: u32,
    pub centre: [f64; 3],
}

/// How many bytes one stretch takes: two points of three single-precision
/// coordinates, a time, and four channels of colour.
pub const STRETCH_BYTES: u64 = 32;

/// What the card draws a curve through space from, worked out once with
/// its line ([`crate::shader::program`]).
pub fn program(spatial: &Spatial) -> crate::shader::Program {
    let centre: [f64; 3] = std::array::from_fn(|axis| {
        let middle = (spatial.low[axis] + spatial.high[axis]) / 2.0;
        if middle.is_finite() {
            middle
        } else {
            0.0
        }
    });
    let count = spatial.curves.len();
    let mut bytes = Vec::new();
    let mut stretches = 0_u32;
    for (index, curve) in spatial.curves.iter().enumerate() {
        let [blue, green, red, _] = colour(index, count).to_le_bytes();
        for (pair, time) in curve.points.windows(2).zip(curve.times.iter().skip(1)) {
            crate::work::checkpoint();
            if !pair.iter().flatten().all(|value| value.is_finite()) {
                continue;
            }
            for point in pair {
                for (value, middle) in point.iter().zip(&centre) {
                    // Single precision is what the card draws with.
                    #[allow(clippy::cast_possible_truncation)]
                    let relative = (value - middle) as f32;
                    bytes.extend_from_slice(&relative.to_le_bytes());
                }
            }
            #[allow(clippy::cast_possible_truncation)]
            let time = *time as f32;
            bytes.extend_from_slice(&time.to_le_bytes());
            bytes.extend_from_slice(&[red, green, blue, 255]);
            stretches += 1;
        }
    }
    crate::shader::Program {
        source: include_str!("space.wgsl").to_owned(),
        approximate: false,
        cost: 1,
        single: false,
        smoothed: false,
        curves: Some(std::sync::Arc::new(Curves {
            bytes,
            count: stretches,
            centre,
        })),
    }
}

/// How thick a curve through space is, in logical pixels: the card draws it
/// as thick as the processor does.
pub const WIDTH: f64 = CURVE_WIDTH;

/// How near and how far the box `spatial` fits in stands from `orbit`
/// looking into `plot`, which the strength of every stroke is measured
/// against, and how strong the furthest is drawn.
pub fn depths(spatial: &Spatial, orbit: &Orbit, plot: Rect) -> (f64, f64, f64) {
    let projector = orbit.projector(plot);
    let (nearest, furthest) = if spatial
        .low
        .iter()
        .chain(&spatial.high)
        .all(|value| value.is_finite())
    {
        corners(spatial.low, spatial.high)
            .iter()
            .filter_map(|corner| projector.project(*corner))
            .fold((f64::INFINITY, 0.0_f64), |(near, far), seen| {
                (near.min(seen.depth), far.max(seen.depth))
            })
    } else {
        (orbit.distance, orbit.distance)
    };
    (nearest, furthest, FURTHEST)
}

/// How far from the pointer, in logical pixels, a part of a curve may be
/// and still be what the camera turns about and comes closer to.
const PICKED: f64 = 12.0;

/// The point of a curve of `spatial` drawn nearest `at` in `plot` as `orbit`
/// sees it, as far as the curve had got by `reach`, when one is within
/// [`PICKED`]; among those almost as near, the one in front.
pub fn under(
    spatial: &Spatial,
    orbit: &Orbit,
    plot: Rect,
    at: (f64, f64),
    reach: f64,
) -> Option<[f64; 3]> {
    let projector = orbit.projector(plot);
    let mut best: Option<(f64, f64, [f64; 3])> = None;
    for curve in &spatial.curves {
        for (point, time) in curve.points.iter().zip(&curve.times) {
            if *time > reach {
                break;
            }
            let Some(seen) = projector.project(*point) else {
                continue;
            };
            let apart = (seen.x - at.0).hypot(seen.y - at.1);
            if apart > PICKED {
                continue;
            }
            let better = best.is_none_or(|(near, depth, _)| {
                apart + 2.0 < near || (apart < near + 2.0 && seen.depth < depth)
            });
            if better {
                best = Some((apart, seen.depth, *point));
            }
        }
    }
    best.map(|(_, _, point)| point)
}

fn colour(index: usize, count: usize) -> u32 {
    if count == 1 {
        theme::CURVE
    } else {
        crate::plot::member_colour(index, count)
    }
}

/// The eight corners of the box from `low` to `high`, corner `k` taking the
/// high end along every axis whose bit is set in `k`.
fn corners(low: [f64; 3], high: [f64; 3]) -> [[f64; 3]; 8] {
    std::array::from_fn(|corner| {
        [0, 1, 2].map(|axis| {
            if corner & (1 << axis) == 0 {
                low[axis]
            } else {
                high[axis]
            }
        })
    })
}

/// Draw the curves of `spatial` into `plot` as `orbit` sees them, as far as
/// they had got by time `reach`, in longer strokes while it is `moving` —
/// or, while the card draws them under the window, only the box round them.
pub fn draw(
    canvas: &mut Canvas,
    text: &Text,
    spatial: &Spatial,
    orbit: &Orbit,
    plot: Rect,
    (reach, moving, on_card): (f64, bool, bool),
) {
    let segment = if moving { MOVING } else { SEGMENT };
    let projector = orbit.projector(plot);
    let style = theme::plot_chart();
    let boxed = spatial
        .low
        .iter()
        .chain(&spatial.high)
        .all(|value| value.is_finite());
    let (nearest, furthest, _) = depths(spatial, orbit, plot);
    let strength = |depth: f64| {
        if furthest > nearest {
            let share = ((depth - nearest) / (furthest - nearest)).clamp(0.0, 1.0);
            1.0 - share * (1.0 - FURTHEST)
        } else {
            1.0
        }
    };
    canvas.clipped(plot, |canvas| {
        if boxed {
            let seen = corners(spatial.low, spatial.high).map(|corner| orbit.project(plot, corner));
            for from in 0..8_usize {
                for axis in 0..3 {
                    let to = from | (1 << axis);
                    if to == from {
                        continue;
                    }
                    if let (Some(a), Some(b)) = (seen[from], seen[to]) {
                        canvas.line((a.x, a.y), (b.x, b.y), 1.0, theme::role_grid());
                    }
                }
            }
            // The three edges from the lowest corner are the axes, named at
            // their far ends.
            for (axis, name) in ["x", "y", "z"].into_iter().enumerate() {
                if let Some(end) = seen[1 << axis] {
                    let size = style.label_size;
                    let width = text.measure(name, size) + 4;
                    let height = text.line_height(size);
                    text.draw_in(
                        canvas,
                        Rect::new(
                            end.x as i32 - width / 2,
                            end.y as i32 - height - 2,
                            width,
                            height,
                        ),
                        Align::Centre,
                        name,
                        size,
                        style.label,
                    );
                }
            }
        }
        if on_card {
            return;
        }
        let count = spatial.curves.len();
        for (index, curve) in spatial.curves.iter().enumerate() {
            let colour = colour(index, count);
            let mut from: Option<Seen> = None;
            let mut head: Option<Seen> = None;
            for (point, time) in curve.points.iter().zip(&curve.times) {
                crate::work::checkpoint();
                if *time > reach {
                    break;
                }
                let Some(seen) = point
                    .iter()
                    .all(|value| value.is_finite())
                    .then(|| projector.project(*point))
                    .flatten()
                else {
                    from = None;
                    continue;
                };
                head = Some(seen);
                match from {
                    None => from = Some(seen),
                    Some(start) => {
                        if (seen.x - start.x).hypot(seen.y - start.y) < segment {
                            continue;
                        }
                        canvas.line_faded(
                            (start.x, start.y),
                            (seen.x, seen.y),
                            CURVE_WIDTH,
                            colour,
                            strength((start.depth + seen.depth) / 2.0),
                        );
                        from = Some(seen);
                    }
                }
            }
            if let (Some(start), Some(end)) = (from, head) {
                if start != end {
                    canvas.line_faded(
                        (start.x, start.y),
                        (end.x, end.y),
                        CURVE_WIDTH,
                        colour,
                        strength((start.depth + end.depth) / 2.0),
                    );
                }
            }
            let finished = curve.times.last().is_none_or(|last| *last <= reach);
            if let (false, Some(end)) = (finished, head) {
                canvas.dot((end.x, end.y), HEAD + 1.0, theme::role_plot_background());
                canvas.dot((end.x, end.y), HEAD, colour);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::SpaceCurve;

    fn spatial() -> Spatial {
        let points: Vec<[f64; 3]> = (0..=200)
            .map(|step| {
                let t = f64::from(step) / 20.0;
                [t.cos(), t.sin(), t / 10.0]
            })
            .collect();
        let times = (0..=200).map(|step| f64::from(step) / 20.0).collect();
        Spatial {
            curves: vec![SpaceCurve { points, times }],
            low: [-1.0, -1.0, 0.0],
            high: [1.0, 1.0, 1.0],
        }
    }

    fn painted(reach: f64, orbit: &Orbit) -> Vec<u8> {
        let mut pixels = vec![0_u8; 200 * 160 * 4];
        let mut canvas = Canvas::new(&mut pixels, 200, 160, 1);
        canvas.clear(theme::role_plot_background());
        let text = Text::new().unwrap();
        draw(
            &mut canvas,
            &text,
            &spatial(),
            orbit,
            Rect::new(0, 0, 200, 160),
            (reach, false, false),
        );
        pixels
    }

    fn inked(pixels: &[u8]) -> usize {
        let background = theme::role_plot_background().to_le_bytes();
        pixels
            .chunks(4)
            .filter(|pixel| pixel[..3] != background[..3])
            .count()
    }

    #[test]
    fn a_curve_drawn_to_an_earlier_time_is_shorter() {
        let orbit = Orbit::fitted([-1.0, -1.0, 0.0], [1.0, 1.0, 1.0]);
        let whole = inked(&painted(10.0, &orbit));
        let half = inked(&painted(5.0, &orbit));
        assert!(half > 0 && half < whole, "{half} of {whole}");
    }

    #[test]
    fn turning_the_camera_draws_the_curve_from_another_side() {
        let mut orbit = Orbit::fitted([-1.0, -1.0, 0.0], [1.0, 1.0, 1.0]);
        let before = painted(10.0, &orbit);
        orbit.turn((0.0, 120.0));
        let after = painted(10.0, &orbit);
        assert_ne!(before, after);
    }
}

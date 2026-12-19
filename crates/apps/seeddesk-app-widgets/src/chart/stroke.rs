//! Strokes polylines via one max-coverage buffer-resolution mask so faded corners have no
//! double-blended knots/seams and hairlines stay crisp at 2x HiDPI. Measuring each segment over its
//! own box avoids the full-box per-segment work that once took 11 ms/frame on a 24-point curve.

use crate::canvas::Canvas;
use crate::geom::{distance_to_segment, edge_coverage, Rect};

/// The most buffer pixels one run's mask may cover. A run that would need more
/// is one no window means to draw, and refusing it keeps a nonsense size from
/// turning into a frame nobody sees the end of.
const MOST_PIXELS: usize = 16_000_000;

/// Draw a line through every point of `points`, in logical pixels, `width`
/// logical pixels thick with round ends, laid `alpha` of the way over what is
/// under it, as one shape.
pub fn polyline(canvas: &mut Canvas, points: &[(f64, f64)], width: f64, colour: u32, alpha: f64) {
    let mut strokes = Strokes::new(width);
    match points {
        [] => return,
        [only] => strokes.segment(*only, *only),
        _ => {
            for pair in points.windows(2) {
                strokes.segment(pair[0], pair[1]);
            }
        }
    }
    strokes.draw(canvas, colour, alpha);
}

/// Segments gathered to be laid down together as one shape: a curve a window
/// samples for itself and strokes a piece at a time, which still meets
/// itself without a seam wherever two of its pieces do.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Strokes {
    width: f64,
    /// Each piece, in logical pixels. A piece whose two ends are one point is
    /// a dot as wide as the line.
    pieces: Vec<((f64, f64), (f64, f64))>,
}

impl Strokes {
    #[must_use]
    pub const fn new(width: f64) -> Self {
        Self {
            width,
            pieces: Vec::new(),
        }
    }

    pub fn segment(&mut self, from: (f64, f64), to: (f64, f64)) {
        if from.0.is_finite() && from.1.is_finite() && to.0.is_finite() && to.1.is_finite() {
            self.pieces.push((from, to));
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    pub fn draw(&self, canvas: &mut Canvas, colour: u32, alpha: f64) {
        if self.pieces.is_empty() || alpha <= 0.0 {
            return;
        }
        let scale = f64::from(canvas.scale());
        let device: Vec<((f64, f64), (f64, f64))> = self
            .pieces
            .iter()
            .map(|(from, to)| {
                (
                    (from.0 * scale, from.1 * scale),
                    (to.0 * scale, to.1 * scale),
                )
            })
            .collect();
        let radius = (self.width * scale / 2.0).max(0.35);
        let first = device[0].0;
        let (mut left, mut top, mut right, mut bottom) = (first.0, first.1, first.0, first.1);
        for (from, to) in &device {
            left = left.min(from.0).min(to.0);
            top = top.min(from.1).min(to.1);
            right = right.max(from.0).max(to.0);
            bottom = bottom.max(from.1).max(to.1);
        }
        let Some(mut mask) = Mask::new(
            bounds(left, top, right, bottom, radius).intersect(canvas.reach()),
            alpha,
        ) else {
            return;
        };
        for (from, to) in device {
            let piece = bounds(
                from.0.min(to.0),
                from.1.min(to.1),
                from.0.max(to.0),
                from.1.max(to.1),
                radius,
            );
            mask.measure(piece, |x, y| distance_to_segment((x, y), from, to) - radius);
        }
        mask.stamp(canvas, colour);
    }
}

struct Mask {
    area: Rect,
    stride: usize,
    alpha: f64,
    coverage: Vec<u8>,
}

impl Mask {
    fn new(area: Rect, alpha: f64) -> Option<Self> {
        if area.is_empty() || alpha <= 0.0 {
            return None;
        }
        let width = usize::try_from(area.width).ok()?;
        let height = usize::try_from(area.height).ok()?;
        let pixels = width.checked_mul(height)?;
        if pixels > MOST_PIXELS {
            return None;
        }
        Some(Self {
            area,
            stride: width,
            alpha: alpha.min(1.0),
            coverage: vec![0_u8; pixels],
        })
    }

    /// Measure one piece of the shape over the box it can reach, and keep
    /// whichever of it and what is already there covers more. `distance`
    /// answers in buffer pixels, negative inside the piece.
    fn measure(&mut self, piece: Rect, distance: impl Fn(f64, f64) -> f64) {
        let piece = piece.intersect(self.area);
        if piece.is_empty() {
            return;
        }
        #[cfg(test)]
        tests::asked(piece);
        let (Ok(down), Ok(across)) = (
            usize::try_from(piece.y - self.area.y),
            usize::try_from(piece.x - self.area.x),
        ) else {
            return;
        };
        for (row, top) in (piece.y..piece.bottom()).enumerate() {
            let y = f64::from(top) + 0.5;
            let offset = (down + row) * self.stride + across;
            for (column, left) in (piece.x..piece.right()).enumerate() {
                let x = f64::from(left) + 0.5;
                let coverage = edge_coverage(distance(x, y)) * self.alpha;
                let byte = (coverage * 255.0).round().clamp(0.0, 255.0) as u8;
                let cell = &mut self.coverage[offset + column];
                *cell = (*cell).max(byte);
            }
        }
    }

    fn stamp(&self, canvas: &mut Canvas, colour: u32) {
        canvas.stamp(
            self.area.x,
            self.area.y,
            self.area.width,
            &self.coverage,
            colour,
        );
    }
}

/// The box a shape between these buffer-pixel corners needs, with room for
/// how thick it is drawn and for the pixel its edge fades across.
fn bounds(left: f64, top: f64, right: f64, bottom: f64, radius: f64) -> Rect {
    let margin = radius + 1.0;
    let down = |value: f64| value.floor().clamp(-1.0e7, 1.0e7) as i32;
    let up = |value: f64| value.ceil().clamp(-1.0e7, 1.0e7) as i32;
    let x = down(left - margin);
    let y = down(top - margin);
    Rect::new(x, y, up(right + margin) - x, up(bottom + margin) - y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    // How many pixels this thread has measured a shape at. Only a test
    // counts: a count is the same answer on a loaded machine as on an idle
    // one, which a stopwatch is not.
    thread_local! {
        static ASKED: Cell<u64> = const { Cell::new(0) };
    }

    pub(super) fn asked(piece: Rect) {
        ASKED.with(|asked| {
            let pixels =
                u64::from(piece.width.unsigned_abs()) * u64::from(piece.height.unsigned_abs());
            asked.set(asked.get() + pixels);
        });
    }

    fn asked_about(draw: impl FnOnce()) -> u64 {
        ASKED.with(|asked| asked.set(0));
        draw();
        ASKED.with(Cell::get)
    }

    const GROUND: u32 = 0xff10_1318;
    const INK: u32 = 0xff5b_9cf0;

    fn painted(size: i32, scale: i32, draw: impl FnOnce(&mut Canvas)) -> Vec<u32> {
        let pixels = (size * scale * size * scale) as usize;
        let mut bytes = vec![0_u8; pixels * 4];
        let mut canvas = Canvas::new(&mut bytes, size * scale, size * scale, scale);
        canvas.clear(GROUND);
        draw(&mut canvas);
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect()
    }

    fn inked(pixels: &[u32]) -> usize {
        pixels.iter().filter(|colour| **colour != GROUND).count()
    }

    #[test]
    fn a_run_joins_its_corners_instead_of_piling_them_up() {
        let pixels = painted(40, 1, |canvas| {
            polyline(
                canvas,
                &[(6.0, 34.0), (20.0, 20.0), (34.0, 6.0)],
                2.0,
                INK,
                1.0,
            );
        });
        for step in 0..14 {
            let (x, y) = (7 + step * 2, 33 - step * 2);
            assert_ne!(pixels[(y * 40 + x) as usize], GROUND, "a hole at {x},{y}");
        }
        // A faded run lays the corner down once: the join is no darker than
        // the middle of a segment.
        let faded = painted(40, 1, |canvas| {
            polyline(
                canvas,
                &[(4.0, 20.0), (20.0, 20.0), (20.0, 36.0)],
                3.0,
                INK,
                0.5,
            );
        });
        assert_eq!(
            faded[20 * 40 + 20],
            faded[20 * 40 + 12],
            "the corner was laid once"
        );
    }

    #[test]
    fn a_run_is_drawn_where_it_was_asked_for_and_never_outside_the_clip() {
        let pixels = painted(40, 1, |canvas| {
            polyline(canvas, &[(8.0, 20.0), (32.0, 20.0)], 3.0, INK, 1.0);
        });
        assert!(inked(&pixels) > 0);
        for (index, colour) in pixels.iter().enumerate() {
            if *colour != GROUND {
                let (x, y) = ((index % 40) as i32, (index / 40) as i32);
                assert!((6..=34).contains(&x) && (17..=23).contains(&y), "{x},{y}");
            }
        }
        let clipped = painted(40, 1, |canvas| {
            canvas.clipped(Rect::new(0, 0, 40, 10), |canvas| {
                polyline(canvas, &[(8.0, 20.0), (32.0, 20.0)], 3.0, INK, 1.0);
            });
        });
        assert_eq!(inked(&clipped), 0, "the whole run stood below the clip");
    }

    #[test]
    fn a_run_lands_on_the_buffers_own_grid() {
        let one = painted(20, 1, |canvas| {
            polyline(canvas, &[(4.0, 10.0), (16.0, 10.0)], 2.0, INK, 1.0)
        });
        let two = painted(20, 2, |canvas| {
            polyline(canvas, &[(4.0, 10.0), (16.0, 10.0)], 2.0, INK, 1.0)
        });
        let (small, large) = (inked(&one) as f64, inked(&two) as f64);
        assert!((large / small - 4.0).abs() < 0.8, "{small} against {large}");
    }

    #[test]
    fn pieces_gathered_apart_are_laid_down_as_one_shape() {
        let mut strokes = Strokes::new(3.0);
        assert!(strokes.is_empty());
        strokes.segment((4.0, 20.0), (20.0, 20.0));
        strokes.segment((20.0, 20.0), (20.0, 36.0));
        strokes.segment((f64::NAN, 1.0), (2.0, 2.0));
        let faded = painted(40, 1, |canvas| strokes.draw(canvas, INK, 0.5));
        assert_eq!(
            faded[20 * 40 + 20],
            faded[20 * 40 + 12],
            "the meeting was laid once"
        );
        assert_ne!(faded[30 * 40 + 20], GROUND, "and the second piece is there");
    }

    #[test]
    fn a_single_point_is_a_dot_and_nothing_is_nothing() {
        assert!(
            inked(&painted(20, 1, |canvas| polyline(
                canvas,
                &[(10.0, 10.0)],
                4.0,
                INK,
                1.0
            ))) > 4
        );
        assert_eq!(
            inked(&painted(20, 1, |canvas| polyline(
                canvas,
                &[],
                4.0,
                INK,
                1.0
            ))),
            0
        );
        assert_eq!(
            inked(&painted(20, 1, |canvas| polyline(
                canvas,
                &[(f64::NAN, 1.0)],
                4.0,
                INK,
                1.0
            ))),
            0
        );
    }

    #[test]
    fn a_run_measures_its_own_line_rather_than_the_box_that_holds_it() {
        const SIZE: i32 = 120;
        let points: Vec<(f64, f64)> = (0..=24)
            .map(|step| {
                let along = f64::from(step) / 24.0;
                (
                    6.0 + along * (f64::from(SIZE) - 12.0),
                    f64::from(SIZE) - 6.0 - along.powf(1.9) * (f64::from(SIZE) - 12.0),
                )
            })
            .collect();
        let mut bytes = vec![0_u8; (SIZE * SIZE * 4) as usize];
        let mut canvas = Canvas::new(&mut bytes, SIZE, SIZE, 1);
        let asked = asked_about(|| polyline(&mut canvas, &points, 2.4, INK, 1.0));
        let whole = u64::from(SIZE.unsigned_abs()) * u64::from(SIZE.unsigned_abs());
        assert!(
            asked < whole / 2,
            "a run across {SIZE}x{SIZE} measured {asked} pixels"
        );
    }
}

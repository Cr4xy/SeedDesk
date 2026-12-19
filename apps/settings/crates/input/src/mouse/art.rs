//! Shapes render via `Canvas::stamp` (pixel blending is private to `seeddesk-app-drawing`) using
//! signed distance over a tight per-shape box so hairlines do not allocate card-sized buffers.

use seeddesk_app_drawing::canvas::Canvas;

use crate::mouse::geom::Rect;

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
        // Cap mask allocation at 4,000,000 pixels (roughly one large window) to prevent bogus
        // geometry from stalling a frame.
        if pixels > 4_000_000 {
            return None;
        }
        Some(Self {
            area,
            stride: width,
            alpha,
            coverage: vec![0_u8; pixels],
        })
    }

    /// Updates coverage with the max over `piece`; `distance` takes canvas-relative buffer pixels
    /// and returns buffer pixels (negative inside) so hairlines stay crisp at HiDPI scales.
    fn measure(&mut self, piece: Rect, distance: impl Fn(f64, f64) -> f64) {
        let piece = piece.intersect(self.area);
        if piece.is_empty() {
            return;
        }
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
                let coverage = (0.5 - distance(x, y)).clamp(0.0, 1.0) * self.alpha;
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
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

fn shape(
    canvas: &mut Canvas,
    box_device: Rect,
    colour: u32,
    alpha: f64,
    distance: impl Fn(f64, f64) -> f64,
) {
    let Some(mut mask) = Mask::new(box_device.intersect(canvas.reach()), alpha) else {
        return;
    };
    mask.measure(box_device, distance);
    mask.stamp(canvas, colour);
}

fn to_segment(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let (dx, dy) = (bx - ax, by - ay);
    let length = dx.mul_add(dx, dy * dy);
    let along = if length <= f64::EPSILON {
        0.0
    } else {
        (((px - ax) * dx + (py - ay) * dy) / length).clamp(0.0, 1.0)
    };
    (px - along.mul_add(dx, ax)).hypot(py - along.mul_add(dy, ay))
}

pub fn line(
    canvas: &mut Canvas,
    from: (f64, f64),
    to: (f64, f64),
    thickness: f64,
    colour: u32,
    alpha: f64,
) {
    let scale = f64::from(canvas.scale());
    let (ax, ay) = (from.0 * scale, from.1 * scale);
    let (bx, by) = (to.0 * scale, to.1 * scale);
    let radius = (thickness * scale / 2.0).max(0.5);
    let area = bounds(ax.min(bx), ay.min(by), ax.max(bx), ay.max(by), radius);
    shape(canvas, area, colour, alpha, |x, y| {
        to_segment(x, y, ax, ay, bx, by) - radius
    });
}

pub fn disc(canvas: &mut Canvas, centre: (f64, f64), radius: f64, colour: u32, alpha: f64) {
    let scale = f64::from(canvas.scale());
    let (cx, cy) = (centre.0 * scale, centre.1 * scale);
    let radius = (radius * scale).max(0.5);
    let area = bounds(cx, cy, cx, cy, radius);
    shape(canvas, area, colour, alpha, |x, y| {
        (x - cx).hypot(y - cy) - radius
    });
}

/// The box a shape between these buffer-pixel corners needs, with room for how
/// thick it is drawn and for the pixel its edge fades across.
fn bounds(left: f64, top: f64, right: f64, bottom: f64, radius: f64) -> Rect {
    let margin = radius + 1.0;
    #[allow(clippy::cast_possible_truncation)]
    let clamp = |value: f64| value.clamp(-1.0e7, 1.0e7) as i32;
    let (x, y) = (
        clamp((left - margin).floor()),
        clamp((top - margin).floor()),
    );
    Rect::new(
        x,
        y,
        clamp((right + margin).ceil()) - x,
        clamp((bottom + margin).ceil()) - y,
    )
}

pub fn mouse(canvas: &mut Canvas, area: Rect, edge: u32, face: u32) {
    if area.is_empty() {
        return;
    }
    let body = Rect::centred_in(area, area.width * 5 / 8, area.height);
    canvas.fill_outlined(body, body.width / 2, 1, edge, face);
    let split = body.y + body.height * 2 / 5;
    canvas.fill(Rect::new(body.x + 1, split, body.width - 2, 1), edge);
    canvas.fill(
        Rect::new(body.x + body.width / 2, body.y + 2, 1, split - body.y - 2),
        edge,
    );
    canvas.fill_rounded(
        Rect::new(body.x + body.width / 2 - 1, body.y + 4, 3, 6),
        1,
        edge,
    );
}

pub fn touchpad(canvas: &mut Canvas, area: Rect, edge: u32, face: u32) {
    if area.is_empty() {
        return;
    }
    let body = Rect::centred_in(area, area.width, area.height * 3 / 4);
    canvas.fill_outlined(body, 3, 1, edge, face);
    let split = body.bottom() - body.height / 3;
    canvas.fill(Rect::new(body.x + 1, split, body.width - 2, 1), edge);
    canvas.fill(
        Rect::new(body.x + body.width / 2, split, 1, body.bottom() - split - 1),
        edge,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mouse::theme;

    fn canvas(size: i32, scale: i32, draw: impl FnOnce(&mut Canvas)) -> Vec<u32> {
        let pixels = (size * scale * size * scale) as usize;
        let mut bytes = vec![0_u8; pixels * 4];
        let mut canvas = Canvas::new(&mut bytes, size * scale, size * scale, scale);
        canvas.clear(theme::background());
        draw(&mut canvas);
        canvas_pixels(&bytes)
    }

    fn canvas_pixels(bytes: &[u8]) -> Vec<u32> {
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| u32::from_le_bytes(*pixel))
            .collect()
    }

    fn painted(pixels: &[u32]) -> usize {
        pixels
            .iter()
            .filter(|colour| **colour != theme::background())
            .count()
    }

    #[test]
    fn a_line_is_drawn_where_it_was_asked_for_and_nowhere_else() {
        let pixels = canvas(40, 1, |canvas| {
            line(canvas, (8.0, 20.0), (32.0, 20.0), 3.0, theme::accent(), 1.0);
        });
        assert!(painted(&pixels) > 0);
        for (index, colour) in pixels.iter().enumerate() {
            if *colour == theme::background() {
                continue;
            }
            let (x, y) = ((index % 40) as i32, (index / 40) as i32);
            assert!((6..=34).contains(&x) && (17..=23).contains(&y), "{x},{y}");
        }
    }

    #[test]
    fn a_shape_never_writes_outside_the_clip_it_was_given() {
        let pixels = canvas(40, 1, |canvas| {
            canvas.clipped(Rect::new(0, 0, 40, 10), |canvas| {
                disc(canvas, (20.0, 20.0), 8.0, theme::trail(), 1.0);
            });
        });
        assert_eq!(painted(&pixels), 0, "the whole disc stood below the clip");
    }

    #[test]
    fn a_shape_lands_on_the_buffers_own_grid_rather_than_the_logical_one() {
        let one = canvas(20, 1, |canvas| {
            disc(canvas, (10.0, 10.0), 4.0, theme::trail(), 1.0);
        });
        let two = canvas(20, 2, |canvas| {
            disc(canvas, (10.0, 10.0), 4.0, theme::trail(), 1.0);
        });
        // Four times the buffer pixels for the same logical circle, give or
        // take the one pixel its edge fades across.
        let (small, large) = (painted(&one) as f64, painted(&two) as f64);
        assert!(
            (large / small - 4.0).abs() < 0.6,
            "{small} against {large}: the shape did not follow the buffer's scale"
        );
    }

    #[test]
    fn a_shape_that_is_completely_see_through_costs_nothing_at_all() {
        let pixels = canvas(20, 1, |canvas| {
            disc(canvas, (10.0, 10.0), 6.0, theme::trail(), 0.0);
        });
        assert_eq!(painted(&pixels), 0);
    }

    #[test]
    fn both_kinds_of_device_are_drawn_inside_the_room_they_were_given() {
        for draw in [
            mouse as fn(&mut Canvas, Rect, u32, u32),
            touchpad as fn(&mut Canvas, Rect, u32, u32),
        ] {
            let area = Rect::new(6, 6, 28, 28);
            let pixels = canvas(40, 1, |canvas| {
                draw(canvas, area, theme::accent(), theme::card());
            });
            assert!(painted(&pixels) > 20);
            for (index, colour) in pixels.iter().enumerate() {
                if *colour == theme::background() {
                    continue;
                }
                let (x, y) = ((index % 40) as i32, (index / 40) as i32);
                assert!(area.holds(f64::from(x), f64::from(y)), "{x},{y}");
            }
        }
    }
}

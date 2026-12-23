//! Dial renderer: angles are in turns clockwise from 12 o'clock (0 = top, 0.25 = 3 o'clock).
//! Draws directly onto the canvas each second without caching, measuring stroke distance in buffer
//! pixels for scale-independent smoothness.

use std::f64::consts::{FRAC_PI_2, TAU};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::icon::{self, Sketch};

use crate::geom::Rect;

/// How wide a mark round the outside of the dial is, in logical pixels: a
/// hairline at every scale, drawn at the screen's own resolution.
const TICK_WIDTH: f64 = 1.4;

/// The ring that fits inside a box: the square it stands in, in logical
/// pixels, and the circle its stroke runs down the middle of, as shares of
/// that square.
#[derive(Clone, Copy, Debug)]
struct Ring {
    square: Rect,
    /// Half way through the stroke.
    radius: f64,
    width: f64,
}

impl Ring {
    /// The ring that fits inside `area` at `thickness`. Nothing at all when
    /// there is no room to draw one: a stroke wider than the box is a smudge.
    fn fitted(canvas: &Canvas, area: Rect, thickness: i32) -> Option<Self> {
        let side = area.width.min(area.height);
        let half = f64::from(thickness.max(1)) / 2.0;
        let outer = f64::from(side) / 2.0;
        if (outer - half) * f64::from(canvas.scale().max(1)) <= 1.0 {
            return None;
        }
        let across = f64::from(side);
        Some(Self {
            square: Rect::centred_in(area, side, side),
            radius: (outer - half) / across,
            width: f64::from(thickness.max(1)) / across,
        })
    }
}

/// One turn clockwise from the top as the angle the renderer measures:
/// radians clockwise from straight right.
fn angle(turn: f64) -> f64 {
    turn * TAU - FRAC_PI_2
}

pub fn track(canvas: &mut Canvas, area: Rect, thickness: i32, colour: u32) {
    if !seeddesk_ui::appearance::high_contrast() {
        arc(canvas, area, thickness, 0.0, 1.0, colour);
        return;
    }
    // Under high contrast, draw the unfilled track as a dark/light surface fill
    // framed by crisp 1px inner and outer edge rings so the empty track stays
    // clearly distinct from the solid filled progress arc.
    let Some(ring) = Ring::fitted(canvas, area, thickness) else {
        return;
    };
    canvas.inked(seeddesk_ui::appearance::Ink::Fill, |canvas| {
        arc(canvas, area, thickness, 0.0, 1.0, colour);
    });
    let side = f64::from(ring.square.width.max(1));
    let edge = (1.0 / side).min(ring.width / 2.0);
    let from = angle(0.0);
    let to = from + TAU;
    let outer_radius = ring.radius + ring.width / 2.0 - edge / 2.0;
    let inner_radius = (ring.radius - ring.width / 2.0 + edge / 2.0).max(0.0);
    let mut outline = Sketch::new();
    outline.band((0.5, 0.5), outer_radius, from, to, edge);
    if inner_radius > edge / 2.0 && ring.width > edge * 2.0 {
        outline.band((0.5, 0.5), inner_radius, from, to, edge);
    }
    canvas.inked(seeddesk_ui::appearance::Ink::Edge, |canvas| {
        icon::draw_once(
            canvas,
            ring.square,
            &outline,
            crate::theme::role_dial_tick_strong(),
        );
    });
}

/// Draws `sweep` turns clockwise from `start` turns (sweep <= 0 draws nothing; >= 1 draws a full
/// ring so full countdowns need no special case).
/// Ends are cut straight across so thin sliver marks stay slivers.
pub fn arc(canvas: &mut Canvas, area: Rect, thickness: i32, start: f64, sweep: f64, colour: u32) {
    if !start.is_finite() || !sweep.is_finite() || sweep <= 0.0 {
        return;
    }
    let Some(ring) = Ring::fitted(canvas, area, thickness) else {
        return;
    };
    let from = angle(start);
    let mut sketch = Sketch::new();
    sketch.band(
        (0.5, 0.5),
        ring.radius,
        from,
        from + sweep.min(1.0) * TAU,
        ring.width,
    );
    icon::draw_once(canvas, ring.square, &sketch, colour);
}

pub fn mark(canvas: &mut Canvas, area: Rect, thickness: i32, turn: f64, width: f64, colour: u32) {
    let width = width.max(0.001);
    arc(canvas, area, thickness, turn - width / 2.0, width, colour);
}

pub fn ticks(
    canvas: &mut Canvas,
    area: Rect,
    thickness: i32,
    count: usize,
    strong: usize,
    (short, long): (i32, i32),
    (plain, bright): (u32, u32),
) {
    let Some(ring) = Ring::fitted(canvas, area, thickness) else {
        return;
    };
    if count == 0 {
        return;
    }
    let side = f64::from(ring.square.width);
    let centre_x = f64::from(ring.square.x) + side / 2.0;
    let centre_y = f64::from(ring.square.y) + side / 2.0;
    // The outside edge of the stroke, which is the edge of the square, and a
    // pixel of room between it and every mark.
    let outside = (ring.radius + ring.width / 2.0) * side + 1.0;
    for index in 0..count {
        let at = index as f64 / count as f64;
        let is_strong = strong > 0 && index % strong == 0;
        let length = f64::from(if is_strong { long } else { short });
        let colour = if is_strong { bright } else { plain };
        let (sin, cos) = (at * TAU).sin_cos();
        // Straight up is the start, so the direction out of the centre is
        // across by `sin` and up by `cos`.
        let point = |reach: f64| (centre_x + sin * reach, centre_y - cos * reach);
        canvas.line(point(outside), point(outside + length), TICK_WIDTH, colour);
    }
}

#[cfg(test)]
mod tests {
    use super::{angle, arc, mark, ticks, track};
    use crate::geom::Rect;
    use crate::theme;
    use seeddesk_app_drawing::canvas::Canvas;

    fn painted(side: i32, scale: i32, draw: impl FnOnce(&mut Canvas)) -> Vec<u32> {
        let across = side * scale;
        let mut bytes = vec![0_u8; (across * across * 4) as usize];
        let mut canvas = Canvas::new(&mut bytes, across, across, scale);
        canvas.clear(0xff000000);
        draw(&mut canvas);
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| u32::from_le_bytes(*pixel))
            .collect()
    }

    fn drawn(pixels: &[u32]) -> usize {
        pixels.iter().filter(|value| **value != 0xff000000).count()
    }

    fn at(pixels: &[u32], across: i32, x: i32, y: i32) -> u32 {
        pixels[(y * across + x) as usize]
    }

    const DIAL: Rect = Rect::new(4, 4, 92, 92);

    #[test]
    fn the_top_of_the_dial_is_where_a_clock_starts_and_it_runs_clockwise() {
        let close = |left: f64, right: f64| (left - right).abs() < 1e-12;
        assert!(
            close(angle(0.0), -std::f64::consts::FRAC_PI_2),
            "nothing is up"
        );
        assert!(close(angle(0.25), 0.0), "a quarter turn is to the right");
        assert!(
            close(angle(0.5), std::f64::consts::FRAC_PI_2),
            "half is down"
        );
        let pixels = painted(100, 1, |canvas| arc(canvas, DIAL, 8, 0.5, 0.25, 0xffffffff));
        assert_ne!(
            at(&pixels, 100, 6, 50),
            0xff000000,
            "half to three quarters is the left"
        );
        assert_eq!(at(&pixels, 100, 94, 50), 0xff000000, "not the right");
    }

    #[test]
    fn an_arc_of_a_quarter_draws_about_a_quarter_of_the_ring() {
        let whole = painted(100, 1, |canvas| track(canvas, DIAL, 8, 0xffffffff));
        let quarter = painted(100, 1, |canvas| arc(canvas, DIAL, 8, 0.0, 0.25, 0xffffffff));
        let ratio = drawn(&quarter) as f64 / drawn(&whole) as f64;
        assert!(
            (ratio - 0.25).abs() < 0.05,
            "a quarter of the ring covered {ratio} of it"
        );
    }

    #[test]
    fn an_arc_starts_where_it_says_it_does() {
        let pixels = painted(100, 1, |canvas| arc(canvas, DIAL, 8, 0.0, 0.25, 0xffffffff));
        assert_ne!(at(&pixels, 100, 50, 6), 0xff000000, "the top is drawn");
        assert_ne!(at(&pixels, 100, 94, 46), 0xff000000, "and the right side");
        assert_eq!(at(&pixels, 100, 6, 50), 0xff000000, "the left side is not");
        assert_eq!(at(&pixels, 100, 50, 94), 0xff000000, "nor the bottom");
    }

    #[test]
    fn nothing_at_all_is_drawn_for_nothing_at_all() {
        for (start, sweep) in [(0.0, 0.0), (0.0, -1.0), (f64::NAN, 0.5), (0.0, f64::NAN)] {
            let pixels = painted(100, 1, |canvas| {
                arc(canvas, DIAL, 8, start, sweep, 0xffffffff)
            });
            assert_eq!(drawn(&pixels), 0, "{start} for {sweep}");
        }
    }

    #[test]
    fn a_sweep_of_more_than_a_whole_turn_is_a_whole_turn() {
        let whole = painted(100, 1, |canvas| arc(canvas, DIAL, 8, 0.0, 1.0, 0xffffffff));
        let over = painted(100, 1, |canvas| arc(canvas, DIAL, 8, 0.3, 4.0, 0xffffffff));
        assert_eq!(drawn(&whole), drawn(&over));
    }

    #[test]
    fn a_ring_with_no_room_to_be_drawn_draws_nothing_rather_than_a_smudge() {
        let pixels = painted(20, 1, |canvas| {
            track(canvas, Rect::new(0, 0, 6, 6), 9, 0xffffffff)
        });
        assert_eq!(drawn(&pixels), 0);
        let pixels = painted(20, 1, |canvas| track(canvas, Rect::EMPTY, 4, 0xffffffff));
        assert_eq!(drawn(&pixels), 0);
    }

    #[test]
    fn the_same_ring_is_drawn_at_the_screens_own_resolution() {
        let single = painted(100, 1, |canvas| track(canvas, DIAL, 8, 0xffffffff));
        let double = painted(100, 2, |canvas| track(canvas, DIAL, 8, 0xffffffff));
        let ratio = drawn(&double) as f64 / drawn(&single) as f64;
        // Four times the pixels, less the softened edge: that edge is a
        // perimeter rather than an area, so it only doubles.
        assert!(
            (3.5..4.2).contains(&ratio),
            "twice the pixels each way is about four times the ring, not {ratio}"
        );
    }

    #[test]
    fn a_laps_mark_is_a_short_piece_of_the_ring_where_it_fell() {
        let pixels = painted(100, 1, |canvas| {
            mark(canvas, DIAL, 8, 0.5, theme::LAP_MARK_TURNS, 0xffffffff);
        });
        assert!(drawn(&pixels) > 0, "a lap leaves a mark");
        assert_ne!(at(&pixels, 100, 50, 94), 0xff000000, "at the bottom");
        assert_eq!(at(&pixels, 100, 50, 6), 0xff000000, "and nowhere else");
        assert!(
            drawn(&pixels) < 60,
            "one lap costs a mark's worth of pixels, not a ring's"
        );
    }

    #[test]
    fn the_marks_round_the_dial_stand_outside_the_ring_it_runs_on() {
        let inner = Rect::new(14, 14, 72, 72);
        let ring_only = painted(100, 1, |canvas| track(canvas, inner, 8, 0xffffffff));
        let with_ticks = painted(100, 1, |canvas| {
            track(canvas, inner, 8, 0xffffffff);
            ticks(
                canvas,
                inner,
                8,
                12,
                3,
                (theme::tick_length(), theme::tick_length_strong()),
                (0xff888888, 0xffcccccc),
            );
        });
        assert!(
            drawn(&with_ticks) > drawn(&ring_only),
            "the marks put pixels down that the ring did not"
        );
        let none = painted(100, 1, |canvas| {
            ticks(
                canvas,
                inner,
                8,
                0,
                3,
                (theme::tick_length(), theme::tick_length_strong()),
                (0xff888888, 0xffcccccc),
            );
        });
        assert_eq!(drawn(&none), 0, "no marks is no marks");
    }

    #[test]
    fn a_mark_drawn_where_the_dial_is_not_lands_nowhere() {
        // The clip is the whole buffer, so this is the stamp's own bounds
        // rather than a clip doing the work.
        let pixels = painted(100, 1, |canvas| {
            arc(
                canvas,
                Rect::new(-400, -400, 92, 92),
                8,
                0.0,
                1.0,
                0xffffffff,
            );
        });
        assert_eq!(drawn(&pixels), 0);
    }
}

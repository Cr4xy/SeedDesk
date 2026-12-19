//! Chart zoom/pan gestures: wheel zooms around the pointer (Ctrl: x-axis only, Shift: y-axis only),
//! drag pans, and secondary drag selects a zoom box. Callers apply these to their view via
//! axis::Span::scaled_about and shifted.

use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::widget::WidgetSource;
use crate::widget_source;

pub const BOX_DRAW: WidgetSource = widget_source!(Draw);

/// How much one notch of the wheel zooms.
pub const STEP: f64 = 1.2;

/// The fewest logical pixels a zoom box is across, either way, before it is
/// a box rather than a slip of the hand.
pub const SMALLEST_BOX: i32 = 6;

/// The most notches one turn of the wheel counts, so a touchpad flung hard
/// does not throw the view past anything worth seeing.
const MOST_NOTCHES: f64 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zoom {
    Both,
    Horizontal,
    Vertical,
}

impl Zoom {
    #[must_use]
    pub const fn held(control: bool, shift: bool) -> Self {
        if control {
            Self::Horizontal
        } else if shift {
            Self::Vertical
        } else {
            Self::Both
        }
    }

    #[must_use]
    pub const fn across(self) -> bool {
        !matches!(self, Self::Vertical)
    }

    #[must_use]
    pub const fn up(self) -> bool {
        !matches!(self, Self::Horizontal)
    }
}

/// Zoom factor for notches (>1 zooms in away from user, <1 zooms out towards user); handles
/// fractional touchpad deltas continuously rather than sign-only steps.
#[must_use]
pub fn wheel_factor(notches: f64) -> f64 {
    if !notches.is_finite() {
        return 1.0;
    }
    STEP.powf(-notches.clamp(-MOST_NOTCHES, MOST_NOTCHES))
}

#[must_use]
pub fn dragged(from: (i32, i32), to: (i32, i32), within: Rect) -> Rect {
    let left = from.0.min(to.0);
    let top = from.1.min(to.1);
    Rect::new(left, top, from.0.max(to.0) - left, from.1.max(to.1) - top).intersect(within)
}

#[must_use]
pub fn chosen(from: (i32, i32), to: (i32, i32), within: Rect) -> Option<Rect> {
    let area = dragged(from, to, within);
    (area.width >= SMALLEST_BOX && area.height >= SMALLEST_BOX).then_some(area)
}

pub fn paint_box(canvas: &mut Canvas, area: Rect, colour: u32) {
    canvas.fill_blended(area, colour, 0.12);
    canvas.stroke(area, 1, colour);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wheel_zooms_by_the_same_step_each_notch_and_both_ways() {
        assert!((wheel_factor(-1.0) - STEP).abs() < 1e-12, "away is closer");
        assert!((wheel_factor(1.0) - 1.0 / STEP).abs() < 1e-12);
        assert!((wheel_factor(0.5) * wheel_factor(0.5) - 1.0 / STEP).abs() < 1e-12);
        assert_eq!(wheel_factor(-100.0), STEP.powf(8.0), "a fling is bounded");
        assert_eq!(wheel_factor(f64::NAN), 1.0);
    }

    #[test]
    fn a_modifier_says_which_axis_the_wheel_stretches() {
        assert_eq!(Zoom::held(false, false), Zoom::Both);
        assert_eq!(Zoom::held(true, false), Zoom::Horizontal);
        assert_eq!(Zoom::held(false, true), Zoom::Vertical);
        assert!(Zoom::Horizontal.across() && !Zoom::Horizontal.up());
        assert!(Zoom::Vertical.up() && !Zoom::Vertical.across());
        assert!(Zoom::Both.up() && Zoom::Both.across());
    }

    #[test]
    fn a_box_is_drawn_whichever_way_it_was_dragged_and_a_slip_is_no_box() {
        let within = Rect::new(0, 0, 200, 100);
        assert_eq!(
            dragged((50, 60), (10, 20), within),
            Rect::new(10, 20, 40, 40)
        );
        assert_eq!(
            dragged((150, 50), (400, 500), within),
            Rect::new(150, 50, 50, 50)
        );
        assert_eq!(chosen((10, 10), (13, 80), within), None);
        assert_eq!(
            chosen((10, 10), (16, 16), within),
            Some(Rect::new(10, 10, 6, 6))
        );
    }
}

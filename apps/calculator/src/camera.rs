//! Plot camera configuration wrapping zoom_pan. Keeps axes independent so implicit curves can use
//! equal scale (round circles) while explicit graphs (e.g. 1000x²) fit their actual range; wheel
//! zoom anchors the plane point under the pointer.

use seeddesk_app_widgets::zoom_pan::{Axes, Extent, Fit, Setup, ZoomPan};

/// The closest and furthest a plot may be looked at from. Past these a step
/// between two neighbouring pixels stops being a number the arithmetic can
/// tell apart.
const CLOSEST: f64 = 1e12;
const FURTHEST: f64 = 1e-9;

/// How many pixels a unit is worth before anything has been fitted.
const STARTING_UNIT: f64 = 40.0;

/// The narrowest a fitted range is taken to be, so that a drawing that is one
/// point still has a view around it.
const NARROWEST: f64 = 1e-9;

pub const SETUP: Setup = Setup::new(Axes::Apart, FURTHEST, CLOSEST)
    .from_the_middle()
    .upwards();

#[must_use]
pub fn starting() -> ZoomPan {
    ZoomPan::new(SETUP).showing((STARTING_UNIT, STARTING_UNIT), (0.0, 0.0))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    pub whole: Extent,
    pub fit: Fit,
}

impl Shown {
    /// `span` units of the plane the short way across the plot, around the
    /// origin, with the same scale both ways — which is what makes a circle
    /// round and what keeps it inside a plot that is wider than it is tall.
    #[must_use]
    pub fn square(span: f64) -> Self {
        let span = span.max(NARROWEST);
        Self {
            whole: Extent::new(-span / 2.0, -span / 2.0, span, span),
            fit: Fit::new(),
        }
    }

    #[must_use]
    pub fn square_around(x: (f64, f64), y: (f64, f64)) -> Self {
        Self {
            whole: extent(x, y),
            fit: Fit::new(),
        }
    }

    #[must_use]
    pub fn spanning(x: (f64, f64), y: (f64, f64)) -> Self {
        Self {
            whole: extent(x, y),
            fit: Fit::new().stretched(),
        }
    }
}

fn extent(x: (f64, f64), y: (f64, f64)) -> Extent {
    let (left, right) = (x.0.min(x.1), x.0.max(x.1));
    let (bottom, top) = (y.0.min(y.1), y.0.max(y.1));
    Extent::new(
        left,
        bottom,
        (right - left).max(NARROWEST),
        (top - bottom).max(NARROWEST),
    )
}

/// Test helper verifying equal axis scales (circles stay round), an invariant maintained by
/// Shown::square and one-axis zoom.
#[cfg(test)]
pub fn square(scale: (f64, f64)) -> bool {
    (scale.0 - scale.1).abs() <= 1e-9 * scale.0.abs().max(1.0)
}

#[cfg(test)]
mod tests {
    use super::{square, starting, Shown};
    use crate::geom::Rect;

    fn area() -> Rect {
        Rect::new(0, 0, 400, 200)
    }

    fn close(left: f64, right: f64) -> bool {
        (left - right).abs() <= 1e-9 * (1.0 + right.abs())
    }

    #[test]
    fn the_middle_of_the_plot_is_the_point_the_view_starts_on() {
        let placed = starting().place(area(), None);
        let (x, y) = placed.to_window((0.0, 0.0));
        assert!(close(x, 200.0) && close(y, 100.0));
        let (_, above) = placed.to_window((0.0, 1.0));
        let (_, below) = placed.to_window((0.0, -1.0));
        assert!(above < below, "a larger y is drawn higher up");
        assert!(close(below - above, 80.0));
    }

    fn shown(shown: Shown) -> seeddesk_app_widgets::zoom_pan::Placed {
        let mut view = starting();
        let placed = view.place(area(), None);
        assert!(view.fit(&placed, shown.whole, shown.fit));
        view.place(area(), None)
    }

    #[test]
    fn a_square_view_shows_what_it_was_asked_for_the_short_way_across() {
        // The area is twice as wide as it is tall, so twenty units down are
        // forty units across — and a circle of ten across fits either way.
        let placed = shown(Shown::square(20.0));
        let seen = placed.visible();
        assert!(square(placed.scale()));
        assert!(close(seen.height, 20.0));
        assert!(close(seen.width, 40.0));
        assert!(close(seen.x, -20.0) && close(seen.right(), 20.0));
    }

    #[test]
    fn a_spanning_view_shows_exactly_the_two_ranges_it_was_given() {
        let placed = shown(Shown::spanning((-1.0, 3.0), (0.0, 1000.0)));
        let seen = placed.visible();
        assert!(close(seen.x, -1.0) && close(seen.right(), 3.0));
        assert!(close(seen.y, 0.0) && close(seen.bottom(), 1000.0));
        assert!(!square(placed.scale()));
    }

    #[test]
    fn a_range_given_backwards_or_of_one_point_still_has_a_view() {
        let placed = shown(Shown::square_around((3.0, -1.0), (2.0, 2.0)));
        assert!(square(placed.scale()));
        let seen = placed.visible();
        assert!(seen.x <= -1.0 && seen.right() >= 3.0);
        assert!(placed.scale().0.is_finite());
    }
}

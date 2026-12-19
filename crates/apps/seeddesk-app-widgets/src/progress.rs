//! The bar that says how far something has got: a track, and the part of it
//! that is filled.
//!
//! The file browser's status meter, a lesson's playhead, a derivation that is
//! still running, a list half ticked off and a film being written all draw
//! this one bar. A window whose bar looks meaningfully different — a pill, a
//! square gauge coloured by how full it is, a fill standing inside a darker
//! backing — states that in a [`ProgressStyle`] rather than drawing a bar of
//! its own.

use seeddesk_ui::appearance::skin;

use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::looks;
use crate::theme;
use crate::widget::WidgetSource;
use crate::widget_source;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProgressStyle {
    /// The empty bar the fill runs along, or nothing for a fill standing on
    /// whatever is under it.
    pub track: Option<u32>,
    pub fill: u32,
    pub radius: Corners,
    pub inset: i32,
    /// The narrowest a fill that has started is drawn, so that one percent of
    /// a long bar still shows that something began.
    pub least: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corners {
    Rounded(i32),
    Pill,
}

impl Corners {
    const fn of(self, area: Rect) -> i32 {
        match self {
            Self::Rounded(radius) => radius,
            Self::Pill => area.height / 2,
        }
    }
}

impl ProgressStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            track: Some(theme::role_progress_track()),
            fill: theme::progress(),
            radius: Corners::Rounded(theme::role_mark_radius()),
            inset: 0,
            least: 0,
        }
    }

    #[must_use]
    pub fn pill() -> Self {
        Self {
            radius: Corners::Pill,
            ..Self::standard()
        }
    }

    #[must_use]
    pub const fn filled_with(self, fill: u32) -> Self {
        Self { fill, ..self }
    }
}

pub const PROGRESS_DRAW: WidgetSource = widget_source!(Draw);

/// How far through `total` steps `done` of them are, from nothing to all of
/// it. Nothing to do at all is nothing done, so an empty list draws an empty
/// bar rather than a full one.
#[must_use]
pub fn fraction(done: u64, total: u64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    (done.min(total) as f64) / (total as f64)
}

/// The part of a bar standing in `area` that is filled `fraction` of the
/// way: its left end, to the nearest whole pixel. Anything placed along the
/// bar — a handle that moves the playhead — stands at this box's right edge.
#[must_use]
pub fn filled(area: Rect, fraction: f64, style: &ProgressStyle) -> Rect {
    let inner = area.inset(style.inset);
    let fraction = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mut width = ((f64::from(inner.width) * fraction).round() as i32).clamp(0, inner.width);
    if fraction > 0.0 {
        width = width.max(style.least.min(inner.width));
    }
    Rect::new(inner.x, inner.y, width, inner.height)
}

pub fn progress_bar(canvas: &mut Canvas, area: Rect, fraction: f64, style: &ProgressStyle) {
    if area.is_empty() {
        return;
    }
    paint(canvas, area, filled(area, fraction, style), style);
}

/// A bar's track and its done part, through the progress skin: each rounded
/// as `style` rounds a box of its own size.
fn paint(canvas: &mut Canvas, area: Rect, done: Rect, style: &ProgressStyle) {
    let track = looks::widget()
        .mark(looks::colour(style.fill))
        .corners(looks::rounded(style.radius.of(area)));
    let track = match style.track {
        Some(colour) => track.rest(looks::colour(colour)),
        None => track,
    };
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::progress_parts(
            canvas,
            theme,
            looks::area(area),
            looks::area(done),
            looks::rounded(style.radius.of(done)),
            &track,
        );
    });
}

pub const SWEEP_WIDTH: f64 = 0.25;

/// Where the travelling mark of a bar that cannot say how far it has got
/// stands at `phase`, from entering at the left at nothing to leaving at the
/// right at one.
#[must_use]
pub fn sweep_mark(area: Rect, phase: f64, style: &ProgressStyle) -> Rect {
    let inner = area.inset(style.inset);
    let width = (f64::from(inner.width) * SWEEP_WIDTH) as i32;
    let travel = f64::from(inner.width + width);
    let phase = if phase.is_finite() {
        phase.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let x = inner.x + (travel * phase) as i32 - width;
    Rect::new(x, inner.y, width, inner.height).intersect(inner)
}

pub fn progress_sweep(canvas: &mut Canvas, area: Rect, phase: f64, style: &ProgressStyle) {
    if area.is_empty() {
        return;
    }
    paint(canvas, area, sweep_mark(area, phase, style), style);
}

#[cfg(test)]
mod tests {
    use super::{
        filled, fraction, progress_bar, progress_sweep, sweep_mark, Corners, ProgressStyle,
    };
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::theme;

    const BAR: Rect = Rect::new(10, 10, 200, 8);

    fn canvas_bytes() -> Vec<u8> {
        vec![0; 240 * 40 * 4]
    }

    #[test]
    fn a_fraction_is_how_much_of_the_whole_is_done_and_nothing_of_nothing() {
        assert!(fraction(0, 0).abs() < f64::EPSILON);
        assert!((fraction(1, 4) - 0.25).abs() < f64::EPSILON);
        assert!(
            (fraction(9, 4) - 1.0).abs() < f64::EPSILON,
            "never past full"
        );
    }

    #[test]
    fn the_fill_is_its_share_of_the_bar_from_the_left_and_never_past_it() {
        let style = ProgressStyle::standard();
        assert_eq!(filled(BAR, 0.0, &style).width, 0);
        assert_eq!(filled(BAR, 0.5, &style), Rect::new(10, 10, 100, 8));
        assert_eq!(filled(BAR, 1.0, &style), BAR);
        assert_eq!(filled(BAR, 7.0, &style), BAR);
        assert_eq!(filled(BAR, -1.0, &style).width, 0);
        assert_eq!(filled(BAR, f64::NAN, &style).width, 0);
        // Rounded to the nearest pixel, not cut short.
        assert_eq!(filled(Rect::new(0, 0, 3, 4), 0.5, &style).width, 2);
    }

    #[test]
    fn a_fill_inside_its_backing_stands_in_from_every_edge_and_shows_once_begun() {
        let style = ProgressStyle {
            inset: 4,
            least: 2,
            ..ProgressStyle::standard()
        };
        assert_eq!(filled(BAR, 1.0, &style), BAR.inset(4));
        assert_eq!(filled(BAR, 0.001, &style).width, 2, "begun is shown");
        assert_eq!(filled(BAR, 0.0, &style).width, 0, "not begun is not");
    }

    #[test]
    fn a_painted_bar_is_fill_up_to_its_share_and_track_after_it() {
        let mut bytes = canvas_bytes();
        let mut canvas = Canvas::new(&mut bytes, 240, 40, 1);
        let style = ProgressStyle::standard();
        progress_bar(&mut canvas, BAR, 0.5, &style);
        assert_eq!(canvas.pixel(BAR.x + 50, BAR.centre_y()), theme::progress());
        assert_eq!(
            canvas.pixel(BAR.x + 150, BAR.centre_y()),
            theme::role_progress_track()
        );
        assert_eq!(canvas.pixel(BAR.x + 50, BAR.y - 2), 0, "nothing outside it");
    }

    #[test]
    fn an_unmeasured_bar_carries_a_mark_from_off_the_left_to_off_the_right() {
        let style = ProgressStyle::pill();
        assert!(sweep_mark(BAR, 0.0, &style).is_empty(), "not yet in");
        assert!(sweep_mark(BAR, 1.0, &style).is_empty(), "already out");
        let middle = sweep_mark(BAR, 0.5, &style);
        assert_eq!(middle.width, 50);
        assert!(BAR.x < middle.x && middle.right() < BAR.right());
        let mut bytes = canvas_bytes();
        let mut canvas = Canvas::new(&mut bytes, 240, 40, 1);
        progress_sweep(&mut canvas, BAR, 0.5, &style);
        assert_eq!(
            canvas.pixel(middle.centre_x(), BAR.centre_y()),
            theme::progress()
        );
        assert_eq!(
            canvas.pixel(BAR.x + 10, BAR.centre_y()),
            theme::role_progress_track()
        );
    }

    #[test]
    fn a_pill_rounds_by_half_its_height() {
        assert_eq!(Corners::Pill.of(BAR), 4);
        assert_eq!(Corners::Rounded(3).of(BAR), 3);
    }
}

//! Shared unit-agnostic scrollbar geometry and pointer-drag logic so row-scrolling views stay
//! aligned and offsets clamp at the track end.
//! Pressing the thumb preserves pointer grip across drags (including past track ends and outside
//! the window); pressing the track jumps the thumb center to the pointer.

use seeddesk_ui::appearance::skin::{self, State};

use crate::canvas::Canvas;
use crate::controls::Bevel;
use crate::geom::{whole_pixel, Rect};
use crate::looks;
use crate::theme;
use crate::widget::WidgetSource;
use crate::widget_source;

pub const DRAW: WidgetSource = widget_source!(Draw);

/// The least a thumb is shrunk to before it stops being something a pointer
/// can take hold of. A track shorter than this is all thumb.
pub const MINIMUM_THUMB: i32 = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scrollbar {
    axis: Axis,
    pub track: Rect,
    /// The thumb, or an empty box when everything fits and there is nothing to
    /// scroll.
    pub thumb: Rect,
    range: i64,
}

/// One part of the standard scrollbar geometry, for non-Canvas presenters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub bounds: Rect,
    pub colour: u32,
    pub radius: i32,
    /// The thumb uses edge ink, including the high-contrast appearance.
    pub thumb: bool,
}

impl Scrollbar {
    pub const NONE: Self = Self {
        axis: Axis::Vertical,
        track: Rect::EMPTY,
        thumb: Rect::EMPTY,
        range: 0,
    };

    pub fn vertical(track: Rect, content: i64, viewport: i64, offset: i64) -> Self {
        Self::laid_out(Axis::Vertical, track, content, viewport, offset)
    }

    pub fn horizontal(track: Rect, content: i64, viewport: i64, offset: i64) -> Self {
        Self::laid_out(Axis::Horizontal, track, content, viewport, offset)
    }

    fn laid_out(axis: Axis, track: Rect, content: i64, viewport: i64, offset: i64) -> Self {
        let range = (content - viewport).max(0);
        let length = along(axis, track).1;
        if track.is_empty() || viewport <= 0 || range == 0 || length <= 0 {
            return Self {
                axis,
                track,
                thumb: Rect::EMPTY,
                range,
            };
        }
        let share = i64::from(length) * viewport / content.max(1);
        let thumb_length = i32::try_from(share)
            .unwrap_or(length)
            .clamp(MINIMUM_THUMB.min(length), length);
        let travel = length - thumb_length;
        let position = divided_rounding(i64::from(travel) * offset.clamp(0, range), range);
        let position = i32::try_from(position).unwrap_or(travel).clamp(0, travel);
        let thumb = match axis {
            Axis::Vertical => Rect::new(track.x, track.y + position, track.width, thumb_length),
            Axis::Horizontal => Rect::new(track.x + position, track.y, thumb_length, track.height),
        };
        Self {
            axis,
            track,
            thumb,
            range,
        }
    }

    /// The same scrollbar with its thumb `inset` pixels in from both long
    /// edges of its track, so the track shows on either side of it.
    #[must_use]
    pub fn inset(mut self, inset: i32) -> Self {
        if self.thumb.is_empty() {
            return self;
        }
        self.thumb = match self.axis {
            Axis::Vertical => {
                let inset = inset.clamp(0, (self.thumb.width - 1).max(0) / 2);
                Rect::new(
                    self.thumb.x + inset,
                    self.thumb.y,
                    self.thumb.width - inset * 2,
                    self.thumb.height,
                )
            }
            Axis::Horizontal => {
                let inset = inset.clamp(0, (self.thumb.height - 1).max(0) / 2);
                Rect::new(
                    self.thumb.x,
                    self.thumb.y + inset,
                    self.thumb.width,
                    self.thumb.height - inset * 2,
                )
            }
        };
        self
    }

    pub const fn axis(self) -> Axis {
        self.axis
    }

    pub const fn is_shown(self) -> bool {
        !self.thumb.is_empty()
    }

    pub const fn range(self) -> i64 {
        self.range
    }

    pub fn press(self, x: f64, y: f64) -> Option<Press> {
        if !self.is_shown() || !self.track.holds(x, y) {
            return None;
        }
        let pointer = self.pointer(x, y);
        let (start, length) = along(self.axis, self.thumb);
        if self.thumb.holds(x, y) {
            return Some(Press {
                hold: Hold {
                    grip: pointer - start,
                },
                offset: None,
            });
        }
        let hold = Hold { grip: length / 2 };
        Some(Press {
            hold,
            offset: Some(hold.offset(self, x, y)),
        })
    }

    fn pointer(self, x: f64, y: f64) -> i32 {
        match self.axis {
            Axis::Vertical => whole_pixel(y),
            Axis::Horizontal => whole_pixel(x),
        }
    }

    /// Visit the standard track and thumb geometry: the square track, when
    /// `look` has one, and the thumb rounded off by `look.radius`.
    pub fn for_each_shape(self, look: Look, mut visit: impl FnMut(Shape)) {
        if !self.is_shown() {
            return;
        }
        if let Some(colour) = look.track {
            visit(Shape {
                bounds: self.track,
                colour,
                radius: skin::APPLICATIONS_SCROLL_TRACK_RADIUS,
                thumb: false,
            });
        }
        visit(Shape {
            bounds: self.thumb,
            colour: look.thumb,
            radius: look.radius,
            thumb: true,
        });
    }

    pub fn paint(self, canvas: &mut Canvas, look: Look) {
        self.paint_faded(canvas, look, 1.0);
    }

    pub fn paint_faded(self, canvas: &mut Canvas, look: Look, alpha: f64) {
        if !self.is_shown() {
            return;
        }
        // The thumb is the mark saying where the view stands, which high
        // contrast lifts clear of the track.
        self.skinned(canvas, look.skin(), alpha);
    }

    fn skinned(self, canvas: &mut Canvas, look: skin::Look, alpha: f64) {
        canvas.cover(self.track.union(self.thumb));
        looks::paint(canvas, alpha, |canvas, theme| {
            skin::scrollbar(
                canvas,
                theme,
                looks::area(self.track),
                looks::area(self.thumb),
                &look,
                State::REST,
            );
        });
    }

    /// Draw the track in `look` and the thumb standing out of it on `bevel`,
    /// the way every control of a window built out of bevels stands out of
    /// it. A raised thumb is square, whatever radius `look` names.
    pub fn paint_raised(self, canvas: &mut Canvas, look: Look, bevel: Bevel) {
        if !self.is_shown() {
            return;
        }
        self.skinned(canvas, looks::bevelled(look.skin(), bevel), 1.0);
    }
}

impl Default for Scrollbar {
    fn default() -> Self {
        Self::NONE
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Press {
    pub hold: Hold,
    /// Where the content goes at once. A press on the track beside the thumb
    /// brings the thumb to the pointer; a press on the thumb itself moves
    /// nothing until the pointer does.
    pub offset: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hold {
    /// How far along the thumb the pointer took hold of it.
    grip: i32,
}

impl Hold {
    pub fn offset(self, bar: Scrollbar, x: f64, y: f64) -> i64 {
        let (track_start, length) = along(bar.axis, bar.track);
        let thumb_length = along(bar.axis, bar.thumb).1;
        let travel = length - thumb_length;
        if travel <= 0 || bar.range == 0 {
            return 0;
        }
        let wanted = (bar.pointer(x, y) - self.grip - track_start).clamp(0, travel);
        divided_rounding(i64::from(wanted) * bar.range, i64::from(travel)).clamp(0, bar.range)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// The track's colour, or nothing for a thumb that floats over what it
    /// scrolls.
    pub track: Option<u32>,
    pub thumb: u32,
    pub radius: i32,
}

impl Look {
    #[must_use]
    pub fn skin(self) -> skin::Look {
        let look = looks::widget()
            .mark(looks::colour(self.thumb))
            .corners(looks::rounded(self.radius));
        match self.track {
            Some(track) => look.rest(looks::colour(track)),
            None => look,
        }
    }

    /// The standard scrollbar in the current theme; STANDARD keeps Original available.
    pub fn standard() -> Self {
        Self {
            track: Some(theme::role_scroll_track()),
            thumb: theme::role_scroll_thumb(),
            radius: seeddesk_ui::appearance::theme::with(|t| t.shape.widgets.scrollbar_radius),
        }
    }

    pub const STANDARD: Self = Self {
        track: Some(theme::SCROLL_TRACK),
        thumb: theme::SCROLL_THUMB,
        radius: seeddesk_ui::appearance::theme::widgets::WidgetShape::ORIGINAL.scrollbar_radius,
    };

    /// The same look for a window that lays itself out in buffer pixels,
    /// `scale` of them to the logical pixel, so its thumb is rounded as far
    /// on the screen as everybody else's.
    #[must_use]
    pub const fn scaled(self, scale: i32) -> Self {
        let scale = if scale > 1 { scale } else { 1 };
        Self {
            radius: self.radius * scale,
            ..self
        }
    }

    #[must_use]
    pub const fn lit(self) -> Self {
        Self {
            thumb: seeddesk_ui::hover_tint_argb(self.thumb),
            ..self
        }
    }
}

const fn along(axis: Axis, rect: Rect) -> (i32, i32) {
    match axis {
        Axis::Vertical => (rect.y, rect.height),
        Axis::Horizontal => (rect.x, rect.width),
    }
}

/// `numerator / denominator` rounded to the nearest whole number, for the
/// non-negative numbers a scrollbar divides.
fn divided_rounding(numerator: i64, denominator: i64) -> i64 {
    if denominator <= 0 {
        return 0;
    }
    (numerator + denominator / 2) / denominator
}

#[cfg(test)]
mod tests {
    #[test]
    fn shape_adapter_keeps_the_canvas_painter_pixel_identical() {
        for scale in [1, 2] {
            for alpha in [0.0, 0.35, 1.0] {
                for look in [
                    Look::STANDARD,
                    Look::STANDARD.lit(),
                    Look {
                        track: None,
                        ..Look::STANDARD
                    },
                ] {
                    let mut adapted = vec![17u8; 128 * 256 * 4];
                    let mut original = adapted.clone();
                    let bar = Scrollbar::vertical(Rect::new(10, 10, 12, 100), 400, 100, 50);
                    bar.paint_faded(&mut Canvas::new(&mut adapted, 128, 256, scale), look, alpha);
                    // Under Original the standard skin draws exactly the
                    // shapes a presenter is handed.
                    let mut canvas = Canvas::new(&mut original, 128, 256, scale);
                    bar.for_each_shape(look, |shape| {
                        if shape.thumb {
                            canvas.inked(seeddesk_ui::appearance::Ink::Edge, |canvas| {
                                canvas.fill_rounded_faded(
                                    shape.bounds,
                                    shape.radius,
                                    shape.colour,
                                    alpha,
                                );
                            });
                        } else {
                            canvas.fill_blended(shape.bounds, shape.colour, alpha);
                        }
                    });
                    assert_eq!(
                        adapted, original,
                        "scale {scale}, alpha {alpha}, look {look:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn primitive_presenters_receive_the_shared_track_and_rounded_thumb() {
        let bar = Scrollbar::vertical(Rect::new(10, 20, 12, 100), 400, 100, 50);
        let mut shapes = Vec::new();
        bar.for_each_shape(Look::STANDARD, |shape| shapes.push(shape));
        assert_eq!(
            shapes,
            vec![
                Shape {
                    bounds: bar.track,
                    colour: Look::STANDARD.track.unwrap(),
                    radius: 0,
                    thumb: false
                },
                Shape {
                    bounds: bar.thumb,
                    colour: Look::STANDARD.thumb,
                    radius: Look::STANDARD.radius,
                    thumb: true
                },
            ]
        );
        shapes.clear();
        Scrollbar::NONE.for_each_shape(Look::STANDARD, |shape| shapes.push(shape));
        assert!(shapes.is_empty());
    }

    use super::{Axis, Look, Scrollbar, Shape, MINIMUM_THUMB};
    use crate::canvas::Canvas;
    use crate::controls::Bevel;
    use crate::geom::Rect;

    const TRACK: Rect = Rect::new(100, 20, 10, 200);

    #[test]
    fn everything_fitting_leaves_nothing_to_draw_or_hold() {
        for (content, viewport) in [(10, 20), (20, 20), (0, 0), (50, 0)] {
            let bar = Scrollbar::vertical(TRACK, content, viewport, 0);
            assert!(!bar.is_shown(), "{content} of which {viewport} is shown");
            assert_eq!(bar.press(105.0, 50.0), None);
        }
        assert!(!Scrollbar::vertical(Rect::EMPTY, 500, 20, 0).is_shown());
        assert!(!Scrollbar::NONE.is_shown());
    }

    #[test]
    fn a_thumb_is_the_share_of_the_content_the_window_shows() {
        let half = Scrollbar::vertical(TRACK, 40, 20, 0);
        assert_eq!(half.thumb, Rect::new(100, 20, 10, 100));
        let quarter = Scrollbar::horizontal(Rect::new(0, 300, 400, 8), 1600, 400, 0);
        assert_eq!(quarter.thumb, Rect::new(0, 300, 100, 8));
        assert_eq!(quarter.axis(), Axis::Horizontal);
    }

    #[test]
    fn a_thumb_is_never_too_short_to_take_hold_of() {
        let bar = Scrollbar::vertical(TRACK, 5000, 20, 0);
        assert_eq!(bar.thumb.height, MINIMUM_THUMB);
        let short = Scrollbar::vertical(Rect::new(0, 0, 10, 15), 5000, 20, 0);
        assert_eq!(short.thumb.height, 15, "a short track is all thumb");
    }

    #[test]
    fn a_thumb_rides_from_one_end_of_its_track_to_the_other() {
        let top = Scrollbar::vertical(TRACK, 5000, 20, 0);
        assert_eq!(top.thumb.y, TRACK.y);
        let bottom = Scrollbar::vertical(TRACK, 5000, 20, 4980);
        assert_eq!(bottom.thumb.bottom(), TRACK.bottom());
        let middle = Scrollbar::vertical(TRACK, 5000, 20, 2490);
        let gap_above = middle.thumb.y - TRACK.y;
        let gap_below = TRACK.bottom() - middle.thumb.bottom();
        assert!(
            (gap_above - gap_below).abs() <= 1,
            "{gap_above} {gap_below}"
        );
    }

    #[test]
    fn an_offset_past_either_end_is_drawn_at_that_end() {
        let past = Scrollbar::vertical(TRACK, 5000, 20, 99_999);
        assert_eq!(past.thumb.bottom(), TRACK.bottom());
        let before = Scrollbar::vertical(TRACK, 5000, 20, -40);
        assert_eq!(before.thumb.y, TRACK.y);
    }

    #[test]
    fn an_inset_thumb_shows_the_track_on_both_sides() {
        let bar = Scrollbar::vertical(TRACK, 40, 20, 0).inset(2);
        assert_eq!(bar.thumb, Rect::new(102, 20, 6, 100));
        let sideways = Scrollbar::horizontal(Rect::new(0, 0, 100, 10), 200, 100, 0).inset(3);
        assert_eq!(sideways.thumb, Rect::new(0, 3, 50, 4));
        let narrow = Scrollbar::vertical(Rect::new(0, 0, 3, 100), 40, 20, 0).inset(5);
        assert_eq!(narrow.thumb.width, 1, "never thinner than one pixel");
        assert!(!Scrollbar::NONE.inset(2).is_shown());
    }

    #[test]
    fn a_thumb_taken_hold_of_moves_nothing_until_the_pointer_does() {
        let bar = Scrollbar::vertical(TRACK, 400, 100, 150);
        let (x, y) = (105.0, f64::from(bar.thumb.y) + 7.0);
        let press = bar.press(x, y).expect("the thumb is under the pointer");
        assert_eq!(press.offset, None);
        assert_eq!(
            Scrollbar::vertical(TRACK, 400, 100, press.hold.offset(bar, x, y)).thumb,
            bar.thumb,
            "held where it was taken, the thumb stays where it was"
        );
    }

    #[test]
    fn a_held_thumb_keeps_its_grip_and_its_track_whatever_the_pointer_does() {
        let bar = Scrollbar::vertical(TRACK, 400, 100, 0);
        let hold = bar.press(105.0, 30.0).expect("on the thumb").hold;
        // Ten pixels down the thumb it was taken; ten pixels down the track
        // from the top is still the top.
        assert_eq!(hold.offset(bar, 105.0, 30.0), 0);
        // The track is 200 long and the thumb 50, so 150 of travel scroll 300.
        assert_eq!(hold.offset(bar, 105.0, 105.0), 150);
        assert_eq!(hold.offset(bar, 105.0, 900.0), 300, "past the end, the end");
        assert_eq!(
            hold.offset(bar, 105.0, -900.0),
            0,
            "before the start, the start"
        );
        assert_eq!(
            hold.offset(bar, -400.0, 105.0),
            150,
            "and wherever the pointer is sideways"
        );
    }

    #[test]
    fn a_press_on_the_track_brings_the_thumb_to_the_pointer() {
        let bar = Scrollbar::vertical(TRACK, 400, 100, 0);
        let press = bar.press(105.0, 145.0).expect("on the track");
        let offset = press.offset.expect("a press beside the thumb moves it");
        let moved = Scrollbar::vertical(TRACK, 400, 100, offset);
        assert!(
            (moved.thumb.y + moved.thumb.height / 2 - 145).abs() <= 1,
            "the thumb's middle is under the pointer: {:?}",
            moved.thumb
        );
        assert_eq!(
            press.hold.offset(bar, 105.0, 145.0),
            offset,
            "and is held there"
        );
        assert_eq!(
            bar.press(95.0, 145.0),
            None,
            "beside the track is not on it"
        );
    }

    #[test]
    fn a_sideways_scrollbar_is_held_along_its_own_axis() {
        let bar = Scrollbar::horizontal(Rect::new(0, 100, 200, 10), 800, 200, 0);
        let hold = bar.press(10.0, 105.0).expect("on the thumb").hold;
        assert_eq!(hold.offset(bar, 10.0, 105.0), 0);
        assert_eq!(hold.offset(bar, 160.0, 105.0), 600);
        assert_eq!(hold.offset(bar, 85.0, -50.0), 300);
    }

    #[test]
    fn every_offset_a_held_thumb_answers_is_one_the_content_can_take() {
        for (content, viewport, length) in [(1000, 30, 200), (7, 3, 97), (123_456, 17, 640)] {
            let bar = Scrollbar::vertical(Rect::new(0, 0, 10, length), content, viewport, 0);
            let hold = bar.press(5.0, 1.0).expect("on the thumb").hold;
            let mut last = 0;
            for y in -20..length + 20 {
                let offset = hold.offset(bar, 5.0, f64::from(y));
                assert!((0..=content - viewport).contains(&offset));
                assert!(offset >= last, "a thumb dragged down never scrolls up");
                last = offset;
            }
            assert_eq!(last, content - viewport, "and the bottom is reachable");
        }
    }

    #[test]
    fn a_scrollbar_is_drawn_in_its_look_and_only_when_shown() {
        let mut bytes = vec![0_u8; 40 * 40 * 4];
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 1);
        canvas.clear(0xff000000);
        let track = Rect::new(30, 0, 10, 40);
        let look = Look {
            track: Some(0xff222222),
            thumb: 0xffcccccc,
            radius: 0,
        };
        Scrollbar::vertical(track, 10, 20, 0).paint(&mut canvas, look);
        assert_eq!(
            canvas.pixel(35, 5),
            0xff000000,
            "nothing to scroll, nothing drawn"
        );
        let bar = Scrollbar::vertical(track, 80, 20, 0);
        bar.paint(&mut canvas, look);
        assert_eq!(canvas.pixel(35, 5), 0xffcccccc, "the thumb at the top");
        assert_eq!(canvas.pixel(35, 35), 0xff222222, "and the track below it");
        assert_eq!(canvas.pixel(29, 5), 0xff000000, "and nothing beside it");
        canvas.clear(0xff000000);
        bar.paint_faded(&mut canvas, look, 0.0);
        assert_eq!(canvas.pixel(35, 5), 0xff000000);
        assert_eq!(canvas.pixel(35, 35), 0xff000000);
        bar.paint_faded(&mut canvas, look, 0.5);
        // The thumb is laid over the faded track, which is laid over black.
        assert_eq!(canvas.pixel(35, 5), 0xff6f6f6f);
        assert_eq!(canvas.pixel(35, 35), 0xff111111);
    }

    #[test]
    fn a_scaled_look_on_a_buffer_pixel_canvas_draws_the_logical_thumb() {
        let paint = |scale: i32, track: Rect, look: Look| {
            let mut bytes = vec![0_u8; 40 * 80 * 4];
            let mut canvas = Canvas::new(&mut bytes, 40, 80, scale);
            canvas.clear(0xff000000);
            // A thumb longer than the least a pointer can hold in either
            // unit: that least is counted in whatever unit the track is laid
            // out in, so a shorter thumb is a different thumb in the two.
            Scrollbar::vertical(track, 80, 60, 10).paint(&mut canvas, look);
            bytes
        };
        let logical = paint(2, Rect::new(10, 0, 10, 40), Look::standard());
        let buffer = paint(1, Rect::new(20, 0, 20, 80), Look::standard().scaled(2));
        assert!(logical == buffer, "the two thumbs differ");
        assert_eq!(Look::standard().scaled(0), Look::standard());
    }

    #[test]
    fn a_lit_thumb_takes_a_buttons_tint_and_leaves_its_track_alone() {
        let look = Look {
            track: Some(0xff222222),
            thumb: 0xff404040,
            radius: 2,
        };
        let lit = look.lit();
        assert_eq!(lit.thumb, seeddesk_ui::hover_tint_argb(look.thumb));
        assert_ne!(
            lit.thumb, look.thumb,
            "a lit thumb is told from one at rest"
        );
        assert_eq!((lit.track, lit.radius), (look.track, look.radius));
        let mut bytes = vec![0_u8; 40 * 40 * 4];
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 1);
        Scrollbar::vertical(Rect::new(30, 0, 10, 40), 80, 20, 0).paint(&mut canvas, lit);
        assert_eq!(canvas.pixel(35, 5), lit.thumb);
        assert_eq!(canvas.pixel(35, 35), 0xff222222);
    }

    #[test]
    fn a_raised_thumb_stands_out_of_its_track_and_only_when_shown() {
        let bevel = Bevel {
            thickness: 1,
            light: 0xffeeeeee,
            shadow: 0xff111111,
        };
        let mut bytes = vec![0_u8; 40 * 40 * 4];
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 1);
        canvas.clear(0xff000000);
        let track = Rect::new(30, 0, 10, 40);
        let look = Look {
            track: Some(0xff222222),
            thumb: 0xff444444,
            radius: 3,
        };
        Scrollbar::vertical(track, 10, 20, 0).paint_raised(&mut canvas, look, bevel);
        assert_eq!(canvas.pixel(35, 35), 0xff000000, "nothing to scroll");
        let bar = Scrollbar::vertical(track, 80, 20, 0);
        bar.paint_raised(&mut canvas, look.lit(), bevel);
        assert_eq!(canvas.pixel(30, 0), bevel.light, "a square corner, lit");
        assert_eq!(canvas.pixel(35, bar.thumb.bottom() - 1), bevel.shadow);
        assert_eq!(canvas.pixel(35, 5), look.lit().thumb, "the face, lit");
        assert_eq!(canvas.pixel(35, 35), 0xff222222, "and the track below");
    }
}

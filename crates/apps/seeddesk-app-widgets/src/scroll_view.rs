//! Shared scroll state parameterized by caller unit (rows, lines, or pixels) so row-scrolling views
//! stay aligned; Extent is passed on every call rather than cached so layout changes cannot leave
//! stale bounds.

use smithay_client_toolkit::seat::pointer::AxisScroll;

use crate::geom::Rect;
use crate::keys::Key;
use crate::scrollbar::{Hold, Look, Scrollbar};

/// One-axis wheel turn (discrete notches) or touchpad stroke (pixel distance, no notches); positive
/// is down or right.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Wheel {
    pub notches: i32,
    pub pixels: f64,
}

impl Wheel {
    #[must_use]
    pub fn of(axis: &AxisScroll) -> Self {
        Self {
            notches: axis.discrete,
            pixels: axis.absolute,
        }
    }

    #[must_use]
    pub const fn notches(notches: i32) -> Self {
        Self {
            notches,
            pixels: 0.0,
        }
    }

    #[must_use]
    pub const fn pixels(pixels: f64) -> Self {
        Self { notches: 0, pixels }
    }

    /// Converts this event into scroll units given `notch` units per wheel notch and `unit` pixels
    /// per scroll unit (row height, or 1.0 for pixel views), scaling touchpad strokes to keep
    /// content under the fingers.
    #[must_use]
    pub fn distance(self, notch: usize, unit: f64) -> isize {
        if self.notches != 0 {
            let notch = isize::try_from(notch).unwrap_or(isize::MAX);
            return isize::try_from(self.notches)
                .unwrap_or(0)
                .saturating_mul(notch);
        }
        if !self.pixels.is_finite() || !unit.is_finite() || unit <= 0.0 {
            return 0;
        }
        let units = (self.pixels / unit).trunc();
        units.clamp(isize::MIN as f64, isize::MAX as f64) as isize
    }
}

/// Converts continuous packets without losing signed sub-unit distance.
/// Finite, positive units and canonical float bits preserve `Copy` and `Eq`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WheelAccumulator {
    unit_bits: u64,
    remainder_bits: u64,
}

impl WheelAccumulator {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            unit_bits: 0,
            remainder_bits: 0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn distance(&mut self, wheel: Wheel, notch: usize, unit: f64) -> isize {
        if !unit.is_finite() || unit <= 0.0 || !wheel.pixels.is_finite() {
            self.reset();
            return 0;
        }
        if wheel.notches != 0 {
            self.reset();
            return wheel.distance(notch, unit);
        }
        if self.unit_bits != unit.to_bits() {
            self.reset();
            self.unit_bits = unit.to_bits();
        }
        let total = f64::from_bits(self.remainder_bits) + wheel.pixels;
        let units = (total / unit).trunc();
        if !total.is_finite()
            || !units.is_finite()
            || units < isize::MIN as f64
            || units >= isize::MAX as f64
        {
            self.reset();
            // Finite strokes retain the stateless conversion's saturation,
            // including when their sum or unit conversion overflows. No
            // unrepresentable remainder is carried into the next packet.
            return if total.is_sign_negative() {
                isize::MIN
            } else {
                isize::MAX
            };
        }
        let remainder = total % unit;
        self.remainder_bits = if remainder == 0.0 {
            0
        } else {
            remainder.to_bits()
        };
        units as isize
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Extent {
    pub content: usize,
    pub viewport: usize,
}

impl Extent {
    #[must_use]
    pub const fn new(content: usize, viewport: usize) -> Self {
        Self { content, viewport }
    }

    #[must_use]
    pub fn pixels(content: i32, viewport: i32) -> Self {
        let length = |pixels: i32| usize::try_from(pixels).unwrap_or(0);
        Self::new(length(content), length(viewport))
    }

    #[must_use]
    pub const fn furthest(self) -> usize {
        self.content.saturating_sub(self.viewport)
    }

    #[must_use]
    pub const fn scrolls(self) -> bool {
        self.furthest() > 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollView {
    offset: usize,
    hold: Option<Hold>,
    wheel: WheelAccumulator,
    wheel_extent: Option<Extent>,
}

impl ScrollView {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            offset: 0,
            hold: None,
            wheel: WheelAccumulator::new(),
            wheel_extent: None,
        }
    }

    /// Scrolled to `offset`, as a window restores where it was. The offset is
    /// taken as it is and kept within the content by the first call that is
    /// told the content's extent.
    #[must_use]
    pub const fn at(offset: usize) -> Self {
        Self {
            offset,
            hold: None,
            wheel: WheelAccumulator::new(),
            wheel_extent: None,
        }
    }

    #[must_use]
    pub const fn offset(self) -> usize {
        self.offset
    }

    #[must_use]
    pub fn pixels(self) -> i32 {
        i32::try_from(self.offset).unwrap_or(i32::MAX)
    }

    /// How far it would be scrolled within `extent`, without moving it: what
    /// a layout reads when the window may have grown since the offset was
    /// last kept within its content.
    #[must_use]
    pub fn within(self, extent: Extent) -> usize {
        self.offset.min(extent.furthest())
    }

    pub fn set(&mut self, offset: usize, extent: Extent) -> bool {
        self.reset_wheel();
        let before = self.offset;
        self.offset = offset.min(extent.furthest());
        self.offset != before
    }

    pub fn clamp(&mut self, extent: Extent) -> bool {
        self.wheel_content(extent);
        let before = self.offset;
        self.offset = self.offset.min(extent.furthest());
        if self.offset != before {
            self.reset_wheel();
        }
        self.offset != before
    }

    pub fn reset(&mut self) -> bool {
        self.reset_wheel();
        let before = self.offset;
        self.offset = 0;
        self.offset != before
    }

    pub fn scroll_by(&mut self, delta: isize, extent: Extent) -> bool {
        let target = if delta < 0 {
            self.offset.saturating_sub(delta.unsigned_abs())
        } else {
            self.offset.saturating_add(delta.unsigned_abs())
        };
        self.set(target, extent)
    }

    pub fn wheel(&mut self, wheel: Wheel, notch: usize, unit: f64, extent: Extent) -> bool {
        self.wheel_with_stride(wheel, notch, unit, 1, extent)
    }

    /// Scroll a pixel view in whole `line_height` units, retaining sub-line
    /// touchpad packets until they form a line.
    pub fn wheel_lines(
        &mut self,
        wheel: Wheel,
        notch: usize,
        line_height: usize,
        extent: Extent,
    ) -> bool {
        let line = line_height.max(1);
        self.offset = self.within(extent) / line * line;
        self.wheel_with_stride(wheel, notch, line as f64, line, extent)
    }

    fn wheel_with_stride(
        &mut self,
        wheel: Wheel,
        notch: usize,
        unit: f64,
        stride: usize,
        extent: Extent,
    ) -> bool {
        self.wheel_content(extent);
        let delta = self
            .wheel
            .distance(wheel, notch, unit)
            .saturating_mul(isize::try_from(stride).unwrap_or(isize::MAX));
        let before = self.offset;
        let target = self.offset.saturating_add_signed(delta);
        self.offset = target.min(extent.furthest());
        let direction = if wheel.notches != 0 {
            f64::from(wheel.notches)
        } else {
            wheel.pixels
        };
        if (direction < 0.0 && self.offset == 0)
            || (direction > 0.0 && self.offset == extent.furthest())
        {
            self.wheel.reset();
        }
        self.offset != before
    }

    /// Resets touchpad gesture state; idle clamp() intentionally leaves it intact.
    pub fn reset_wheel(&mut self) {
        self.wheel.reset();
        self.wheel_extent = None;
    }

    fn wheel_content(&mut self, extent: Extent) {
        if self.wheel_extent != Some(extent) {
            self.wheel.reset();
            self.wheel_extent = Some(extent);
        }
    }

    pub fn page_by(&mut self, pages: isize, overlap: usize, extent: Extent) -> bool {
        let page = extent.viewport.saturating_sub(overlap).max(1);
        let distance = page.saturating_mul(pages.unsigned_abs());
        let distance = isize::try_from(distance).unwrap_or(isize::MAX);
        self.scroll_by(if pages < 0 { -distance } else { distance }, extent)
    }

    pub fn key(&mut self, key: Key, step: usize, extent: Extent) -> Option<bool> {
        let step = isize::try_from(step).unwrap_or(isize::MAX);
        Some(match key {
            Key::Up => self.scroll_by(-step, extent),
            Key::Down => self.scroll_by(step, extent),
            Key::PageUp => self.page_by(-1, 0, extent),
            Key::PageDown => self.page_by(1, 0, extent),
            Key::Home => self.set(0, extent),
            Key::End => self.set(extent.furthest(), extent),
            _ => return None,
        })
    }

    #[must_use]
    pub fn shows(self, start: usize, length: usize, extent: Extent) -> bool {
        let offset = self.within(extent);
        start >= offset && start.saturating_add(length) <= offset.saturating_add(extent.viewport)
    }

    /// Bring the span from `start`, `length` long, into the window, moving as
    /// little as possible: a span above the window comes to its top, one
    /// below it to its bottom. A span longer than the window shows its start.
    pub fn reveal(&mut self, start: usize, length: usize, extent: Extent) -> bool {
        let offset = self.within(extent);
        let end = start.saturating_add(length);
        let target = if start < offset || length > extent.viewport {
            start
        } else if end > offset.saturating_add(extent.viewport) {
            end - extent.viewport
        } else {
            offset
        };
        self.set(target, extent)
    }

    #[must_use]
    pub fn bar(self, track: Rect, extent: Extent) -> Scrollbar {
        Scrollbar::vertical(
            track,
            count(extent.content),
            count(extent.viewport),
            count(self.within(extent)),
        )
    }

    #[must_use]
    pub fn bar_across(self, track: Rect, extent: Extent) -> Scrollbar {
        Scrollbar::horizontal(
            track,
            count(extent.content),
            count(extent.viewport),
            count(self.within(extent)),
        )
    }

    /// Handles a pointer press on `bar`: grabs the thumb if hit, or jumps the thumb to the pointer
    /// on the track; returns `false` if outside the bar.
    pub fn press(&mut self, bar: Scrollbar, x: f64, y: f64, extent: Extent) -> bool {
        let Some(press) = bar.press(x, y) else {
            return false;
        };
        self.hold = Some(press.hold);
        if let Some(offset) = press.offset {
            self.set(usize::try_from(offset).unwrap_or(0), extent);
        }
        true
    }

    /// Handles a pointer press on `bar` for paged lists: grabs the thumb if hit, or pages by
    /// viewport minus `overlap` toward the pointer on the track; returns `false` if outside the
    /// bar.
    pub fn press_paging(
        &mut self,
        bar: Scrollbar,
        x: f64,
        y: f64,
        overlap: usize,
        extent: Extent,
    ) -> bool {
        let Some(press) = bar.press(x, y) else {
            return false;
        };
        match press.offset {
            None => self.hold = Some(press.hold),
            Some(towards) => {
                let here = i64::try_from(self.within(extent)).unwrap_or(i64::MAX);
                self.page_by(if towards > here { 1 } else { -1 }, overlap, extent);
            }
        }
        true
    }

    pub fn drag(&mut self, bar: Scrollbar, x: f64, y: f64, extent: Extent) -> bool {
        let Some(hold) = self.hold else {
            return false;
        };
        let offset = usize::try_from(hold.offset(bar, x, y)).unwrap_or(0);
        self.set(offset, extent)
    }

    pub fn release(&mut self) -> bool {
        self.hold.take().is_some()
    }

    #[must_use]
    pub const fn held(self) -> bool {
        self.hold.is_some()
    }

    #[must_use]
    pub const fn look(self, look: Look, pointed_at: bool) -> Look {
        if pointed_at || self.held() {
            look.lit()
        } else {
            look
        }
    }
}

fn count(length: usize) -> i64 {
    i64::try_from(length).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {

    #[test]
    fn pixel_message_wheels_retain_small_packets_and_move_whole_lines() {
        let mut view = super::ScrollView::new();
        let extent = super::Extent::new(1600, 160);
        assert!(!view.wheel_lines(super::Wheel::pixels(5.0), 3, 16, extent));
        assert!(!view.wheel_lines(super::Wheel::pixels(5.0), 3, 16, extent));
        assert!(!view.wheel_lines(super::Wheel::pixels(5.0), 3, 16, extent));
        assert!(view.wheel_lines(super::Wheel::pixels(5.0), 3, 16, extent));
        assert_eq!(view.offset(), 16);
        assert!(view.wheel_lines(super::Wheel::notches(1), 3, 16, extent));
        assert_eq!(view.offset(), 64);
        view.set(usize::MAX, extent);
        assert!(view.wheel_lines(super::Wheel::notches(-1), 3, 16, extent));
        assert_eq!(view.offset(), extent.furthest() - 48);
    }
    use super::{Extent, ScrollView, Wheel, WheelAccumulator};
    use crate::geom::Rect;
    use crate::keys::Key;
    use crate::scrollbar::Look;

    const LIST: Extent = Extent::new(100, 10);

    #[test]
    fn continuous_packets_keep_signed_remainders_and_real_notches_clear_them() {
        let mut wheel = WheelAccumulator::new();
        assert_eq!(
            (0..100)
                .map(|_| wheel.distance(Wheel::pixels(15.0), 3, 24.0))
                .sum::<isize>(),
            62
        );
        assert_eq!(f64::from_bits(wheel.remainder_bits), 12.0);
        assert_eq!(wheel.distance(Wheel::pixels(-15.0), 3, 24.0), 0);
        assert_eq!(f64::from_bits(wheel.remainder_bits), -3.0);
        assert_eq!(wheel.distance(Wheel::pixels(-21.0), 3, 24.0), -1);
        wheel.distance(Wheel::pixels(15.0), 3, 24.0);
        assert_eq!(wheel.distance(Wheel::notches(1), 3, 24.0), 3);
        assert_eq!(wheel.remainder_bits, 0);
        wheel.distance(Wheel::pixels(15.0), 3, 24.0);
        assert_eq!(
            wheel.distance(Wheel::pixels(15.0), 3, 30.0),
            0,
            "unit change drops the old fraction"
        );
        wheel.reset();
        assert_eq!(wheel, WheelAccumulator::new());
    }

    #[test]
    fn invalid_continuous_input_resets_without_emitting_distance() {
        for (pixels, unit) in [
            (f64::NAN, 24.0),
            (f64::INFINITY, 24.0),
            (15.0, f64::NAN),
            (15.0, f64::INFINITY),
            (15.0, 0.0),
            (15.0, -24.0),
        ] {
            let mut wheel = WheelAccumulator::new();
            wheel.distance(Wheel::pixels(15.0), 3, 24.0);
            assert_eq!(wheel.distance(Wheel::pixels(pixels), 3, unit), 0);
            assert_eq!(wheel, WheelAccumulator::new());
        }
    }

    #[test]
    fn large_finite_strokes_saturate_and_clear_the_remainder() {
        for unit in [1.0, f64::MIN_POSITIVE, f64::MAX] {
            for pixels in [f64::MAX, -f64::MAX] {
                let mut wheel = WheelAccumulator::new();
                wheel.distance(Wheel::pixels(pixels / 2.0), 3, unit);
                if unit == f64::MAX {
                    // A finite input may overflow when added to a retained
                    // sub-unit distance, even before conversion to units.
                    assert_eq!(
                        wheel.distance(Wheel::pixels(pixels), 3, unit),
                        if pixels < 0.0 { isize::MIN } else { isize::MAX }
                    );
                } else {
                    assert_eq!(
                        wheel.distance(Wheel::pixels(pixels), 3, unit),
                        Wheel::pixels(pixels).distance(3, unit)
                    );
                }
                assert_eq!(wheel, WheelAccumulator::new());
            }
        }
        let mut view = ScrollView::at(45);
        assert!(view.wheel(Wheel::pixels(f64::MAX), 3, 1.0, LIST));
        assert_eq!(view.offset(), LIST.furthest());
        assert!(view.wheel(Wheel::pixels(-f64::MAX), 3, 1.0, LIST));
        assert_eq!(view.offset(), 0);
    }

    #[test]
    fn view_accumulation_survives_idle_clamps_and_resets_at_both_ends() {
        let mut view = ScrollView::new();
        for _ in 0..100 {
            view.wheel(Wheel::pixels(15.0), 3, 24.0, LIST);
            view.clamp(LIST);
        }
        assert_eq!(view.offset(), 62);
        assert_eq!(f64::from_bits(view.wheel.remainder_bits), 12.0);
        view.set(0, LIST);
        assert!(!view.wheel(Wheel::pixels(-15.0), 3, 24.0, LIST));
        assert!(!view.wheel(Wheel::pixels(15.0), 3, 24.0, LIST));
        assert!(view.wheel(Wheel::pixels(15.0), 3, 24.0, LIST));
        view.set(LIST.furthest(), LIST);
        assert!(!view.wheel(Wheel::pixels(15.0), 3, 24.0, LIST));
        assert!(!view.wheel(Wheel::pixels(-15.0), 3, 24.0, LIST));
        assert!(view.wheel(Wheel::pixels(-15.0), 3, 24.0, LIST));
        view.reset();
        view.wheel(Wheel::pixels(15.0), 3, 24.0, LIST);
        view.clamp(Extent::new(101, 10));
        assert!(!view.wheel(Wheel::pixels(15.0), 3, 24.0, Extent::new(101, 10)));
        view.scroll_by(1, LIST);
        assert!(!view.wheel(Wheel::pixels(15.0), 3, 24.0, LIST));
    }

    #[test]
    fn nothing_moves_past_either_end() {
        let mut view = ScrollView::new();
        assert!(!view.scroll_by(-5, LIST), "already at the start");
        assert!(view.scroll_by(500, LIST));
        assert_eq!(view.offset(), 90, "the last row stands at the bottom");
        assert!(!view.scroll_by(1, LIST));
        assert!(view.scroll_by(isize::MIN, LIST));
        assert_eq!(view.offset(), 0);
        assert!(view.set(usize::MAX, LIST));
        assert_eq!(view.offset(), 90);
    }

    #[test]
    fn content_that_fits_never_scrolls() {
        for extent in [Extent::new(10, 10), Extent::new(3, 10), Extent::default()] {
            let mut view = ScrollView::new();
            assert!(!extent.scrolls());
            assert!(!view.scroll_by(4, extent));
            assert!(!view.wheel(Wheel::notches(3), 3, 24.0, extent));
            assert_eq!(view.offset(), 0);
        }
    }

    #[test]
    fn a_window_that_grows_or_content_that_shrinks_pulls_the_offset_back() {
        let mut view = ScrollView::new();
        view.set(90, LIST);
        assert_eq!(view.within(Extent::new(100, 40)), 60, "read without moving");
        assert_eq!(view.offset(), 90);
        assert!(view.clamp(Extent::new(100, 40)));
        assert_eq!(view.offset(), 60);
        assert!(view.clamp(Extent::new(20, 40)));
        assert_eq!(view.offset(), 0);
        assert!(
            !view.clamp(Extent::new(20, 40)),
            "and stays put once it fits"
        );
        let restored = ScrollView::at(1000);
        assert_eq!(restored.within(LIST), 90);
    }

    #[test]
    fn the_wheel_turns_a_step_a_notch_either_way() {
        let mut view = ScrollView::new();
        assert!(view.wheel(Wheel::notches(2), 3, 24.0, LIST));
        assert_eq!(view.offset(), 6);
        assert!(view.wheel(Wheel::notches(-1), 3, 24.0, LIST));
        assert_eq!(view.offset(), 3);
        assert!(!view.wheel(Wheel::default(), 3, 24.0, LIST));
        assert!(view.wheel(Wheel::notches(i32::MIN), usize::MAX, 24.0, LIST));
        assert_eq!(view.offset(), 0);
        assert!(view.wheel(Wheel::notches(i32::MAX), usize::MAX, 24.0, LIST));
        assert_eq!(view.offset(), 90);
    }

    #[test]
    fn a_touchpad_moves_the_view_as_far_as_it_was_stroked() {
        assert_eq!(Wheel::pixels(50.0).distance(3, 24.0), 2, "whole rows");
        assert_eq!(Wheel::pixels(-50.0).distance(3, 24.0), -2);
        assert_eq!(Wheel::pixels(10.0).distance(3, 24.0), 0, "less than a row");
        assert_eq!(
            Wheel::pixels(37.6).distance(40, 1.0),
            37,
            "a page of pixels"
        );
        assert_eq!(Wheel::pixels(f64::NAN).distance(3, 24.0), 0);
        assert_eq!(Wheel::pixels(f64::INFINITY).distance(3, 24.0), 0);
        assert_eq!(Wheel::pixels(9.0).distance(3, 0.0), 0);
        let axis = super::AxisScroll {
            discrete: -1,
            absolute: -15.0,
            ..super::AxisScroll::default()
        };
        assert_eq!(Wheel::of(&axis).distance(3, 24.0), -3, "a notch is a notch");
        let mut view = ScrollView::new();
        assert!(view.wheel(Wheel::pixels(240.0), 3, 24.0, LIST));
        assert_eq!(view.offset(), 10);
    }

    #[test]
    fn a_page_keeps_some_of_the_last_one_in_sight() {
        let mut view = ScrollView::new();
        assert!(view.page_by(1, 1, LIST));
        assert_eq!(view.offset(), 9, "the last row of one page heads the next");
        assert!(view.page_by(-1, 0, LIST));
        assert_eq!(view.offset(), 0);
        let mut tiny = ScrollView::new();
        assert!(
            tiny.page_by(1, 50, Extent::new(100, 1)),
            "never a page of nothing"
        );
        assert_eq!(tiny.offset(), 1);
    }

    #[test]
    fn the_keys_move_by_a_step_a_page_and_to_the_ends() {
        let mut view = ScrollView::new();
        assert_eq!(view.key(Key::Down, 2, LIST), Some(true));
        assert_eq!(view.offset(), 2);
        assert_eq!(view.key(Key::PageDown, 2, LIST), Some(true));
        assert_eq!(view.offset(), 12, "a whole window");
        assert_eq!(view.key(Key::End, 2, LIST), Some(true));
        assert_eq!(view.offset(), 90);
        assert_eq!(view.key(Key::PageUp, 2, LIST), Some(true));
        assert_eq!(view.offset(), 80);
        assert_eq!(view.key(Key::Up, 2, LIST), Some(true));
        assert_eq!(view.offset(), 78);
        assert_eq!(view.key(Key::Home, 2, LIST), Some(true));
        assert_eq!(view.key(Key::Home, 2, LIST), Some(false));
        assert_eq!(
            view.key(Key::Enter, 2, LIST),
            None,
            "not a key of the view's"
        );
    }

    #[test]
    fn revealing_moves_as_little_as_it_can() {
        let mut view = ScrollView::new();
        assert!(!view.reveal(4, 1, LIST), "already in sight");
        assert!(view.reveal(15, 1, LIST));
        assert_eq!(view.offset(), 6, "a row below comes to the bottom");
        assert!(view.shows(15, 1, LIST));
        assert!(!view.shows(16, 1, LIST));
        assert!(view.reveal(2, 1, LIST));
        assert_eq!(view.offset(), 2, "a row above comes to the top");
        assert!(view.reveal(30, 25, LIST));
        assert_eq!(
            view.offset(),
            30,
            "a span longer than the window shows its start"
        );
        assert!(view.reveal(99, 1, LIST));
        assert_eq!(view.offset(), 90);
        assert!(!view.reveal(500, 1, LIST), "past the end is the end");
    }

    #[test]
    fn pixel_lengths_that_came_out_negative_are_nothing() {
        assert_eq!(Extent::pixels(-5, 30), Extent::new(0, 30));
        assert_eq!(Extent::pixels(400, -1), Extent::new(400, 0));
        let mut page = ScrollView::new();
        page.set(250, Extent::pixels(400, 100));
        assert_eq!(page.pixels(), 250);
        assert_eq!(ScrollView::at(usize::MAX).pixels(), i32::MAX);
    }

    #[test]
    fn its_scrollbar_is_laid_out_from_the_same_offset() {
        let track = Rect::new(100, 0, 10, 200);
        let mut view = ScrollView::new();
        assert!(!view.bar(track, Extent::new(5, 10)).is_shown());
        view.set(90, LIST);
        let bar = view.bar(track, LIST);
        assert_eq!(
            bar.thumb.bottom(),
            track.bottom(),
            "at the end, the thumb at the end"
        );
        // A window that grew since: drawn where it would be, not past the end.
        let grown = ScrollView::at(95).bar(track, LIST);
        assert_eq!(grown, bar);
        let across = view.bar_across(Rect::new(0, 50, 200, 8), LIST);
        assert_eq!(across.thumb.right(), 200);
    }

    #[test]
    fn a_held_thumb_follows_the_pointer_until_it_is_let_go() {
        let track = Rect::new(100, 0, 10, 200);
        let mut view = ScrollView::new();
        let bar = view.bar(track, LIST);
        assert!(
            !view.press(bar, 50.0, 5.0, LIST),
            "beside the bar is not on it"
        );
        assert!(!view.held());
        assert!(view.press(bar, 105.0, 5.0, LIST), "on the thumb");
        assert!(view.held());
        assert_eq!(view.offset(), 0, "taking hold moves nothing");
        assert!(view.drag(view.bar(track, LIST), 105.0, 105.0, LIST));
        assert!(
            view.offset() > 40 && view.offset() < 60,
            "{}",
            view.offset()
        );
        assert!(view.drag(view.bar(track, LIST), -300.0, 9000.0, LIST));
        assert_eq!(view.offset(), 90, "wherever the pointer went");
        assert!(view.release());
        assert!(!view.release());
        assert!(
            !view.drag(view.bar(track, LIST), 105.0, 0.0, LIST),
            "let go"
        );
        assert_eq!(view.offset(), 90);
    }

    #[test]
    fn a_press_on_the_track_brings_the_thumb_to_the_pointer() {
        let track = Rect::new(100, 0, 10, 200);
        let mut view = ScrollView::new();
        assert!(view.press(view.bar(track, LIST), 105.0, 199.0, LIST));
        assert_eq!(view.offset(), 90);
        assert!(view.held(), "and holds it there");
    }

    #[test]
    fn a_list_read_a_page_at_a_time_turns_a_page_towards_a_press_beside_the_thumb() {
        let track = Rect::new(100, 0, 10, 200);
        let mut view = ScrollView::new();
        let bar = view.bar(track, LIST);
        assert!(
            !view.press_paging(bar, 50.0, 199.0, 2, LIST),
            "not the bar's"
        );
        assert!(view.press_paging(bar, 105.0, 199.0, 2, LIST));
        assert_eq!(view.offset(), 8, "a page, keeping two rows in sight");
        assert!(!view.held(), "and nothing is held");
        assert!(view.press_paging(view.bar(track, LIST), 105.0, 199.0, 2, LIST));
        assert_eq!(view.offset(), 16);
        assert!(view.press_paging(view.bar(track, LIST), 105.0, 0.0, 2, LIST));
        assert_eq!(view.offset(), 8, "back up towards a press above it");
        let thumb = view.bar(track, LIST).thumb;
        let on = f64::from(thumb.y + 1);
        assert!(view.press_paging(view.bar(track, LIST), 105.0, on, 2, LIST));
        assert!(view.held(), "the thumb itself is taken hold of");
        assert_eq!(view.offset(), 8, "where it was");
    }

    #[test]
    fn a_held_or_pointed_at_thumb_is_lit() {
        let track = Rect::new(100, 0, 10, 200);
        let mut view = ScrollView::new();
        assert_eq!(view.look(Look::standard(), false), Look::standard());
        assert_eq!(view.look(Look::standard(), true), Look::standard().lit());
        view.press(view.bar(track, LIST), 105.0, 5.0, LIST);
        assert_eq!(view.look(Look::standard(), false), Look::standard().lit());
    }
}

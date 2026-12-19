//! A bounded set of pixel rectangles of one buffer: what changed in it.
//!
//! The broker and its render daemon both keep what of a client's pixels is
//! still to be copied as one of these. Adding to a region never loses a
//! pixel: past [`MAX_PIXEL_RECTS`] rectangles are joined, which copies more
//! than changed and never less.

use serde::{Deserialize, Serialize};

/// The most rectangles one region holds and one message names.
pub const MAX_PIXEL_RECTS: usize = 16;

/// A rectangle of whole pixels, from the buffer's top left corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PixelRect {
    #[must_use]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    const fn right(self) -> u32 {
        self.x.saturating_add(self.width)
    }

    const fn bottom(self) -> u32 {
        self.y.saturating_add(self.height)
    }

    #[must_use]
    pub const fn area(self) -> u64 {
        self.width as u64 * self.height as u64
    }

    fn overlaps(self, other: Self) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self::new(
            x,
            y,
            self.right().max(other.right()) - x,
            self.bottom().max(other.bottom()) - y,
        )
    }

    fn clamped(self, [width, height]: [u32; 2]) -> Self {
        let x = self.x.min(width);
        let y = self.y.min(height);
        Self::new(
            x,
            y,
            self.right().min(width) - x,
            self.bottom().min(height) - y,
        )
    }
}

/// Some of the pixels of a buffer of one size, as at most
/// [`MAX_PIXEL_RECTS`] rectangles that are inside it, not empty and do not
/// overlap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PixelRegion {
    size: [u32; 2],
    rects: Vec<PixelRect>,
}

impl PixelRegion {
    #[must_use]
    pub const fn empty(width: u32, height: u32) -> Self {
        Self {
            size: [width, height],
            rects: Vec::new(),
        }
    }

    #[must_use]
    pub fn full(width: u32, height: u32) -> Self {
        let mut region = Self::empty(width, height);
        region.add_everything();
        region
    }

    /// The rectangles, in no particular order.
    #[must_use]
    pub fn rects(&self) -> &[PixelRect] {
        &self.rects
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    #[must_use]
    pub fn is_full(&self) -> bool {
        self.rects.first() == Some(&self.whole())
    }

    pub fn clear(&mut self) {
        self.rects.clear();
    }

    fn whole(&self) -> PixelRect {
        PixelRect::new(0, 0, self.size[0], self.size[1])
    }

    pub fn add_everything(&mut self) {
        self.rects.clear();
        let whole = self.whole();
        if whole.area() > 0 {
            self.rects.push(whole);
        }
    }

    pub fn add(&mut self, rect: PixelRect) {
        let rect = rect.clamped(self.size);
        if rect.area() == 0 {
            return;
        }
        self.join(rect);
        while self.rects.len() > MAX_PIXEL_RECTS {
            self.join_cheapest();
        }
    }

    pub fn add_region(&mut self, other: &Self) {
        for &rect in &other.rects {
            self.add(rect);
        }
    }

    /// Adds `rect`, joined with whatever it overlaps or leaves no gap to.
    fn join(&mut self, mut rect: PixelRect) {
        while let Some(index) = self.rects.iter().position(|&held| {
            held.overlaps(rect) || held.union(rect).area() <= held.area() + rect.area()
        }) {
            rect = rect.union(self.rects.swap_remove(index));
        }
        self.rects.push(rect);
    }

    /// Joins the two rectangles whose join adds the fewest pixels.
    fn join_cheapest(&mut self) {
        let mut cheapest: Option<(u64, usize, usize)> = None;
        for (first, &one) in self.rects.iter().enumerate() {
            for (second, &other) in self.rects.iter().enumerate().skip(first + 1) {
                let added = one.union(other).area() - (one.area() + other.area());
                if cheapest.is_none_or(|(least, ..)| added < least) {
                    cheapest = Some((added, first, second));
                }
            }
        }
        if let Some((_, first, second)) = cheapest {
            // `second` comes after `first`, so taking it out moves neither.
            let other = self.rects.swap_remove(second);
            let one = self.rects.swap_remove(first);
            self.join(one.union(other));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks what every region promises, and answers which pixels it covers.
    fn covered(region: &PixelRegion) -> Vec<bool> {
        let [width, height] = region.size;
        assert!(region.rects.len() <= MAX_PIXEL_RECTS);
        let mut pixels = vec![false; (width * height) as usize];
        for rect in &region.rects {
            assert!(rect.area() > 0);
            assert!(rect.right() <= width && rect.bottom() <= height);
            for y in rect.y..rect.bottom() {
                for x in rect.x..rect.right() {
                    let pixel = &mut pixels[(y * width + x) as usize];
                    assert!(!*pixel, "two rectangles overlap at ({x}, {y})");
                    *pixel = true;
                }
            }
        }
        pixels
    }

    #[test]
    fn rectangles_that_touch_or_overlap_become_one() {
        let mut region = PixelRegion::empty(100, 50);
        assert!(region.is_empty() && !region.is_full());
        region.add(PixelRect::new(10, 10, 5, 5));
        region.add(PixelRect::new(15, 10, 5, 5));
        assert_eq!(region.rects(), [PixelRect::new(10, 10, 10, 5)]);
        region.add(PixelRect::new(12, 12, 1, 1));
        assert_eq!(region.rects(), [PixelRect::new(10, 10, 10, 5)]);
        region.add(PixelRect::new(60, 10, 5, 5));
        assert_eq!(region.rects().len(), 2);
        region.add(PixelRect::new(0, 12, 100, 1));
        assert_eq!(region.rects(), [PixelRect::new(0, 10, 100, 5)]);
        region.add_everything();
        assert!(region.is_full());
        region.clear();
        assert!(region.is_empty());
    }

    #[test]
    fn nothing_outside_the_buffer_is_held() {
        let mut region = PixelRegion::empty(100, 50);
        region.add(PixelRect::new(100, 0, 5, 5));
        region.add(PixelRect::new(0, 60, 5, 5));
        region.add(PixelRect::new(3, 3, 0, 5));
        assert!(region.is_empty());
        region.add(PixelRect::new(90, 40, u32::MAX, u32::MAX));
        assert_eq!(region.rects(), [PixelRect::new(90, 40, 10, 10)]);
        region.add(PixelRect::new(0, 0, u32::MAX, u32::MAX));
        assert!(region.is_full());
        assert!(PixelRegion::full(0, 50).is_empty());
    }

    #[test]
    fn joining_past_the_limit_loses_no_pixel() {
        const SIZE: [u32; 2] = [64, 40];
        let mut state = 1u32;
        let mut random = |below: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) % below
        };
        for _ in 0..40 {
            let mut region = PixelRegion::empty(SIZE[0], SIZE[1]);
            let mut other = PixelRegion::empty(SIZE[0], SIZE[1]);
            let mut wanted = vec![false; (SIZE[0] * SIZE[1]) as usize];
            for round in 0..60 {
                let rect = PixelRect::new(random(70), random(44), 1 + random(4), 1 + random(4));
                if round % 2 == 0 {
                    region.add(rect);
                } else {
                    other.add(rect);
                }
                for y in rect.y..rect.bottom().min(SIZE[1]) {
                    for x in rect.x..rect.right().min(SIZE[0]) {
                        wanted[(y * SIZE[0] + x) as usize] = true;
                    }
                }
            }
            region.add_region(&other);
            let held = covered(&region);
            assert!(wanted
                .iter()
                .zip(&held)
                .all(|(wanted, held)| !wanted || *held));
        }
    }

    /// A few scattered rectangles stay as they are: nothing between them is
    /// copied.
    #[test]
    fn scattered_rectangles_are_kept_apart() {
        let mut region = PixelRegion::empty(1000, 1000);
        for index in 0..MAX_PIXEL_RECTS as u32 {
            region.add(PixelRect::new(index * 50, index * 50, 3, 3));
        }
        assert_eq!(region.rects().len(), MAX_PIXEL_RECTS);
        assert_eq!(
            region.rects().iter().map(|rect| rect.area()).sum::<u64>(),
            9 * MAX_PIXEL_RECTS as u64
        );
        region.add(PixelRect::new(990, 0, 3, 3));
        assert_eq!(region.rects().len(), MAX_PIXEL_RECTS);
        covered(&region);
    }
}

//! What one undo step keeps of the picture. An edit inside a box keeps the pixels it replaced
//! there, so a long run of strokes on a large picture fits in the memory the history may take; an
//! edit of the whole picture keeps the picture before it.
//! Undo and redo exchange the kept pixels with the picture's own, which turns a step into the one
//! going back the other way without any memory for it.

use crate::geom::Rect;
use crate::image::Image;
use crate::messages::Notice;

#[derive(Clone, Debug)]
pub enum StepImage {
    Whole(Image),
    /// The pixels of `area` as they were, row by row. Nothing outside it may have changed since
    /// without a step of its own.
    Patch {
        area: Rect,
        pixels: Vec<u32>,
    },
}

impl StepImage {
    /// What takes `now` back to `before`, which differs from it inside `area` at most. When there
    /// is no memory for the pixels alone `before` is kept whole, which asks for none.
    pub fn taking_back(before: Image, now: &Image, area: Rect) -> Self {
        if before.bounds() != now.bounds() {
            return Self::Whole(before);
        }
        let area = now.changed_in(&before, area);
        if area == before.bounds() {
            return Self::Whole(before);
        }
        match before.pixels_of(area) {
            Ok(pixels) => Self::Patch { area, pixels },
            Err(_) => Self::Whole(before),
        }
    }

    /// The step of an edit that leaves the picture alone.
    pub const fn unchanged() -> Self {
        Self::Patch {
            area: Rect::EMPTY,
            pixels: Vec::new(),
        }
    }

    pub fn bytes(&self) -> usize {
        match self {
            Self::Whole(image) => image.bytes(),
            Self::Patch { pixels, .. } => std::mem::size_of_val(pixels.as_slice()),
        }
    }

    pub const fn is_patch(&self) -> bool {
        matches!(self, Self::Patch { .. })
    }

    /// Make `image` the picture this step keeps, and this step the one that makes it what it was.
    /// Refused the memory to change pixels something else still holds, neither changes.
    pub fn exchange(&mut self, image: &mut Image) -> Result<(), Notice> {
        match self {
            Self::Whole(kept) => {
                std::mem::swap(kept, image);
                Ok(())
            }
            Self::Patch { area, pixels } => image.exchange(*area, pixels),
        }
    }

    /// The picture as this step keeps it, beside `now`, the picture as it stands after it.
    pub fn picture(&self, now: &Image) -> Result<Image, Notice> {
        let mut image = now.clone();
        self.clone().exchange(&mut image)?;
        Ok(image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{refusal, Paint, Storage, WHITE};
    use crate::test_support::{BLUE, RED};

    fn dotted(at: &[(i32, i32)]) -> Image {
        let mut image = Image::new(40, 30, WHITE).unwrap();
        for (x, y) in at {
            image.set(*x, *y, RED);
        }
        image
    }

    #[test]
    fn a_patch_keeps_the_changed_box_alone_and_goes_both_ways() {
        let before = dotted(&[(1, 1)]);
        let mut now = before.clone();
        now.set(5, 7, BLUE);
        now.set(9, 8, BLUE);
        let after = now.clone();
        let mut step = StepImage::taking_back(before.clone(), &now, now.bounds());
        assert!(matches!(step, StepImage::Patch { area, .. } if area == Rect::new(5, 7, 5, 2)));
        assert_eq!(step.bytes(), 5 * 2 * 4);
        assert_eq!(step.picture(&now).unwrap(), before);
        for _ in 0..3 {
            step.exchange(&mut now).unwrap();
            assert_eq!(now, before);
            step.exchange(&mut now).unwrap();
            assert_eq!(now, after);
        }
    }

    #[test]
    fn a_change_of_every_pixel_or_of_the_size_keeps_the_whole_picture() {
        let before = dotted(&[(3, 3)]);
        let mut filled = before.clone();
        filled.fill(filled.bounds(), BLUE, Paint::Replace).unwrap();
        let larger = Image::new(41, 30, WHITE).unwrap();
        for now in [filled, larger] {
            let mut step = StepImage::taking_back(before.clone(), &now, now.bounds());
            assert!(!step.is_patch());
            assert_eq!(step.bytes(), before.bytes());
            let mut image = now.clone();
            step.exchange(&mut image).unwrap();
            assert_eq!(image, before);
            step.exchange(&mut image).unwrap();
            assert_eq!(image, now);
        }
    }

    #[test]
    fn a_patch_refused_its_memory_keeps_the_picture_it_has_and_a_refused_exchange_changes_nothing()
    {
        let before = dotted(&[]);
        let now = dotted(&[(4, 4)]);
        refusal::refuse(Storage::Patch, 0);
        let mut step = StepImage::taking_back(before.clone(), &now, now.bounds());
        assert!(!refusal::pending());
        assert!(!step.is_patch());
        let mut image = now.clone();
        step.exchange(&mut image).unwrap();
        assert_eq!(image, before);

        let mut step = StepImage::taking_back(before.clone(), &now, now.bounds());
        assert!(step.is_patch());
        // Something else still holds these pixels, as a copy being saved does.
        let mut image = now.clone();
        refusal::refuse(Storage::Pixels, 0);
        assert!(step.exchange(&mut image).is_err());
        assert_eq!(image, now);
        step.exchange(&mut image).unwrap();
        assert_eq!(image, before);
        assert_eq!(now.pixel(4, 4), RED, "what else held them keeps its own");
    }
}

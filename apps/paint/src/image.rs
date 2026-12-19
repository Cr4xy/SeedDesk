//! `Image` stores straight-alpha `0xAARRGGBB` pixels to match PNG and exact colour-picking.
//! Premultiplication is confined to arithmetic mixing (`Image::resampled` and flood-fill edge
//! blending) to avoid dark fringes along transparent edges.

use std::sync::Arc;

use crate::geom::{distance_to_segment, edge_coverage, nearest_on_segment, Rect};
use seeddesk_app_media::picture;

/// The coordinate representation keeps sums and differences inside i32.
pub const MAX_DIMENSION: i32 = 1 << 30;

pub const TRANSPARENT: u32 = 0x0000_0000;
pub const WHITE: u32 = 0xffff_ffff; // theme-ratchet: content

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paint {
    Over,
    /// Written straight into the picture, which is the only way to put
    /// transparency *back* — an eraser cannot blend a hole into anything.
    Replace,
    /// Darkens each channel toward the colour (preserving black writing under yellow) rather than
    /// covering it.
    /// Falls back to `Paint::Over` where the destination is transparent.
    Highlight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flip {
    Across,
    Down,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    width: i32,
    height: i32,
    pixels: Arc<Vec<u32>>,
}

/// What one large allocation holds, so a test can refuse exactly that one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Storage {
    Pixels,
    Mask,
}

fn short_of_memory() -> crate::messages::Notice {
    crate::messages::notice("There is not enough memory for the picture operation.", &[])
}

pub(crate) fn needs_memory(shortfall: &picture::Shortfall) -> crate::messages::Notice {
    use seeddesk_app_services::regional::size;
    let needed = size(shortfall.needed);
    match (shortfall.size, shortfall.free) {
        (Some((width, height)), Some(free)) => crate::messages::notice(
            "This {width} × {height} picture needs about {needed} of memory, but only {free} is free. Close other programs and try again.",
            &[
                ("width", &width.to_string()),
                ("height", &height.to_string()),
                ("needed", &needed),
                ("free", &size(free)),
            ],
        ),
        (None, Some(free)) => crate::messages::notice(
            "This picture needs about {needed} of memory, but only {free} is free. Close other programs and try again.",
            &[("needed", &needed), ("free", &size(free))],
        ),
        (_, None) => {
            crate::messages::notice("There is not enough memory to hold the picture.", &[])
        }
    }
}

fn named_size(width: i32, height: i32) -> Option<(u32, u32)> {
    u32::try_from(width).ok().zip(u32::try_from(height).ok())
}

pub(crate) fn room<T>(
    values: &mut Vec<T>,
    count: usize,
    (width, height): (i32, i32),
) -> Result<(), crate::messages::Notice> {
    picture::memory::reserve(values, count, named_size(width, height))
        .map_err(|shortfall| needs_memory(&shortfall))
}

fn grow<T>(values: &mut Vec<T>, size: (i32, i32)) -> Result<(), crate::messages::Notice> {
    if values.len() == values.capacity() {
        let more = values.capacity().max(16);
        room(values, more, size)?;
    }
    Ok(())
}

/// Checks free memory before allocating `count` elements of `storage` so large ops fail gracefully
/// instead of OOM-killing Paint.
fn reserve<T>(
    values: &mut Vec<T>,
    count: usize,
    storage: Storage,
    (width, height): (i32, i32),
) -> Result<(), crate::messages::Notice> {
    #[cfg(test)]
    if refusal::refuses(storage) {
        return Err(short_of_memory());
    }
    #[cfg(not(test))]
    let _ = storage;
    picture::memory::reserve(values, count, named_size(width, height))
        .map_err(|shortfall| needs_memory(&shortfall))
}

/// Refuse one chosen allocation on this thread, as a machine short of memory
/// would, so a test can see what each operation does when it is refused.
#[cfg(test)]
pub(crate) mod refusal {
    use super::Storage;
    use std::cell::Cell;

    thread_local! {
        static NEXT: Cell<Option<(Storage, usize)>> = const { Cell::new(None) };
    }

    /// Refuse the allocation of `storage` that comes after `skipped` more of
    /// it have been made, and only that one.
    pub fn refuse(storage: Storage, skipped: usize) {
        NEXT.with(|next| next.set(Some((storage, skipped))));
    }

    pub fn pending() -> bool {
        NEXT.with(|next| next.get().is_some())
    }

    pub(super) fn refuses(storage: Storage) -> bool {
        NEXT.with(|next| match next.get() {
            Some((wanted, 0)) if wanted == storage => {
                next.set(None);
                true
            }
            Some((wanted, skipped)) if wanted == storage => {
                next.set(Some((wanted, skipped - 1)));
                false
            }
            _ => false,
        })
    }
}

struct PixelsMut<'a> {
    width: i32,
    height: i32,
    pixels: &'a mut [u32],
}
impl PixelsMut<'_> {
    fn index(&self, x: i32, y: i32) -> Option<usize> {
        (x >= 0 && y >= 0 && x < self.width && y < self.height)
            .then(|| y as usize * self.width as usize + x as usize)
    }
    fn set(&mut self, x: i32, y: i32, colour: u32) {
        if let Some(index) = self.index(x, y) {
            self.pixels[index] = colour;
        }
    }
    fn over(&mut self, x: i32, y: i32, colour: u32, coverage: f64) {
        if let Some(index) = self.index(x, y) {
            self.pixels[index] = blend(self.pixels[index], colour, coverage);
        }
    }
    fn mark(&mut self, x: i32, y: i32, colour: u32, coverage: f64, paint: Paint) {
        match paint {
            Paint::Over => self.over(x, y, colour, coverage),
            Paint::Replace if coverage >= 0.5 => self.set(x, y, colour),
            Paint::Replace => {}
            Paint::Highlight => {
                if let Some(index) = self.index(x, y) {
                    self.pixels[index] = highlight(self.pixels[index], colour, coverage);
                }
            }
        }
    }
}

impl Image {
    pub fn new(width: i32, height: i32, colour: u32) -> Result<Self, crate::messages::Notice> {
        let count = check_size(width, height)?;
        let mut pixels = Vec::new();
        picture::memory::reserve(&mut pixels, count, named_size(width, height))
            .map_err(|shortfall| needs_memory(&shortfall))?;
        pixels.resize(count, colour);
        Ok(Self {
            width,
            height,
            pixels: Arc::new(pixels),
        })
    }

    pub fn from_argb(
        width: i32,
        height: i32,
        pixels: Vec<u32>,
    ) -> Result<Self, crate::messages::Notice> {
        let count = check_size(width, height)?;
        if pixels.len() != count {
            return Err(crate::messages::notice(
                "a {width}x{height} picture needs {count} pixels, not {actual}",
                &[
                    ("width", &(width).to_string()),
                    ("height", &(height).to_string()),
                    ("count", &(count).to_string()),
                    ("actual", &(pixels.len()).to_string()),
                ],
            ));
        }
        Ok(Self {
            width,
            height,
            pixels: Arc::new(pixels),
        })
    }

    pub fn argb(&self) -> &[u32] {
        self.pixels.as_slice()
    }

    pub fn to_rgba(&self) -> Result<Vec<u8>, crate::messages::Notice> {
        let length = self
            .pixels
            .len()
            .checked_mul(4)
            .filter(|length| *length <= isize::MAX as usize)
            .ok_or_else(|| {
                crate::messages::notice("that picture's bytes cannot be represented", &[])
            })?;
        let mut bytes = Vec::new();
        room(&mut bytes, length, (self.width, self.height))?;
        for pixel in self.pixels.iter() {
            bytes.extend_from_slice(&[
                (pixel >> 16) as u8,
                (pixel >> 8) as u8,
                *pixel as u8,
                (pixel >> 24) as u8,
            ]);
        }
        Ok(bytes)
    }

    pub const fn width(&self) -> i32 {
        self.width
    }

    pub const fn height(&self) -> i32 {
        self.height
    }

    pub const fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    /// How much memory this picture takes, which is what bounds the undo
    /// history.
    pub fn bytes(&self) -> usize {
        self.pixels.len() * 4
    }

    /// Match a lifted selection's original picture to its retained history step.
    pub(crate) fn storage_identity(&self) -> *const Vec<u32> {
        Arc::as_ptr(&self.pixels)
    }

    pub fn pixel(&self, x: i32, y: i32) -> u32 {
        self.index(x, y)
            .map_or(TRANSPARENT, |index| self.pixels[index])
    }

    /// Returns a scanline slice with one bounds check per row instead of per pixel, keeping
    /// viewport rendering loops free of bounds checks.
    pub fn row(&self, y: i32) -> Option<&[u32]> {
        if y < 0 || y >= self.height {
            return None;
        }
        let width = usize::try_from(self.width).ok()?;
        let start = usize::try_from(y).ok()?.checked_mul(width)?;
        self.pixels.get(start..start.checked_add(width)?)
    }

    /// Copy-on-write access to pixels shared with history or strokes; if cloning fails for lack of
    /// memory, returns an error leaving the image untouched.
    fn drawing(&mut self) -> Result<PixelsMut<'_>, crate::messages::Notice> {
        self.make_unique()?;
        let pixels = Arc::get_mut(&mut self.pixels).expect("pixels made this picture's own");
        Ok(PixelsMut {
            width: self.width,
            height: self.height,
            pixels: pixels.as_mut_slice(),
        })
    }
    #[cfg(test)]
    pub fn set(&mut self, x: i32, y: i32, colour: u32) {
        if self.index(x, y).is_some() {
            self.drawing()
                .expect("memory for a test picture")
                .set(x, y, colour);
        }
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return None;
        }
        Some((y as usize) * (self.width as usize) + (x as usize))
    }

    #[cfg(test)]
    pub fn over(&mut self, x: i32, y: i32, colour: u32, coverage: f64) {
        if self.index(x, y).is_some() {
            self.drawing()
                .expect("memory for a test picture")
                .over(x, y, colour, coverage);
        }
    }

    pub fn stamp(&mut self, other: &Self, x: i32, y: i32) -> Result<(), crate::messages::Notice> {
        let mut drawing = self.drawing()?;
        for row in 0..other.height {
            for column in 0..other.width {
                let colour = other.pixel(column, row);
                if colour >> 24 == 0xff {
                    drawing.set(x.saturating_add(column), y.saturating_add(row), colour);
                } else {
                    drawing.over(x.saturating_add(column), y.saturating_add(row), colour, 1.0);
                }
            }
        }
        Ok(())
    }

    pub fn fill(
        &mut self,
        rect: Rect,
        colour: u32,
        paint: Paint,
    ) -> Result<(), crate::messages::Notice> {
        let area = rect.intersect(self.bounds());
        if area.is_empty() {
            return Ok(());
        }
        let mut drawing = self.drawing()?;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                drawing.mark(x, y, colour, 1.0, paint);
            }
        }
        Ok(())
    }

    /// Overwrites `rect` in `block`-sized tiles (from `rect`'s top-left) with alpha-weighted
    /// averages so transparent pixels do not bleed colour.
    /// Every original pixel is destructively replaced so nothing redacted survives in memory or
    /// saved files.
    pub fn pixelate(&mut self, rect: Rect, block: i32) -> Result<(), crate::messages::Notice> {
        let area = rect.intersect(self.bounds());
        let block = block.max(1);
        if area.is_empty() {
            return Ok(());
        }
        let mut drawing = self.drawing()?;
        let mut top = area.y;
        while top < area.bottom() {
            let bottom = (top + block).min(area.bottom());
            let mut left = area.x;
            while left < area.right() {
                let right = (left + block).min(area.right());
                let mut sums = [0u64; 3];
                let mut opacity = 0u64;
                let mut count = 0u64;
                for y in top..bottom {
                    for x in left..right {
                        let Some(index) = drawing.index(x, y) else {
                            continue;
                        };
                        let pixel = drawing.pixels[index];
                        let alpha = u64::from(pixel >> 24);
                        sums[0] += u64::from((pixel >> 16) & 0xff) * alpha;
                        sums[1] += u64::from((pixel >> 8) & 0xff) * alpha;
                        sums[2] += u64::from(pixel & 0xff) * alpha;
                        opacity += alpha;
                        count += 1;
                    }
                }
                let colour = if opacity == 0 || count == 0 {
                    TRANSPARENT
                } else {
                    let channel = |sum: u64| ((sum + opacity / 2) / opacity).min(255) as u32;
                    let alpha = ((opacity + count / 2) / count).min(255) as u32;
                    alpha << 24 | channel(sums[0]) << 16 | channel(sums[1]) << 8 | channel(sums[2])
                };
                for y in top..bottom {
                    for x in left..right {
                        drawing.set(x, y, colour);
                    }
                }
                left = right;
            }
            top = bottom;
        }
        Ok(())
    }

    pub fn cropped(&self, rect: Rect) -> Result<Self, crate::messages::Notice> {
        let area = rect.intersect(self.bounds());
        if area.is_empty() {
            return Err(crate::messages::notice(
                "that crop would leave no picture at all",
                &[],
            ));
        }
        let mut cropped = Self::new(area.width, area.height, TRANSPARENT)?;
        let mut drawing = cropped.drawing()?;
        for y in 0..area.height {
            for x in 0..area.width {
                drawing.set(x, y, self.pixel(area.x + x, area.y + y));
            }
        }
        Ok(cropped)
    }

    /// Repositions the image onto a new canvas of `area` (in image coordinates, allowed outside
    /// bounds), filling uncovered regions with `colour` without resampling.
    pub fn on_canvas(&self, area: Rect, colour: u32) -> Result<Self, crate::messages::Notice> {
        let mut grown = Self::new(area.width, area.height, colour)?;
        let kept = self.bounds().intersect(area);
        let mut drawing = grown.drawing()?;
        for y in 0..kept.height {
            for x in 0..kept.width {
                drawing.set(
                    kept.x - area.x + x,
                    kept.y - area.y + y,
                    self.pixel(kept.x + x, kept.y + y),
                );
            }
        }
        Ok(grown)
    }

    pub fn flipped(&self, flip: Flip) -> Result<Self, crate::messages::Notice> {
        let mut pixels = Vec::new();
        let size = (self.width, self.height);
        reserve(&mut pixels, self.pixels.len(), Storage::Pixels, size)?;
        let width = self.width.max(1) as usize;
        let rows = self.pixels.chunks_exact(width);
        match flip {
            Flip::Across => {
                for row in rows {
                    pixels.extend(row.iter().rev());
                }
            }
            Flip::Down => {
                for row in rows.rev() {
                    pixels.extend_from_slice(row);
                }
            }
        }
        Ok(Self {
            width: self.width,
            height: self.height,
            pixels: Arc::new(pixels),
        })
    }

    /// Lossless quarter turns use the same pixel mapping as camera import.
    pub fn turned_until(
        &self,
        turns: u8,
        cancelled: impl Fn() -> bool,
    ) -> Result<Self, crate::messages::Notice> {
        use seeddesk_app_media::picture::Orientation;
        let orientation = match turns % 4 {
            0 => return Ok(self.clone()),
            1 => Orientation::Clockwise,
            2 => Orientation::HalfTurn,
            _ => Orientation::Counterclockwise,
        };
        let (width, height) = orientation.dimensions(self.width, self.height);
        let mut result = Image::new(width, height, TRANSPARENT)?;
        let pixels = Arc::make_mut(&mut result.pixels);
        for y in 0..self.height {
            if cancelled() {
                return Err(crate::messages::notice(
                    "The picture operation was cancelled.",
                    &[],
                ));
            }
            for x in 0..self.width {
                let (dx, dy) = orientation.destination(x, y, self.width, self.height);
                pixels[dy as usize * width as usize + dx as usize] = self.pixel(x, y);
            }
        }
        Ok(result)
    }

    /// Fast nearest-neighbour resize for interactive drag previews where `resampled` would lag.
    pub fn sampled(&self, width: i32, height: i32) -> Result<Self, crate::messages::Notice> {
        let mut sampled = Self::new(width, height, TRANSPARENT)?;
        let nearest = |at: i32, to: i32, from: i32| {
            let spot = (f64::from(at) + 0.5) * f64::from(from) / f64::from(to);
            (spot as i32).clamp(0, from - 1) as usize
        };
        let mut columns = Vec::new();
        room(&mut columns, width as usize, (width, height))?;
        columns.extend((0..width).map(|x| nearest(x, width, self.width)));
        let source_width = self.width as usize;
        for (y, row) in Arc::make_mut(&mut sampled.pixels)
            .chunks_exact_mut(width as usize)
            .enumerate()
        {
            let start = nearest(y as i32, height, self.height) * source_width;
            let source = &self.pixels[start..start + source_width];
            for (pixel, column) in row.iter_mut().zip(&columns) {
                *pixel = source[*column];
            }
        }
        Ok(sampled)
    }

    /// Separable two-pass resize (box-averaging downscale, linear-interpolation upscale).
    /// Premultiplies alpha between passes so transparent neighbours do not darken semi-transparent
    /// edges.
    #[cfg(test)]
    pub fn resampled(&self, width: i32, height: i32) -> Result<Self, crate::messages::Notice> {
        self.resampled_until(width, height, || false)
    }

    pub fn resampled_until(
        &self,
        width: i32,
        height: i32,
        cancelled: impl Fn() -> bool,
    ) -> Result<Self, crate::messages::Notice> {
        check_size(width, height)?;
        if width == self.width && height == self.height {
            return Ok(self.clone());
        }
        let columns = weights(self.width, width)?;
        let rows = weights(self.height, height)?;
        let mut scaled = Self::new(width, height, TRANSPARENT)?;
        // Keep coverage and premultiplied colour unrounded through both
        // passes. Reuse a 64-column tile instead of a full floating raster.
        const TILE: usize = 64;
        let tile_width = TILE.min(width as usize);
        let count = tile_width
            .checked_mul(self.height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| {
                crate::messages::notice("there is not enough memory to resize this picture", &[])
            })?;
        let mut horizontal = Vec::new();
        room(&mut horizontal, count, (width, height))?;
        horizontal.resize(count, 0.0_f64);
        let pixels = Arc::get_mut(&mut scaled.pixels).expect("a newly allocated raster");
        for first in (0..width as usize).step_by(TILE) {
            let across = tile_width.min(width as usize - first);
            for y in 0..self.height {
                if cancelled() {
                    return Err(crate::messages::notice(
                        "The picture operation was cancelled.",
                        &[],
                    ));
                }
                for x in 0..across {
                    let weight = &columns[first + x];
                    let mut sums = [0.0_f64; 4];
                    for (offset, share) in weight.shares.iter().enumerate() {
                        let source = self.pixel(weight.start + offset as i32, y);
                        let alpha = f64::from(source >> 24) / 255.0;
                        sums[0] += f64::from((source >> 16) & 0xff) * alpha * share;
                        sums[1] += f64::from((source >> 8) & 0xff) * alpha * share;
                        sums[2] += f64::from(source & 0xff) * alpha * share;
                        sums[3] += f64::from(source >> 24) * share;
                    }
                    let base = (y as usize * tile_width + x) * 4;
                    horizontal[base..base + 4].copy_from_slice(&sums);
                }
            }
            for (y, weight) in rows.iter().enumerate() {
                if cancelled() {
                    return Err(crate::messages::notice(
                        "The picture operation was cancelled.",
                        &[],
                    ));
                }
                for x in 0..across {
                    let mut sums = [0.0_f64; 4];
                    for (offset, share) in weight.shares.iter().enumerate() {
                        let row = (weight.start + offset as i32).clamp(0, self.height - 1) as usize;
                        let base = (row * tile_width + x) * 4;
                        for (channel, sum) in sums.iter_mut().enumerate() {
                            *sum += horizontal[base + channel] * share;
                        }
                    }
                    let alpha = sums[3].round().clamp(0.0, 255.0);
                    let colour = if alpha == 0.0 {
                        TRANSPARENT
                    } else {
                        // Unpremultiply with unrounded coverage; rounding it
                        // first changes the hue of faint uniform pixels.
                        let channel =
                            |value: f64| (value * 255.0 / sums[3]).round().clamp(0.0, 255.0) as u32;
                        (alpha as u32) << 24
                            | channel(sums[0]) << 16
                            | channel(sums[1]) << 8
                            | channel(sums[2])
                    };
                    pixels[y * width as usize + first + x] = colour;
                }
            }
        }
        Ok(scaled)
    }

    pub fn rectangle(
        &mut self,
        rect: Rect,
        degrees: f64,
        thickness: f64,
        colour: u32,
        paint: Paint,
    ) -> Result<(), crate::messages::Notice> {
        let tilt = Tilt::about(rect, degrees);
        if thickness <= 0.0 && tilt.is_upright() {
            return self.fill(rect, colour, paint);
        }
        let half = thickness.max(0.0) / 2.0;
        // Everything the outline could reach: the box, grown by half the
        // thickness and one pixel for the softened edge.
        let area = tilt.reach(rect, half + 1.0).intersect(self.bounds());
        if area.is_empty() {
            return Ok(());
        }
        let mut drawing = self.drawing()?;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let point = tilt.upright((f64::from(x) + 0.5, f64::from(y) + 0.5));
                // The distance to the border itself, which is the outline's
                // own centre line, and which a filled box is inside of.
                let border = box_distance(point, rect);
                let inked = if thickness <= 0.0 {
                    edge_coverage(border)
                } else {
                    edge_coverage(border.abs() - half)
                };
                drawing.mark(x, y, colour, inked, paint);
            }
        }
        Ok(())
    }

    pub fn ellipse(
        &mut self,
        rect: Rect,
        degrees: f64,
        thickness: f64,
        colour: u32,
        paint: Paint,
    ) -> Result<(), crate::messages::Notice> {
        if rect.is_empty() {
            return Ok(());
        }
        let half = if thickness <= 0.0 {
            0.0
        } else {
            thickness / 2.0
        };
        let tilt = Tilt::about(rect, degrees);
        let area = tilt.reach(rect, half + 1.0).intersect(self.bounds());
        if area.is_empty() {
            return Ok(());
        }
        let centre = (
            f64::from(rect.x) + f64::from(rect.width) / 2.0,
            f64::from(rect.y) + f64::from(rect.height) / 2.0,
        );
        let radii = (f64::from(rect.width) / 2.0, f64::from(rect.height) / 2.0);
        let mut drawing = self.drawing()?;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let point = tilt.upright((f64::from(x) + 0.5, f64::from(y) + 0.5));
                let distance = ellipse_distance(point, centre, radii);
                let inked = if thickness <= 0.0 {
                    edge_coverage(distance)
                } else {
                    edge_coverage(distance.abs() - half)
                };
                drawing.mark(x, y, colour, inked, paint);
            }
        }
        Ok(())
    }

    /// Draws a rotated elliptical glow using a `(1 - d^2)^2` falloff so the core stays bright and
    /// tapers to zero at the edge without needing edge antialiasing.
    pub fn glow(
        &mut self,
        rect: Rect,
        degrees: f64,
        colour: u32,
        paint: Paint,
    ) -> Result<(), crate::messages::Notice> {
        if rect.is_empty() {
            return Ok(());
        }
        let tilt = Tilt::about(rect, degrees);
        let area = tilt.reach(rect, 0.0).intersect(self.bounds());
        if area.is_empty() {
            return Ok(());
        }
        let centre = (
            f64::from(rect.x) + f64::from(rect.width) / 2.0,
            f64::from(rect.y) + f64::from(rect.height) / 2.0,
        );
        let radii = (f64::from(rect.width) / 2.0, f64::from(rect.height) / 2.0);
        let mut drawing = self.drawing()?;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let point = tilt.upright((f64::from(x) + 0.5, f64::from(y) + 0.5));
                let across = (point.0 - centre.0) / radii.0;
                let down = (point.1 - centre.1) / radii.1;
                let left = 1.0 - across.mul_add(across, down * down);
                if left > 0.0 {
                    drawing.mark(x, y, colour, left * left, paint);
                }
            }
        }
        Ok(())
    }

    /// Fills/outlines a closed polygon using the non-zero winding rule (so self-intersections fill
    /// solid, not even-odd).
    /// Uses scanline crossings and only measures segment distances near borders so live drags over
    /// curved paths stay fast.
    pub fn polygon(
        &mut self,
        corners: &[(f64, f64)],
        thickness: f64,
        colour: u32,
        paint: Paint,
    ) -> Result<(), crate::messages::Notice> {
        self.shade_polygon(corners, thickness, None, colour, paint)
    }

    /// Fills a polygon with alpha fading linearly from full at `from` to zero at the farthest
    /// corner; degenerate zero-extent shapes fill solid.
    pub fn fading_polygon(
        &mut self,
        corners: &[(f64, f64)],
        from: (f64, f64),
        colour: u32,
        paint: Paint,
    ) -> Result<(), crate::messages::Notice> {
        self.shade_polygon(corners, 0.0, Some(from), colour, paint)
    }

    fn shade_polygon(
        &mut self,
        corners: &[(f64, f64)],
        thickness: f64,
        fading_from: Option<(f64, f64)>,
        colour: u32,
        paint: Paint,
    ) -> Result<(), crate::messages::Notice> {
        let Some(first) = corners.first() else {
            return Ok(());
        };
        let fade = fading_from.and_then(|from| {
            let reach = corners
                .iter()
                .map(|corner| (corner.0 - from.0).hypot(corner.1 - from.1))
                .fold(0.0, f64::max);
            (reach > f64::EPSILON).then_some((from, reach))
        });
        let filled = thickness <= 0.0;
        let half = if filled { 0.0 } else { thickness / 2.0 };
        let mut area = segment_bounds(*first, *first, half);
        for corner in corners {
            area = area.union(segment_bounds(*corner, *corner, half));
        }
        let area = area.intersect(self.bounds());
        if area.is_empty() {
            return Ok(());
        }
        let border = border_distances(corners, area, half + 1.0)?;
        let width = area.width as usize;
        let mut crossings: Vec<(f64, i32)> = Vec::new();
        let mut drawing = self.drawing()?;
        for y in area.y..area.bottom() {
            let centre_y = f64::from(y) + 0.5;
            crossings.clear();
            if filled {
                for (index, from) in corners.iter().enumerate() {
                    let to = corners[(index + 1) % corners.len()];
                    let upward = from.1 <= centre_y && to.1 > centre_y;
                    let downward = to.1 <= centre_y && from.1 > centre_y;
                    if upward || downward {
                        let x = from.0 + (centre_y - from.1) * (to.0 - from.0) / (to.1 - from.1);
                        crossings.push((x, if upward { 1 } else { -1 }));
                    }
                }
                crossings.sort_by(|one, other| one.0.total_cmp(&other.0));
            }
            let row = (y - area.y) as usize * width;
            let mut winding = 0;
            let mut passed = 0;
            for x in area.x..area.right() {
                let centre_x = f64::from(x) + 0.5;
                while passed < crossings.len() && crossings[passed].0 <= centre_x {
                    winding += crossings[passed].1;
                    passed += 1;
                }
                let distance = border[row + (x - area.x) as usize];
                let mut inked = if !filled {
                    edge_coverage(distance - half)
                } else if winding != 0 {
                    edge_coverage(-distance)
                } else {
                    edge_coverage(distance)
                };
                if let Some((from, reach)) = fade {
                    let away = (centre_x - from.0).hypot(centre_y - from.1);
                    inked *= (1.0 - away / reach).max(0.0);
                }
                if inked > 0.0 {
                    drawing.mark(x, y, colour, inked, paint);
                }
            }
        }
        Ok(())
    }

    /// Composites `colour` over immutable `base` using the per-pixel max of `masks`, preventing
    /// alpha buildup, edge hardening, and self-overlap darkening during live strokes.
    pub fn compose(
        &mut self,
        base: &Self,
        area: Rect,
        masks: &[&Coverage],
        colour: u32,
        paint: Paint,
    ) -> Result<(), crate::messages::Notice> {
        if base.width != self.width || base.height != self.height {
            return Ok(());
        }
        let area = area.intersect(self.bounds());
        if area.is_empty() {
            return Ok(());
        }
        let mut drawing = self.drawing()?;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let Some(index) = drawing.index(x, y) else {
                    continue;
                };
                drawing.pixels[index] = base.pixels[index];
                let covered = masks
                    .iter()
                    .map(|mask| mask.at(x, y))
                    .max()
                    .unwrap_or_default();
                if covered > 0 {
                    drawing.mark(x, y, colour, f64::from(covered) / 255.0, paint);
                }
            }
        }
        Ok(())
    }

    /// Applies a unified `Coverage` mask in one pass so translucent paths do not darken where they
    /// overlap or cross.
    pub fn cover(
        &mut self,
        mask: &Coverage,
        colour: u32,
        paint: Paint,
    ) -> Result<(), crate::messages::Notice> {
        let area = mask.area().intersect(self.bounds());
        if area.is_empty() {
            return Ok(());
        }
        let mut drawing = self.drawing()?;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let covered = mask.at(x, y);
                if covered > 0 {
                    drawing.mark(x, y, colour, f64::from(covered) / 255.0, paint);
                }
            }
        }
        Ok(())
    }

    /// Flood-fills connected pixels within `tolerance` across all four ARGB channels, returning
    /// whether anything changed.
    /// Feathers one pixel past the boundary via `blend_fraction` to replace antialiased edge halos
    /// without bleeding across hard edges.
    pub fn flood(
        &mut self,
        x: i32,
        y: i32,
        colour: u32,
        tolerance: u32,
    ) -> Result<bool, crate::messages::Notice> {
        if self.index(x, y).is_none()
            || colour >> 24 == 0
            || (tolerance == 0 && blend(self.pixel(x, y), colour, 1.0) == self.pixel(x, y))
        {
            return Ok(false);
        }
        let Some(area) = self.flood_area_until(x, y, tolerance, || false)? else {
            return Ok(false);
        };
        if blend(area.target, colour, 1.0) == area.target && tolerance == 0 {
            return Ok(false);
        }
        self.paint_area(&area, Paint::Over, |_, _| colour)
    }

    /// Computes a feathered flood region once so interactive operations (like gradient drags) can
    /// repaint it repeatedly without re-flooding.
    #[cfg(test)]
    pub fn flood_area(&self, x: i32, y: i32, tolerance: u32) -> Option<FloodArea> {
        self.flood_area_until(x, y, tolerance, || false)
            .ok()
            .flatten()
    }

    pub fn flood_area_until(
        &self,
        x: i32,
        y: i32,
        tolerance: u32,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<FloodArea>, crate::messages::Notice> {
        if cancelled() {
            return Err(crate::messages::notice(
                "The fill operation was cancelled.",
                &[],
            ));
        }
        let Some(start) = self.index(x, y) else {
            return Ok(None);
        };
        let target = self.pixels[start];
        let size = (self.width, self.height);
        let mut share = Vec::new();
        room(&mut share, self.pixels.len(), size)?;
        share.resize(self.pixels.len(), 0u8);
        let mut pending = Vec::new();
        grow(&mut pending, size)?;
        pending.push((x, y));
        let mut border = Vec::new();
        let mut touched = Rect::default();
        let matching = |x: i32, y: i32| alike(self.pixel(x, y), target, tolerance);
        while let Some((x, y)) = pending.pop() {
            if cancelled() {
                return Err(crate::messages::notice(
                    "The fill operation was cancelled.",
                    &[],
                ));
            }
            let Some(index) = self.index(x, y) else {
                continue;
            };
            if share[index] == 255 {
                continue;
            }
            if !matching(x, y) {
                grow(&mut border, size)?;
                border.push((x, y));
                continue;
            }
            let mut left = x;
            let mut right = x;
            while left > 0
                && share[self.index(left - 1, y).unwrap()] != 255
                && matching(left - 1, y)
            {
                left -= 1;
            }
            while right + 1 < self.width
                && share[self.index(right + 1, y).unwrap()] != 255
                && matching(right + 1, y)
            {
                right += 1;
            }
            for column in left..=right {
                share[self.index(column, y).unwrap()] = 255;
            }
            touched = touched.union(Rect::new(left, y, right - left + 1, 1));
            for column in [left - 1, right + 1] {
                if self.index(column, y).is_some() && !matching(column, y) {
                    grow(&mut border, size)?;
                    border.push((column, y));
                }
            }
            for row in [y - 1, y + 1] {
                if row < 0 || row >= self.height {
                    continue;
                }
                let mut queued = false;
                for column in left..=right {
                    let index = self.index(column, row).unwrap();
                    if share[index] == 255 {
                        queued = false;
                    } else if matching(column, row) {
                        if !queued {
                            grow(&mut pending, size)?;
                            pending.push((column, row));
                            queued = true;
                        }
                    } else {
                        grow(&mut border, size)?;
                        border.push((column, row));
                        queued = false;
                    }
                }
            }
        }
        if !border.is_empty() {
            touched = touched
                .union(self.feather_until(&border, &mut share, target, tolerance, &cancelled)?);
        }
        Ok(Some(FloodArea {
            share,
            touched,
            target,
            width: self.width,
        }))
    }

    /// Extracts `area` into its bounding box: interior pixels copy verbatim, while feathered border
    /// pixels use `area`'s target colour at fractional alpha.
    /// Avoids lifting background fringes from gradients or photos when the cut-out is placed
    /// elsewhere.
    pub fn cut_out(&self, area: &FloodArea) -> Result<Self, crate::messages::Notice> {
        if !area.fits(self) || area.touched.is_empty() {
            return Err(crate::messages::notice(
                "there is no shape there to cut out",
                &[],
            ));
        }
        let bounds = area.touched;
        let mut piece = Self::new(bounds.width, bounds.height, TRANSPARENT)?;
        let mut drawing = piece.drawing()?;
        for y in bounds.y..bounds.bottom() {
            for x in bounds.x..bounds.right() {
                let colour = match area.share(x, y) {
                    0 => continue,
                    255 => self.pixel(x, y),
                    part => {
                        let alpha = f64::from(area.target >> 24) * f64::from(part) / 255.0;
                        ((alpha.round() as u32) << 24) | (area.target & 0x00ff_ffff)
                    }
                };
                drawing.set(x - bounds.x, y - bounds.y, colour);
            }
        }
        Ok(piece)
    }

    fn make_unique(&mut self) -> Result<(), crate::messages::Notice> {
        if Arc::get_mut(&mut self.pixels).is_none() {
            let mut pixels = Vec::new();
            let size = (self.width, self.height);
            reserve(&mut pixels, self.pixels.len(), Storage::Pixels, size)?;
            pixels.extend_from_slice(&self.pixels);
            self.pixels = Arc::new(pixels);
        }
        Ok(())
    }

    /// Paints `area` using `colour_at`, compositing translucent colours over existing pixels
    /// instead of replacing them so fills tint rather than punch transparent holes.
    pub fn paint_area(
        &mut self,
        area: &FloodArea,
        paint: Paint,
        colour_at: impl Fn(i32, i32) -> u32,
    ) -> Result<bool, crate::messages::Notice> {
        self.paint_area_until(area, paint, colour_at, || false)
    }

    pub fn paint_area_until(
        &mut self,
        area: &FloodArea,
        paint: Paint,
        colour_at: impl Fn(i32, i32) -> u32,
        cancelled: impl Fn() -> bool,
    ) -> Result<bool, crate::messages::Notice> {
        if area.share.len() != self.pixels.len() {
            return Ok(false);
        }
        if cancelled() {
            return Err(crate::messages::notice(
                "The fill operation was cancelled.",
                &[],
            ));
        }
        self.make_unique()?;
        let width = self.width as usize;
        let height = self.height;
        let pixels = Arc::get_mut(&mut self.pixels).expect("an owned worker picture");
        let mut painted = false;
        for y in area.touched.y..area.touched.bottom() {
            if cancelled() {
                return Err(crate::messages::notice(
                    "The fill operation was cancelled.",
                    &[],
                ));
            }
            for x in area.touched.x..area.touched.right() {
                if x < 0 || x as usize >= width || y < 0 || y >= height {
                    continue;
                }
                let index = y as usize * width + x as usize;
                let before = pixels[index];
                let share = area.share[index];
                if share == 0 {
                    continue;
                }
                let ink = colour_at(x, y);
                if paint == Paint::Over && ink >> 24 == 0 {
                    continue;
                }
                // Whole pixels keep their own shading underneath the ink.
                // A partial mask instead replaces the seed-colour component
                // of the softened edge, preserving its background component.
                pixels[index] = match (share, paint) {
                    (255, Paint::Replace) => ink,
                    (255, Paint::Over) => blend(before, ink, 1.0),
                    (255, Paint::Highlight) => highlight(before, ink, 1.0),
                    (part, mode) => {
                        let colour = match mode {
                            Paint::Replace => ink,
                            Paint::Over => blend(area.target, ink, 1.0),
                            Paint::Highlight => highlight(area.target, ink, 1.0),
                        };
                        swap_share(before, area.target, colour, f64::from(part) / 255.0)
                    }
                };
                painted |= pixels[index] != before;
            }
        }
        Ok(painted)
    }

    /// Renders a linear gradient across `area` from `start` to `end`, clamping to endpoint colours
    /// before `start` and past `end`.
    #[cfg(test)]
    pub fn gradient(
        &mut self,
        area: &FloodArea,
        from: (f64, f64),
        to: (f64, f64),
        start: u32,
        end: u32,
    ) -> bool {
        self.gradient_until(area, from, to, start, end, || false)
            .unwrap_or(false)
    }

    pub fn gradient_until(
        &mut self,
        area: &FloodArea,
        from: (f64, f64),
        to: (f64, f64),
        start: u32,
        end: u32,
        cancelled: impl Fn() -> bool,
    ) -> Result<bool, crate::messages::Notice> {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length = dx.mul_add(dx, dy * dy);
        self.paint_area_until(
            area,
            Paint::Over,
            |x, y| {
                let along = if length <= f64::EPSILON {
                    0.0
                } else {
                    ((f64::from(x) + 0.5 - from.0) * dx + (f64::from(y) + 0.5 - from.1) * dy)
                        / length
                };
                mix(start, end, along.clamp(0.0, 1.0))
            },
            cancelled,
        )
    }

    #[cfg(test)]
    fn feather(
        &self,
        border: &[(i32, i32)],
        share: &mut [u8],
        target: u32,
        tolerance: u32,
    ) -> Rect {
        self.feather_until(border, share, target, tolerance, &|| false)
            .unwrap()
    }

    fn feather_until(
        &self,
        border: &[(i32, i32)],
        share: &mut [u8],
        target: u32,
        tolerance: u32,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Rect, crate::messages::Notice> {
        let size = (self.width, self.height);
        let mut ring = Vec::new();
        room(&mut ring, border.len(), size)?;
        ring.extend_from_slice(border);
        let mut reached = Vec::new();
        room(&mut reached, self.pixels.len(), size)?;
        reached.resize(self.pixels.len(), false);
        let mut touched = Rect::default();
        for _ in 0..FEATHER_DEPTH {
            let mut next = Vec::new();
            for (x, y) in ring.drain(..) {
                if cancelled() {
                    return Err(crate::messages::notice(
                        "The fill operation was cancelled.",
                        &[],
                    ));
                }
                let Some(index) = self.index(x, y) else {
                    continue;
                };
                if share[index] == 255 || reached[index] {
                    continue;
                }
                reached[index] = true;
                // A pixel of the area's own colour the fill did not reach is
                // part of another area, on the far side of whatever this edge
                // belongs to: it is never this fill's to take, however faint
                // the line between the two.
                if alike(self.pixels[index], target, tolerance) {
                    continue;
                }
                let fraction = blend_fraction(self, (x, y), target);
                if fraction <= 0.0 {
                    continue;
                }
                let part = (fraction * 255.0).round().clamp(0.0, 255.0) as u8;
                share[index] = share[index].max(part);
                touched = touched.union(Rect::new(x, y, 1, 1));
                for _ in 0..4 {
                    grow(&mut next, size)?;
                }
                next.extend_from_slice(&[(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)]);
            }
            ring = next;
        }
        Ok(touched)
    }
}

/// Cached flood-fill mask: per-pixel coverage `share`, non-zero bounding `touched` rect, and seed
/// `target` colour for border feathering.
#[derive(Clone, Debug)]
pub struct FloodArea {
    share: Vec<u8>,
    touched: Rect,
    target: u32,
    /// How wide the picture it was measured on is, which is how a pixel's
    /// place in `share` is found.
    width: i32,
}

impl FloodArea {
    /// The retained membership buffer, conservatively counted by every history step.
    pub fn bytes(&self) -> usize {
        self.share.len()
    }

    pub const fn bounds(&self) -> Rect {
        self.touched
    }

    pub fn share(&self, x: i32, y: i32) -> u8 {
        if !self.touched.holds_pixel(x, y) {
            return 0;
        }
        self.share
            .get(y as usize * self.width as usize + x as usize)
            .copied()
            .unwrap_or_default()
    }

    pub fn parts(&self) -> (&[u8], Rect, u32, i32) {
        (&self.share, self.touched, self.target, self.width)
    }

    /// Reconstructs a `FloodArea` without copying `share`, rejecting invalid dimensions,
    /// out-of-bounds rects, or non-zero weights outside `bounds`.
    pub fn from_parts(
        share: Vec<u8>,
        bounds: Rect,
        target: u32,
        width: i32,
    ) -> Result<Self, crate::messages::Notice> {
        let refused = || crate::messages::notice("there is no shape there to cut out", &[]);
        let columns = usize::try_from(width).map_err(|_| refused())?;
        if columns == 0 || share.len() % columns != 0 {
            return Err(refused());
        }
        let height = i32::try_from(share.len() / columns).map_err(|_| refused())?;
        if check_size(width, height).ok() != Some(share.len()) {
            return Err(refused());
        }
        let picture = Rect::new(0, 0, width, height);
        if bounds.width < 0 || bounds.height < 0 || bounds.intersect(picture) != bounds {
            return Err(refused());
        }
        let outside = share.chunks_exact(columns).enumerate().any(|(y, row)| {
            row.iter()
                .enumerate()
                .any(|(x, part)| *part != 0 && !bounds.holds_pixel(x as i32, y as i32))
        });
        if outside {
            return Err(refused());
        }
        Ok(Self {
            share,
            touched: bounds,
            target,
            width,
        })
    }

    pub fn fits(&self, image: &Image) -> bool {
        self.width == image.width && self.share.len() == image.pixels.len()
    }

    pub fn shifted(&self, dx: i64, dy: i64) -> Result<Self, crate::messages::Notice> {
        let height = if self.width > 0 {
            i32::try_from(self.share.len() / self.width as usize).unwrap_or(0)
        } else {
            0
        };
        let picture = Rect::new(0, 0, self.width, height);
        let mut share = Vec::new();
        room(&mut share, self.share.len(), (self.width, height))?;
        share.resize(self.share.len(), 0u8);
        let left = (i64::from(self.touched.x) + dx).clamp(0, i64::from(picture.width)) as i32;
        let top = (i64::from(self.touched.y) + dy).clamp(0, i64::from(picture.height)) as i32;
        let right =
            (i64::from(self.touched.right()) + dx).clamp(0, i64::from(picture.width)) as i32;
        let bottom =
            (i64::from(self.touched.bottom()) + dy).clamp(0, i64::from(picture.height)) as i32;
        let touched = Rect::new(left, top, right - left, bottom - top);
        for y in touched.y..touched.bottom() {
            for x in touched.x..touched.right() {
                share[y as usize * self.width as usize + x as usize] = self.share(
                    i32::try_from(i64::from(x) - dx).unwrap_or(-1),
                    i32::try_from(i64::from(y) - dy).unwrap_or(-1),
                );
            }
        }
        Ok(Self {
            share,
            touched,
            target: self.target,
            width: self.width,
        })
    }
}

/// A colour `share` of the way from one colour to another, mixed as light is:
/// a colour fading to nothing keeps its own hue rather than greying as it
/// goes.
fn mix(from: u32, to: u32, share: f64) -> u32 {
    swap_share(from, from, to, share)
}

/// Maximum pixels (3) flood fill looks past the filled area for an antialiased edge; without this
/// bound, a gentle gradient would be walked across the entire image.
const FEATHER_DEPTH: u32 = 3;

/// Search radius 2 handles 2px anti-aliased edges (resized/photo) without grabbing unrelated nearby
/// colours.
const BLEND_REACH: i32 = 2;

/// Share of `at` belonging to `target` by comparing against the farthest colour within
/// `BLEND_REACH`: finds the solid line colour on antialiased edges, while returning 0 at hard
/// colour borders so fill never bleeds.
fn blend_fraction(image: &Image, at: (i32, i32), target: u32) -> f64 {
    let here = apart(image.pixel(at.0, at.1), target);
    let mut beyond = 0;
    for dy in -BLEND_REACH..=BLEND_REACH {
        for dx in -BLEND_REACH..=BLEND_REACH {
            if (dx, dy) == (0, 0) {
                continue;
            }
            let (x, y) = (at.0 + dx, at.1 + dy);
            if image.index(x, y).is_some() {
                beyond = beyond.max(apart(image.pixel(x, y), target));
            }
        }
    }
    if beyond <= here {
        return 0.0;
    }
    1.0 - f64::from(here) / f64::from(beyond)
}

/// Replaces `from`'s `share` in `pixel` with `to` via premultiplied channels instead of
/// alpha-blending over `pixel`, which would leave a pale ring inside antialiased edges; transparent
/// fills preserve the line's opacity.
fn swap_share(pixel: u32, from: u32, to: u32, share: f64) -> u32 {
    let opacity = |colour: u32| f64::from(colour >> 24);
    let alpha = share
        .mul_add(opacity(to) - opacity(from), opacity(pixel))
        .clamp(0.0, 255.0);
    if alpha <= 0.0 {
        return TRANSPARENT;
    }
    let premultiplied =
        |colour: u32, shift: u32| f64::from((colour >> shift) & 0xff) * opacity(colour) / 255.0;
    let channel = |shift: u32| {
        let mixed = share
            .mul_add(
                premultiplied(to, shift) - premultiplied(from, shift),
                premultiplied(pixel, shift),
            )
            .clamp(0.0, alpha);
        ((mixed * 255.0 / alpha).round().clamp(0.0, 255.0) as u32) << shift
    };
    (alpha.round() as u32) << 24 | channel(16) | channel(8) | channel(0)
}

/// Max per-pixel coverage mask for one stroke, composed once via [`Image::compose`] from the
/// pre-stroke image; drawing segments incrementally would harden edges and darken
/// self-intersections.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coverage {
    /// Where in the picture this mask lies. A stroke's own mask covers the
    /// whole picture; the one for the piece that still reaches the pointer
    /// covers only that piece, and is thrown away on the next step.
    area: Rect,
    values: Vec<u8>,
}

impl Coverage {
    pub fn over(area: Rect) -> Result<Self, crate::messages::Notice> {
        let count = usize::try_from(area.width.max(0))
            .ok()
            .zip(usize::try_from(area.height.max(0)).ok())
            .and_then(|(width, height)| width.checked_mul(height))
            .ok_or_else(short_of_memory)?;
        let mut values = Vec::new();
        reserve(&mut values, count, Storage::Mask, (area.width, area.height))?;
        values.resize(count, 0u8);
        Ok(Self { area, values })
    }

    #[cfg(test)]
    pub fn of_feathered_path(points: &[(f64, f64)], radius: f64, feather: f64) -> Self {
        let mut mask = Self::over(path_bounds(points, radius)).expect("memory for a test mask");
        mask.lay_feathered(points, radius, feather);
        mask
    }

    /// Combines separate paths (such as dashes of one broken line) into one mask so translucent
    /// overlaps do not darken; allocates only inside `clip` even when paths extend past it.
    pub fn of_paths(
        paths: &[Vec<(f64, f64)>],
        radius: f64,
        feather: f64,
        clip: Rect,
    ) -> Result<Self, crate::messages::Notice> {
        let area = paths.iter().fold(Rect::default(), |area, path| {
            area.union(path_bounds(path, radius))
        });
        let mut mask = Self::over(area.intersect(clip))?;
        for path in paths {
            if path_bounds(path, radius).intersect(mask.area).is_empty() {
                continue;
            }
            mask.lay_feathered(path, radius, feather);
        }
        Ok(mask)
    }

    /// Softened path mask that also fades 1-to-0 by nearest-point distance along the full path
    /// (following bends), allocating only inside `clip`; zero-length paths are laid whole.
    pub fn of_fading_path(
        points: &[(f64, f64)],
        radius: f64,
        feather: f64,
        clip: Rect,
    ) -> Result<Self, crate::messages::Notice> {
        let mut mask = Self::over(path_bounds(points, radius).intersect(clip))?;
        mask.lay_path(points, radius, feather, true);
        Ok(mask)
    }

    pub const fn area(&self) -> Rect {
        self.area
    }

    pub fn at(&self, x: i32, y: i32) -> u8 {
        if !self.area.holds_pixel(x, y) {
            return 0;
        }
        let column = (x - self.area.x) as usize;
        let row = (y - self.area.y) as usize;
        self.values
            .get(row * (self.area.width as usize) + column)
            .copied()
            .unwrap_or_default()
    }

    /// Cover one pixel at least `covered` out of 255: one pixel of a letter,
    /// which arrives already measured rather than as a path. A pixel outside
    /// the mask is left out.
    pub fn cover(&mut self, x: i32, y: i32, covered: u8) {
        if !self.area.holds_pixel(x, y) {
            return;
        }
        let column = (x - self.area.x) as usize;
        let row = (y - self.area.y) as usize;
        let index = row * (self.area.width as usize) + column;
        self.values[index] = self.values[index].max(covered);
    }

    /// Lays `points` with round ends and joins (a single point makes a dot) and returns the touched
    /// bounds.
    pub fn lay(&mut self, points: &[(f64, f64)], radius: f64) -> Rect {
        self.lay_feathered(points, radius, 0.0)
    }

    /// Add one source pen segment with linearly interpolated radius. Zero
    /// pressure covers nothing; only the segment's bounding area is visited.
    pub fn lay_pressure(
        &mut self,
        from: (f64, f64),
        to: (f64, f64),
        radii: (f64, f64),
        softness: f64,
    ) -> Rect {
        let radius = radii.0.max(radii.1);
        if !radius.is_finite()
            || radius <= 0.0
            || !from.0.is_finite()
            || !from.1.is_finite()
            || !to.0.is_finite()
            || !to.1.is_finite()
        {
            return Rect::default();
        }
        let area = path_bounds(&[from, to], radius).intersect(self.area);
        let dx = to.0 - from.0;
        let dy = to.1 - from.1;
        let length = dx * dx + dy * dy;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let at = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                let along = if length > 0.0 {
                    ((at.0 - from.0) * dx + (at.1 - from.1) * dy) / length
                } else {
                    1.0
                }
                .clamp(0.0, 1.0);
                let radius = radii.0 + (radii.1 - radii.0) * along;
                if radius <= 0.0 {
                    continue;
                }
                let away = (at.0 - from.0 - dx * along).hypot(at.1 - from.1 - dy * along);
                let coverage = feathered(radius - away, softness * radius);
                self.cover(x, y, (coverage * 255.0).round().clamp(0.0, 255.0) as u8);
            }
        }
        area
    }

    pub fn lay_feathered(&mut self, points: &[(f64, f64)], radius: f64, feather: f64) -> Rect {
        self.lay_path(points, radius, feather, false)
    }

    fn lay_path(&mut self, points: &[(f64, f64)], radius: f64, feather: f64, fading: bool) -> Rect {
        let radius = radius.max(0.5);
        let mut touched = Rect::default();
        let Some(first) = points.first() else {
            return touched;
        };
        let lone = [*first, *first];
        let pairs: &[(f64, f64)] = if points.len() == 1 { &lone } else { points };
        let length = |pair: &[(f64, f64)]| (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1);
        let total: f64 = pairs.windows(2).map(length).sum();
        let fading = fading && total > f64::EPSILON;
        let mut reached = 0.0;
        for pair in pairs.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            let span = length(pair);
            let area = segment_bounds(from, to, radius).intersect(self.area);
            if area.is_empty() {
                reached += span;
                continue;
            }
            for y in area.y..area.bottom() {
                for x in area.x..area.right() {
                    let point = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                    let (distance, share) = nearest_on_segment(point, from, to);
                    let mut covered = feathered(radius - distance, feather);
                    if fading {
                        covered *= 1.0 - share.mul_add(span, reached) / total;
                    }
                    if covered <= 0.0 {
                        continue;
                    }
                    let column = (x - self.area.x) as usize;
                    let row = (y - self.area.y) as usize;
                    let index = row * (self.area.width as usize) + column;
                    let value = (covered * 255.0).round().clamp(0.0, 255.0) as u8;
                    self.values[index] = self.values[index].max(value);
                }
            }
            reached += span;
            touched = touched.union(area);
        }
        touched
    }

    /// Fills a convex polygon into the mask (e.g. arrowheads sharing a stroke mask so translucent
    /// joins do not darken) via max edge signed distance; fewer than 3 corners encloses nothing.
    pub fn lay_convex(&mut self, corners: &[(f64, f64)]) -> Rect {
        if corners.len() < 3 {
            return Rect::default();
        }
        // Which way round the corners go, so "outside" is the same side of
        // every edge however they were listed.
        let turning: f64 = corners
            .iter()
            .zip(corners.iter().cycle().skip(1))
            .map(|(from, to)| from.0.mul_add(to.1, -(to.0 * from.1)))
            .sum();
        if turning.abs() <= f64::EPSILON {
            return Rect::default();
        }
        let way = turning.signum();
        let mut area = Rect::default();
        for corner in corners {
            area = area.union(segment_bounds(*corner, *corner, 0.5));
        }
        let area = area.intersect(self.area);
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let point = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                let outside = corners
                    .iter()
                    .zip(corners.iter().cycle().skip(1))
                    .map(|(from, to)| {
                        let (along_x, along_y) = (to.0 - from.0, to.1 - from.1);
                        let length = along_x.hypot(along_y);
                        if length <= f64::EPSILON {
                            return f64::MIN;
                        }
                        // Positive on the side away from the inside.
                        -way * along_x.mul_add(point.1 - from.1, -(along_y * (point.0 - from.0)))
                            / length
                    })
                    .fold(f64::MIN, f64::max);
                let covered = edge_coverage(outside);
                if covered <= 0.0 {
                    continue;
                }
                let column = (x - self.area.x) as usize;
                let row = (y - self.area.y) as usize;
                let index = row * (self.area.width as usize) + column;
                let value = (covered * 255.0).round().clamp(0.0, 255.0) as u8;
                self.values[index] = self.values[index].max(value);
            }
        }
        area
    }
}

fn segment_bounds(from: (f64, f64), to: (f64, f64), radius: f64) -> Rect {
    let left = (from.0.min(to.0) - radius - 1.0).floor() as i32;
    let right = (from.0.max(to.0) + radius + 1.0).ceil() as i32;
    let top = (from.1.min(to.1) - radius - 1.0).floor() as i32;
    let bottom = (from.1.max(to.1) + radius + 1.0).ceil() as i32;
    Rect::between((left, top), (right, bottom))
}

pub(crate) fn path_bounds(points: &[(f64, f64)], radius: f64) -> Rect {
    let radius = radius.max(0.5);
    let mut bounds = Rect::default();
    let Some(first) = points.first() else {
        return bounds;
    };
    bounds = segment_bounds(*first, *first, radius);
    for point in points {
        bounds = bounds.union(segment_bounds(*point, *point, radius));
    }
    bounds
}

pub(crate) fn check_size(width: i32, height: i32) -> Result<usize, crate::messages::Notice> {
    if width <= 0 || height <= 0 {
        return Err(crate::messages::notice(
            "a picture cannot be {width} by {height}",
            &[
                ("width", &(width).to_string()),
                ("height", &(height).to_string()),
            ],
        ));
    }
    if width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(crate::messages::notice(
            "{width}x{height} is larger than Paint's coordinates can represent",
            &[
                ("width", &(width).to_string()),
                ("height", &(height).to_string()),
            ],
        ));
    }
    let count = usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .filter(|count| {
            count
                .checked_mul(4)
                .is_some_and(|bytes| bytes <= isize::MAX as usize)
        });
    count.ok_or_else(|| {
        crate::messages::notice(
            "{width}x{height} needs more pixel storage than this machine can represent",
            &[
                ("width", &(width).to_string()),
                ("height", &(height).to_string()),
            ],
        )
    })
}

/// Pixel coverage `inside` an edge over `feather` pixels: `<= 1.0` uses [`edge_coverage`], and
/// wider feathers ease at both ends to avoid a visible ridge.
pub fn feathered(inside: f64, feather: f64) -> f64 {
    if feather <= 1.0 {
        return edge_coverage(-inside);
    }
    let along = (inside / feather).clamp(0.0, 1.0);
    (-2.0f64).mul_add(along, 3.0) * along * along
}

/// How far apart two colours are: the most any one of their four channels
/// differs, which is what makes a tolerance mean the same thing whether a
/// colour is off in one channel or in all of them.
fn apart(pixel: u32, target: u32) -> u32 {
    (0..4)
        .map(|channel| {
            let shift = channel * 8;
            ((pixel >> shift) & 0xff).abs_diff((target >> shift) & 0xff)
        })
        .max()
        .unwrap_or_default()
}

fn alike(pixel: u32, target: u32, tolerance: u32) -> bool {
    if tolerance == 0 {
        return pixel == target;
    }
    apart(pixel, target) <= tolerance
}

/// Row-by-row nearest-edge distance within `reach` for `corners` (pixels beyond `reach` stay
/// infinite), pruning each edge to rows and x-spans within `reach`.
fn border_distances(
    corners: &[(f64, f64)],
    area: Rect,
    reach: f64,
) -> Result<Vec<f64>, crate::messages::Notice> {
    let width = area.width.max(0) as usize;
    let count = width * area.height.max(0) as usize;
    let mut distances = Vec::new();
    room(&mut distances, count, (area.width, area.height))?;
    distances.resize(count, f64::INFINITY);
    for (index, from) in corners.iter().enumerate() {
        let to = corners[(index + 1) % corners.len()];
        let top = ((from.1.min(to.1) - reach).floor() as i32).max(area.y);
        let bottom = ((from.1.max(to.1) + reach).ceil() as i32).min(area.bottom());
        for y in top..bottom {
            let centre_y = f64::from(y) + 0.5;
            let across = |at: f64| {
                if (to.1 - from.1).abs() <= f64::EPSILON {
                    return if at < centre_y {
                        from.0.min(to.0)
                    } else {
                        from.0.max(to.0)
                    };
                }
                let t = ((at - from.1) / (to.1 - from.1)).clamp(0.0, 1.0);
                from.0 + t * (to.0 - from.0)
            };
            let (one, other) = (across(centre_y - reach), across(centre_y + reach));
            let left = ((one.min(other) - reach).floor() as i32).max(area.x);
            let right = ((one.max(other) + reach).ceil() as i32).min(area.right());
            let row = (y - area.y) as usize * width;
            for x in left..right {
                let distance = distance_to_segment((f64::from(x) + 0.5, centre_y), *from, to);
                let slot = &mut distances[row + (x - area.x) as usize];
                if distance < *slot {
                    *slot = distance;
                }
            }
        }
    }
    Ok(distances)
}

pub fn blend(under: u32, colour: u32, coverage: f64) -> u32 {
    let source_alpha = f64::from(colour >> 24) / 255.0 * coverage.clamp(0.0, 1.0);
    if source_alpha <= 0.0 {
        return under;
    }
    let under_alpha = f64::from(under >> 24) / 255.0;
    let alpha = source_alpha + under_alpha * (1.0 - source_alpha);
    if alpha <= 0.0 {
        return TRANSPARENT;
    }
    let channel = |shift: u32| {
        let over = f64::from((colour >> shift) & 0xff);
        let below = f64::from((under >> shift) & 0xff);
        let mixed = (over * source_alpha + below * under_alpha * (1.0 - source_alpha)) / alpha;
        (mixed.round().clamp(0.0, 255.0) as u32) << shift
    };
    ((alpha * 255.0).round().clamp(0.0, 255.0) as u32) << 24 | channel(16) | channel(8) | channel(0)
}

/// Highlighter composite: multiplies RGB so dark lines stay dark and existing paint keeps its
/// opacity, falling back to [`blend`] over transparent pixels so highlights still show on empty
/// canvas.
pub fn highlight(under: u32, colour: u32, coverage: f64) -> u32 {
    let strength = f64::from(colour >> 24) / 255.0 * coverage.clamp(0.0, 1.0);
    if strength <= 0.0 {
        return under;
    }
    let under_alpha = under >> 24;
    if under_alpha == 0 {
        return blend(under, colour, coverage);
    }
    let channel = |shift: u32| {
        let below = f64::from((under >> shift) & 0xff);
        let tint = f64::from((colour >> shift) & 0xff) / 255.0;
        let factor = (tint - 1.0).mul_add(strength, 1.0);
        ((below * factor).round().clamp(0.0, 255.0) as u32) << shift
    };
    let tinted = under_alpha << 24 | channel(16) | channel(8) | channel(0);
    if under_alpha == 255 {
        return tinted;
    }
    // A partly see-through pixel is tinted as far as it is there, and takes
    // the colour as paint for the part of it that is not.
    blend(
        tinted,
        colour,
        coverage * (1.0 - f64::from(under_alpha) / 255.0),
    )
}

/// Rotation about a rect's centre; tilted shapes inverse-transform pixels into upright space for
/// identical outlines, softened edges, and fades while upright shapes short-circuit.
#[derive(Clone, Copy, Debug)]
struct Tilt {
    centre: (f64, f64),
    cos: f64,
    sin: f64,
}

impl Tilt {
    /// `degrees` clockwise, as the picture is seen, about the middle of
    /// `rect`.
    fn about(rect: Rect, degrees: f64) -> Self {
        let radians = degrees.to_radians();
        Self {
            centre: (
                f64::from(rect.x) + f64::from(rect.width) / 2.0,
                f64::from(rect.y) + f64::from(rect.height) / 2.0,
            ),
            cos: radians.cos(),
            sin: radians.sin(),
        }
    }

    fn is_upright(self) -> bool {
        self.sin.abs() < f64::EPSILON && self.cos > 0.0
    }

    fn upright(self, point: (f64, f64)) -> (f64, f64) {
        if self.is_upright() {
            return point;
        }
        let (dx, dy) = (point.0 - self.centre.0, point.1 - self.centre.1);
        (
            dx.mul_add(self.cos, dy * self.sin) + self.centre.0,
            dy.mul_add(self.cos, -(dx * self.sin)) + self.centre.1,
        )
    }

    fn reach(self, rect: Rect, grow: f64) -> Rect {
        let (left, top) = (f64::from(rect.x), f64::from(rect.y));
        let (right, bottom) = (f64::from(rect.right()), f64::from(rect.bottom()));
        let (mut least, mut most) = ((f64::MAX, f64::MAX), (f64::MIN, f64::MIN));
        for (x, y) in [(left, top), (right, top), (right, bottom), (left, bottom)] {
            let (dx, dy) = (x - self.centre.0, y - self.centre.1);
            let turned = (
                dx.mul_add(self.cos, -(dy * self.sin)) + self.centre.0,
                dx.mul_add(self.sin, dy * self.cos) + self.centre.1,
            );
            least = (least.0.min(turned.0), least.1.min(turned.1));
            most = (most.0.max(turned.0), most.1.max(turned.1));
        }
        Rect::between(
            (
                (least.0 - grow).floor() as i32,
                (least.1 - grow).floor() as i32,
            ),
            ((most.0 + grow).ceil() as i32, (most.1 + grow).ceil() as i32),
        )
    }
}

fn box_distance(point: (f64, f64), rect: Rect) -> f64 {
    let centre = (
        f64::from(rect.x) + f64::from(rect.width) / 2.0,
        f64::from(rect.y) + f64::from(rect.height) / 2.0,
    );
    let half = (f64::from(rect.width) / 2.0, f64::from(rect.height) / 2.0);
    let dx = (point.0 - centre.0).abs() - half.0;
    let dy = (point.1 - centre.1).abs() - half.1;
    if dx > 0.0 || dy > 0.0 {
        dx.max(0.0).hypot(dy.max(0.0))
    } else {
        dx.max(dy)
    }
}

/// Approximate signed distance to an ellipse (negative inside) via the gradient-scaled implicit
/// function; exact for circles and keeps outline thickness uniform around ellipses.
fn ellipse_distance(point: (f64, f64), centre: (f64, f64), radii: (f64, f64)) -> f64 {
    let (a, b) = (radii.0.max(0.5), radii.1.max(0.5));
    let x = (point.0 - centre.0) / a;
    let y = (point.1 - centre.1) / b;
    let value = x.mul_add(x, y * y) - 1.0;
    let gradient = ((2.0 * x / a).powi(2) + (2.0 * y / b).powi(2)).sqrt();
    if gradient <= f64::EPSILON {
        -a.min(b)
    } else {
        value / gradient
    }
}

/// Which source pixels one output pixel is made of, and how much of each.
struct Weight {
    start: i32,
    shares: Vec<f64>,
}

fn weights(source: i32, destination: i32) -> Result<Vec<Weight>, crate::messages::Notice> {
    let memory =
        || crate::messages::notice("there is not enough memory to resize this picture", &[]);
    let ratio = f64::from(source) / f64::from(destination);
    // Every output pixel's weight, and its shares: every source pixel once
    // when shrinking, two a pixel when growing, and one more at each seam.
    let shares = u64::from(source.unsigned_abs()) + 2 * u64::from(destination.unsigned_abs());
    let needed = u64::from(destination.unsigned_abs())
        .saturating_mul(std::mem::size_of::<Weight>() as u64)
        .saturating_add(shares.saturating_mul(std::mem::size_of::<f64>() as u64));
    picture::memory::admit(None, needed).map_err(|shortfall| needs_memory(&shortfall))?;
    let mut weights = Vec::new();
    weights
        .try_reserve_exact(destination as usize)
        .map_err(|_| memory())?;
    for index in 0..destination {
        let mut shares = Vec::new();
        let start;
        if ratio > 1.0 {
            let from = f64::from(index) * ratio;
            let to = from + ratio;
            start = from.floor() as i32;
            let last = ((to.ceil() as i32) - 1).min(source - 1);
            shares
                .try_reserve_exact((last - start + 1).max(1) as usize)
                .map_err(|_| memory())?;
            for pixel in start..=last {
                shares.push(
                    (f64::from(pixel + 1).min(to) - f64::from(pixel).max(from)).max(0.0) / ratio,
                );
            }
        } else {
            let centre = (f64::from(index) + 0.5) * ratio - 0.5;
            let first = (centre.floor() as i32).clamp(-1, source - 1);
            let fraction = centre - centre.floor();
            start = first.max(0);
            shares.try_reserve_exact(2).map_err(|_| memory())?;
            if first < 0 || first >= source - 1 {
                shares.push(1.0);
            } else {
                shares.extend_from_slice(&[1.0 - fraction, fraction]);
            }
        }
        weights.push(Weight { start, shares });
    }
    Ok(weights)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: u32 = 0xffff_0000;
    const BLUE: u32 = 0xff00_00ff;
    const BLACK: u32 = 0xff00_0000;

    const YELLOW: u32 = 0xffff_ff00;

    #[test]
    fn a_highlight_tints_light_parts_and_leaves_dark_writing_as_dark() {
        assert_eq!(highlight(WHITE, YELLOW, 1.0), YELLOW);
        assert_eq!(highlight(BLACK, YELLOW, 1.0), BLACK);
        assert_eq!(highlight(0xff80_8080, YELLOW, 1.0), 0xff80_8000);
        assert_eq!(highlight(WHITE, YELLOW, 0.5), 0xffff_ff80);
        assert_eq!(highlight(WHITE, 0x80ff_ff00, 1.0), 0xffff_ff7f);
        assert_eq!(highlight(RED, YELLOW, 0.0), RED);
        assert_eq!(highlight(TRANSPARENT, YELLOW, 1.0), YELLOW);
        assert!(highlight(0x80ff_ffff, YELLOW, 1.0) >> 24 > 0x80);
    }

    #[test]
    fn a_convex_shape_is_laid_whole_inside_and_softened_only_along_its_sides() {
        let mut mask = Coverage::over(Rect::new(0, 0, 40, 40)).unwrap();
        let corners = [(5.0, 5.0), (35.0, 5.0), (5.0, 35.0)];
        let reached = mask.lay_convex(&corners);
        assert_eq!(mask.at(10, 10), 255, "inside");
        assert_eq!(mask.at(30, 30), 0, "past the long side");
        assert_eq!(mask.at(2, 2), 0, "past the corner");
        assert!(reached.holds_pixel(10, 10));
        let mut reversed = Coverage::over(Rect::new(0, 0, 40, 40)).unwrap();
        let mut backwards = corners;
        backwards.reverse();
        reversed.lay_convex(&backwards);
        assert_eq!(reversed.values, mask.values);
        let mut half = Coverage::over(Rect::new(0, 0, 10, 10)).unwrap();
        half.lay_convex(&[(0.0, 0.0), (10.0, 0.0), (10.0, 5.5), (0.0, 5.5)]);
        assert_eq!(half.at(3, 4), 255);
        assert_eq!(half.at(3, 5), 128);
        assert_eq!(half.at(3, 6), 0);
        let mut nothing = Coverage::over(Rect::new(0, 0, 10, 10)).unwrap();
        assert!(nothing.lay_convex(&[(1.0, 1.0), (8.0, 8.0)]).is_empty());
        assert!(nothing
            .lay_convex(&[(1.0, 1.0), (4.0, 4.0), (8.0, 8.0)])
            .is_empty());
        assert!(nothing.values.iter().all(|value| *value == 0));
    }

    #[test]
    fn pixelating_replaces_every_pixel_with_its_blocks_average() {
        let mut image = Image::new(20, 12, WHITE).unwrap();
        for y in (0..12).step_by(2) {
            for x in (0..20).step_by(2) {
                image.set(x, y, BLACK);
            }
        }
        let outside = image.pixel(0, 11);
        image.pixelate(Rect::new(2, 2, 10, 8), 4).unwrap();
        let grey = 0xffbf_bfbf;
        for (x, y) in [(2, 2), (5, 5), (9, 9), (6, 2)] {
            assert_eq!(image.pixel(x, y), grey, "({x}, {y})");
        }
        for y in 2..10 {
            for x in 2..12 {
                assert_eq!(image.pixel(x, y), grey, "({x}, {y})");
            }
        }
        assert_eq!(image.pixel(0, 0), BLACK);
        assert_eq!(image.pixel(12, 2), BLACK);
        assert_eq!(image.pixel(0, 11), outside);
        let mut faded = Image::new(2, 1, RED).unwrap();
        faded.set(1, 0, 0x0000_00ff);
        faded.pixelate(faded.bounds(), 2).unwrap();
        assert_eq!(faded.pixel(0, 0), 0x80ff_0000);
    }

    #[test]
    fn path_masks_allocate_only_the_pixels_the_picture_can_receive() {
        let clip = Rect::new(0, 0, 40, 40);
        let crossing = vec![(-5.5, -5.5), (4096.5, 4096.5)];
        let outside = vec![(100.5, 200.5), (4096.5, 4096.5)];
        for mask in [
            Coverage::of_paths(&[crossing.clone(), outside.clone()], 2.0, 1.0, clip).unwrap(),
            Coverage::of_fading_path(&crossing, 2.0, 1.0, clip).unwrap(),
        ] {
            assert_eq!(mask.area(), clip);
            assert_eq!(mask.values.len(), 40 * 40);
            assert!(mask.at(5, 5) > 0);
        }
        for mask in [
            Coverage::of_paths(std::slice::from_ref(&outside), 2.0, 1.0, clip).unwrap(),
            Coverage::of_fading_path(&outside, 2.0, 1.0, clip).unwrap(),
        ] {
            assert!(mask.area().is_empty());
            assert!(mask.values.is_empty());
        }
    }

    #[test]
    fn a_picture_is_the_size_it_was_asked_for_and_no_other_size_is_allowed() {
        let image = Image::new(4, 3, RED).expect("a small picture");
        assert_eq!((image.width(), image.height()), (4, 3));
        assert_eq!(image.bounds(), Rect::new(0, 0, 4, 3));
        assert_eq!(image.bytes(), 4 * 3 * 4);
        assert!(image.pixels.iter().all(|pixel| *pixel == RED));
        assert!(Image::new(0, 10, RED).is_err());
        assert!(Image::new(-2, 10, RED).is_err());
        assert!(Image::new(MAX_DIMENSION + 1, 1, RED).is_err());
        assert_eq!(check_size(6000, 4000).unwrap(), 24_000_000);
        let wide = Image::new(8193, 1, RED).unwrap();
        assert_eq!(wide.bytes(), 8193 * 4);
        assert_eq!(wide.resampled(8194, 1).unwrap().width(), 8194);
        assert!(Image::from_argb(8193, 1, vec![RED]).is_err());
    }

    #[test]
    fn tolerated_fills_overlay_each_pixel_and_transparent_ink_changes_nothing() {
        let base = Image::from_argb(2, 1, vec![0xff80_8080, 0xf788_8888]).unwrap();
        for seed in 0..2 {
            let mut unchanged = base.clone();
            assert!(!unchanged.flood(seed, 0, 0x0012_3456, 13).unwrap());
            assert_eq!(unchanged, base);
            for ink in [0x40ff_0000, 0x80ff_0000] {
                let mut filled = base.clone();
                assert!(filled.flood(seed, 0, ink, 13).unwrap());
                for x in 0..2 {
                    assert_eq!(filled.pixel(x, 0), blend(base.pixel(x, 0), ink, 1.0));
                }
            }
        }
    }

    #[test]
    fn replacing_an_area_erases_full_pixels_and_preserves_the_unselected_share() {
        let base = Image::from_argb(3, 1, vec![RED, 0xff80_0080, BLUE]).unwrap();
        let area = FloodArea {
            share: vec![255, 128, 0],
            touched: base.bounds(),
            target: RED,
            width: 3,
        };
        for ink in [TRANSPARENT, 0x4000_ff00] {
            let mut replaced = base.clone();
            assert!(replaced
                .paint_area(&area, Paint::Replace, |_, _| ink)
                .unwrap());
            assert_eq!(replaced.pixel(0, 0), ink);
            assert_eq!(
                replaced.pixel(1, 0),
                swap_share(base.pixel(1, 0), RED, ink, 128.0 / 255.0)
            );
            assert_eq!(replaced.pixel(2, 0), BLUE);
        }
    }

    #[test]
    fn a_picture_turned_over_is_mirrored_one_way_and_turned_back_by_the_same_flip() {
        let mut image = Image::new(3, 2, TRANSPARENT).expect("a picture");
        for y in 0..2 {
            for x in 0..3 {
                image.set(x, y, 0xff00_0000 | (y as u32) << 8 | x as u32);
            }
        }
        let across = image.flipped(Flip::Across).unwrap();
        let down = image.flipped(Flip::Down).unwrap();
        assert_eq!((across.width(), across.height()), (3, 2));
        for y in 0..2 {
            for x in 0..3 {
                assert_eq!(
                    across.pixel(x, y),
                    image.pixel(2 - x, y),
                    "across at {x},{y}"
                );
                assert_eq!(down.pixel(x, y), image.pixel(x, 1 - y), "down at {x},{y}");
            }
        }
        assert_eq!(across.flipped(Flip::Across).unwrap(), image);
        assert_eq!(down.flipped(Flip::Down).unwrap(), image);
        assert_ne!(across, down);
    }

    #[test]
    fn a_quickly_sampled_picture_copies_the_nearest_pixel() {
        let mut image = Image::new(2, 2, RED).expect("a picture");
        image.set(1, 1, BLUE);
        let doubled = image.sampled(4, 4).expect("twice the size");
        assert_eq!(doubled.pixel(0, 0), RED);
        assert_eq!(doubled.pixel(1, 2), RED);
        assert_eq!(doubled.pixel(2, 2), BLUE);
        assert_eq!(doubled.pixel(3, 3), BLUE);
        assert_eq!(image.sampled(1, 1).expect("one pixel").pixel(0, 0), BLUE);
        assert!(image.sampled(0, 3).is_err());
    }

    #[test]
    fn outside_the_picture_there_is_no_pixel_to_read_or_write() {
        let mut image = Image::new(2, 2, BLACK).expect("a picture");
        image.set(5, 0, RED);
        image.set(-1, 0, RED);
        assert_eq!(image.pixel(5, 0), TRANSPARENT);
        assert_eq!(image.pixel(-1, -1), TRANSPARENT);
        assert!(image.pixels.iter().all(|pixel| *pixel == BLACK));
    }

    #[test]
    fn pixels_arrive_as_they_are_and_leave_as_rgba_bytes() {
        let pixels = vec![0x7812_3456, 0xff00_0000, 0x0000_0000, 0x80ff_ff00];
        let image = Image::from_argb(2, 2, pixels.clone()).expect("four pixels");
        assert_eq!(image.pixel(0, 0), pixels[0]);
        assert_eq!(image.pixel(1, 1), pixels[3]);
        assert!(Image::from_argb(2, 2, pixels[..3].to_vec()).is_err());
        assert!(Image::from_argb(0, 2, Vec::new()).is_err());
        assert_eq!(&image.to_rgba().unwrap()[..4], &[0x12, 0x34, 0x56, 0x78]);
    }

    #[test]
    fn laying_a_colour_over_another_mixes_both_the_colour_and_the_opacity() {
        let mut image = Image::new(1, 1, TRANSPARENT).expect("a pixel");
        image.over(0, 0, 0x80ff_0000, 1.0);
        assert_eq!(image.pixel(0, 0) >> 24, 0x80);
        assert_eq!(image.pixel(0, 0) & 0x00ff_ffff, 0x00ff_0000);
        let mut image = Image::new(1, 1, BLUE).expect("a pixel");
        image.over(0, 0, RED, 0.5);
        let mixed = image.pixel(0, 0);
        assert_eq!(
            mixed >> 24,
            0xff,
            "over an opaque pixel nothing turns clear"
        );
        assert_eq!((mixed >> 16) & 0xff, 128);
        assert_eq!(mixed & 0xff, 128);
        let before = image.pixel(0, 0);
        image.over(0, 0, RED, 0.0);
        assert_eq!(image.pixel(0, 0), before);
    }

    #[test]
    fn an_eraser_writes_a_hole_that_blending_could_never_make() {
        let mut image = Image::new(3, 3, RED).expect("a picture");
        image
            .fill(Rect::new(1, 1, 1, 1), TRANSPARENT, Paint::Replace)
            .unwrap();
        assert_eq!(image.pixel(1, 1), TRANSPARENT);
        assert_eq!(image.pixel(0, 0), RED);
        let mut blended = Image::new(3, 3, RED).expect("a picture");
        blended
            .fill(Rect::new(1, 1, 1, 1), TRANSPARENT, Paint::Over)
            .unwrap();
        assert_eq!(blended.pixel(1, 1), RED);
    }

    #[test]
    fn a_fading_polygon_fades_from_where_it_begins_to_nothing_at_its_farthest_point() {
        let wedge = [(10.5, 40.5), (90.5, 10.5), (90.5, 70.5)];
        let mut image = Image::new(100, 80, TRANSPARENT).expect("a picture");
        image
            .fading_polygon(&wedge, wedge[0], RED, Paint::Over)
            .unwrap();
        let along: Vec<u32> = (12..=89).map(|x| image.pixel(x, 40) >> 24).collect();
        assert!(along[0] >= 240, "{along:?}");
        assert!((120..=150).contains(&along[38]), "{along:?}");
        assert!(along[77] <= 30, "{along:?}");
        assert!(along.windows(2).all(|pair| pair[1] <= pair[0]), "{along:?}");
        assert!(image.pixel(80, 20) >> 24 < image.pixel(80, 40) >> 24);
        assert_eq!(image.pixel(50, 5) >> 24, 0);
        let mut solid = Image::new(100, 80, TRANSPARENT).expect("a picture");
        solid.polygon(&wedge, 0.0, RED, Paint::Over).unwrap();
        assert_eq!(solid.pixel(89, 40), RED);
    }

    #[test]
    fn a_shape_is_cut_out_of_its_background_with_nothing_of_the_background_round_it() {
        let mut image = Image::new(60, 40, WHITE).expect("a picture");
        for y in 0..40 {
            for x in 0..60 {
                image.set(x, y, 0xff00_00c0 | ((x as u32 * 4) << 8));
            }
        }
        image
            .ellipse(Rect::new(20, 10, 20, 20), 0.0, 0.0, RED, Paint::Over)
            .unwrap();
        let disc = image.flood_area(30, 20, 0).expect("the disc");
        let bounds = disc.bounds();
        assert!(bounds.holds_pixel(20, 20) && bounds.holds_pixel(39, 20));
        assert!(!bounds.holds_pixel(18, 20) && !bounds.holds_pixel(30, 32));
        let piece = image.cut_out(&disc).expect("a piece");
        assert_eq!(
            (piece.width(), piece.height()),
            (bounds.width, bounds.height)
        );
        assert_eq!(piece.pixel(10, 10), RED);
        assert_eq!(piece.pixel(0, 0), TRANSPARENT);
        let edge: Vec<u32> = (0..piece.height())
            .flat_map(|y| (0..piece.width()).map(move |x| (x, y)))
            .map(|(x, y)| piece.pixel(x, y))
            .filter(|pixel| (1..255).contains(&(pixel >> 24)))
            .collect();
        assert!(!edge.is_empty(), "the edge is not softened at all");
        assert!(
            edge.iter()
                .all(|pixel| pixel & 0x00ff_ffff == RED & 0x00ff_ffff),
            "{edge:08x?}"
        );
        let mut elsewhere = image.clone();
        elsewhere.stamp(&piece, 2, 2).unwrap();
        assert_eq!(elsewhere.pixel(2, 2), image.pixel(2, 2));
        assert_eq!(elsewhere.pixel(12, 12), RED);
        let moved = disc.shifted(5, -3).unwrap();
        assert_eq!(
            moved.bounds(),
            bounds.offset(5, -3).intersect(image.bounds())
        );
        assert_eq!(moved.share(35, 17), 255);
        assert_eq!(moved.share(30, 20), disc.share(25, 23));
        assert!(moved.fits(&image));
    }

    /// Test helper drawing a line segment in continuous coordinates where pixel centres sit at `(x
    /// + 0.5, y + 0.5)` (integer coordinates straddle two pixels).
    fn stroke(image: &mut Image, from: (f64, f64), to: (f64, f64), radius: f64, colour: u32) {
        image
            .cover(
                &Coverage::of_feathered_path(&[from, to], radius, 0.0),
                colour,
                Paint::Over,
            )
            .unwrap();
    }

    #[test]
    fn a_stroke_joins_two_points_rather_than_dotting_them() {
        let mut image = Image::new(40, 40, TRANSPARENT).expect("a picture");
        stroke(&mut image, (5.5, 20.5), (35.5, 20.5), 2.0, BLACK);
        for x in 6..34 {
            assert!(image.pixel(x, 20) >> 24 > 0, "the stroke has a hole at {x}");
        }
        assert_eq!(image.pixel(20, 20), BLACK, "and its middle is solid");
        assert_eq!(image.pixel(20, 30), TRANSPARENT, "and it is not everywhere");
        assert!(image.pixel(36, 20) >> 24 > 0);
        assert_eq!(image.pixel(39, 20), TRANSPARENT);
    }

    #[test]
    fn a_stroke_is_the_width_it_was_given() {
        let measure = |radius: f64| {
            let mut image = Image::new(40, 40, TRANSPARENT).expect("a picture");
            stroke(&mut image, (5.5, 20.5), (35.5, 20.5), radius, BLACK);
            (0..40).filter(|y| image.pixel(20, *y) >> 24 > 200).count()
        };
        assert_eq!(measure(0.5), 1, "the thinnest stroke is one pixel");
        assert!(measure(4.0) >= 7 && measure(4.0) <= 9, "{}", measure(4.0));
        assert!(measure(8.0) > measure(4.0));
    }

    #[test]
    fn a_stroke_of_one_point_is_a_dot() {
        let mut image = Image::new(20, 20, TRANSPARENT).expect("a picture");
        stroke(&mut image, (10.5, 10.5), (10.5, 10.5), 3.0, BLACK);
        assert_eq!(image.pixel(10, 10), BLACK);
        assert_eq!(image.pixel(19, 19), TRANSPARENT);
        let inked = (0..20)
            .flat_map(|y| (0..20).map(move |x| (x, y)))
            .filter(|(x, y)| image.pixel(*x, *y) >> 24 > 0)
            .count();
        assert!((20..=60).contains(&inked), "a dot covered {inked} pixels");
    }

    #[test]
    fn a_rectangle_is_drawn_outlined_or_filled() {
        let mut outline = Image::new(20, 20, TRANSPARENT).expect("a picture");
        outline
            .rectangle(Rect::new(4, 4, 12, 12), 0.0, 2.0, BLACK, Paint::Over)
            .unwrap();
        assert!(outline.pixel(4, 10) >> 24 > 0, "the left edge is drawn");
        assert!(outline.pixel(15, 10) >> 24 > 0, "and the right one");
        assert_eq!(outline.pixel(10, 10), TRANSPARENT, "the middle is not");

        let mut filled = Image::new(20, 20, TRANSPARENT).expect("a picture");
        filled
            .rectangle(Rect::new(4, 4, 12, 12), 0.0, 0.0, RED, Paint::Over)
            .unwrap();
        assert_eq!(filled.pixel(10, 10), RED);
        assert_eq!(filled.pixel(4, 4), RED);
        assert_eq!(filled.pixel(16, 16), TRANSPARENT, "and stops at its edge");
    }

    #[test]
    fn an_ellipse_is_round_rather_than_square() {
        let mut image = Image::new(40, 40, TRANSPARENT).expect("a picture");
        image
            .ellipse(Rect::new(5, 5, 30, 30), 0.0, 0.0, BLACK, Paint::Over)
            .unwrap();
        assert_eq!(image.pixel(20, 20), BLACK, "its middle is filled");
        assert_eq!(image.pixel(6, 6), TRANSPARENT, "and its corners are not");
        assert!(image.pixel(20, 6) >> 24 > 0, "but the top of it is");

        let mut outline = Image::new(40, 40, TRANSPARENT).expect("a picture");
        outline
            .ellipse(Rect::new(5, 5, 30, 30), 0.0, 2.0, BLACK, Paint::Over)
            .unwrap();
        assert!(outline.pixel(20, 5) >> 24 > 0);
        assert_eq!(outline.pixel(20, 20), TRANSPARENT);
    }

    /// Whether two pictures differ by no more than one step in any channel
    /// of any pixel: the last bit of a turn worked out in floating point.
    fn alike(one: &Image, other: &Image) -> bool {
        (0..one.height()).all(|y| {
            (0..one.width()).all(|x| {
                let (a, b) = (one.pixel(x, y), other.pixel(x, y));
                (0..4)
                    .all(|byte| ((a >> (8 * byte)) & 0xff).abs_diff((b >> (8 * byte)) & 0xff) <= 1)
            })
        })
    }

    #[test]
    fn a_tilted_shape_is_the_upright_one_turned_about_its_middle() {
        let blank = || Image::new(60, 60, WHITE).expect("a picture");
        let (wide, tall) = (Rect::new(10, 22, 40, 16), Rect::new(22, 10, 16, 40));
        let (mut turned, mut upright) = (blank(), blank());
        turned.ellipse(wide, 90.0, 2.0, BLACK, Paint::Over).unwrap();
        upright.ellipse(tall, 0.0, 2.0, BLACK, Paint::Over).unwrap();
        assert!(
            alike(&turned, &upright),
            "the turned oval is not the tall one"
        );
        let (mut turned, mut upright) = (blank(), blank());
        turned
            .rectangle(wide, -90.0, 0.0, RED, Paint::Over)
            .unwrap();
        upright.rectangle(tall, 0.0, 0.0, RED, Paint::Over).unwrap();
        assert!(
            alike(&turned, &upright),
            "the turned box is not the tall one"
        );
        let (mut turned, mut upright) = (blank(), blank());
        turned.glow(wide, 90.0, RED, Paint::Over).unwrap();
        upright.glow(tall, 0.0, RED, Paint::Over).unwrap();
        assert!(
            alike(&turned, &upright),
            "the turned glow is not the tall one"
        );
        let mut slanted = blank();
        slanted
            .rectangle(Rect::new(5, 27, 50, 6), 45.0, 0.0, RED, Paint::Over)
            .unwrap();
        for (x, y) in [(30, 30), (44, 44), (15, 15)] {
            assert_eq!(slanted.pixel(x, y), RED, "the diagonal at {x},{y}");
        }
        for (x, y) in [(50, 30), (8, 30), (44, 15)] {
            assert_eq!(slanted.pixel(x, y), WHITE, "off the diagonal at {x},{y}");
        }
    }

    #[test]
    fn a_glow_is_strongest_in_its_middle_and_fades_to_nothing_at_its_edge() {
        let mut image = Image::new(40, 40, TRANSPARENT).expect("a picture");
        image
            .glow(Rect::new(0, 0, 40, 40), 0.0, RED, Paint::Over)
            .unwrap();
        let alpha = |x: i32, y: i32| image.pixel(x, y) >> 24;
        assert!(alpha(20, 20) >= 250, "nearly all of it in the middle");
        for step in 20..39 {
            assert!(alpha(step + 1, 20) <= alpha(step, 20), "brighter at {step}");
            assert!(alpha(20, step + 1) <= alpha(20, step), "brighter at {step}");
        }
        assert!(alpha(30, 20) < alpha(25, 20), "it really fades");
        assert!(alpha(39, 20) < 8, "{} at the edge", alpha(39, 20));
        assert_eq!(image.pixel(1, 1), TRANSPARENT);
        let mut over = Image::new(40, 40, BLUE).expect("a picture");
        over.glow(Rect::new(10, 10, 20, 20), 0.0, RED, Paint::Over)
            .unwrap();
        assert_eq!(over.pixel(2, 2), BLUE, "outside it, the picture is kept");
        let [alpha, red, _, blue] = over.pixel(24, 20).to_be_bytes();
        assert_eq!(alpha, 255, "the picture stays solid");
        assert!(red > 0 && blue > 0, "part blue, part red: {red} {blue}");
    }

    #[test]
    fn a_polygon_is_filled_inside_its_corners_and_nowhere_else() {
        let triangle = [(20.0, 4.0), (36.0, 36.0), (4.0, 36.0)];
        let mut image = Image::new(40, 40, TRANSPARENT).expect("a picture");
        image.polygon(&triangle, 0.0, RED, Paint::Over).unwrap();
        assert_eq!(image.pixel(20, 25), RED, "its middle is filled");
        assert_eq!(image.pixel(8, 8), TRANSPARENT, "beside the point is not");
        assert_eq!(image.pixel(32, 8), TRANSPARENT);
        assert_eq!(image.pixel(20, 38), TRANSPARENT, "nor below the base");
        assert!(image.pixel(20, 5) >> 24 > 0, "but the point itself is");

        let mut outline = Image::new(40, 40, TRANSPARENT).expect("a picture");
        outline.polygon(&triangle, 2.0, BLACK, Paint::Over).unwrap();
        assert_eq!(outline.pixel(20, 25), TRANSPARENT, "an outline is hollow");
        assert!(outline.pixel(20, 35) >> 24 > 0, "the base is drawn");
        assert!(outline.pixel(28, 20) >> 24 > 0, "and the side back to it");
    }

    #[test]
    fn a_colour_that_can_be_seen_through_tints_what_it_is_laid_on() {
        let half_red = 0x80ff_0000;
        let mut image = Image::new(10, 10, BLUE).expect("a picture");
        assert!(image.flood(5, 5, half_red, 0).unwrap());
        let [alpha, red, green, blue] = image.pixel(5, 5).to_be_bytes();
        assert_eq!(alpha, 255, "the picture stays solid");
        assert!(
            red > 100 && blue > 100 && green == 0,
            "{:08x}",
            image.pixel(5, 5)
        );
        let mut image = Image::new(10, 10, BLUE).expect("a picture");
        image
            .polygon(
                &[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)],
                0.0,
                half_red,
                Paint::Over,
            )
            .unwrap();
        assert_eq!(image.pixel(5, 5) >> 24, 255);
        assert!((image.pixel(5, 5) >> 16) & 0xff > 100);
        assert_eq!(
            blend(BLUE, TRANSPARENT, 1.0),
            BLUE,
            "nothing over is nothing"
        );
    }

    #[test]
    fn a_polygon_of_hundreds_of_sides_is_softened_only_along_its_edge() {
        // Exercises the row-by-row polygon rasterizer on a 600-sided curve to verify solid
        // interior, softened edge, and no spill beyond 1px.
        let corners: Vec<(f64, f64)> = (0..600)
            .map(|index| {
                let angle = std::f64::consts::TAU * f64::from(index) / 600.0;
                (400.0 + 380.0 * angle.cos(), 300.0 + 280.0 * angle.sin())
            })
            .collect();
        let mut image = Image::new(800, 600, WHITE).expect("a picture");
        image.polygon(&corners, 0.0, RED, Paint::Over).unwrap();
        assert_eq!(image.pixel(400, 300), RED);
        assert_eq!(image.pixel(778, 300), RED, "solid right up to the edge");
        assert_eq!(image.pixel(782, 300), WHITE, "and nothing past it");
        assert_eq!(image.pixel(5, 5), WHITE);
        let softened = (0..600)
            .flat_map(|y| (0..800).map(move |x| (x, y)))
            .filter(|(x, y)| ![RED, WHITE].contains(&image.pixel(*x, *y)))
            .count();
        assert!(
            softened > 1_000,
            "the edge is softened all round: {softened}"
        );
        assert!(softened < 6_000, "and only the edge: {softened}");

        let mut outline = Image::new(800, 600, WHITE).expect("a picture");
        outline.polygon(&corners, 4.0, BLUE, Paint::Over).unwrap();
        assert_eq!(outline.pixel(780, 300), BLUE, "the outline is drawn");
        assert_eq!(outline.pixel(400, 300), WHITE, "and is hollow");
    }

    #[test]
    fn a_polygon_that_crosses_itself_is_filled_everywhere_it_encloses() {
        // A five-pointed star drawn in one stroke, whose middle the outline
        // goes round twice: an even-odd fill would leave it empty.
        let star: Vec<(f64, f64)> = (0..5)
            .map(|index| {
                let angle = std::f64::consts::PI * (-0.5 + 0.8 * f64::from(index));
                (30.0 + 25.0 * angle.cos(), 30.0 + 25.0 * angle.sin())
            })
            .collect();
        let mut image = Image::new(60, 60, TRANSPARENT).expect("a picture");
        image.polygon(&star, 0.0, BLUE, Paint::Over).unwrap();
        assert_eq!(image.pixel(30, 30), BLUE, "the middle of the star");
        assert_eq!(image.pixel(30, 9), BLUE, "and its top point");
        assert_eq!(image.pixel(2, 2), TRANSPARENT);
        image.polygon(&[], 0.0, RED, Paint::Over).unwrap();
        let mut edge = Image::new(10, 10, TRANSPARENT).expect("a picture");
        edge.polygon(
            &[(-20.0, -20.0), (30.0, -20.0), (5.0, 30.0)],
            0.0,
            RED,
            Paint::Over,
        )
        .unwrap();
        assert_eq!(edge.pixel(5, 5), RED);
    }

    #[test]
    fn a_flood_fill_takes_one_area_and_stops_at_its_border() {
        let mut image = Image::new(10, 10, WHITE).expect("a picture");
        image
            .fill(Rect::new(5, 0, 1, 10), BLACK, Paint::Replace)
            .unwrap();
        assert!(image.flood(0, 0, RED, 0).unwrap());
        assert_eq!(image.pixel(4, 9), RED);
        assert_eq!(image.pixel(5, 5), BLACK, "the wall is still there");
        assert_eq!(image.pixel(6, 5), WHITE, "and so is the far side");
        assert!(!image.flood(0, 0, RED, 0).unwrap());
        assert!(
            !image.flood(-1, 0, RED, 0).unwrap(),
            "and outside the picture is not a place"
        );
    }

    #[test]
    fn a_flood_fill_with_room_to_spare_crosses_a_near_enough_colour() {
        let mut image = Image::new(4, 1, WHITE).expect("a picture");
        image.set(1, 0, 0xfff8_f8f8);
        image.set(2, 0, BLACK);
        assert!(image.flood(0, 0, RED, 16).unwrap());
        assert_eq!(image.pixel(1, 0), RED, "near enough is the same area");
        assert_eq!(image.pixel(2, 0), BLACK, "and far enough is not");
    }

    #[test]
    fn a_flood_fill_takes_a_softened_edge_two_pixels_wide_with_it() {
        // Guards 2px antialiased edges (as from resizing): stopping at the solid edge leaves a pale
        // halo, while 1px lookahead misreads the outer pixel as the line colour.
        let mut image = Image::new(9, 1, WHITE).expect("a picture");
        let greys = [0xffcc_cccc, 0xff66_6666, BLACK, 0xff66_6666, 0xffcc_cccc];
        for (step, grey) in greys.iter().enumerate() {
            image.set(2 + step as i32, 0, *grey);
        }
        assert!(image.flood(0, 0, RED, 0).unwrap());
        assert_eq!(image.pixel(1, 0), RED, "the white area itself");
        for (x, red) in [(2, 0xcc), (3, 0x66)] {
            let pixel = image.pixel(x, 0);
            assert!(
                ((pixel >> 16) & 0xff).abs_diff(red) <= 2,
                "{x}: {pixel:08x}"
            );
            assert!(pixel & 0xffff <= 0x0202, "{x} kept some white: {pixel:08x}");
        }
        assert_eq!(image.pixel(4, 0), BLACK, "and the line itself is the line");
        assert_eq!(image.pixel(8, 0), WHITE);
        assert_eq!(image.pixel(6, 0), 0xffcc_cccc);
    }

    #[test]
    fn a_fill_takes_every_trace_of_the_old_colour_out_of_a_line_s_softened_edge() {
        let mut image = Image::new(60, 60, WHITE).expect("a picture");
        image
            .ellipse(Rect::new(10, 10, 40, 40), 0.0, 3.0, BLACK, Paint::Over)
            .unwrap();
        assert!(image.flood(30, 30, RED, 0).unwrap());
        let mut edge = 0;
        for y in 0..60 {
            for x in 0..60 {
                let from_middle = (f64::from(x) + 0.5 - 30.0).hypot(f64::from(y) + 0.5 - 30.0);
                // Check within radius 19.5 (inside the r=20 ellipse centerline) so only fill, line,
                // or their mix remains with zero green or blue.
                if from_middle > 19.5 {
                    continue;
                }
                let pixel = image.pixel(x, y);
                let (green, blue) = ((pixel >> 8) & 0xff, pixel & 0xff);
                assert!(
                    green <= 2 && blue <= 2,
                    "{x},{y} kept some of the white: {pixel:08x}"
                );
                if pixel != RED && pixel != BLACK {
                    edge += 1;
                }
            }
        }
        assert!(edge > 20, "the outline had no softened edge to test");
    }

    #[test]
    fn a_fill_never_reaches_across_a_faint_line_into_the_area_beyond_it() {
        // A faint line with one dark pixel in it: the edge beside that pixel
        // is partly the area's colour, and the white on the line's far side is
        // a different area even though it is the same white.
        let mut image = Image::new(20, 5, WHITE).expect("a picture");
        image
            .fill(Rect::new(10, 0, 1, 5), 0xffe0_e0e0, Paint::Replace)
            .unwrap();
        image.set(10, 0, BLACK);
        assert!(image.flood(2, 2, RED, 0).unwrap());
        assert_eq!(image.pixel(5, 2), RED, "the area clicked in was filled");
        for y in 0..5 {
            for x in 11..20 {
                assert_eq!(image.pixel(x, y), WHITE, "the fill leaked to {x},{y}");
            }
        }
    }

    #[test]
    fn swapping_a_share_keeps_the_line_and_changes_only_what_it_was_drawn_on() {
        let half_grey = 0xff80_8080;
        let swapped = swap_share(half_grey, WHITE, RED, 128.0 / 255.0);
        assert_eq!(swapped >> 24, 0xff);
        assert!(((swapped >> 16) & 0xff).abs_diff(128) <= 1, "{swapped:08x}");
        assert!(
            (swapped >> 8) & 0xff <= 1 && swapped & 0xff <= 1,
            "{swapped:08x}"
        );
        let cleared = swap_share(half_grey, WHITE, TRANSPARENT, 128.0 / 255.0);
        assert!((cleared >> 24).abs_diff(127) <= 1, "{cleared:08x}");
        assert_eq!(cleared & 0x00ff_ffff, 0, "{cleared:08x}");
        assert_eq!(swap_share(WHITE, WHITE, RED, 1.0), RED);
    }

    #[test]
    fn a_flood_fill_does_not_bleed_across_a_border_that_is_a_real_one() {
        let mut image = Image::new(8, 3, WHITE).expect("a picture");
        image
            .fill(Rect::new(4, 0, 4, 3), BLUE, Paint::Replace)
            .unwrap();
        assert!(image.flood(0, 0, RED, 0).unwrap());
        for y in 0..3 {
            assert_eq!(image.pixel(3, y), RED, "the white side was not filled");
            assert_eq!(image.pixel(4, y), BLUE, "the blue side was tinted");
            assert_eq!(image.pixel(5, y), BLUE);
        }
    }

    #[test]
    fn a_stroke_gathered_into_a_mask_is_laid_down_exactly_once() {
        let ink = 0x80ff_0000;
        let path: Vec<(f64, f64)> = (0..20).map(|step| (5.5 + f64::from(step), 10.5)).collect();
        let base = Image::new(40, 20, WHITE).expect("a picture");
        let mut gathered = base.clone();
        let mut mask = Coverage::over(base.bounds()).unwrap();
        let area = mask.lay(&path, 3.0);
        gathered
            .compose(&base, area, &[&mask], ink, Paint::Over)
            .unwrap();

        let mut piecemeal = base.clone();
        for pair in path.windows(2) {
            stroke(&mut piecemeal, pair[0], pair[1], 3.0, ink);
        }
        assert_ne!(
            piecemeal.pixel(15, 10),
            gathered.pixel(15, 10),
            "drawing piece by piece did not pile the colour up at all"
        );
        for x in 8..18 {
            assert_eq!(
                gathered.pixel(x, 10),
                gathered.pixel(8, 10),
                "the stroke is uneven at {x}"
            );
        }
        // And laying the same path in again changes nothing, which is what
        // lets a drag keep adding to a stroke.
        let again = mask.lay(&path, 3.0);
        let mut twice = base.clone();
        twice
            .compose(&base, again, &[&mask], ink, Paint::Over)
            .unwrap();
        assert_eq!(twice, gathered);
    }

    #[test]
    fn a_mask_covers_only_where_it_was_laid_and_only_what_it_is_over() {
        let mut mask = Coverage::over(Rect::new(0, 0, 20, 20)).unwrap();
        let touched = mask.lay(&[(10.5, 10.5)], 0.5);
        assert_eq!(mask.at(10, 10), 255, "the dot itself");
        assert_eq!(mask.at(0, 0), 0, "and nowhere else");
        assert!(touched.holds_pixel(10, 10));
        assert!(!touched.holds_pixel(0, 0));
        let small = Coverage::of_feathered_path(&[(3.5, 3.5), (5.5, 3.5)], 1.0, 0.0);
        assert!(small.at(4, 3) > 0);
        assert_eq!(small.at(15, 15), 0);
        assert!(small.area().holds_pixel(4, 3));
        let nothing = Coverage::of_feathered_path(&[], 4.0, 0.0);
        assert!(nothing.area().is_empty());
        assert_eq!(nothing.at(0, 0), 0);
    }

    #[test]
    fn cropping_keeps_exactly_the_part_that_was_asked_for() {
        let mut image = Image::new(8, 8, WHITE).expect("a picture");
        image.set(3, 4, RED);
        let cropped = image.cropped(Rect::new(2, 2, 4, 4)).expect("inside");
        assert_eq!((cropped.width(), cropped.height()), (4, 4));
        assert_eq!(cropped.pixel(1, 2), RED, "the marked pixel moved with it");
        assert_eq!(cropped.pixel(0, 0), WHITE);
        let clipped = image.cropped(Rect::new(6, 6, 10, 10)).expect("overlapping");
        assert_eq!((clipped.width(), clipped.height()), (2, 2));
        assert!(image.cropped(Rect::new(20, 20, 4, 4)).is_err());
        assert!(image.cropped(Rect::new(0, 0, 0, 4)).is_err());
    }

    #[test]
    fn a_bigger_canvas_keeps_the_picture_and_pads_the_rest() {
        let image = Image::new(2, 2, RED).expect("a picture");
        let grown = image
            .on_canvas(Rect::new(0, 0, 4, 3), WHITE)
            .expect("a bigger canvas");
        assert_eq!((grown.width(), grown.height()), (4, 3));
        assert_eq!(grown.pixel(1, 1), RED);
        assert_eq!(grown.pixel(2, 0), WHITE);
        assert_eq!(grown.pixel(3, 2), WHITE);
        let shrunk = image
            .on_canvas(Rect::new(0, 0, 1, 1), WHITE)
            .expect("a smaller canvas");
        assert_eq!((shrunk.width(), shrunk.height()), (1, 1));
        assert_eq!(shrunk.pixel(0, 0), RED);
    }

    #[test]
    fn a_canvas_reaching_past_an_edge_keeps_the_picture_where_the_box_puts_it() {
        let mut image = Image::new(2, 2, RED).expect("a picture");
        image.set(0, 0, WHITE);
        let grown = image
            .on_canvas(Rect::new(-1, -1, 4, 4), TRANSPARENT)
            .expect("a canvas around it");
        assert_eq!((grown.width(), grown.height()), (4, 4));
        assert_eq!(grown.pixel(1, 1), WHITE, "the old corner moved by one");
        assert_eq!(grown.pixel(2, 2), RED);
        assert_eq!(grown.pixel(0, 0), TRANSPARENT);
        assert_eq!(grown.pixel(3, 3), TRANSPARENT);
        let cut = image
            .on_canvas(Rect::new(1, 1, 1, 1), TRANSPARENT)
            .expect("a canvas inside it");
        assert_eq!((cut.width(), cut.height()), (1, 1));
        assert_eq!(cut.pixel(0, 0), RED);
        let away = image
            .on_canvas(Rect::new(8, 8, 2, 2), WHITE)
            .expect("a canvas beside it");
        assert_eq!(away.pixel(0, 0), WHITE);
        assert!(image.on_canvas(Rect::new(0, 0, 0, 4), WHITE).is_err());
    }

    #[test]
    fn resizing_keeps_the_picture_recognisable_both_ways() {
        let mut image = Image::new(8, 8, WHITE).expect("a picture");
        image
            .fill(Rect::new(0, 0, 4, 8), RED, Paint::Replace)
            .unwrap();
        let doubled = image.resampled(16, 16).expect("twice the size");
        assert_eq!((doubled.width(), doubled.height()), (16, 16));
        assert_eq!(doubled.pixel(2, 2), RED, "the left half is still red");
        assert_eq!(doubled.pixel(13, 2), WHITE, "and the right half is not");
        let halved = image.resampled(4, 4).expect("half the size");
        assert_eq!(halved.pixel(0, 0), RED);
        assert_eq!(halved.pixel(3, 3), WHITE);
        assert_eq!(image.resampled(8, 8).expect("unchanged"), image);
        assert!(image.resampled(0, 4).is_err());
    }

    #[test]
    fn shrinking_averages_rather_than_dropping_every_other_pixel() {
        let mut image = Image::new(8, 8, BLACK).expect("a picture");
        for y in 0..8 {
            for x in 0..8 {
                if (x + y) % 2 == 0 {
                    image.set(x, y, WHITE);
                }
            }
        }
        let half = image.resampled(4, 4).expect("half the size");
        for y in 0..4 {
            for x in 0..4 {
                let grey = (half.pixel(x, y) >> 16) & 0xff;
                assert!((120..=136).contains(&grey), "{x},{y} came out {grey}");
            }
        }
    }

    #[test]
    fn shrinking_a_transparent_edge_keeps_the_colour_it_had() {
        // Premultiplied mixing is the whole point: a red pixel beside a
        // transparent one averages to a fainter red, never to a dark one.
        let mut image = Image::new(2, 1, TRANSPARENT).expect("a picture");
        image.set(0, 0, RED);
        let single = image.resampled(1, 1).expect("one pixel");
        let pixel = single.pixel(0, 0);
        assert_eq!(pixel >> 24, 128, "half of it was covered");
        assert_eq!((pixel >> 16) & 0xff, 255, "and what covered it was red");
        assert_eq!(pixel & 0xffff, 0);
    }

    #[test]
    fn stamping_lays_one_picture_over_another_where_it_was_put() {
        let mut image = Image::new(6, 6, WHITE).expect("a picture");
        let mut piece = Image::new(2, 2, RED).expect("a piece");
        piece.set(1, 1, TRANSPARENT);
        image.stamp(&piece, 3, 3).unwrap();
        assert_eq!(image.pixel(3, 3), RED);
        assert_eq!(image.pixel(4, 4), WHITE, "a clear pixel covers nothing");
        assert_eq!(image.pixel(0, 0), WHITE);
        image.stamp(&piece, 5, 5).unwrap();
        assert_eq!(image.pixel(5, 5), RED);
    }
    #[test]
    fn drawing_refused_the_memory_for_its_own_pixels_leaves_the_picture_as_it_was() {
        let image = Image::new(12, 9, WHITE).unwrap();
        refusal::refuse(Storage::Pixels, 0);
        assert!(image.flipped(Flip::Across).is_err());
        assert!(!refusal::pending());
        refusal::refuse(Storage::Mask, 0);
        assert!(Coverage::over(image.bounds()).is_err());
        assert!(!refusal::pending());

        let piece = Image::new(3, 3, RED).unwrap();
        let mut mask = Coverage::over(image.bounds()).unwrap();
        mask.lay(&[(4.5, 4.5)], 2.0);
        let area = image.flood_area(0, 0, 0).unwrap();
        type Refused = fn(&mut Image, &Image, &Coverage, &FloodArea) -> bool;
        let operations: [(&str, Refused); 11] = [
            ("stamp", |image, piece, _, _| {
                image.stamp(piece, 2, 2).is_err()
            }),
            ("fill", |image, _, _, _| {
                image.fill(Rect::new(1, 1, 3, 3), RED, Paint::Over).is_err()
            }),
            ("rectangle", |image, _, _, _| {
                image
                    .rectangle(Rect::new(1, 1, 6, 5), 15.0, 2.0, RED, Paint::Over)
                    .is_err()
            }),
            ("ellipse", |image, _, _, _| {
                image
                    .ellipse(Rect::new(1, 1, 6, 5), 0.0, 0.0, RED, Paint::Over)
                    .is_err()
            }),
            ("glow", |image, _, _, _| {
                image
                    .glow(Rect::new(1, 1, 6, 5), 0.0, RED, Paint::Over)
                    .is_err()
            }),
            ("polygon", |image, _, _, _| {
                let corners = [(1.5, 1.5), (9.5, 2.5), (5.5, 8.5)];
                image.polygon(&corners, 0.0, RED, Paint::Over).is_err()
            }),
            ("fading polygon", |image, _, _, _| {
                let corners = [(1.5, 1.5), (9.5, 2.5), (5.5, 8.5)];
                image
                    .fading_polygon(&corners, corners[0], RED, Paint::Over)
                    .is_err()
            }),
            ("compose", |image, _, mask, _| {
                let base = image.clone();
                image
                    .compose(&base, mask.area(), &[mask], RED, Paint::Over)
                    .is_err()
            }),
            ("cover", |image, _, mask, _| {
                image.cover(mask, RED, Paint::Over).is_err()
            }),
            ("flood", |image, _, _, _| image.flood(0, 0, RED, 0).is_err()),
            ("paint an area", |image, _, _, area| {
                image.paint_area(area, Paint::Replace, |_, _| RED).is_err()
            }),
        ];
        for (name, operation) in operations {
            // Held as the history holds the picture it keeps.
            let held = image.clone();
            let mut drawn = image.clone();
            refusal::refuse(Storage::Pixels, 0);
            assert!(operation(&mut drawn, &piece, &mask, &area), "{name}");
            assert!(!refusal::pending(), "{name} never asked for its own pixels");
            assert_eq!(drawn, held, "{name}");
            assert_eq!(drawn.storage_identity(), held.storage_identity(), "{name}");
            assert!(!operation(&mut drawn, &piece, &mask, &area), "{name}");
            assert_ne!(drawn, held, "{name}");
        }
    }

    #[test]
    fn a_noop_fill_keeps_the_shared_pixel_storage_without_traversing_it() {
        let mut image = Image::new(120, 100, WHITE).unwrap();
        let original = image.clone();
        assert!(Arc::ptr_eq(&image.pixels, &original.pixels));
        assert!(!image.flood(0, 0, WHITE, 0).unwrap());
        assert!(!image.flood(0, 0, TRANSPARENT, 255).unwrap());
        assert!(Arc::ptr_eq(&image.pixels, &original.pixels));
        image.set(0, 0, BLACK);
        assert_eq!(original.pixel(0, 0), WHITE);
    }

    #[test]
    fn scanline_membership_matches_pixel_traversal_including_soft_borders() {
        for tolerance in [0, 13, 64] {
            let mut image = Image::new(40, 30, WHITE).unwrap();
            image
                .fill(Rect::new(12, 0, 2, 25), BLACK, Paint::Replace)
                .unwrap();
            image
                .ellipse(Rect::new(3, 4, 32, 21), 0.0, 2.0, RED, Paint::Over)
                .unwrap();
            for (x, y) in [(0, 0), (20, 0), (12, 5), (15, 28)] {
                let target = image.pixel(x, y);
                let mut share = vec![0; image.pixels.len()];
                let mut pending = vec![(x, y)];
                let mut border = Vec::new();
                while let Some((x, y)) = pending.pop() {
                    let Some(index) = image.index(x, y) else {
                        continue;
                    };
                    if share[index] == 255 {
                        continue;
                    }
                    if !super::alike(image.pixel(x, y), target, tolerance) {
                        border.push((x, y));
                        continue;
                    }
                    share[index] = 255;
                    pending.extend_from_slice(&[(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)]);
                }
                if !border.is_empty() {
                    image.feather(&border, &mut share, target, tolerance);
                }
                assert_eq!(image.flood_area(x, y, tolerance).unwrap().share, share);
            }
        }
    }
}

#[cfg(test)]
#[path = "resample_tests.rs"]
mod resample_tests;

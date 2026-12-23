//! ARGB8888 window buffer shared by all repo apps (implements
//! `seeddesk_ui::appearance::skin::Painter`). Layout and `line`/`dot` take logical pixels (real
//! `f64`), while `stamp`/`fill_device`/`blend` use buffer pixels; `crate::icon` draws pictures and
//! `crate::frame_png::keep` writes PNGs when `SEEDDESK_APP_FRAME_DIR` is set.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use crate::geom::{distance_to_segment, edge_coverage, whole_pixel, Rect};
use seeddesk_ui::appearance::skin::Part;
use seeddesk_ui::appearance::Ink;

mod painter;

struct TrustedBuffer {
    width: i32,
    height: i32,
    mask: Vec<u8>,
}

thread_local! {
    static TRACK_TRUSTED: Cell<bool> = const { Cell::new(false) };
    static TRUSTED_BUFFERS: RefCell<HashMap<usize, TrustedBuffer>> =
        RefCell::new(HashMap::new());
}

/// Scope that records per-pixel [`seeddesk_ui::appearance::TrustedSurface`]
/// masks for canvases painted on this thread while style-gallery pictures are
/// captured. Outside this scope, canvas painting allocates and records nothing.
#[must_use]
pub struct TrustedMaskScope {
    previous: bool,
}

impl Drop for TrustedMaskScope {
    fn drop(&mut self) {
        TRACK_TRUSTED.with(|active| active.set(self.previous));
        if !self.previous {
            TRUSTED_BUFFERS.with(|buffers| buffers.borrow_mut().clear());
        }
    }
}

pub fn track_trusted_masks() -> TrustedMaskScope {
    let previous = TRACK_TRUSTED.with(|active| {
        let was = active.get();
        active.set(true);
        was
    });
    TrustedMaskScope { previous }
}

#[must_use]
pub fn take_trusted_mask(bytes: &[u8], width: i32, height: i32) -> Option<Vec<u8>> {
    TRUSTED_BUFFERS.with(|buffers| {
        let mut buffers = buffers.borrow_mut();
        let entry = buffers.remove(&(bytes.as_ptr() as usize))?;
        (entry.width == width && entry.height == height).then_some(entry.mask)
    })
}

/// Write or retire the `.trusted-mask` sidecar beside `png_path` using the
/// trusted-surface mask recorded while painting `bytes`.
pub fn keep_trusted_mask(png_path: &Path, bytes: &[u8], width: i32, height: i32) {
    let mask_path = seeddesk_ui::appearance::theme::probe::trusted_mask_path(png_path);
    let encoded = take_trusted_mask(bytes, width, height).and_then(|mask| {
        let (Ok(w), Ok(h)) = (u32::try_from(width), u32::try_from(height)) else {
            return None;
        };
        seeddesk_ui::appearance::theme::probe::encode_trusted_mask(w, h, &mask)
    });
    seeddesk_app_media::frame_png::write_sidecar(&mask_path, encoded.as_deref())
        .expect("keep gallery trusted mask");
}

fn mark_trusted_span(buffer_key: usize, width: i32, height: i32, start_pixel: usize, count: usize) {
    if !TRACK_TRUSTED.with(Cell::get) || count == 0 {
        return;
    }
    let (Ok(w), Ok(h)) = (usize::try_from(width), usize::try_from(height)) else {
        return;
    };
    let Some(total) = w.checked_mul(h) else {
        return;
    };
    let trusted = u8::from(seeddesk_ui::appearance::TrustedSurface::active());
    TRUSTED_BUFFERS.with(|buffers| {
        let mut buffers = buffers.borrow_mut();
        let entry = buffers.entry(buffer_key).or_insert_with(|| TrustedBuffer {
            width,
            height,
            mask: vec![0; total],
        });
        if entry.width != width || entry.height != height || entry.mask.len() != total {
            *entry = TrustedBuffer {
                width,
                height,
                mask: vec![0; total],
            };
        }
        if let Some(span) = entry
            .mask
            .get_mut(start_pixel..start_pixel.saturating_add(count))
        {
            span.fill(trusted);
        }
    });
}

fn mark_trusted_pixel(buffer_key: usize, width: i32, height: i32, pixel: usize) {
    mark_trusted_span(buffer_key, width, height, pixel, 1);
}

/// Window pixels in `wl_shm`'s `ARGB8888` order.
/// All writes are bounded by the canvas clip box so content never overflows surrounding UI.
pub struct Canvas<'a> {
    time: Option<Instant>,
    bytes: &'a mut [u8],
    /// The buffer's own size, which is the logical size times the scale.
    width: i32,
    height: i32,
    scale: i32,
    /// In buffer pixels, so that a clip costs nothing to test against.
    clip: Rect,
    /// The clip without a partial repaint's limit: where what is drawn can be
    /// seen once the window shows it ([`crate::shown_text`]).
    view: Rect,
    /// Scratch column-mapping buffer for [`Canvas::picture`], reused across thumbnails so a window
    /// allocates once per frame.
    columns: Vec<(i32, i32)>,
    /// What is being drawn, for high contrast: set by the shapes that know,
    /// and otherwise read off a box's thickness ([`Ink::of_box`]).
    ink: Option<Ink>,
    /// The part of a control a skin says it is drawing, and how far what
    /// the skin draws is laid over what is under it ([`Canvas::skin_faded`]).
    part: Part,
    strength: f64,
    /// Whether this canvas draws document or artwork content rather than
    /// window UI: colours bypass high-contrast remapping and drawing never
    /// touches thread-local shown-text or trusted-mask state.
    content: bool,
}

impl Canvas<'_> {
    /// Wrap a buffer that holds `width * height` pixels, where those are the
    /// buffer's own pixels: `scale` of them make one logical pixel.
    pub fn new(bytes: &mut [u8], width: i32, height: i32, scale: i32) -> Canvas<'_> {
        crate::shown_text::painting((width, height), Rect::new(0, 0, width, height));
        Self::over(bytes, width, height, scale)
    }

    /// Wrap a buffer for document or artwork content rather than window UI.
    ///
    /// Colours bypass high-contrast remapping, and drawing never touches
    /// thread-local shown-text or trusted-surface tracking.
    pub fn content(bytes: &mut [u8], width: i32, height: i32, scale: i32) -> Canvas<'_> {
        Canvas {
            content: true,
            ..Self::over(bytes, width, height, scale)
        }
    }

    pub(crate) const fn is_content(&self) -> bool {
        self.content
    }

    fn over(bytes: &mut [u8], width: i32, height: i32, scale: i32) -> Canvas<'_> {
        Canvas {
            time: None,
            bytes,
            width,
            height,
            scale: scale.max(1),
            clip: Rect::new(0, 0, width, height),
            view: Rect::new(0, 0, width, height),
            columns: Vec::new(),
            ink: None,
            part: Part::Ground,
            strength: 1.0,
            content: false,
        }
    }

    /// Use one supplied clock sample throughout a frame, including caret painting.
    /// A headless test can keep its frame at a chosen blink phase.
    pub fn at_time(mut self, time: Instant) -> Self {
        self.time = Some(time);
        self
    }

    /// The frame's supplied sample, or the toolkit's clock for an ordinary
    /// frame (the recorder's in an app the footage recorder started).
    pub fn now(&self) -> Instant {
        self.time.unwrap_or_else(seeddesk_ui::clock::behaviour)
    }

    /// Draws `draw` as `ink`, whatever an enclosing shape said.
    pub fn inked<T>(&mut self, ink: Ink, draw: impl FnOnce(&mut Self) -> T) -> T {
        let outer = self.ink.replace(ink);
        let result = draw(self);
        self.ink = outer;
        result
    }

    /// Draws `draw` as `ink` unless an enclosing shape already said what it
    /// draws: a rounded box that is an outline's outer half is an edge.
    fn with_default_ink<T>(&mut self, ink: Ink, draw: impl FnOnce(&mut Self) -> T) -> T {
        if self.ink.is_some() {
            draw(self)
        } else {
            self.inked(ink, draw)
        }
    }

    /// `colour` as high contrast draws it in a box `width` by `height` of
    /// this buffer's pixels.
    fn presented(&self, colour: u32, width: i32, height: i32) -> u32 {
        if self.content {
            return colour;
        }
        let ink = self.ink.unwrap_or_else(|| {
            Ink::of_box(
                i64::from(width),
                i64::from(height),
                i64::from(2 * self.scale),
            )
        });
        seeddesk_ui::appearance::presented_argb(colour, ink)
    }

    /// How many buffer pixels make one logical pixel.
    pub const fn scale(&self) -> i32 {
        self.scale
    }

    /// The whole buffer's size in logical pixels, which is what a window lays
    /// itself out in.
    pub const fn size(&self) -> (i32, i32) {
        (self.width / self.scale, self.height / self.scale)
    }

    /// Writable clip box in buffer pixels; pixel-by-pixel shapes check this first to skip
    /// arithmetic outside the clip or partial-repaint damage.
    pub const fn reach(&self) -> Rect {
        self.clip
    }

    /// Whether anything drawn in logical `area` could land in what is being painted. Rows of a list
    /// ask this first, so that a frame repainting one of them does not measure the words of all the
    /// others. What they say is still known from the frame that painted them.
    pub const fn reaches(&self, area: Rect) -> bool {
        !self.device(area).intersect(self.clip).is_empty()
    }

    /// One logical box as the buffer pixels it covers.
    pub const fn device(&self, rect: Rect) -> Rect {
        Rect::new(
            rect.x * self.scale,
            rect.y * self.scale,
            rect.width * self.scale,
            rect.height * self.scale,
        )
    }

    /// Canvas clipped to logical `damage` for partial repaints.
    /// Valid only when [`crate::frames`] ensures pixels outside `damage` still hold the prior
    /// frame.
    pub fn damaged(
        bytes: &mut [u8],
        width: i32,
        height: i32,
        scale: i32,
        damage: Rect,
    ) -> Canvas<'_> {
        let mut canvas = Canvas::over(bytes, width, height, scale);
        canvas.clip = canvas.clip.intersect(canvas.device(damage));
        crate::shown_text::painting((width, height), canvas.clip);
        canvas
    }

    /// Temporarily intersect the clip (and view) with logical `area`; nested clips can only narrow,
    /// never expand past the outer clip.
    pub fn clipped<T>(&mut self, area: Rect, draw: impl FnOnce(&mut Self) -> T) -> T {
        let (restored, view) = (self.clip, self.view);
        self.clip = self.clip.intersect(self.device(area));
        self.view = self.view.intersect(self.device(area));
        let result = draw(self);
        self.clip = restored;
        self.view = view;
        result
    }

    /// Draw an interactive control for [`crate::shown_text`]: presses on its text activate the
    /// control rather than selecting text unless Alt is held.
    pub fn control<T>(&mut self, draw: impl FnOnce(&mut Self) -> T) -> T {
        if self.content {
            return draw(self);
        }
        let _control = crate::shown_text::control();
        draw(self)
    }

    /// Begin a control scope over logical `area` for [`crate::shown_text`]: text drawn before drop
    /// belongs to the control and right-clicking anywhere in `area` offers to copy it.
    #[must_use = "the control ends when this is dropped"]
    pub fn control_area(&mut self, area: Rect) -> crate::shown_text::Scope {
        crate::shown_text::control_in(self.view.intersect(self.device(area)))
    }

    /// Mark logical `area` as occluding underlying text in [`crate::shown_text`] (used by overlays,
    /// scrollbars, popovers, dialogs, tooltips) so clicks hit the overlay instead of selecting text
    /// beneath.
    pub fn cover(&mut self, area: Rect) {
        if !self.content {
            crate::shown_text::cover(self.view.intersect(self.device(area)));
        }
    }

    /// Where what is drawn now can be seen, in buffer pixels, ignoring only
    /// the limit of a partial repaint.
    pub const fn view(&self) -> Rect {
        self.view
    }

    /// [`Canvas::view`] in logical pixels: every logical pixel any of whose
    /// buffer pixels can be seen.
    pub(crate) fn logical_view(&self) -> Rect {
        let scale = self.scale;
        let x = self.view.x.div_euclid(scale);
        let y = self.view.y.div_euclid(scale);
        Rect::new(
            x,
            y,
            (self.view.right() + scale - 1).div_euclid(scale) - x,
            (self.view.bottom() + scale - 1).div_euclid(scale) - y,
        )
    }

    /// Temporarily draw with `scale` buffer pixels per logical pixel while keeping the buffer-pixel
    /// clip unchanged, letting scale-1 pixel-snapped apps render shared controls at screen scale.
    pub fn at_scale<T>(&mut self, scale: i32, draw: impl FnOnce(&mut Canvas<'_>) -> T) -> T {
        let mut view = Canvas {
            time: self.time,
            bytes: &mut *self.bytes,
            width: self.width,
            height: self.height,
            scale: scale.max(1),
            clip: self.clip,
            view: self.view,
            columns: std::mem::take(&mut self.columns),
            ink: self.ink,
            part: self.part,
            strength: self.strength,
            content: self.content,
        };
        let result = draw(&mut view);
        self.columns = view.columns;
        result
    }

    fn offset(&self, x: i32, y: i32) -> Option<usize> {
        // The clip starts at buffer bounds and only ever narrows, so checking `self.clip` alone
        // guarantees in-bounds buffer indexing.
        if x < self.clip.x || x >= self.clip.right() || y < self.clip.y || y >= self.clip.bottom() {
            return None;
        }
        let index = (usize::try_from(y).ok()? * usize::try_from(self.width).ok()?)
            + usize::try_from(x).ok()?;
        let offset = index.checked_mul(4)?;
        (offset + 4 <= self.bytes.len()).then_some(offset)
    }

    /// Clipped byte slice for buffer row `y` in `[left, right)`, allowing box fills to write whole
    /// rows instead of looping per pixel (essential for 4K throughput).
    fn row_unmarked(&mut self, y: i32, left: i32, right: i32) -> Option<(usize, &mut [u8])> {
        if y < self.clip.y || y >= self.clip.bottom() {
            return None;
        }
        let left = left.max(self.clip.x);
        let right = right.min(self.clip.right());
        if left >= right {
            return None;
        }
        let start = (usize::try_from(y).ok()? * usize::try_from(self.width).ok()?
            + usize::try_from(left).ok()?)
        .checked_mul(4)?;
        let count = usize::try_from(right - left).ok()?;
        let end = start + count * 4;
        if end > self.bytes.len() {
            return None;
        }
        Some((start / 4, &mut self.bytes[start..end]))
    }

    fn row(&mut self, y: i32, left: i32, right: i32) -> Option<&mut [u8]> {
        let buffer_key = self.bytes.as_ptr() as usize;
        let (width, height, content) = (self.width, self.height, self.content);
        let (start_pixel, slice) = self.row_unmarked(y, left, right)?;
        let count = slice.len() / 4;
        if !content {
            mark_trusted_span(buffer_key, width, height, start_pixel, count);
        }
        Some(slice)
    }

    /// Return `(first_col, bytes)` for buffer row `y` clipped to `[left, right)`, for row-at-a-time
    /// rendering mixed with [`laid_over_covered`] to match canvas rounding.
    pub fn device_row(&mut self, y: i32, left: i32, right: i32) -> Option<(i32, &mut [u8])> {
        let start = left.max(self.clip.x);
        self.row(y, left, right).map(|row| (start, row))
    }

    /// The colour at one pixel, ignoring the clip, so a test can read back
    /// anything the app drew.
    pub fn pixel(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return 0;
        }
        let Ok(row) = usize::try_from(y) else {
            return 0;
        };
        let Ok(column) = usize::try_from(x) else {
            return 0;
        };
        let Ok(stride) = usize::try_from(self.width) else {
            return 0;
        };
        let offset = (row * stride + column) * 4;
        if offset + 4 > self.bytes.len() {
            return 0;
        }
        u32::from_le_bytes(
            self.bytes[offset..offset + 4]
                .try_into()
                .expect("four bytes"),
        )
    }

    /// The colour at the top left buffer pixel of one logical pixel, which is
    /// where a test that thinks in the units the layout does looks.
    pub fn logical_pixel(&self, x: i32, y: i32) -> u32 {
        self.pixel(x * self.scale, y * self.scale)
    }

    /// Paint every pixel the clip allows. The start of a frame does this over
    /// a whole window; a frame redrawing only what changed does it over that.
    pub fn clear(&mut self, colour: u32) {
        self.fill_device(self.clip, colour);
    }

    pub fn fill(&mut self, rect: Rect, colour: u32) {
        self.fill_device(self.device(rect), colour);
    }

    /// Fill `area` in buffer pixels; use this instead of logical fills for 1-screen-pixel hairlines
    /// (grid lines, plot samples) on HiDPI outputs.
    pub fn fill_device(&mut self, area: Rect, colour: u32) {
        let colour = self.presented(colour, area.width, area.height);
        let area = area.intersect(self.clip);
        let bytes = colour.to_le_bytes();
        for y in area.y..area.bottom() {
            let Some(row) = self.row(y, area.x, area.right()) else {
                continue;
            };
            for pixel in row.as_chunks_mut::<4>().0 {
                pixel.copy_from_slice(&bytes);
            }
        }
    }

    /// Blend `colour` over buffer pixel `(x, y)` by `alpha` (0..1); apps rendering custom
    /// anti-aliased shapes use this so edges round identically to canvas primitives.
    pub fn blend(&mut self, x: i32, y: i32, colour: u32, alpha: f64) {
        if alpha <= 0.0 {
            return;
        }
        self.blend_presented(x, y, self.presented(colour, 1, 1), alpha);
    }

    /// A covered pixel whose component colours already have their display inks.
    fn blend_presented(&mut self, x: i32, y: i32, colour: u32, alpha: f64) {
        let Some(offset) = self.offset(x, y) else {
            return;
        };
        laid_over(&mut self.bytes[offset..offset + 4], colour, alpha);
        if !self.content {
            mark_trusted_span(
                self.bytes.as_ptr() as usize,
                self.width,
                self.height,
                offset / 4,
                1,
            );
        }
    }

    pub fn fill_blended(&mut self, rect: Rect, colour: u32, alpha: f64) {
        self.fill_device_blended(self.device(rect), colour, alpha);
    }

    /// [`Canvas::fill_blended`] for a box already in the buffer's own pixels:
    /// one row of a translucent shape an app works out itself.
    pub fn fill_device_blended(&mut self, area: Rect, colour: u32, alpha: f64) {
        if alpha <= 0.0 {
            return;
        }
        let colour = self.presented(colour, area.width, area.height);
        let area = area.intersect(self.clip);
        if area.is_empty() {
            return;
        }
        if alpha >= 1.0 {
            let bytes = colour.to_le_bytes();
            for y in area.y..area.bottom() {
                let Some(row) = self.row(y, area.x, area.right()) else {
                    continue;
                };
                for pixel in row.as_chunks_mut::<4>().0 {
                    pixel.copy_from_slice(&bytes);
                }
            }
            return;
        }
        let pixels = i64::from(area.width) * i64::from(area.height);
        if pixels < 64 {
            for y in area.y..area.bottom() {
                let Some(row) = self.row(y, area.x, area.right()) else {
                    continue;
                };
                for pixel in row.as_chunks_mut::<4>().0 {
                    laid_over(pixel, colour, alpha);
                }
            }
            return;
        }
        let [blue, green, red, opacity] = blend_table(colour, alpha);
        for y in area.y..area.bottom() {
            let Some(row) = self.row(y, area.x, area.right()) else {
                continue;
            };
            for pixel in row.as_chunks_mut::<4>().0 {
                pixel[0] = blue[usize::from(pixel[0])];
                pixel[1] = green[usize::from(pixel[1])];
                pixel[2] = red[usize::from(pixel[2])];
                pixel[3] = opacity[usize::from(pixel[3])];
            }
        }
    }

    /// Fill logical `rect` at integer `coverage`/255 via [`laid_over_covered`], avoiding
    /// per-channel float conversions on hot overlays while matching float blending byte-for-byte.
    pub fn fill_covered(&mut self, rect: Rect, colour: u32, coverage: u8) {
        self.fill_device_covered(self.device(rect), colour, coverage);
    }

    /// [`Canvas::fill_covered`] for a box already in the buffer's own pixels.
    pub fn fill_device_covered(&mut self, area: Rect, colour: u32, coverage: u8) {
        if coverage == 0 {
            return;
        }
        let colour = self.presented(colour, area.width, area.height);
        let area = area.intersect(self.clip);
        for y in area.y..area.bottom() {
            let Some(row) = self.row(y, area.x, area.right()) else {
                continue;
            };
            for pixel in row.as_chunks_mut::<4>().0 {
                laid_over_covered(pixel, colour, coverage);
            }
        }
    }

    /// Lay `colour` over one buffer pixel, `coverage` out of 255 of the way:
    /// [`Canvas::blend`] in whole numbers, for a shape an app works out a
    /// pixel at a time on every frame it presents.
    pub fn blend_covered(&mut self, x: i32, y: i32, colour: u32, coverage: u8) {
        if coverage == 0 {
            return;
        }
        let colour = self.presented(colour, 1, 1);
        let Some(offset) = self.offset(x, y) else {
            return;
        };
        laid_over_covered(&mut self.bytes[offset..offset + 4], colour, coverage);
        if !self.content {
            mark_trusted_span(
                self.bytes.as_ptr() as usize,
                self.width,
                self.height,
                offset / 4,
                1,
            );
        }
    }

    /// Fill logical `rect` with anti-aliased corners of `radius` in buffer pixels.
    /// Samples only one corner square and mirrors it to all four (~50x faster than full-box
    /// sampling, matching it pixel-for-pixel).
    pub fn fill_rounded(&mut self, rect: Rect, radius: i32, colour: u32) {
        self.fill_rounded_faded(rect, radius, colour, 1.0);
    }

    /// Alpha-faded [`Canvas::fill_rounded`]; identical to `fill_rounded` pixel-for-pixel at `alpha
    /// >= 1.0`.
    pub fn fill_rounded_faded(&mut self, rect: Rect, radius: i32, colour: u32, alpha: f64) {
        self.with_default_ink(Ink::Fill, |canvas| {
            if rect.is_empty() || alpha <= 0.0 {
                return;
            }
            let box_ = canvas.device(rect);
            let radius = (radius * canvas.scale).clamp(0, box_.width.min(box_.height) / 2);
            canvas.fill_rounded_body(box_, radius, colour, alpha);
        });
    }

    /// [`Canvas::fill_rounded_faded`]'s pixels, for a box and rounding in
    /// buffer pixels.
    fn fill_rounded_body(&mut self, box_: Rect, radius: i32, colour: u32, alpha: f64) {
        let canvas = self;
        if radius <= 0 {
            canvas.fill_device_faded(box_, colour, alpha);
            return;
        }
        canvas.fill_device_faded(
            Rect::new(
                box_.x,
                box_.y + radius,
                box_.width,
                box_.height - radius * 2,
            ),
            colour,
            alpha,
        );
        for top in [box_.y, box_.bottom() - radius] {
            canvas.fill_device_faded(
                Rect::new(box_.x + radius, top, box_.width - radius * 2, radius),
                colour,
                alpha,
            );
        }
        // Skip sampling any corner fully outside `self.clip`, avoiding corner math outside
        // partial-repaint damage.
        let corners = [
            (box_.x, box_.y, 1, 1),
            (box_.right() - 1, box_.y, -1, 1),
            (box_.x, box_.bottom() - 1, 1, -1),
            (box_.right() - 1, box_.bottom() - 1, -1, -1),
        ];
        let drawn = corners.map(|(x, y, across, down)| {
            !Rect::new(
                x.min(x + (radius - 1) * across),
                y.min(y + (radius - 1) * down),
                radius,
                radius,
            )
            .intersect(canvas.clip)
            .is_empty()
        });
        if !drawn.iter().any(|corner| *corner) {
            return;
        }
        for down in 0..radius {
            for across in 0..radius {
                let coverage = corner_coverage(f64::from(radius), across, down);
                if coverage <= 0.0 {
                    continue;
                }
                for (corner, (x, y, step_x, step_y)) in corners.into_iter().enumerate() {
                    if drawn[corner] {
                        canvas.blend(
                            x + across * step_x,
                            y + down * step_y,
                            colour,
                            coverage * alpha,
                        );
                    }
                }
            }
        }
    }

    pub fn fill_outlined(&mut self, rect: Rect, radius: i32, edge: i32, outline: u32, face: u32) {
        self.fill_outlined_faded(rect, radius, edge, outline, face, 1.0);
    }

    pub fn fill_outlined_faded(
        &mut self,
        rect: Rect,
        radius: i32,
        edge: i32,
        outline: u32,
        face: u32,
        alpha: f64,
    ) {
        if rect.is_empty() {
            return;
        }
        let edge = edge.clamp(0, rect.width.min(rect.height) / 2);
        // The outline shows only as the ring the face leaves, which is an
        // edge; the face is an area.
        self.inked(Ink::Edge, |canvas| {
            canvas.fill_rounded_faded(rect, radius, outline, alpha);
        });
        self.inked(Ink::Fill, |canvas| {
            canvas.fill_rounded_faded(rect.inset(edge), (radius - edge).max(0), face, alpha);
        });
    }

    fn fill_device_faded(&mut self, area: Rect, colour: u32, alpha: f64) {
        if alpha >= 1.0 {
            self.fill_device(area, colour);
        } else {
            self.fill_device_blended(area, colour, alpha);
        }
    }

    /// Fill logical `rect` with top corners rounded by `radius` and a square bottom, implemented as
    /// a clipped taller rounded box so top curves match [`Canvas::fill_rounded`] with no bottom
    /// seam.
    pub fn fill_tab(&mut self, rect: Rect, radius: i32, colour: u32) {
        if rect.is_empty() {
            return;
        }
        let radius = radius.clamp(0, rect.width.min(rect.height) / 2);
        self.clipped(rect, |canvas| {
            canvas.fill_rounded(
                Rect::new(rect.x, rect.y, rect.width, rect.height + radius),
                radius,
                colour,
            );
        });
    }

    /// An outline of `thickness` logical pixels drawn inside `rect`.
    pub fn stroke(&mut self, rect: Rect, thickness: i32, colour: u32) {
        self.with_default_ink(Ink::Edge, |canvas| {
            if rect.is_empty() {
                return;
            }
            let thickness = thickness.clamp(1, rect.width.min(rect.height));
            canvas.fill(Rect::new(rect.x, rect.y, rect.width, thickness), colour);
            canvas.fill(
                Rect::new(rect.x, rect.bottom() - thickness, rect.width, thickness),
                colour,
            );
            canvas.fill(Rect::new(rect.x, rect.y, thickness, rect.height), colour);
            canvas.fill(
                Rect::new(rect.right() - thickness, rect.y, thickness, rect.height),
                colour,
            );
        });
    }

    /// 1-pixel dashed outline inside `rect` with `dash`-length runs alternating `first` and
    /// `second` (or gaps if `None`).
    /// Dashes anchor to the window origin so resizing does not slide them; opposite edges are a
    /// dash out of step.
    pub fn dashed_outline(&mut self, rect: Rect, dash: i32, first: u32, second: Option<u32>) {
        self.with_default_ink(Ink::Edge, |canvas| {
            if rect.is_empty() {
                return;
            }
            let dash = dash.max(1);
            let (top, bottom) = (rect.y, rect.bottom() - 1);
            let (left, right) = (rect.x, rect.right() - 1);
            canvas.dashes(
                Rect::new(rect.x, top, rect.width, 1),
                0,
                dash,
                first,
                second,
            );
            canvas.dashes(
                Rect::new(rect.x, bottom, rect.width, 1),
                dash,
                dash,
                first,
                second,
            );
            canvas.dashes(
                Rect::new(left, rect.y, 1, rect.height),
                dash,
                dash,
                first,
                second,
            );
            canvas.dashes(
                Rect::new(right, rect.y, 1, rect.height),
                0,
                dash,
                first,
                second,
            );
        });
    }

    /// One edge of [`Canvas::dashed_outline`]: a run one pixel thick along
    /// its longer side, in dashes whose count starts `phase` pixels before
    /// the window's origin.
    fn dashes(&mut self, run: Rect, phase: i32, dash: i32, first: u32, second: Option<u32>) {
        let across = run.width >= run.height;
        let (start, end) = if across {
            (run.x, run.right())
        } else {
            (run.y, run.bottom())
        };
        let mut along = start;
        while along < end {
            let count = (along + phase).div_euclid(dash);
            let next = ((count + 1) * dash - phase).min(end);
            let colour = if count.rem_euclid(2) == 0 {
                Some(first)
            } else {
                second
            };
            if let Some(colour) = colour {
                let piece = if across {
                    Rect::new(along, run.y, next - along, 1)
                } else {
                    Rect::new(run.x, along, 1, next - along)
                };
                self.fill(piece, colour);
            }
            along = next;
        }
    }

    /// Top-left-lit bevel outline inside `rect` (`top_left` on top/left, `bottom_right` on
    /// bottom/right); light edges draw last so overlapping corners belong to `top_left`.
    pub fn bevel(&mut self, rect: Rect, thickness: i32, top_left: u32, bottom_right: u32) {
        self.bevel_faded(rect, thickness, top_left, bottom_right, 1.0);
    }

    pub fn bevel_faded(
        &mut self,
        rect: Rect,
        thickness: i32,
        top_left: u32,
        bottom_right: u32,
        alpha: f64,
    ) {
        self.with_default_ink(Ink::Edge, |canvas| {
            if rect.is_empty() || alpha <= 0.0 {
                return;
            }
            let thickness = thickness.clamp(1, rect.width.min(rect.height));
            for (edge, colour) in [
                (
                    Rect::new(rect.x, rect.bottom() - thickness, rect.width, thickness),
                    bottom_right,
                ),
                (
                    Rect::new(rect.right() - thickness, rect.y, thickness, rect.height),
                    bottom_right,
                ),
                (Rect::new(rect.x, rect.y, rect.width, thickness), top_left),
                (Rect::new(rect.x, rect.y, thickness, rect.height), top_left),
            ] {
                let device = canvas.device(edge);
                canvas.fill_device_faded(device, colour, alpha);
            }
        });
    }

    /// Anti-aliased line between real logical positions `from` and `to` with logical `width`, using
    /// per-buffer-pixel segment distance and rounded caps so chained segments join without a notch.
    pub fn line(&mut self, from: (f64, f64), to: (f64, f64), width: f64, colour: u32) {
        self.line_faded(from, to, width, colour, 1.0);
    }

    pub fn line_faded(
        &mut self,
        from: (f64, f64),
        to: (f64, f64),
        width: f64,
        colour: u32,
        alpha: f64,
    ) {
        self.with_default_ink(Ink::Edge, |canvas| {
            if alpha <= 0.0 {
                return;
            }
            let scale = f64::from(canvas.scale);
            let (x0, y0) = (from.0 * scale, from.1 * scale);
            let (x1, y1) = (to.0 * scale, to.1 * scale);
            if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
                return;
            }
            let half = (width * scale / 2.0).max(0.35);
            let bounds = canvas.clip.intersect(Rect::new(
                floor(x0.min(x1) - half - 1.0),
                floor(y0.min(y1) - half - 1.0),
                ceil(x0.max(x1) - x0.min(x1) + half * 2.0 + 3.0),
                ceil(y0.max(y1) - y0.min(y1) + half * 2.0 + 3.0),
            ));
            if bounds.is_empty() {
                return;
            }
            for y in bounds.y..bounds.bottom() {
                for x in bounds.x..bounds.right() {
                    let distance = distance_to_segment(
                        (f64::from(x) + 0.5, f64::from(y) + 0.5),
                        (x0, y0),
                        (x1, y1),
                    );
                    canvas.blend(
                        x,
                        y,
                        colour,
                        (half + 0.5 - distance).clamp(0.0, 1.0) * alpha,
                    );
                }
            }
        });
    }

    /// Draw a filled circle at one real logical position: a point on a curve,
    /// a marked value, the middle of a crosshair.
    pub fn dot(&mut self, centre: (f64, f64), radius: f64, colour: u32) {
        self.dot_faded(centre, radius, colour, 1.0);
    }

    pub fn dot_faded(&mut self, centre: (f64, f64), radius: f64, colour: u32, alpha: f64) {
        self.with_default_ink(Ink::Edge, |canvas| {
            canvas.ring(centre, radius, 0.0, colour, alpha);
        });
    }

    /// Draw a circle with a hole of `hole` in the middle of it, `alpha` of the
    /// way over what is under it. A hole of nothing is a filled dot.
    pub fn ring(&mut self, centre: (f64, f64), radius: f64, hole: f64, colour: u32, alpha: f64) {
        self.with_default_ink(Ink::Edge, |canvas| {
            if alpha <= 0.0 {
                return;
            }
            let scale = f64::from(canvas.scale);
            let (cx, cy) = (centre.0 * scale, centre.1 * scale);
            if !(cx.is_finite() && cy.is_finite()) {
                return;
            }
            let radius = (radius * scale).max(0.5);
            let hole = (hole * scale).clamp(0.0, radius);
            let bounds = canvas.clip.intersect(Rect::new(
                floor(cx - radius - 1.0),
                floor(cy - radius - 1.0),
                ceil(radius * 2.0 + 3.0),
                ceil(radius * 2.0 + 3.0),
            ));
            for y in bounds.y..bounds.bottom() {
                for x in bounds.x..bounds.right() {
                    let distance = (f64::from(x) + 0.5 - cx).hypot(f64::from(y) + 0.5 - cy);
                    let outside = (radius + 0.5 - distance).clamp(0.0, 1.0);
                    let inside = if hole <= 0.0 {
                        0.0
                    } else {
                        (hole + 0.5 - distance).clamp(0.0, 1.0)
                    };
                    canvas.blend(x, y, colour, (outside - inside).max(0.0) * alpha);
                }
            }
        });
    }

    /// Draw a checkbox tick fitted to logical `area` using anti-aliased lines whose stroke width
    /// scales with `area`.
    pub fn tick(&mut self, area: Rect, colour: u32) {
        self.tick_faded(area, colour, 1.0);
    }

    pub fn tick_faded(&mut self, area: Rect, colour: u32, alpha: f64) {
        self.with_default_ink(Ink::Edge, |canvas| {
            if area.is_empty() {
                return;
            }
            let (x, y) = (f64::from(area.x), f64::from(area.y));
            let (width, height) = (f64::from(area.width), f64::from(area.height));
            let at = |across: f64, down: f64| (x + width * across, y + height * down);
            let stroke = (width.min(height) / 6.0).max(1.5);
            let elbow = at(0.38, 0.80);
            canvas.line_faded(at(0.08, 0.50), elbow, stroke, colour, alpha);
            canvas.line_faded(elbow, at(0.92, 0.18), stroke, colour, alpha);
        });
    }

    /// Draw a comet-tail loading ring in `area` on the buffer grid; `phase` is in turns (advance by
    /// a fraction each frame).
    pub fn spinner(&mut self, area: Rect, thickness: i32, phase: f64, colour: u32) {
        self.with_default_ink(Ink::Edge, |canvas| {
            let box_ = canvas.device(area);
            if box_.width < 4 || box_.height < 4 {
                return;
            }
            let centre_x = f64::from(box_.x) + f64::from(box_.width) / 2.0;
            let centre_y = f64::from(box_.y) + f64::from(box_.height) / 2.0;
            let outer = f64::from(box_.width.min(box_.height)) / 2.0;
            let inner = (outer - f64::from((thickness * canvas.scale).max(1))).max(1.0);
            let head = phase.rem_euclid(1.0) * std::f64::consts::TAU;
            let area = box_.intersect(canvas.clip);
            for y in area.y..area.bottom() {
                for x in area.x..area.right() {
                    let dx = f64::from(x) + 0.5 - centre_x;
                    let dy = f64::from(y) + 0.5 - centre_y;
                    let distance = dx.hypot(dy);
                    // One buffer pixel of softness on each edge of the ring.
                    let across =
                        ((distance - inner + 0.5).min(outer - distance + 0.5)).clamp(0.0, 1.0);
                    if across <= 0.0 {
                        continue;
                    }
                    // Zero at the head, one just behind it: the tail fades away
                    // round the ring so the mark reads as turning one way.
                    let behind = (head - dy.atan2(dx)).rem_euclid(std::f64::consts::TAU)
                        / std::f64::consts::TAU;
                    let alpha = across * (1.0 - behind).powi(2);
                    canvas.blend(x, y, colour, alpha);
                }
            }
        });
    }

    /// Draw a padlock icon in `area` using per-pixel SDF coverage over its bounding pixels so
    /// curves stay sharp at small sizes and all DPI scales.
    pub fn padlock(&mut self, area: Rect, colour: u32) {
        self.with_default_ink(Ink::Edge, |canvas| {
            let box_ = canvas.device(area);
            let width = f64::from(box_.width).min(f64::from(box_.height) / LOCK_HEIGHT);
            if width < 3.0 {
                return;
            }
            let body_height = LOCK_BODY_HEIGHT * width;
            let ring = LOCK_RING * width;
            let half_stroke = LOCK_STROKE * width / 2.0;
            let centre_x = f64::from(box_.x) + f64::from(box_.width) / 2.0;
            // The shackle's centre of curvature, which everything else hangs off.
            let arc_y = f64::from(box_.y)
                + (f64::from(box_.height) - LOCK_HEIGHT * width) / 2.0
                + ring
                + half_stroke;
            let body_top = arc_y + LOCK_LEG * width;
            let body_centre_y = body_top + body_height / 2.0;
            let leg_bottom = body_top + half_stroke;
            let eye_y = body_top + KEYHOLE_EYE_DEPTH * body_height;
            let stem_bottom = body_top + KEYHOLE_STEM_DEPTH * body_height;

            let left = whole_pixel(centre_x - width / 2.0) - 1;
            let top = whole_pixel(arc_y - ring - half_stroke) - 1;
            let right = whole_pixel(centre_x + width / 2.0) + 2;
            let bottom = whole_pixel(body_top + body_height) + 2;
            let reach = Rect::new(left, top, right - left, bottom - top).intersect(canvas.clip);
            for y in reach.y..reach.bottom() {
                for x in reach.x..reach.right() {
                    let point_x = f64::from(x) + 0.5;
                    let point_y = f64::from(y) + 0.5;
                    let body = crate::geom::distance_to_rounded_box(
                        (point_x, point_y),
                        (centre_x, body_centre_y),
                        (width / 2.0, body_height / 2.0),
                        LOCK_BODY_RADIUS * width,
                    );
                    // Above the centre of curvature the shackle is a ring; below
                    // it, the two legs that carry the ring down into the body.
                    let spine = if point_y <= arc_y {
                        ((point_x - centre_x).hypot(point_y - arc_y) - ring).abs()
                    } else {
                        upright_distance(point_x, point_y, centre_x - ring, arc_y, leg_bottom).min(
                            upright_distance(point_x, point_y, centre_x + ring, arc_y, leg_bottom),
                        )
                    };
                    let lock = body.min(spine - half_stroke);
                    let keyhole =
                        ((point_x - centre_x).hypot(point_y - eye_y) - KEYHOLE_EYE * width).min(
                            upright_distance(point_x, point_y, centre_x, eye_y, stem_bottom)
                                - KEYHOLE_STEM * width,
                        );
                    // Subtract keyhole coverage rather than overpainting so the background shows
                    // through with matched edge anti-aliasing.
                    canvas.blend(x, y, colour, edge_coverage(lock) - edge_coverage(keyhole));
                }
            }
        });
    }

    /// Draw a picture using alpha-weighted area averaging over covered source pixels.
    /// Weighting by alpha prevents transparent margins from washing out edges, and output stays
    /// opaque so the desktop never bleeds through.
    pub fn picture(&mut self, area: Rect, picture: &crate::picture::Picture) {
        let box_ = self.device(area);
        if box_.is_empty() || picture.width() <= 0 || picture.height() <= 0 {
            return;
        }
        let visible = box_.intersect(self.clip);
        if visible.is_empty() {
            return;
        }
        if (box_.width, box_.height) == (picture.width(), picture.height()) {
            self.picture_as_it_is(box_, visible, picture);
            return;
        }
        // Precompute source column spans once per column rather than per pixel; avoids two
        // divisions per pixel (~half the draw cost on thumbnail grids).
        let mut columns = std::mem::take(&mut self.columns);
        columns.clear();
        columns.extend(
            (visible.x..visible.right())
                .map(|x| source_span(x - box_.x, box_.width, picture.width())),
        );
        let buffer_key = self.bytes.as_ptr() as usize;
        let (canvas_width, canvas_height, content) = (self.width, self.height, self.content);
        for y in visible.y..visible.bottom() {
            let (top, bottom) = source_span(y - box_.y, box_.height, picture.height());
            let Some((start_pixel, row)) = self.row_unmarked(y, visible.x, visible.right()) else {
                continue;
            };
            for (index, (drawn, (left, right))) in row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(columns.iter().copied())
                .enumerate()
            {
                // Fast path for 1:1 pixel spans (common in thumbnail grids) to avoid three
                // divisions per pixel.
                if bottom - top == 1 && right - left == 1 {
                    let Some(pixel) = picture.span(top, left, right).first().copied() else {
                        continue;
                    };
                    let alpha = (pixel >> 24) & 0xff;
                    if alpha == 0 {
                        continue;
                    }
                    let colour = 0xff00_0000 | (pixel & 0x00ff_ffff); // theme-ratchet: content
                    if alpha == 0xff {
                        drawn.copy_from_slice(&colour.to_le_bytes());
                    } else {
                        laid_over(drawn, colour, f64::from(alpha) / 255.0);
                    }
                    if !content {
                        mark_trusted_pixel(
                            buffer_key,
                            canvas_width,
                            canvas_height,
                            start_pixel + index,
                        );
                    }
                    continue;
                }
                let rows = (top..bottom).map(|row| picture.span(row, left, right));
                let (colour, opacity) = averaged(rows);
                if opacity <= 0.0 {
                    continue;
                }
                if opacity >= 1.0 {
                    drawn.copy_from_slice(&colour.to_le_bytes());
                } else {
                    laid_over(drawn, colour, opacity);
                }
                if !content {
                    mark_trusted_pixel(
                        buffer_key,
                        canvas_width,
                        canvas_height,
                        start_pixel + index,
                    );
                }
            }
        }
        self.columns = columns;
    }

    /// [`Canvas::picture`] for one that has a pixel for every pixel of its
    /// box: each row is laid down whole wherever it is opaque.
    fn picture_as_it_is(&mut self, box_: Rect, visible: Rect, picture: &crate::picture::Picture) {
        let buffer_key = self.bytes.as_ptr() as usize;
        let (width, height, content) = (self.width, self.height, self.content);
        for y in visible.y..visible.bottom() {
            let Some((start, row)) = self.row_unmarked(y, visible.x, visible.right()) else {
                continue;
            };
            let pixels = picture.span(y - box_.y, visible.x - box_.x, visible.right() - box_.x);
            let row = row.as_chunks_mut::<4>().0.iter_mut().zip(pixels);
            if pixels.iter().fold(u32::MAX, |all, pixel| all & pixel) >> 24 == 0xff {
                for (drawn, pixel) in row {
                    *drawn = pixel.to_le_bytes();
                }
                if !content {
                    mark_trusted_span(buffer_key, width, height, start, pixels.len());
                }
                continue;
            }
            for (index, (drawn, pixel)) in row.enumerate() {
                let alpha = pixel >> 24;
                if alpha == 0 {
                    continue;
                }
                let colour = 0xff00_0000 | (pixel & 0x00ff_ffff); // theme-ratchet: content
                if alpha == 0xff {
                    *drawn = colour.to_le_bytes();
                } else {
                    laid_over(drawn, colour, f64::from(alpha) / 255.0);
                }
                if !content {
                    mark_trusted_pixel(buffer_key, width, height, start + index);
                }
            }
        }
    }

    /// `picture` as [`Canvas::picture`] would draw it in a box of `width` by
    /// `height` buffer pixels, for a window that draws it there in many
    /// frames to work out once.
    #[must_use]
    pub fn fitted_picture(
        picture: &crate::picture::Picture,
        width: i32,
        height: i32,
    ) -> Option<crate::picture::Picture> {
        let (across, down) = (picture.width(), picture.height());
        if width <= 0 || height <= 0 {
            return None;
        }
        let columns: Vec<_> = (0..width).map(|x| source_span(x, width, across)).collect();
        let mut pixels = Vec::with_capacity(usize::try_from(width * height).ok()?);
        for y in 0..height {
            let (top, bottom) = source_span(y, height, down);
            for &(left, right) in &columns {
                let rows = (top..bottom).map(|row| picture.span(row, left, right));
                let (colour, opacity) = averaged(rows);
                let alpha = (opacity * 255.0).round() as u32;
                pixels.push(if alpha == 0 {
                    0
                } else {
                    (alpha << 24) | (colour & 0x00ff_ffff)
                });
            }
        }
        crate::picture::Picture::new(width, height, pixels)
    }

    /// Blend a width-wide glyph coverage mask in `colour` at buffer pixels (`x`, `y`).
    /// Coordinates are in buffer pixels because fonts rasterize glyphs at screen scale.
    pub fn stamp(&mut self, x: i32, y: i32, width: i32, mask: &[u8], colour: u32) {
        self.stamp_faded(x, y, width, mask, colour, 1.0);
    }

    pub fn stamp_faded(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        mask: &[u8],
        colour: u32,
        alpha: f64,
    ) {
        self.with_default_ink(Ink::Text, |canvas| {
            if width <= 0 || alpha <= 0.0 {
                return;
            }
            // Glyphs are written straight into the rows, so the colour is
            // presented here rather than by a fill.
            let colour = canvas.presented(colour, 1, 1);
            let solid = alpha >= 1.0;
            let Ok(stride) = usize::try_from(width) else {
                return;
            };
            // Hoist horizontal clip bounds once per glyph mask rather than checking per pixel (was
            // most of page-drawing cost).
            let first = (canvas.clip.x - x).max(0);
            let last = width.min((canvas.clip.right() - x).max(0));
            if first >= last {
                return;
            }
            let buffer_key = canvas.bytes.as_ptr() as usize;
            let (canvas_width, canvas_height, content) =
                (canvas.width, canvas.height, canvas.content);
            for (row, line) in mask.chunks(stride).enumerate() {
                let Ok(row) = i32::try_from(row) else {
                    return;
                };
                let last = last.min(i32::try_from(line.len()).unwrap_or(i32::MAX));
                if first >= last {
                    continue;
                }
                let Some((start_pixel, destination)) =
                    canvas.row_unmarked(y + row, x + first, x + last)
                else {
                    continue;
                };
                let covered = &line[usize::try_from(first).unwrap_or(0)..];
                for (index, (pixel, coverage)) in destination
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(covered)
                    .enumerate()
                {
                    if *coverage == 0 {
                        continue;
                    }
                    if solid {
                        laid_over_covered(pixel, colour, *coverage);
                    } else {
                        laid_over(pixel, colour, f64::from(*coverage) / 255.0 * alpha);
                    }
                    if !content {
                        mark_trusted_pixel(
                            buffer_key,
                            canvas_width,
                            canvas_height,
                            start_pixel + index,
                        );
                    }
                }
            }
        });
    }
}

impl Canvas<'_> {
    /// Blend a premultiplied RGBA colour glyph `width` wide at buffer pixels (`x`, `y`) scaled by
    /// `alpha`.
    /// Intentionally preserves the glyph's own colours without applying text colour or high
    /// contrast.
    pub fn stamp_color(&mut self, x: i32, y: i32, width: i32, rgba: &[u8], alpha: f64) {
        if width <= 0 || alpha <= 0.0 {
            return;
        }
        let Ok(stride) = usize::try_from(width) else {
            return;
        };
        let first = (self.clip.x - x).max(0);
        let last = width.min((self.clip.right() - x).max(0));
        if first >= last {
            return;
        }
        let strength = (alpha.min(1.0) * 255.0).round() as u32;
        let buffer_key = self.bytes.as_ptr() as usize;
        let (canvas_width, canvas_height, content) = (self.width, self.height, self.content);
        for (row, line) in rgba.chunks(stride * 4).enumerate() {
            let Ok(row) = i32::try_from(row) else {
                return;
            };
            let last = last.min(i32::try_from(line.len() / 4).unwrap_or(i32::MAX));
            if first >= last {
                continue;
            }
            let Some((start_pixel, destination)) = self.row_unmarked(y + row, x + first, x + last)
            else {
                continue;
            };
            let source = &line[usize::try_from(first).unwrap_or(0) * 4..];
            for (index, (pixel, colour)) in destination
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(source.as_chunks::<4>().0.iter())
                .enumerate()
            {
                if (u32::from(colour[3]) * strength + 127) / 255 == 0 {
                    continue;
                }
                laid_over_premultiplied(pixel, colour, strength);
                if !content {
                    mark_trusted_pixel(
                        buffer_key,
                        canvas_width,
                        canvas_height,
                        start_pixel + index,
                    );
                }
            }
        }
    }
}

/// Lay one premultiplied RGBA pixel over one `ARGB8888` buffer pixel, its
/// strength scaled by `strength` out of 255.
fn laid_over_premultiplied(pixel: &mut [u8], rgba: &[u8], strength: u32) {
    let scaled = |channel: u8| (u32::from(channel) * strength + 127) / 255;
    let alpha = scaled(rgba[3]);
    if alpha == 0 {
        return;
    }
    // The buffer's bytes are blue, green, red, alpha.
    let source = [scaled(rgba[2]), scaled(rgba[1]), scaled(rgba[0]), alpha];
    let keep = 255 - alpha;
    for (under, over) in pixel.iter_mut().zip(source) {
        *under = u8::try_from((over + (u32::from(*under) * keep + 127) / 255).min(255))
            .unwrap_or(u8::MAX);
    }
}

/// Integer fast-path equivalent of `laid_over(pixel, colour, coverage / 255.0)` (avoids four
/// rounding library calls per pixel on baseline CPUs).
/// Packs alternating 8-bit channels into 16-bit lanes (`0x00ff_00ff`) so `* 255` fits without lane
/// overflow.
pub fn laid_over_covered(pixel: &mut [u8], colour: u32, coverage: u8) {
    if coverage == 0xff {
        pixel.copy_from_slice(&colour.to_le_bytes());
        return;
    }
    let under = u32::from_le_bytes(pixel.try_into().expect("four bytes"));
    let over = u32::from(coverage);
    let below = 255 - over;
    let mix = |half: u32| {
        let mixed = (under >> half & 0x00ff_00ff) * below + (colour >> half & 0x00ff_00ff) * over;
        // Divide each of the two by 255 and round to the nearest whole
        // number, which is what the fraction below rounds to as well.
        let carried = mixed + 0x0080_0080;
        (carried + (carried >> 8 & 0x00ff_00ff)) >> 8 & 0x00ff_00ff
    };
    pixel.copy_from_slice(&(mix(0) | mix(8) << 8).to_le_bytes());
}

#[inline]
fn laid_over_channel(below: u8, over: u8, alpha: f64) -> u8 {
    let over = f64::from(over);
    let below = f64::from(below);
    byte(below + (over - below) * alpha)
}

/// Precomputed `[blue, green, red, alpha]` lookup tables for `Canvas::fill_device_blended` using
/// the exact `laid_over` formula.
/// Pays for four 256-entry tables once instead of four floating-point blends per pixel.
fn blend_table(colour: u32, alpha: f64) -> [[u8; 256]; 4] {
    let over = colour.to_le_bytes();
    let mut tables = [[0u8; 256]; 4];
    for channel in 0..4 {
        if let Some(earlier) = (0..channel).find(|&prev| over[prev] == over[channel]) {
            tables[channel] = tables[earlier];
        } else {
            let target = over[channel];
            for below in 0..=u8::MAX {
                tables[channel][usize::from(below)] = laid_over_channel(below, target, alpha);
            }
        }
    }
    tables
}

/// Blend `colour` over one pixel by `alpha`; canonical rounding reference that all canvas blending
/// paths must match.
fn laid_over(pixel: &mut [u8], colour: u32, alpha: f64) {
    if alpha >= 1.0 {
        pixel.copy_from_slice(&colour.to_le_bytes());
        return;
    }
    let under: [u8; 4] = pixel.try_into().expect("four bytes");
    let over = colour.to_le_bytes();
    pixel.copy_from_slice(&[
        laid_over_channel(under[0], over[0], alpha),
        laid_over_channel(under[1], over[1], alpha),
        laid_over_channel(under[2], over[2], alpha),
        laid_over_channel(under[3], over[3], alpha),
    ]);
}

/// Mix `from` `amount` of the way towards `to`, leaving alpha unchanged (shared helper so theme
/// shades stay in step).
pub fn mix(from: u32, to: u32, amount: f64) -> u32 {
    let amount = amount.clamp(0.0, 1.0);
    let channel = |shift: u32| {
        let start = f64::from((from >> shift) & 0xff);
        let end = f64::from((to >> shift) & 0xff);
        u32::from(byte(start + (end - start) * amount)) << shift
    };
    (from & 0xff00_0000) | channel(16) | channel(8) | channel(0) // theme-ratchet: content
}

fn floor(value: f64) -> i32 {
    let floored = value
        .floor()
        .clamp(f64::from(i32::MIN) / 2.0, f64::from(i32::MAX) / 2.0);
    floored as i32
}

fn ceil(value: f64) -> i32 {
    let ceiled = value
        .ceil()
        .clamp(f64::from(i32::MIN) / 2.0, f64::from(i32::MAX) / 2.0);
    ceiled as i32
}

/// Padlock proportions as fractions of body width so the mark keeps the same shape from 52px rows
/// to 80px tiles.
const LOCK_BODY_HEIGHT: f64 = 0.72;
const LOCK_BODY_RADIUS: f64 = 0.20; // theme-ratchet: content
const LOCK_RING: f64 = 0.30;
const LOCK_STROKE: f64 = 0.155;
const LOCK_LEG: f64 = 0.12;
/// The whole mark's height, from the top of the shackle to the foot of the
/// body, in those same units.
const LOCK_HEIGHT: f64 = LOCK_BODY_HEIGHT + LOCK_RING + LOCK_STROKE / 2.0 + LOCK_LEG;
/// Keyhole dimensions: `*_DEPTH` are fractions of body height, while `KEYHOLE_EYE` and
/// `KEYHOLE_STEM` widths are fractions of body width.
/// The eye is wider than the stem so small file marks still read as keyholes.
const KEYHOLE_EYE_DEPTH: f64 = 0.30;
const KEYHOLE_STEM_DEPTH: f64 = 0.68;
const KEYHOLE_EYE: f64 = 0.175;
const KEYHOLE_STEM: f64 = 0.065;

fn upright_distance(x: f64, y: f64, line_x: f64, top: f64, bottom: f64) -> f64 {
    (x - line_x).hypot((top - y).max(y - bottom).max(0.0))
}

/// Source pixel range `[first, last)` covered by one destination pixel along an axis; clamped to at
/// least 1 pixel so upscaling repeats rather than skipping.
/// The one colour `rows` of pixels average to, each counting as much as it is opaque, and how
/// opaque they are together.
fn averaged<'a>(rows: impl Iterator<Item = &'a [u32]>) -> (u32, f64) {
    let (mut red, mut green, mut blue) = (0_u64, 0_u64, 0_u64);
    let (mut opacity, mut counted) = (0_u64, 0_u64);
    for pixel in rows.flatten().copied() {
        let alpha = u64::from((pixel >> 24) & 0xff);
        red += u64::from((pixel >> 16) & 0xff) * alpha;
        green += u64::from((pixel >> 8) & 0xff) * alpha;
        blue += u64::from(pixel & 0xff) * alpha;
        opacity += alpha;
        counted += 1;
    }
    if opacity == 0 {
        return (0, 0.0);
    }
    let channel = |sum: u64| ((sum / opacity) & 0xff) as u32;
    let colour = 0xff00_0000 | (channel(red) << 16) | (channel(green) << 8) | channel(blue); // theme-ratchet: content
    if opacity == counted * 255 {
        (colour, 1.0)
    } else {
        (colour, opacity as f64 / (counted as f64 * 255.0))
    }
}

fn source_span(offset: i32, span: i32, source: i32) -> (i32, i32) {
    let span = span.max(1);
    let first = (offset * source / span).clamp(0, (source - 1).max(0));
    let last = ((offset + 1) * source / span).clamp(first + 1, source);
    (first, last)
}

/// Round an interpolated channel value in 0..=255 to `u8` without `f64::round` (avoids a library
/// call on baseline CPUs lacking a hardware rounding instruction).
fn byte(value: f64) -> u8 {
    let whole = value as u32;
    let rounded = whole.saturating_add(u32::from(value - f64::from(whole) >= 0.5));
    rounded.min(255) as u8
}

// Test-only counter of `corner_coverage` calls; deterministically guards against the 15x cost
// regression of sampling interior box pixels (unlike wall-clock timing).
#[cfg(test)]
thread_local! {
    static ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub fn asked_about<T>(draw: impl FnOnce() -> T) -> u64 {
    ASKED.with(|asked| asked.set(0));
    drop(draw());
    ASKED.with(std::cell::Cell::get)
}

/// How many places across one pixel the curve is asked about, along each
/// axis: nine samples to the pixel.
const SAMPLES: i32 = 3;

const SAMPLE_CENTRES: [f64; 3] = [0.5 / 3.0, 1.5 / 3.0, 2.5 / 3.0];

/// 3x3 subpixel coverage of a rounded corner at (`across`, `down`) pixels inward from any corner
/// (identical quarter-circle across all four corners).
/// Computes separable per-axis squared offsets and early-outs via nearest (`[2]`) and furthest
/// (`[0]`) samples.
fn corner_coverage(radius: f64, across: i32, down: i32) -> f64 {
    #[cfg(test)]
    ASKED.with(|asked| asked.set(asked.get() + 1));
    if radius <= 0.0 {
        return 1.0;
    }
    let offsets = |along: i32| {
        let from_middle = radius - f64::from(along);
        SAMPLE_CENTRES.map(|centre| {
            let distance = from_middle - centre;
            distance * distance
        })
    };
    let horizontal = offsets(across);
    let vertical = offsets(down);
    let reach = radius * radius;
    // The nearest sample is the last of each three and the furthest is the
    // first, because a sample further along an axis is nearer the middle.
    if horizontal[0] + vertical[0] <= reach {
        return 1.0;
    }
    if horizontal[2] + vertical[2] > reach {
        return 0.0;
    }
    let mut covered = 0;
    for from_middle_down in vertical {
        for from_middle_across in horizontal {
            if from_middle_across + from_middle_down <= reach {
                covered += 1;
            }
        }
    }
    f64::from(covered) / f64::from(SAMPLES * SAMPLES)
}

/// Test-only reference oracle for `Canvas::fill_rounded` that evaluates 3x3 subpixel coverage
/// directly without corner-symmetry caching.
#[cfg(test)]
fn rounded_coverage(rect: Rect, radius: f64, x: i32, y: i32) -> f64 {
    if radius <= 0.0 {
        return 1.0;
    }
    let mut covered = 0;
    for row in 0..SAMPLES {
        for column in 0..SAMPLES {
            let sample_x = f64::from(x) + (f64::from(column) + 0.5) / f64::from(SAMPLES);
            let sample_y = f64::from(y) + (f64::from(row) + 0.5) / f64::from(SAMPLES);
            if inside_rounded(rect, radius, sample_x, sample_y) {
                covered += 1;
            }
        }
    }
    f64::from(covered) / f64::from(SAMPLES * SAMPLES)
}

#[cfg(test)]
fn inside_rounded(rect: Rect, radius: f64, x: f64, y: f64) -> bool {
    let left = f64::from(rect.x);
    let top = f64::from(rect.y);
    let right = f64::from(rect.right());
    let bottom = f64::from(rect.bottom());
    if x < left || y < top || x >= right || y >= bottom {
        return false;
    }
    let inner_x = x.clamp(left + radius, (right - radius).max(left + radius));
    let inner_y = y.clamp(top + radius, (bottom - radius).max(top + radius));
    let distance_x = x - inner_x;
    let distance_y = y - inner_y;
    distance_x.mul_add(distance_x, distance_y * distance_y) <= radius * radius
}

#[cfg(test)]
mod tests {
    use super::{mix, Canvas};
    use crate::geom::{whole_pixel, Rect};

    fn buffer(width: i32, height: i32) -> Vec<u8> {
        vec![0; usize::try_from(width * height * 4).expect("a test window fits in memory")]
    }

    #[test]
    fn high_contrast_moves_faces_outlines_and_text_by_what_they_paint() {
        use seeddesk_ui::appearance::{self, Snapshot};
        struct Restore(Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(self.0.clone());
            }
        }
        let _restore = Restore(appearance::current());
        let draw = |high_contrast: bool| {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.high_contrast = high_contrast;
            appearance::adopt(snapshot);
            let mut bytes = buffer(40, 20);
            let mut canvas = Canvas::new(&mut bytes, 40, 20, 1);
            canvas.clear(0xff1b1e24);
            canvas.fill_outlined(Rect::new(0, 0, 20, 20), 4, 1, 0xff44506a, 0xff23272f);
            canvas.stamp(30, 10, 1, &[255], 0xff8090a0);
            [
                canvas.pixel(10, 10),
                canvas.pixel(10, 0),
                canvas.pixel(30, 10),
            ]
        };
        let plain = draw(false);
        assert_eq!(plain, [0xff23272f, 0xff44506a, 0xff8090a0]);
        let [face, outline, text] = draw(true);
        let luminance = |pixel: u32| {
            let [_, r, g, b] = pixel.to_be_bytes();
            0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b)
        };
        assert!(luminance(face) < 5.0, "the face goes dark: {face:08x}");
        assert!(
            luminance(outline) > 140.0,
            "its outline rises clear: {outline:08x}"
        );
        assert!(
            luminance(text) > 230.0,
            "text goes towards white: {text:08x}"
        );
    }

    #[test]
    fn a_fill_paints_its_own_box_and_nothing_around_it() {
        let mut bytes = buffer(20, 10);
        let mut canvas = Canvas::new(&mut bytes, 20, 10, 1);
        canvas.clear(0xff000000);
        canvas.fill(Rect::new(4, 2, 3, 2), 0xffffffff);
        assert_eq!(canvas.pixel(4, 2), 0xffffffff);
        assert_eq!(canvas.pixel(6, 3), 0xffffffff);
        assert_eq!(
            canvas.pixel(7, 3),
            0xff000000,
            "the right edge is exclusive"
        );
        assert_eq!(canvas.pixel(4, 4), 0xff000000, "and so is the bottom");
        assert_eq!(canvas.pixel(3, 2), 0xff000000);
    }

    #[test]
    fn a_clip_stops_everything_drawn_inside_it() {
        let mut bytes = buffer(20, 10);
        let mut canvas = Canvas::new(&mut bytes, 20, 10, 1);
        canvas.clear(0xff000000);
        canvas.clipped(Rect::new(0, 0, 5, 10), |canvas| {
            canvas.fill(Rect::new(0, 0, 20, 10), 0xffffffff);
        });
        assert_eq!(canvas.pixel(4, 5), 0xffffffff);
        assert_eq!(canvas.pixel(5, 5), 0xff000000, "the clip held");
        canvas.fill(Rect::new(0, 0, 20, 1), 0xff00ff00);
        assert_eq!(canvas.pixel(19, 0), 0xff00ff00, "and was put back after");
    }

    #[test]
    fn clips_narrow_each_other_rather_than_replacing_each_other() {
        let mut bytes = buffer(20, 10);
        let mut canvas = Canvas::new(&mut bytes, 20, 10, 1);
        canvas.clear(0xff000000);
        canvas.clipped(Rect::new(0, 0, 6, 10), |canvas| {
            canvas.clipped(Rect::new(0, 0, 20, 10), |canvas| {
                canvas.fill(Rect::new(0, 0, 20, 10), 0xffffffff);
            });
        });
        assert_eq!(canvas.pixel(5, 5), 0xffffffff);
        assert_eq!(
            canvas.pixel(6, 5),
            0xff000000,
            "the inner clip cannot widen the outer one"
        );
    }

    #[test]
    fn blending_interpolates_every_channel_towards_the_new_colour() {
        let mut bytes = buffer(4, 1);
        let mut canvas = Canvas::new(&mut bytes, 4, 1, 1);
        canvas.clear(0xff000000);
        canvas.blend(0, 0, 0xffffffff, 0.5);
        assert_eq!(canvas.pixel(0, 0), 0xff808080);
        canvas.blend(1, 0, 0xffffffff, 0.0);
        assert_eq!(canvas.pixel(1, 0), 0xff000000, "nothing at all is nothing");
        canvas.blend(2, 0, 0xffffffff, 1.0);
        assert_eq!(canvas.pixel(2, 0), 0xffffffff, "and all the way is all");
    }

    /// Exhaustively checks that integer `laid_over_covered` matches `laid_over` byte-for-byte; even
    /// a 1-value mismatch on rare channels visibly tints lines of text.
    #[test]
    fn a_coverage_is_mixed_in_exactly_as_far_as_the_fraction_it_stands_for() {
        for coverage in 0..=u8::MAX {
            let alpha = f64::from(coverage) / 255.0;
            for under in 0..=u8::MAX {
                for over in 0..=u8::MAX {
                    let mut whole = [under, under, under, under];
                    let mut fraction = whole;
                    let colour = u32::from_le_bytes([over, over, over, over]);
                    super::laid_over_covered(&mut whole, colour, coverage);
                    super::laid_over(&mut fraction, colour, alpha);
                    assert_eq!(
                        whole, fraction,
                        "{under} under {over} at a coverage of {coverage}"
                    );
                }
            }
        }
    }

    /// Where the parts of a padlock drawn into `area` land, worked out the
    /// way [`Canvas::padlock`] works them out, so that a change to the lock's
    /// proportions moves what the tests look at with it.
    struct LockPoints {
        shackle_hole: (i32, i32),
        shackle: (i32, i32),
        eye: (i32, i32),
        body: (i32, i32),
    }

    fn lock_points(area: Rect) -> LockPoints {
        let width = f64::from(area.width).min(f64::from(area.height) / super::LOCK_HEIGHT);
        let ring = super::LOCK_RING * width;
        let arc_y = f64::from(area.y)
            + (f64::from(area.height) - super::LOCK_HEIGHT * width) / 2.0
            + ring
            + super::LOCK_STROKE * width / 2.0;
        let body_top = arc_y + super::LOCK_LEG * width;
        let body_height = super::LOCK_BODY_HEIGHT * width;
        let centre_x = f64::from(area.x) + f64::from(area.width) / 2.0;
        let at = |x: f64, y: f64| (whole_pixel(x), whole_pixel(y));
        LockPoints {
            shackle_hole: at(centre_x, arc_y),
            shackle: at(centre_x, arc_y - ring),
            eye: at(centre_x, body_top + super::KEYHOLE_EYE_DEPTH * body_height),
            body: at(centre_x - 0.4 * width, body_top + 0.9 * body_height),
        }
    }

    #[test]
    fn a_padlock_is_a_shackle_over_a_body_with_a_keyhole_taken_out_of_it() {
        let mut bytes = buffer(60, 80);
        let mut canvas = Canvas::new(&mut bytes, 60, 80, 1);
        canvas.clear(0xff000000);
        let area = Rect::new(10, 10, 40, 60);
        canvas.padlock(area, 0xffffffff);
        let points = lock_points(area);
        let colour = |(x, y): (i32, i32)| canvas.pixel(x, y);
        assert_eq!(
            colour(points.shackle_hole),
            0xff000000,
            "the shackle is a ring, so what it stands over shows through it"
        );
        assert_eq!(
            colour(points.eye),
            0xff000000,
            "and the keyhole is a hole through the body, not a mark on it"
        );
        assert_eq!(colour(points.shackle), 0xffffffff, "the shackle is drawn");
        assert_eq!(colour(points.body), 0xffffffff, "and the body is solid");
    }

    #[test]
    fn a_padlock_keeps_to_its_box_and_softens_the_edges_of_its_curves() {
        let mut bytes = buffer(60, 80);
        let mut canvas = Canvas::new(&mut bytes, 60, 80, 1);
        canvas.clear(0xff000000);
        let area = Rect::new(10, 10, 40, 60);
        canvas.padlock(area, 0xffffffff);
        for y in 0..80 {
            for x in 0..60 {
                if area.holds(f64::from(x), f64::from(y)) {
                    continue;
                }
                assert_eq!(
                    canvas.pixel(x, y),
                    0xff000000,
                    "nothing of the lock was drawn outside its box, at {x},{y}"
                );
            }
        }
        let softened = (area.y..area.bottom())
            .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
            .filter(|(x, y)| {
                let colour = canvas.pixel(*x, *y);
                colour != 0xff000000 && colour != 0xffffffff
            })
            .count();
        assert!(
            softened > 40,
            "the curves are drawn with softened edges rather than as a \
             staircase: {softened} part-covered pixels"
        );
    }

    #[test]
    fn a_padlock_drawn_at_twice_the_scale_is_the_same_lock_with_more_pixels() {
        let mut ordinary = buffer(60, 80);
        let mut small = Canvas::new(&mut ordinary, 60, 80, 1);
        small.clear(0xff000000);
        small.padlock(Rect::new(10, 10, 40, 60), 0xffffffff);
        let mut doubled = buffer(120, 160);
        let mut large = Canvas::new(&mut doubled, 120, 160, 2);
        large.clear(0xff000000);
        large.padlock(Rect::new(10, 10, 40, 60), 0xffffffff);
        let covered = |canvas: &Canvas, scale: i32| {
            (0..80 * scale)
                .flat_map(|y| (0..60 * scale).map(move |x| (x, y)))
                .filter(|(x, y)| canvas.pixel(*x, *y) != 0xff000000)
                .count()
        };
        let one = covered(&small, 1) * 4;
        let two = covered(&large, 2);
        assert!(one > 0, "a lock was drawn at all");
        let apart = one.abs_diff(two) * 100 / one;
        assert!(
            apart < 15,
            "the same lock at twice the scale covers the same part of the box, \
             not a different shape: {one} against {two}"
        );
    }

    #[test]
    fn a_padlock_with_no_room_to_be_one_is_not_drawn_at_all() {
        let mut bytes = buffer(10, 10);
        let mut canvas = Canvas::new(&mut bytes, 10, 10, 1);
        canvas.clear(0xff000000);
        canvas.padlock(Rect::new(2, 2, 2, 2), 0xffffffff);
        assert!(
            (0..10)
                .flat_map(|y| (0..10).map(move |x| (x, y)))
                .all(|(x, y)| canvas.pixel(x, y) == 0xff000000),
            "a lock too small to have a shackle and a keyhole is no lock"
        );
    }

    #[test]
    fn a_rounded_box_leaves_its_corners_and_fills_its_middle() {
        let mut bytes = buffer(40, 20);
        let mut canvas = Canvas::new(&mut bytes, 40, 20, 1);
        canvas.clear(0xff000000);
        let rect = Rect::new(4, 4, 32, 12);
        canvas.fill_rounded(rect, 6, 0xffffffff);
        assert_eq!(
            canvas.pixel(rect.x + rect.width / 2, rect.centre_y()),
            0xffffffff
        );
        assert_eq!(canvas.pixel(rect.x, rect.y), 0xff000000, "corner cut away");
        assert_eq!(
            canvas.pixel(rect.right() - 1, rect.bottom() - 1),
            0xff000000
        );
        assert_eq!(canvas.pixel(rect.x + rect.width / 2, rect.y), 0xffffffff);
    }

    #[test]
    fn an_outlined_box_shows_its_edge_around_its_face() {
        let mut bytes = buffer(40, 20);
        let mut canvas = Canvas::new(&mut bytes, 40, 20, 1);
        canvas.clear(0xff000000);
        let rect = Rect::new(4, 4, 32, 12);
        canvas.fill_outlined(rect, 0, 2, 0xffff0000, 0xff00ff00);
        assert_eq!(canvas.pixel(rect.x, rect.centre_y()), 0xffff0000);
        assert_eq!(canvas.pixel(rect.x + 2, rect.centre_y()), 0xff00ff00);
        assert_eq!(
            canvas.pixel(rect.x + rect.width / 2, rect.centre_y()),
            0xff00ff00
        );
    }

    #[test]
    fn a_stamped_mask_lands_where_it_was_put_and_carries_its_coverage() {
        let mut bytes = buffer(10, 10);
        let mut canvas = Canvas::new(&mut bytes, 10, 10, 1);
        canvas.clear(0xff000000);
        canvas.stamp(2, 3, 2, &[255, 0, 0, 128], 0xffffffff);
        assert_eq!(canvas.pixel(2, 3), 0xffffffff);
        assert_eq!(
            canvas.pixel(3, 3),
            0xff000000,
            "zero coverage draws nothing"
        );
        assert_eq!(canvas.pixel(2, 4), 0xff000000);
        assert_eq!(canvas.pixel(3, 4), 0xff808080, "half coverage is half way");
    }

    #[test]
    fn a_scaled_canvas_lays_a_logical_box_over_the_buffer_pixels_it_covers() {
        let mut bytes = buffer(20, 20);
        let mut canvas = Canvas::new(&mut bytes, 20, 20, 2);
        assert_eq!(canvas.scale(), 2);
        assert_eq!(canvas.device(Rect::new(1, 2, 3, 4)), Rect::new(2, 4, 6, 8));
        canvas.clear(0xff000000);
        canvas.fill(Rect::new(1, 1, 2, 2), 0xffffffff);
        assert_eq!(canvas.pixel(2, 2), 0xffffffff);
        assert_eq!(canvas.pixel(5, 5), 0xffffffff);
        assert_eq!(canvas.pixel(1, 2), 0xff000000, "and starts where it starts");
        assert_eq!(canvas.pixel(6, 2), 0xff000000, "and ends where it ends");
        let ink = (0..20)
            .flat_map(|y| (0..20).map(move |x| (x, y)))
            .filter(|(x, y)| canvas.pixel(*x, *y) == 0xffffffff)
            .count();
        assert_eq!(ink, 16, "four buffer pixels for each of the four logical");
    }

    #[test]
    fn a_scaled_clip_holds_in_buffer_pixels_too() {
        let mut bytes = buffer(20, 20);
        let mut canvas = Canvas::new(&mut bytes, 20, 20, 2);
        canvas.clear(0xff000000);
        canvas.clipped(Rect::new(0, 0, 3, 10), |canvas| {
            canvas.fill(Rect::new(0, 0, 10, 10), 0xffffffff);
        });
        assert_eq!(canvas.pixel(5, 4), 0xffffffff);
        assert_eq!(
            canvas.pixel(6, 4),
            0xff000000,
            "three logical pixels is six"
        );
    }

    /// Test reference for `Canvas::fill_rounded`: must match pixel-for-pixel, as `fill_rounded` may
    /// only skip querying guaranteed-interior pixels.
    fn naively_rounded(canvas: &mut Canvas, rect: Rect, radius: i32, colour: u32) {
        if rect.is_empty() {
            return;
        }
        let box_ = canvas.device(rect);
        let radius = f64::from((radius * canvas.scale()).clamp(0, box_.width.min(box_.height) / 2));
        for y in box_.y..box_.bottom() {
            for x in box_.x..box_.right() {
                canvas.blend(x, y, colour, super::rounded_coverage(box_, radius, x, y));
            }
        }
    }

    #[test]
    fn a_rounded_box_is_the_same_box_however_few_pixels_were_asked_about() {
        for (width, height, radius, scale) in [
            (130, 126, 4, 1),
            (130, 126, 4, 2),
            (40, 40, 20, 1),
            (9, 9, 4, 1),
            (7, 3, 8, 1),
            (60, 24, 0, 1),
            (1, 1, 1, 3),
        ] {
            let (buffer_width, buffer_height) = ((width + 8) * scale, (height + 8) * scale);
            let mut fast = buffer(buffer_width, buffer_height);
            let mut plain = buffer(buffer_width, buffer_height);
            {
                let mut canvas = Canvas::new(&mut fast, buffer_width, buffer_height, scale);
                canvas.clear(0xff101010);
                canvas.fill_rounded(Rect::new(3, 3, width, height), radius, 0xffcc8844);
            }
            {
                let mut canvas = Canvas::new(&mut plain, buffer_width, buffer_height, scale);
                canvas.clear(0xff101010);
                naively_rounded(
                    &mut canvas,
                    Rect::new(3, 3, width, height),
                    radius,
                    0xffcc8844,
                );
            }
            assert_eq!(
                fast, plain,
                "a {width}x{height} box with a radius of {radius} at a scale of {scale}"
            );
        }
    }

    #[test]
    fn only_the_corners_of_a_rounded_box_are_asked_about() {
        let mut bytes = buffer(200, 200);
        let mut canvas = Canvas::new(&mut bytes, 200, 200, 1);
        canvas.clear(0xff000000);
        let tile = Rect::new(10, 10, 130, 126);
        let asked = super::asked_about(|| canvas.fill_rounded(tile, 4, 0xff112233));
        assert!(
            asked <= 4 * 4,
            "{asked} places were asked about; a corner is sixteen pixels and \
             all four corners are the same sixteen"
        );
        assert_eq!(
            canvas.pixel(tile.x + 60, tile.y + 60),
            0xff112233,
            "and the box was filled all the same"
        );
        assert_eq!(canvas.pixel(tile.x, tile.y), 0xff000000, "corner and all");
    }

    #[test]
    fn a_rounded_box_is_drawn_inside_the_clip_it_was_given() {
        let mut bytes = buffer(40, 40);
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 1);
        canvas.clear(0xff000000);
        canvas.clipped(Rect::new(0, 0, 20, 40), |canvas| {
            canvas.fill_rounded(Rect::new(4, 4, 32, 32), 6, 0xffffffff);
        });
        assert_eq!(canvas.pixel(10, 20), 0xffffffff, "inside the clip");
        assert_eq!(canvas.pixel(30, 20), 0xff000000, "and nothing outside it");
    }

    #[test]
    fn a_rounded_corner_is_curved_at_the_resolution_the_screen_has() {
        let edges = |scale: i32| {
            let side = 40 * scale;
            let mut bytes = buffer(side, side);
            let mut canvas = Canvas::new(&mut bytes, side, side, scale);
            canvas.clear(0xff000000);
            canvas.fill_rounded(Rect::new(2, 2, 36, 36), 8, 0xffffffff);
            (0..side)
                .flat_map(|y| (0..side).map(move |x| (x, y)))
                .filter(|(x, y)| {
                    let colour = canvas.pixel(*x, *y);
                    colour != 0xff000000 && colour != 0xffffffff
                })
                .count()
        };
        // A curve drawn twice as finely has about twice as many part-covered
        // pixels along it, not four times as many as a doubled picture would.
        let one = edges(1);
        let two = edges(2);
        assert!(one > 0 && two > one, "{one} then {two}");
        assert!(
            two < one * 4,
            "a stretched curve would have four times as many: {one} then {two}"
        );
    }

    fn striped() -> crate::picture::Picture {
        let mut pixels = Vec::new();
        for y in 0..4 {
            for x in 0..4 {
                pixels.push(if x == 3 {
                    0x0000_0000
                } else if y < 2 {
                    0xffff_0000
                } else {
                    0xff00_00ff
                });
            }
        }
        crate::picture::Picture::new(4, 4, pixels).expect("a picture")
    }

    #[test]
    fn a_picture_is_drawn_where_it_was_put_and_nowhere_else() {
        let mut bytes = buffer(12, 12);
        let mut canvas = Canvas::new(&mut bytes, 12, 12, 1);
        canvas.clear(0xff000000);
        canvas.picture(Rect::new(2, 2, 8, 8), &striped());
        assert_eq!(canvas.pixel(3, 3), 0xffff0000, "the top of it");
        assert_eq!(canvas.pixel(3, 8), 0xff0000ff, "and the bottom");
        assert_eq!(
            canvas.pixel(9, 5),
            0xff000000,
            "the transparent edge lets what is behind it through"
        );
        assert_eq!(
            canvas.pixel(1, 5),
            0xff000000,
            "and nothing outside its box"
        );
        assert!(
            (0..12)
                .flat_map(|y| (0..12).map(move |x| (x, y)))
                .all(|(x, y)| canvas.pixel(x, y) >> 24 == 0xff),
            "every pixel it wrote is opaque"
        );
    }

    #[test]
    fn a_picture_reduced_to_fit_is_averaged_rather_than_sampled() {
        let mut bytes = buffer(4, 4);
        let mut canvas = Canvas::new(&mut bytes, 4, 4, 1);
        canvas.clear(0xff000000);
        canvas.picture(Rect::new(0, 0, 2, 2), &striped());
        let mixed = canvas.pixel(0, 0);
        assert_eq!(mixed, 0xffff0000, "the top row is all red");
        let below = canvas.pixel(0, 1);
        assert_eq!(below, 0xff0000ff, "and the bottom all blue");

        let mut bytes = buffer(4, 4);
        let mut canvas = Canvas::new(&mut bytes, 4, 4, 1);
        canvas.clear(0xff000000);
        canvas.picture(Rect::new(0, 0, 1, 1), &striped());
        let one = canvas.pixel(0, 0);
        let red = (one >> 16) & 0xff;
        let blue = one & 0xff;
        assert!(
            red > 0x40 && blue > 0x40,
            "the whole picture in one pixel holds both halves: {one:#010x}"
        );
    }

    /// One picture with a partly transparent edge, so a reduction of it has
    /// to weight its samples rather than average them flat.
    fn dappled() -> crate::picture::Picture {
        let mut pixels = Vec::new();
        for y in 0..6 {
            for x in 0..6 {
                let alpha = match (x + y) % 4 {
                    0 => 0x00,
                    1 => 0x40,
                    2 => 0xc0,
                    _ => 0xff,
                };
                let red = (x * 40 + 15) as u32;
                let green = (y * 40 + 15) as u32;
                let blue = ((x * y * 7) & 0xff) as u32;
                pixels.push((alpha << 24) | (red << 16) | (green << 8) | blue);
            }
        }
        crate::picture::Picture::new(6, 6, pixels).expect("a picture")
    }

    /// What one drawn pixel of a picture has to come out as, worked out the
    /// plain way: every picture pixel the drawn one covers, averaged with
    /// each weighted by how opaque it is, laid over what was already there.
    fn averaged(picture: &crate::picture::Picture, box_: Rect, x: i32, y: i32, under: u32) -> u32 {
        let (top, bottom) = super::source_span(y - box_.y, box_.height, picture.height());
        let (left, right) = super::source_span(x - box_.x, box_.width, picture.width());
        let mut red = 0_u64;
        let mut green = 0_u64;
        let mut blue = 0_u64;
        let mut opacity = 0_u64;
        let mut counted = 0_u64;
        for sample_y in top..bottom {
            for sample_x in left..right {
                let pixel = picture.pixel(sample_x, sample_y);
                let alpha = u64::from((pixel >> 24) & 0xff);
                red += u64::from((pixel >> 16) & 0xff) * alpha;
                green += u64::from((pixel >> 8) & 0xff) * alpha;
                blue += u64::from(pixel & 0xff) * alpha;
                opacity += alpha;
                counted += 1;
            }
        }
        if opacity == 0 || counted == 0 {
            return under;
        }
        let channel = |sum: u64| ((sum / opacity) & 0xff) as u32;
        let colour = 0xff00_0000 | (channel(red) << 16) | (channel(green) << 8) | channel(blue);
        let mut pixel = under.to_le_bytes();
        super::laid_over(
            &mut pixel,
            colour,
            opacity as f64 / (counted as f64 * 255.0),
        );
        u32::from_le_bytes(pixel)
    }

    /// Verifies the 1:1 and all-opaque fast paths in `Canvas::picture` match `averaged` across both
    /// upscaled and downscaled sizes.
    #[test]
    fn the_short_ways_through_a_picture_draw_what_the_average_draws() {
        const UNDER: u32 = 0xff204060;
        for side in [1, 2, 3, 5, 6, 7, 11, 12] {
            for picture in [striped(), dappled()] {
                let mut bytes = buffer(16, 16);
                let mut canvas = Canvas::new(&mut bytes, 16, 16, 1);
                canvas.clear(UNDER);
                let box_ = Rect::new(2, 1, side, side);
                canvas.picture(box_, &picture);
                for y in box_.y..box_.bottom() {
                    for x in box_.x..box_.right() {
                        assert_eq!(
                            canvas.pixel(x, y),
                            averaged(&picture, box_, x, y, UNDER),
                            "a {side}-pixel box, at {x},{y}"
                        );
                    }
                }
            }
        }
    }

    /// A clip narrower than the box must not slide the picture along: the
    /// span each drawn column covers is the column's, not the clip's.
    #[test]
    fn a_picture_fitted_beforehand_draws_what_it_would_have_drawn() {
        let plain: Vec<u32> = (0..40 * 30)
            .map(|at| 0xff00_0000 | (at * 7919) & 0x00ff_ffff)
            .collect();
        let opaque = crate::picture::Picture::new(40, 30, plain).unwrap();
        for (picture, slack) in [(opaque, 0), (dappled(), 1)] {
            for (width, height) in [(13, 9), (40, 30), (61, 47), (1, 1)] {
                let area = Rect::new(3, 2, width, height);
                let paint = |picture: &crate::picture::Picture| {
                    let mut bytes = buffer(80, 60);
                    let mut canvas = Canvas::new(&mut bytes, 80, 60, 1);
                    canvas.fill(Rect::new(0, 0, 80, 60), 0xff20_4060);
                    canvas.picture(area, picture);
                    bytes
                };
                let fitted = Canvas::fitted_picture(&picture, width, height).unwrap();
                assert_eq!((fitted.width(), fitted.height()), (width, height));
                let (straight, beforehand) = (paint(&picture), paint(&fitted));
                let worst = straight
                    .iter()
                    .zip(&beforehand)
                    .map(|(a, b)| a.abs_diff(*b));
                assert!(worst.max().unwrap() <= slack, "{width} by {height} differs");
            }
        }
        assert!(Canvas::fitted_picture(&dappled(), 0, 4).is_none());
    }

    #[test]
    fn only_what_meets_the_clip_is_reached() {
        let mut bytes = buffer(40, 40);
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 2);
        assert!(canvas.reaches(Rect::new(0, 0, 5, 5)));
        canvas.clipped(Rect::new(0, 10, 20, 5), |canvas| {
            assert!(!canvas.reaches(Rect::new(0, 5, 20, 5)));
            assert!(canvas.reaches(Rect::new(0, 14, 20, 5)));
            assert!(!canvas.reaches(Rect::new(0, 15, 20, 5)));
        });
    }

    #[test]
    fn a_clipped_picture_draws_the_same_pixels_it_would_unclipped() {
        let mut whole = buffer(16, 16);
        let mut canvas = Canvas::new(&mut whole, 16, 16, 1);
        canvas.clear(0xff000000);
        canvas.picture(Rect::new(2, 2, 9, 9), &dappled());
        let expected: Vec<u32> = (0..16)
            .flat_map(|y| (0..16).map(move |x| (x, y)))
            .map(|(x, y)| canvas.pixel(x, y))
            .collect();

        let mut clipped = buffer(16, 16);
        let mut canvas = Canvas::new(&mut clipped, 16, 16, 1);
        canvas.clear(0xff000000);
        canvas.clipped(Rect::new(5, 4, 3, 5), |canvas| {
            canvas.picture(Rect::new(2, 2, 9, 9), &dappled());
        });
        for y in 0..16 {
            for x in 0..16 {
                let inside = (5..8).contains(&x) && (4..9).contains(&y);
                let wanted = if inside {
                    expected[(y * 16 + x) as usize]
                } else {
                    0xff000000
                };
                assert_eq!(canvas.pixel(x, y), wanted, "at {x},{y}");
            }
        }
    }

    #[test]
    fn a_picture_with_no_room_and_a_picture_with_nothing_in_it_draw_nothing() {
        let mut bytes = buffer(4, 4);
        let mut canvas = Canvas::new(&mut bytes, 4, 4, 1);
        canvas.clear(0xff000000);
        canvas.picture(Rect::new(0, 0, 0, 0), &striped());
        let clear = crate::picture::Picture::new(2, 2, vec![0; 4]).expect("a picture");
        canvas.picture(Rect::new(0, 0, 4, 4), &clear);
        assert!((0..4)
            .flat_map(|y| (0..4).map(move |x| (x, y)))
            .all(|(x, y)| canvas.pixel(x, y) == 0xff000000));
    }

    #[test]
    fn reading_a_pixel_outside_the_window_answers_nothing() {
        let mut bytes = buffer(4, 4);
        let canvas = Canvas::new(&mut bytes, 4, 4, 1);
        assert_eq!(canvas.pixel(-1, 0), 0);
        assert_eq!(canvas.pixel(0, 4), 0);
    }

    #[test]
    fn a_stroke_outlines_a_box_without_touching_its_middle() {
        let mut bytes = buffer(20, 20);
        let mut canvas = Canvas::new(&mut bytes, 20, 20, 1);
        canvas.clear(0xff000000);
        let rect = Rect::new(2, 2, 10, 10);
        canvas.stroke(rect, 2, 0xffff0000);
        assert_eq!(canvas.pixel(rect.x + 1, rect.y + 1), 0xffff0000);
        assert_eq!(canvas.pixel(rect.x + 2, rect.y + 2), 0xff000000);
        assert_eq!(
            canvas.pixel(rect.right() - 1, rect.bottom() - 1),
            0xffff0000
        );
        assert_eq!(canvas.pixel(rect.x - 1, rect.y), 0xff000000);
    }

    #[test]
    fn a_dashed_outline_takes_turns_in_two_colours_round_the_edge_only() {
        const BLACK: u32 = 0xff00_0000;
        const WHITE: u32 = 0xffff_ffff;
        const RED: u32 = 0xffff_0000;
        let mut bytes = buffer(20, 20);
        let mut canvas = Canvas::new(&mut bytes, 20, 20, 1);
        canvas.clear(BLACK);
        let rect = Rect::new(2, 2, 10, 10);
        canvas.dashed_outline(rect, 2, WHITE, Some(RED));
        // Between the corners, which the edges running down draw.
        let top: Vec<u32> = (3..11).map(|x| canvas.pixel(x, 2)).collect();
        assert_eq!(
            top,
            [RED, WHITE, WHITE, RED, RED, WHITE, WHITE, RED],
            "dashes two pixels long, counted from the window's origin"
        );
        for (x, y) in [(2, 11), (11, 2), (2, 2), (11, 11), (6, 2), (2, 6)] {
            assert_ne!(canvas.pixel(x, y), BLACK, "{x},{y} is on the edge");
        }
        assert_ne!(
            canvas.pixel(4, 2),
            canvas.pixel(4, 11),
            "opposite edges are a dash out of step"
        );
        for (x, y) in [(6, 6), (3, 3), (10, 10), (1, 2), (12, 2), (2, 12)] {
            assert_eq!(canvas.pixel(x, y), BLACK, "{x},{y} is not on the edge");
        }
    }

    #[test]
    fn a_dashed_outline_without_a_second_colour_leaves_its_gaps_alone() {
        const BLACK: u32 = 0xff00_0000;
        const WHITE: u32 = 0xffff_ffff;
        let mut bytes = buffer(30, 30);
        let mut canvas = Canvas::new(&mut bytes, 30, 30, 1);
        canvas.clear(BLACK);
        canvas.dashed_outline(Rect::new(5, 5, 20, 20), 5, WHITE, None);
        let top: Vec<u32> = (6..24).map(|x| canvas.pixel(x, 5)).collect();
        assert_eq!(
            top,
            [&[BLACK; 4][..], &[WHITE; 5], &[BLACK; 5], &[WHITE; 4]].concat(),
            "dashes five pixels long with gaps as long"
        );
        // Moving the corner along does not move a single dash.
        canvas.clear(BLACK);
        canvas.dashed_outline(Rect::new(7, 5, 18, 20), 5, WHITE, None);
        assert_eq!(
            (8..24).map(|x| canvas.pixel(x, 5)).collect::<Vec<_>>(),
            top[2..]
        );
        canvas.clear(BLACK);
        canvas.dashed_outline(Rect::new(1, 1, 1, 1), 5, WHITE, None);
        assert_eq!(canvas.pixel(1, 1), WHITE);
        canvas.dashed_outline(Rect::new(3, 3, 0, 4), 5, WHITE, None);
        assert_eq!(canvas.pixel(3, 3), BLACK, "an empty box draws nothing");
    }

    #[test]
    fn a_line_is_drawn_along_the_way_it_points() {
        let mut bytes = buffer(40, 40);
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 1);
        canvas.clear(0xff000000);
        canvas.line((5.0, 20.5), (35.0, 20.5), 1.0, 0xffffffff);
        assert_eq!(canvas.pixel(20, 20), 0xffffffff, "along the middle of it");
        assert_eq!(canvas.pixel(20, 17), 0xff000000, "and nowhere above");
        assert_eq!(canvas.pixel(20, 24), 0xff000000);
        assert_eq!(canvas.pixel(2, 20), 0xff000000, "and not past either end");
    }

    #[test]
    fn a_sloped_line_is_shaded_rather_than_stepped() {
        let mut bytes = buffer(40, 40);
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 1);
        canvas.clear(0xff000000);
        canvas.line((4.0, 4.0), (36.0, 20.0), 1.5, 0xffffffff);
        let shades = (0..40)
            .flat_map(|y| (0..40).map(move |x| (x, y)))
            .map(|(x, y)| canvas.pixel(x, y))
            .filter(|pixel| *pixel != 0xff000000 && *pixel != 0xffffffff)
            .count();
        assert!(
            shades > 20,
            "a sloped line drawn as {shades} part-covered pixels is a staircase"
        );
    }

    #[test]
    fn a_line_outside_the_clip_draws_nothing_and_a_bad_one_is_dropped() {
        let mut bytes = buffer(20, 20);
        let mut canvas = Canvas::new(&mut bytes, 20, 20, 1);
        canvas.clear(0xff000000);
        canvas.clipped(Rect::new(0, 0, 20, 10), |canvas| {
            canvas.line((0.0, 15.0), (20.0, 15.0), 2.0, 0xffffffff);
            canvas.line((f64::NAN, 5.0), (10.0, 5.0), 2.0, 0xffffffff);
            canvas.line((0.0, f64::INFINITY), (10.0, 5.0), 2.0, 0xffffffff);
        });
        let drawn = (0..20)
            .flat_map(|y| (0..20).map(move |x| (x, y)))
            .map(|(x, y)| canvas.pixel(x, y))
            .filter(|pixel| *pixel != 0xff000000)
            .count();
        assert_eq!(drawn, 0);
    }

    #[test]
    fn a_dot_is_round_and_sits_where_it_was_put() {
        let mut bytes = buffer(30, 30);
        let mut canvas = Canvas::new(&mut bytes, 30, 30, 1);
        canvas.clear(0xff000000);
        canvas.dot((15.0, 15.0), 5.0, 0xffffffff);
        assert_eq!(canvas.pixel(15, 15), 0xffffffff);
        assert_eq!(canvas.pixel(18, 15), 0xffffffff, "and out to its edge");
        assert_eq!(canvas.pixel(15, 9), 0xff000000, "past the top of it");
        assert_eq!(
            canvas.pixel(10, 10),
            0xff000000,
            "and the corner of its box is outside the circle"
        );
    }

    #[test]
    fn a_line_on_a_high_resolution_screen_is_drawn_at_that_resolution() {
        let mut bytes = buffer(40, 40);
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 2);
        canvas.clear(0xff000000);
        // Half a logical pixel is a whole buffer pixel, so a curve crossing one
        // has somewhere to be drawn rather than being snapped onto the logical
        // grid the layout uses.
        canvas.line((2.0, 10.0), (18.0, 10.5), 1.0, 0xffffffff);
        let rows = (0..40)
            .filter(|y| (0..40).any(|x| canvas.pixel(x, *y) != 0xff000000))
            .count();
        assert!(rows >= 3, "a nearly flat line covered only {rows} rows");
        assert_eq!(
            canvas.pixel(0, 20),
            0xff000000,
            "and starts where it starts"
        );
    }

    #[test]
    fn a_device_fill_paints_the_buffer_pixels_it_names() {
        let mut bytes = buffer(20, 20);
        let mut canvas = Canvas::new(&mut bytes, 20, 20, 2);
        canvas.clear(0xff000000);
        canvas.fill_device(Rect::new(3, 3, 2, 2), 0xffffffff);
        assert_eq!(canvas.pixel(3, 3), 0xffffffff);
        assert_eq!(canvas.pixel(4, 4), 0xffffffff);
        assert_eq!(
            canvas.pixel(5, 5),
            0xff000000,
            "and not the logical box of that name"
        );
    }

    #[test]
    fn mixing_two_colours_keeps_the_alpha_and_walks_the_channels() {
        assert_eq!(mix(0xff000000, 0xffffffff, 0.5), 0xff808080);
        assert_eq!(mix(0xff102030, 0xff102030, 1.0), 0xff102030);
        assert_eq!(mix(0xff000000, 0xffffffff, -1.0), 0xff000000, "clamped");
        assert_eq!(mix(0xff000000, 0xffffffff, 2.0), 0xffffffff);
        assert_eq!(
            mix(0xff204060, 0xffffffff, 0.0) & 0xff00_0000,
            0xff00_0000,
            "a mixed colour is as opaque as the one it started from"
        );
    }

    #[test]
    fn a_bevel_puts_its_light_edge_on_the_top_and_left() {
        let mut bytes = buffer(20, 20);
        let mut canvas = Canvas::new(&mut bytes, 20, 20, 1);
        canvas.clear(0xff000000);
        let rect = Rect::new(4, 4, 10, 8);
        canvas.bevel(rect, 1, 0xffffffff, 0xff444444);
        assert_eq!(canvas.pixel(rect.x + 3, rect.y), 0xffffffff, "the top");
        assert_eq!(canvas.pixel(rect.x, rect.y + 3), 0xffffffff, "and the left");
        assert_eq!(
            canvas.pixel(rect.x + 3, rect.bottom() - 1),
            0xff444444,
            "the bottom"
        );
        assert_eq!(
            canvas.pixel(rect.right() - 1, rect.y + 3),
            0xff444444,
            "and the right"
        );
        assert_eq!(
            canvas.pixel(rect.x, rect.y),
            0xffffffff,
            "the corner the two meet in belongs to the light edge"
        );
        assert_eq!(
            canvas.pixel(rect.x + 3, rect.y + 3),
            0xff000000,
            "and the middle is left for whatever fills it"
        );
    }

    #[test]
    fn a_ring_leaves_its_middle_alone_and_a_dot_does_not() {
        let mut bytes = buffer(30, 30);
        let mut canvas = Canvas::new(&mut bytes, 30, 30, 1);
        canvas.clear(0xff000000);
        canvas.ring((15.0, 15.0), 7.0, 4.0, 0xffffffff, 1.0);
        assert_eq!(canvas.pixel(15, 15), 0xff000000, "a ring is hollow");
        assert!(canvas.pixel(15, 9) & 0xff > 0x80, "and drawn at its radius");
        canvas.dot((15.0, 15.0), 7.0, 0xffffffff);
        assert_eq!(canvas.pixel(15, 15), 0xffffffff, "a dot is not");
    }

    #[test]
    fn a_faded_line_and_dot_lay_down_only_part_of_their_colour() {
        let mut bytes = buffer(40, 40);
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 1);
        canvas.clear(0xff000000);
        canvas.line_faded((5.0, 10.5), (35.0, 10.5), 1.0, 0xffffffff, 0.5);
        canvas.dot_faded((20.0, 28.0), 5.0, 0xffffffff, 0.5);
        assert_eq!(
            canvas.pixel(20, 10),
            0xff808080,
            "half a white line on black"
        );
        assert_eq!(canvas.pixel(20, 28), 0xff808080, "and half a white dot");
        canvas.line_faded((5.0, 20.5), (35.0, 20.5), 1.0, 0xffffffff, 0.0);
        assert_eq!(canvas.pixel(20, 20), 0xff000000, "none of it is nothing");
    }

    #[test]
    fn a_blended_device_box_mixes_only_the_buffer_pixels_it_names() {
        let mut bytes = buffer(20, 20);
        let mut canvas = Canvas::new(&mut bytes, 20, 20, 2);
        canvas.clear(0xff000000);
        canvas.fill_device_blended(Rect::new(3, 3, 2, 1), 0xffffffff, 0.5);
        assert_eq!(canvas.pixel(3, 3), 0xff808080);
        assert_eq!(canvas.pixel(4, 3), 0xff808080);
        assert_eq!(canvas.pixel(3, 4), 0xff000000, "one row and no more");
    }

    #[test]
    fn blended_device_fills_match_the_floating_point_formula_byte_for_byte() {
        fn reference_laid_over(pixel: &mut [u8], colour: u32, alpha: f64) {
            if alpha <= 0.0 {
                return;
            }
            if alpha >= 1.0 {
                pixel.copy_from_slice(&colour.to_le_bytes());
                return;
            }
            let under = u32::from_le_bytes(pixel.try_into().expect("four bytes"));
            let mix = |shift: u32| {
                let over = f64::from((colour >> shift) & 0xff);
                let below = f64::from((under >> shift) & 0xff);
                let value = below + (over - below) * alpha;
                let whole = value as u32;
                let rounded = whole.saturating_add(u32::from(value - f64::from(whole) >= 0.5));
                u32::from(rounded.min(255) as u8) << shift
            };
            pixel.copy_from_slice(&(mix(24) | mix(16) | mix(8) | mix(0)).to_le_bytes());
        }

        // Four independent bijections over 0..=255 so every channel value is
        // tested across all four channels (including alpha) simultaneously.
        let seed_strip = || -> Vec<u8> {
            let mut bytes = vec![0u8; 256 * 4];
            for (index, pixel) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let value = index as u8;
                *pixel = [value, value ^ 0x55, 255 - value, value.wrapping_mul(37)];
            }
            bytes
        };

        let alphas = [
            -0.25,
            0.0,
            1e-9,
            1.0 / 255.0,
            0.07,
            0.12,
            0.18,
            0.25,
            1.0 / 3.0,
            0.45,
            0.5,
            0.55,
            0.6,
            0.73,
            127.0 / 255.0,
            0.99,
            254.0 / 255.0,
            1.0,
            1.5,
        ];
        let colours = [
            0x0000_0000,
            0xff00_0000,
            0xffff_ffff,
            0x8012_3456,
            0xff0b_0f14,
            0x37f0_8010,
            0xc37f_ff01,
            0x01fe_7f80,
        ];

        for &colour in &colours {
            for &alpha in &alphas {
                let mut actual = seed_strip();
                let mut expected = actual.clone();
                {
                    let mut canvas = Canvas::new(&mut actual, 256, 1, 1);
                    canvas.fill_device_blended(Rect::new(0, 0, 256, 1), colour, alpha);
                }
                for pixel in expected.as_chunks_mut::<4>().0 {
                    reference_laid_over(pixel, colour, alpha);
                }
                assert_eq!(
                    actual, expected,
                    "LUT fill disagreed for colour {colour:#010x} at alpha {alpha}"
                );

                // Also verify the small-area direct path matches byte-for-byte.
                let mut small_actual = seed_strip();
                {
                    let mut canvas = Canvas::new(&mut small_actual, 256, 1, 1);
                    for start in (0..256).step_by(16) {
                        canvas.fill_device_blended(Rect::new(start, 0, 16, 1), colour, alpha);
                    }
                }
                assert_eq!(
                    small_actual, expected,
                    "small-box fill disagreed for colour {colour:#010x} at alpha {alpha}"
                );
            }
        }
    }

    #[test]
    fn a_covered_box_mixes_as_far_as_its_coverage_and_no_further() {
        let mut bytes = buffer(20, 20);
        let mut canvas = Canvas::new(&mut bytes, 20, 20, 2);
        canvas.clear(0xff102030);
        canvas.fill_covered(Rect::new(1, 1, 2, 1), 0xffe0c080, 168);
        let mut expected = 0xff102030u32.to_le_bytes();
        super::laid_over_covered(&mut expected, 0xffe0c080, 168);
        let expected = u32::from_le_bytes(expected);
        for (x, y) in [(2, 2), (5, 2), (2, 3), (5, 3)] {
            assert_eq!(canvas.pixel(x, y), expected, "({x}, {y})");
        }
        for (x, y) in [(1, 2), (6, 2), (2, 1), (2, 4)] {
            assert_eq!(canvas.pixel(x, y), 0xff102030, "({x}, {y}) is outside it");
        }
        canvas.fill_device_covered(Rect::new(10, 10, 2, 2), 0xffffffff, 0);
        assert_eq!(canvas.pixel(10, 10), 0xff102030, "no coverage is nothing");
        canvas.fill_device_covered(Rect::new(10, 10, 2, 2), 0xffffffff, 0xff);
        assert_eq!(canvas.pixel(11, 11), 0xffffffff, "and all of it is all");
        canvas.clipped(Rect::new(0, 0, 7, 10), |canvas| {
            canvas.fill_device_covered(Rect::new(12, 0, 4, 1), 0xffffffff, 0xff);
        });
        assert_eq!(canvas.pixel(13, 0), 0xffffffff, "inside the clip");
        assert_eq!(canvas.pixel(14, 0), 0xff102030, "the clip held");
    }

    #[test]
    fn a_covered_pixel_is_the_covered_box_one_pixel_wide() {
        let mut boxed = buffer(8, 8);
        let mut single = buffer(8, 8);
        {
            let mut by_box = Canvas::new(&mut boxed, 8, 8, 1);
            let mut by_pixel = Canvas::new(&mut single, 8, 8, 1);
            by_box.clear(0xff000000);
            by_pixel.clear(0xff000000);
            for (x, coverage) in (0..).zip([0, 1, 96, 200, 255]) {
                by_box.fill_device_covered(Rect::new(x, 3, 1, 1), 0xffffe08a, coverage);
                by_pixel.blend_covered(x, 3, 0xffffe08a, coverage);
                assert_eq!(by_box.pixel(x, 3), by_pixel.pixel(x, 3), "{coverage}");
            }
            by_pixel.blend_covered(-1, 3, 0xffffffff, 0xff);
            by_pixel.blend_covered(8, 3, 0xffffffff, 0xff);
        }
        assert_eq!(single, boxed, "a pixel off the canvas writes nothing");
    }

    #[test]
    fn a_scaled_canvas_knows_its_logical_size_and_reads_logical_pixels() {
        let mut bytes = buffer(40, 20);
        let mut canvas = Canvas::new(&mut bytes, 40, 20, 2);
        canvas.clear(0xff000000);
        canvas.fill(Rect::new(3, 4, 1, 1), 0xffffffff);
        assert_eq!(canvas.size(), (20, 10));
        assert_eq!(canvas.logical_pixel(3, 4), 0xffffffff);
        assert_eq!(canvas.logical_pixel(4, 4), 0xff000000);
    }

    #[test]
    fn a_device_row_is_what_the_clip_lets_through_and_says_where_it_starts() {
        let mut bytes = buffer(20, 10);
        let mut canvas = Canvas::new(&mut bytes, 20, 10, 1);
        canvas.clear(0xff000000);
        canvas.clipped(Rect::new(5, 0, 10, 4), |canvas| {
            let (start, row) = canvas.device_row(2, 0, 20).expect("a row inside the clip");
            assert_eq!((start, row.len()), (5, 40));
            for pixel in row.as_chunks_mut::<4>().0 {
                super::laid_over_covered(pixel, 0xffffffff, 0xff);
            }
            assert!(canvas.device_row(6, 0, 20).is_none(), "below the clip");
            assert!(canvas.device_row(2, 15, 20).is_none(), "beside it");
        });
        assert_eq!(canvas.pixel(4, 2), 0xff000000);
        assert_eq!(canvas.pixel(5, 2), 0xffffffff);
        assert_eq!(canvas.pixel(14, 2), 0xffffffff);
        assert_eq!(canvas.pixel(15, 2), 0xff000000);
    }

    #[test]
    fn a_tick_runs_down_to_its_elbow_and_up_to_the_far_corner() {
        let mut bytes = buffer(40, 40);
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 1);
        canvas.clear(0xff000000);
        let area = Rect::new(10, 10, 20, 20);
        canvas.tick(area, 0xffffffff);
        let inked = |x: i32, y: i32| canvas.pixel(x, y) & 0xff > 0x80;
        assert!(inked(17, 26), "the elbow, low and left of the middle");
        assert!(inked(28, 14), "the long stroke up to the far corner");
        assert!(inked(12, 20), "the short stroke in from the left");
        assert!(!inked(12, 13), "the top left is empty");
        assert!(!inked(27, 27), "and so is the bottom right");
        let outside = (0..40)
            .flat_map(|y| (0..40).map(move |x| (x, y)))
            .filter(|(x, y)| !Rect::new(9, 9, 22, 22).holds(f64::from(*x), f64::from(*y)))
            .filter(|(x, y)| canvas.pixel(*x, *y) != 0xff000000)
            .count();
        assert_eq!(outside, 0, "a tick stays inside its box");
    }

    fn drawn_outside(canvas: &Canvas, area: Rect, background: u32) -> usize {
        let (width, height) = canvas.size();
        let scale = canvas.scale();
        (0..height * scale)
            .flat_map(|y| (0..width * scale).map(move |x| (x, y)))
            .filter(|(x, y)| !area.holds_pixel(*x, *y))
            .filter(|(x, y)| canvas.pixel(*x, *y) != background)
            .count()
    }

    #[test]
    fn a_tab_is_rounded_at_the_top_and_square_at_its_foot() {
        let mut bytes = buffer(40, 40);
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 1);
        canvas.clear(0xff000000);
        let tab = Rect::new(4, 4, 32, 26);
        canvas.fill_tab(tab, 8, 0xffffffff);
        assert_eq!(canvas.pixel(4, 4), 0xff000000, "the top corners are cut");
        assert_eq!(canvas.pixel(35, 4), 0xff000000);
        assert_ne!(canvas.pixel(6, 6), 0xff000000, "and the cut is blended");
        assert_eq!(canvas.pixel(4, 29), 0xffffffff, "the foot is square");
        assert_eq!(canvas.pixel(35, 29), 0xffffffff);
        assert_eq!(canvas.pixel(20, 15), 0xffffffff);
        assert_eq!(
            drawn_outside(&canvas, tab, 0xff000000),
            0,
            "the rounded box it is cut from does not show below its foot"
        );
    }

    #[test]
    fn a_tab_on_a_doubled_screen_is_the_same_tab_with_more_pixels() {
        let mut bytes = buffer(80, 80);
        let mut canvas = Canvas::new(&mut bytes, 80, 80, 2);
        canvas.clear(0xff000000);
        let tab = Rect::new(4, 4, 32, 26);
        canvas.fill_tab(tab, 8, 0xffffffff);
        assert_eq!(canvas.pixel(8, 8), 0xff000000);
        assert_eq!(canvas.pixel(8, 59), 0xffffffff);
        assert_eq!(drawn_outside(&canvas, canvas.device(tab), 0xff000000), 0);
    }

    #[test]
    fn marks_with_no_room_draw_nothing() {
        let mut bytes = buffer(20, 20);
        let mut canvas = Canvas::new(&mut bytes, 20, 20, 1);
        canvas.clear(0xff000000);
        canvas.fill_tab(Rect::new(5, 5, 0, 10), 4, 0xffffffff);
        assert_eq!(drawn_outside(&canvas, Rect::EMPTY, 0xff000000), 0);
    }

    #[test]
    fn a_view_at_another_scale_draws_what_a_canvas_of_that_scale_draws() {
        let draw = |canvas: &mut Canvas| {
            canvas.fill_outlined(Rect::new(2, 3, 12, 8), 3, 1, 0xff4050a0, 0xff202020);
            canvas.line((16.5, 2.5), (21.5, 7.5), 1.0, 0xffffffff);
        };
        let mut scaled = buffer(48, 28);
        {
            let mut canvas = Canvas::new(&mut scaled, 48, 28, 2);
            canvas.clear(0xff000000);
            draw(&mut canvas);
        }
        let mut viewed = buffer(48, 28);
        let mut canvas = Canvas::new(&mut viewed, 48, 28, 1);
        canvas.clear(0xff000000);
        canvas.at_scale(2, draw);
        assert_eq!(canvas.scale(), 1, "and the canvas keeps its own scale");
        drop(canvas);
        assert!(viewed == scaled, "the view drew something else");
    }

    #[test]
    fn a_view_at_another_scale_keeps_the_clip_it_was_given() {
        let mut bytes = buffer(40, 20);
        let mut canvas = Canvas::new(&mut bytes, 40, 20, 1);
        canvas.clear(0xff000000);
        canvas.clipped(Rect::new(0, 0, 11, 20), |canvas| {
            canvas.at_scale(2, |view| view.fill(Rect::new(0, 0, 20, 10), 0xffffffff));
        });
        assert_eq!(
            canvas.pixel(10, 19),
            0xffffffff,
            "a logical box covers both"
        );
        assert_eq!(
            canvas.pixel(11, 0),
            0xff000000,
            "the buffer pixel clip held"
        );
        canvas.at_scale(2, |view| view.fill(Rect::new(10, 0, 10, 10), 0xffffffff));
        assert_eq!(canvas.pixel(39, 19), 0xffffffff, "and is gone afterwards");
    }

    #[test]
    fn a_faded_fill_at_full_strength_is_the_plain_fill_and_less_lets_the_ground_show() {
        let rect = Rect::new(3, 3, 30, 20);
        let painted = |draw: &dyn Fn(&mut Canvas)| {
            let mut bytes = buffer(40, 30);
            let mut canvas = Canvas::new(&mut bytes, 40, 30, 2);
            canvas.clear(0xff000000);
            draw(&mut canvas);
            drop(canvas);
            bytes
        };
        let plain = painted(&|canvas| {
            canvas.fill_outlined(rect, 6, 1, 0xff4060a0, 0xffc0c0c0);
            canvas.bevel(rect.inset(4), 2, 0xffffffff, 0xff202020);
        });
        let faded = painted(&|canvas| {
            canvas.fill_outlined_faded(rect, 6, 1, 0xff4060a0, 0xffc0c0c0, 1.0);
            canvas.bevel_faded(rect.inset(4), 2, 0xffffffff, 0xff202020, 1.0);
        });
        assert_eq!(plain, faded, "full strength changes nothing");

        let mut bytes = buffer(40, 30);
        let mut canvas = Canvas::new(&mut bytes, 40, 30, 1);
        canvas.clear(0xff000000);
        canvas.fill_rounded_faded(rect, 6, 0xffc0c0c0, 0.5);
        let middle = canvas.pixel(18, 13) & 0xff;
        assert!(
            middle > 0x50 && middle < 0x70,
            "half of the way: {middle:x}"
        );
        let corner = canvas.pixel(rect.x + 1, rect.y + 1) & 0xff;
        assert!(corner < middle, "a corner is softened as well as faded");
        canvas.fill_rounded_faded(Rect::new(0, 0, 40, 30), 0, 0xffffffff, 0.0);
        assert_eq!(
            canvas.pixel(18, 13) & 0xff,
            middle,
            "nothing at no strength"
        );
    }
}

#[cfg(test)]
mod frame_clock_tests {
    #[test]
    fn a_supplied_frame_clock_survives_clipping_and_scaling() {
        let now = std::time::Instant::now();
        let mut bytes = [0; 64];
        let mut canvas = super::Canvas::new(&mut bytes, 4, 4, 1).at_time(now);
        assert_eq!(canvas.now(), now);
        canvas.clipped(crate::geom::Rect::new(0, 0, 2, 2), |canvas| {
            canvas.at_scale(2, |canvas| assert_eq!(canvas.now(), now));
        });
        assert_eq!(canvas.now(), now);
    }

    #[test]
    fn trusted_mask_tracking_marks_trusted_writes_and_clears_untrusted_overwrites() {
        let mut bytes = [0u8; 4 * 4 * 4];
        let _scope = super::track_trusted_masks();
        {
            let mut canvas = super::Canvas::new(&mut bytes, 4, 4, 1);
            canvas.clear(0xff102030);
            {
                let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
                canvas.fill_device(crate::geom::Rect::new(0, 0, 2, 2), 0xff161616);
                canvas.blend(3, 3, 0xff161616, 0.5);
                // Sparse glyph stamp marks only covered pixels, never transparent
                // cells in its bounding box.
                canvas.stamp(2, 0, 2, &[0, 255], 0xff161616);
            }
            // Untrusted write over (1, 1) clears trust on that pixel alone.
            canvas.blend_covered(1, 1, 0xff405060, 200);
        }
        let mask = super::take_trusted_mask(&bytes, 4, 4).expect("trusted mask recorded");
        assert_eq!(mask[0], 1);
        assert_eq!(mask[1], 1);
        assert_eq!(mask[2], 0, "transparent glyph cell stays unmarked");
        assert_eq!(mask[3], 1, "covered glyph pixel is marked trusted");
        assert_eq!(mask[4], 1);
        assert_eq!(mask[5], 0, "untrusted write clears trust");
        assert_eq!(mask[15], 1, "trusted blend marks pixel");
        assert_eq!(mask[6], 0, "untrusted clear stays unmarked");
    }

    #[test]
    fn content_canvas_bypasses_high_contrast_and_preserves_window_tracking() {
        use seeddesk_ui::appearance::{self, Snapshot, TrustedSurface};

        struct Restore(Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(self.0.clone());
            }
        }
        let _restore = Restore(appearance::current());
        let mut high_contrast = Snapshot::default();
        high_contrast.preferences.high_contrast = true;
        appearance::adopt(high_contrast);

        let mut ui_bytes = [0u8; 8 * 8 * 4];
        let mut content_bytes = [0xffu8; 8 * 8 * 4];
        let _trusted_scope = super::track_trusted_masks();
        {
            let mut ui = super::Canvas::new(&mut ui_bytes, 8, 8, 1);
            ui.fill(crate::geom::Rect::new(0, 0, 8, 8), 0xff10_2030);
            let _trusted = TrustedSurface::enter();
            let mut content = super::Canvas::content(&mut content_bytes, 8, 8, 1);
            content.fill(crate::geom::Rect::new(0, 0, 8, 1), 0xffcc_cccc);
            content.stamp(1, 2, 2, &[255, 255], 0xff00_0000);
            assert_eq!(content.pixel(0, 0), 0xffcc_cccc);
            assert_eq!(content.pixel(1, 2), 0xff00_0000);
        }
        assert!(super::take_trusted_mask(&content_bytes, 8, 8).is_none());
        let ui_mask = super::take_trusted_mask(&ui_bytes, 8, 8).expect("ui mask recorded");
        assert!(ui_mask.iter().all(|&b| b == 0));
    }

    #[test]
    fn stamp_respects_enclosing_ink_under_high_contrast() {
        use seeddesk_ui::appearance::{self, Ink, Snapshot};

        struct Restore(Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(self.0.clone());
            }
        }
        let _restore = Restore(appearance::current());
        let mut high_contrast = Snapshot::default();
        high_contrast.preferences.high_contrast = true;
        appearance::adopt(high_contrast);

        let mut bytes = [0u8; 4 * 4 * 4];
        let mut canvas = super::Canvas::new(&mut bytes, 4, 4, 1);
        canvas.clear(0xff00_0000);
        // Default stamp keeps Ink::Text (pushed bright in dark high contrast).
        canvas.stamp(0, 0, 1, &[255], 0xff29_2f3a);
        // Explicit enclosing Ink::Fill keeps dark fill ink instead of overriding with Ink::Text.
        canvas.inked(Ink::Fill, |canvas| {
            canvas.stamp(1, 0, 1, &[255], 0xff29_2f3a);
        });
        assert_eq!(
            canvas.pixel(0, 0),
            appearance::presented_argb(0xff29_2f3a, Ink::Text)
        );
        assert_eq!(
            canvas.pixel(1, 0),
            appearance::presented_argb(0xff29_2f3a, Ink::Fill)
        );
        assert_ne!(canvas.pixel(0, 0), canvas.pixel(1, 0));
    }
}

//! Indexed outline rasterization without eager glyph expansion. Painters own
//! their caches; this function returns one bounded mask and stores nothing.
use super::FontFace;
use ab_glyph_rasterizer::{point, Point, Rasterizer};
use skrifa::{
    instance::{LocationRef, Size},
    outline::{DrawSettings, OutlinePen},
    GlyphId, MetadataProvider,
};

pub const MAX_RASTER_SIZE: f32 = 2048.0;
pub const MAX_MASK_BYTES: usize = 1024 * 1024;
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GlyphMask {
    /// Coverage, one byte per pixel. For a colour glyph it is the image's
    /// alpha, so a painter that sets text in one colour draws its silhouette.
    pub mask: Vec<u8>,
    pub width: i32,
    pub height: i32,
    pub left: i32,
    pub top: i32,
    pub advance: f32,
    /// A colour glyph's own pixels, premultiplied RGBA over the same box as
    /// `mask`. Painters draw these as they are, whatever colour the text is.
    pub color: Option<Vec<u8>>,
}
/// A glyph's outline extents, y up, and its advance, all in font units.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Extents {
    pub x_min: f32,
    pub y_min: f32,
    pub x_max: f32,
    pub y_max: f32,
    pub advance: f32,
}
impl Extents {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.x_min >= self.x_max || self.y_min >= self.y_max
    }
}
/// Per-glyph scale (pixels/em x, y) and horizontal pen offset for rasterize_scaled.
/// Used by fixed-cell painters to narrow or shorten broad fallback glyphs so they fit their cells.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scale {
    pub x: f32,
    pub y: f32,
    pub offset: f32,
}
impl Scale {
    /// The whole pixels a glyph with `extents` covers at this scale, as
    /// `(left, top, right, bottom)` from the pen on the baseline, y down:
    /// exactly the box [`rasterize_scaled`] fills.
    #[must_use]
    pub fn pixel_box(&self, extents: &Extents, units_per_em: u16) -> (f32, f32, f32, f32) {
        let (across, up) = self.per_unit(units_per_em);
        (
            (extents.x_min * across + self.offset).floor(),
            (-extents.y_max * up).floor(),
            (extents.x_max * across + self.offset).ceil(),
            (-extents.y_min * up).ceil(),
        )
    }
    fn per_unit(&self, units_per_em: u16) -> (f32, f32) {
        let units = f32::from(units_per_em.max(1));
        (self.x / units, self.y / units)
    }
}
struct Outline {
    raster: Rasterizer,
    /// Scale and horizontal offset from the drawn outline's coordinates to
    /// pixels, before the mask's own `left` and `top` are taken off.
    across: f32,
    up: f32,
    offset: f32,
    left: f32,
    top: f32,
    start: Point,
    current: Point,
}
impl Outline {
    fn point(&self, x: f32, y: f32) -> Point {
        point(
            x * self.across + self.offset - self.left,
            -(y * self.up) - self.top,
        )
    }
}
impl OutlinePen for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.start = self.point(x, y);
        self.current = self.start;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.point(x, y);
        self.raster.draw_line(self.current, p);
        self.current = p;
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let c = self.point(x1, y1);
        let p = self.point(x, y);
        self.raster.draw_quad(self.current, c, p);
        self.current = p;
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let c1 = self.point(x1, y1);
        let c2 = self.point(x2, y2);
        let p = self.point(x, y);
        self.raster.draw_cubic(self.current, c1, c2, p);
        self.current = p;
    }
    fn close(&mut self) {
        self.raster.draw_line(self.current, self.start);
        self.current = self.start;
    }
}
/// Font size is in device pixels. Reject nonfinite, nonpositive or masks over
/// the allocation budget, with no persistent derived state or partial mask.
pub fn rasterize(font: &FontFace<'_>, glyph: u16, size: f32) -> Option<GlyphMask> {
    if !size.is_finite() || size <= 0.0 || size > MAX_RASTER_SIZE {
        return None;
    }
    let f = &font.face;
    let id = GlyphId::new(u32::from(glyph));
    let metrics = f.glyph_metrics(Size::new(size), LocationRef::default());
    let advance = metrics.advance_width(id).unwrap_or_default();
    if let Some(image) = super::color::rasterize_color(font, glyph, size) {
        return Some(GlyphMask {
            mask: image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .map(|pixel| pixel[3])
                .collect(),
            width: image.width,
            height: image.height,
            left: image.left,
            top: image.top,
            advance,
            color: Some(image.rgba),
        });
    }
    let Some(bounds) = metrics.bounds(id) else {
        return Some(GlyphMask {
            advance,
            ..GlyphMask::default()
        });
    };
    let left = (bounds.x_min).floor();
    let top = (-bounds.y_max).floor();
    let width = (bounds.x_max).ceil() - left;
    let height = (-bounds.y_min).ceil() - top;
    if !width.is_finite()
        || !height.is_finite()
        || width < 0.0
        || height < 0.0
        || width > 2048.0
        || height > 2048.0
    {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    let count = w.checked_mul(h)?;
    if count > MAX_MASK_BYTES {
        return None;
    }
    if count == 0 {
        return Some(GlyphMask {
            advance,
            ..GlyphMask::default()
        });
    }
    let mask = coverage(
        font,
        id,
        Size::new(size),
        Outline {
            raster: Rasterizer::new(w, h),
            across: 1.0,
            up: 1.0,
            offset: 0.0,
            left,
            top,
            start: point(0.0, 0.0),
            current: point(0.0, 0.0),
        },
        count,
    )?;
    Some(GlyphMask {
        mask,
        width: w as i32,
        height: h as i32,
        left: left as i32,
        top: top as i32,
        advance,
        color: None,
    })
}

fn coverage(
    font: &FontFace<'_>,
    id: GlyphId,
    size: Size,
    mut outline: Outline,
    count: usize,
) -> Option<Vec<u8>> {
    font.face
        .outline_glyphs()
        .get(id)?
        .draw(
            DrawSettings::unhinted(size, LocationRef::default()),
            &mut outline,
        )
        .ok()?;
    let mut mask = vec![0; count];
    outline
        .raster
        .for_each_pixel(|i, a| mask[i] = (a * 255.0).round().clamp(0.0, 255.0) as u8);
    Some(mask)
}

/// Single-glyph font-unit extents and advance read without touching other glyphs, for fixed-cell
/// Scale calculation.
/// Empty extents mean no ink; None means a malformed face could not express the glyph.
pub fn extents(font: &FontFace<'_>, glyph: u16) -> Option<Extents> {
    let id = GlyphId::new(u32::from(glyph));
    let metrics = font
        .face
        .glyph_metrics(Size::unscaled(), LocationRef::default());
    let advance = metrics.advance_width(id).unwrap_or_default();
    let bounds = metrics.bounds(id).unwrap_or_default();
    let extents = Extents {
        x_min: bounds.x_min,
        y_min: bounds.y_min,
        x_max: bounds.x_max,
        y_max: bounds.y_max,
        advance,
    };
    [
        extents.x_min,
        extents.y_min,
        extents.x_max,
        extents.y_max,
        extents.advance,
    ]
    .iter()
    .all(|value| value.is_finite())
    .then_some(extents)
}

/// Rasterize outline with rasterize's coverage/budget and Scale::pixel_box bounds (advance scaled
/// horizontally).
/// Outlines only: colour glyphs keep their proportions and must use rasterize.
pub fn rasterize_scaled(font: &FontFace<'_>, glyph: u16, scale: Scale) -> Option<GlyphMask> {
    let valid = |size: f32| size.is_finite() && size > 0.0 && size <= MAX_RASTER_SIZE;
    if !valid(scale.x) || !valid(scale.y) || !scale.offset.is_finite() {
        return None;
    }
    let extents = extents(font, glyph)?;
    let (across, up) = scale.per_unit(font.units_per_em());
    let advance = extents.advance * across;
    if extents.is_empty() {
        return Some(GlyphMask {
            advance,
            ..GlyphMask::default()
        });
    }
    let (left, top, right, bottom) = scale.pixel_box(&extents, font.units_per_em());
    let (width, height) = (right - left, bottom - top);
    if !width.is_finite()
        || !height.is_finite()
        || !left.is_finite()
        || !top.is_finite()
        || width < 0.0
        || height < 0.0
        || width > 2048.0
        || height > 2048.0
        || left.abs() > MAX_RASTER_SIZE * 2.0
        || top.abs() > MAX_RASTER_SIZE * 2.0
    {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    let count = w.checked_mul(h)?;
    if count > MAX_MASK_BYTES {
        return None;
    }
    if count == 0 {
        return Some(GlyphMask {
            advance,
            ..GlyphMask::default()
        });
    }
    let mask = coverage(
        font,
        GlyphId::new(u32::from(glyph)),
        Size::unscaled(),
        Outline {
            raster: Rasterizer::new(w, h),
            across,
            up,
            offset: scale.offset,
            left,
            top,
            start: point(0.0, 0.0),
            current: point(0.0, 0.0),
        },
        count,
    )?;
    Some(GlyphMask {
        mask,
        width: w as i32,
        height: h as i32,
        left: left as i32,
        top: top as i32,
        advance,
        color: None,
    })
}

//! Strictly Background-only decorative text validation, deterministic font
//! metrics, TrueType outline rasterization, and `NodeKind::GlyphRun` shaping
//! for sandboxed world modules.
//!
//! Reads SFNT (`head`, `hhea`, `maxp`, `loca`, `glyf`, `hmtx`, `cmap`) tables
//! once from SeedDesk's compiled-in interface font
//! (`seeddesk_appearance::InterfaceFont::Sans`) with zero filesystem I/O and
//! zero new crate dependencies, and rasterizes outlines via `vello_cpu` into
//! straight-alpha white glyph masks for [`TextureAtlas`]. Emitted nodes never
//! carry `ShownLine`, `ShownTextMeta`, or `ControlAnchorNode`, and are
//! structurally restricted to `DecorationLayer::Background`.

use std::sync::OnceLock;

use seeddesk_scene::{ColorRgba, NodeId, NodeKind, PositionedGlyph, RectF, SceneNode};
use vello_cpu::kurbo::{Affine, BezPath, Point, Shape};
use vello_cpu::peniko::{Color, Fill};

use crate::atlas::{GlyphEntry, GlyphKey, TextureAtlas};
use crate::sandbox::host_api::{DecorationLayer, EmittedDecoration};

/// Maximum UTF-8 byte length accepted by `host_measure_background_text`.
pub const MAX_TEXT_MEASURE_BYTES: usize = 512;

/// Maximum UTF-8 byte length accepted by one `host_emit_background_text` call.
pub const MAX_SANDBOX_TEXT_LINE_BYTES: usize = 512;

/// Maximum decorative background text nodes a world module may emit per frame.
pub const MAX_SANDBOX_BG_TEXT_NODES_PER_FRAME: usize = 256;

/// Maximum total Unicode scalar characters emitted across all decorative
/// background text nodes in a single frame.
pub const MAX_SANDBOX_BG_TEXT_CHARS_PER_FRAME: usize = 4096;

/// Minimum clamped logical font size in pixels for decorative background text.
pub const MIN_SANDBOX_TEXT_FONT_PX: f32 = 6.0;

/// Maximum clamped logical font size in pixels for decorative background text.
pub const MAX_SANDBOX_TEXT_FONT_PX: f32 = 144.0;

/// Maximum new decorative background glyph rasterizations performed into
/// [`TextureAtlas`] in a single frame across all render tiers.
pub const MAX_NEW_BG_GLYPHS_PER_FRAME: usize = 256;

/// Cap on SFNT `cmap` format-12 groups accepted when indexing a font table.
const MAX_CMAP_GROUPS: usize = 65_536;

/// Cap on contours and points per glyph when decoding TrueType outlines.
const MAX_GLYPH_CONTOURS: usize = 256;
const MAX_GLYPH_POINTS: usize = 4096;
const MAX_COMPOSITE_DEPTH: usize = 8;
const MAX_RASTER_GLYPH_DIM: i32 = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextDecorError {
    InvalidInput,
}

/// Measured dimensions of one decorative text line in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeasuredBackgroundText {
    pub width: f32,
    pub height: f32,
    pub ascent: f32,
    pub font_px: f32,
}

/// Shaped decorative text ready to become a Background `NodeKind::GlyphRun`.
#[derive(Clone, Debug, PartialEq)]
pub struct ShapedBackgroundText {
    pub font_id: u32,
    pub metrics: MeasuredBackgroundText,
    pub glyphs: Vec<PositionedGlyph>,
}

/// Straight-alpha RGBA8 white glyph mask rasterized for [`TextureAtlas`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RasterizedBackgroundGlyph {
    pub width: u32,
    pub height: u32,
    pub bearing_x: i32,
    pub bearing_y: i32,
    pub rgba: Vec<u8>,
}

impl RasterizedBackgroundGlyph {
    fn empty() -> Self {
        Self {
            width: 1,
            height: 1,
            bearing_x: 0,
            bearing_y: 0,
            rgba: vec![0u8; 4],
        }
    }
}

/// Deterministic `font_id` assigned to SeedDesk's compiled-in background
/// decorative text face (high bit set so it stays disjoint from small IDs).
#[must_use]
pub fn default_background_font_id() -> u32 {
    default_font_metrics().font_id
}

/// Unpacks a `0xRRGGBBAA` 32-bit colour into straight-alpha normalized channels.
#[must_use]
pub fn unpack_rgba_u32(rgba: u32) -> ColorRgba {
    ColorRgba([
        ((rgba >> 24) & 0xFF) as f32 / 255.0,
        ((rgba >> 16) & 0xFF) as f32 / 255.0,
        ((rgba >> 8) & 0xFF) as f32 / 255.0,
        (rgba & 0xFF) as f32 / 255.0,
    ])
}

/// Returns `true` for control characters, bidi-override/isolate/mark controls,
/// zero-width/invisible/filler/variation/tag characters, line/paragraph
/// separators, and BOM characters forbidden in decorative text.
#[must_use]
pub fn is_disallowed_decorative_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'..='\u{1160}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

/// Validates UTF-8 bytes for decorative background text measurement or emission.
pub fn validate_decorative_text(
    bytes: &[u8],
    max_bytes: usize,
    allow_empty: bool,
) -> Result<&str, TextDecorError> {
    if bytes.len() > max_bytes || (!allow_empty && bytes.is_empty()) {
        return Err(TextDecorError::InvalidInput);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| TextDecorError::InvalidInput)?;
    if text.chars().any(is_disallowed_decorative_char) {
        return Err(TextDecorError::InvalidInput);
    }
    Ok(text)
}

/// Validates and clamps a decorative text font size in logical pixels.
pub fn clamp_font_px(font_px: f32) -> Result<f32, TextDecorError> {
    if !font_px.is_finite() || font_px <= 0.0 {
        return Err(TextDecorError::InvalidInput);
    }
    Ok(font_px.clamp(MIN_SANDBOX_TEXT_FONT_PX, MAX_SANDBOX_TEXT_FONT_PX))
}

/// Deterministically measures one validated decorative text line.
pub fn measure_background_text(
    text: &str,
    font_px: f32,
) -> Result<MeasuredBackgroundText, TextDecorError> {
    let font_px = clamp_font_px(font_px)?;
    let metrics = default_font_metrics();
    Ok(metrics.measure(text, font_px))
}

#[cfg(test)]
static SHAPE_CALL_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn shape_call_count() -> u64 {
    SHAPE_CALL_COUNT.load(std::sync::atomic::Ordering::SeqCst)
}

/// Deterministically shapes one validated non-empty decorative text line into
/// positioned glyphs matching [`measure_background_text`].
pub fn shape_background_text(
    text: &str,
    font_px: f32,
) -> Result<ShapedBackgroundText, TextDecorError> {
    if text.is_empty() {
        return Err(TextDecorError::InvalidInput);
    }
    let font_px = clamp_font_px(font_px)?;
    #[cfg(test)]
    SHAPE_CALL_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let metrics = default_font_metrics();
    Ok(metrics.shape(text, font_px))
}

/// Builds a strictly decorative Background [`SceneNode`] (`NodeKind::GlyphRun`)
/// with no `ShownLine`, no `ShownTextMeta`, and no `ControlAnchorNode`.
#[must_use]
pub fn build_background_glyph_run_node(
    id: NodeId,
    x: f32,
    y: f32,
    color: ColorRgba,
    shaped: ShapedBackgroundText,
) -> SceneNode {
    let bounds = RectF::new(x, y, shaped.metrics.width, shaped.metrics.height);
    let origin = [x, y + shaped.metrics.ascent];
    SceneNode::new(
        id,
        NodeKind::GlyphRun {
            bounds,
            origin,
            color,
            font_id: shaped.font_id,
            font_size_px: shaped.metrics.font_px,
            glyphs: shaped.glyphs,
            shown_line: None,
        },
    )
}

/// Rasterizes one glyph of the built-in background text face at `font_size_px`
/// and `scale_percent` into a straight-alpha white RGBA8 mask.
#[must_use]
pub fn rasterize_background_glyph(
    glyph_id: u32,
    font_size_px: f32,
    scale_percent: u16,
) -> Option<RasterizedBackgroundGlyph> {
    let clamped = clamp_font_px(font_size_px).ok()?;
    let scale = f32::from(scale_percent.max(1)) / 100.0;
    let device_px = clamped * scale;
    if !device_px.is_finite() || device_px <= 0.0 {
        return None;
    }
    default_font_metrics().rasterize_glyph(glyph_id, device_px)
}

/// Ensures `key` (when it belongs to [`default_background_font_id`]) is
/// rasterized and cached in `atlas` under `subpixel_bin == 0`, returning its
/// [`GlyphEntry`] so all render tiers can sample it with zero missing glyphs.
pub fn ensure_background_glyph_in_atlas(
    atlas: &mut TextureAtlas,
    key: GlyphKey,
) -> Option<GlyphEntry> {
    if key.font_id != default_background_font_id() {
        return None;
    }
    let base_key = GlyphKey {
        subpixel_bin: 0,
        ..key
    };
    if let Some(existing) = atlas.get_glyph(base_key) {
        return Some(existing);
    }
    let font_size_px = f32::from(base_key.size_tenths) / 10.0;
    let rasterized =
        rasterize_background_glyph(base_key.glyph_id, font_size_px, base_key.scale_percent)?;
    atlas
        .insert_glyph_with_bearing(
            base_key,
            rasterized.width,
            rasterized.height,
            rasterized.bearing_x,
            rasterized.bearing_y,
            &rasterized.rgba,
        )
        .ok()?;
    atlas.get_glyph(base_key)
}

/// Pre-rasterizes all missing glyphs for Background decorative `GlyphRun`
/// decorations into `atlas` at `scale_percent`, returning how many new glyphs
/// were inserted.
pub fn rasterize_background_text_glyphs(
    atlas: &mut TextureAtlas,
    decorations: &[EmittedDecoration],
    scale_percent: u16,
) -> usize {
    let bg_font_id = default_background_font_id();
    let mut inserted = 0usize;
    for dec in decorations {
        if dec.layer != DecorationLayer::Background {
            continue;
        }
        let NodeKind::GlyphRun {
            font_id,
            font_size_px,
            glyphs,
            ..
        } = &dec.node.kind
        else {
            continue;
        };
        if *font_id != bg_font_id {
            continue;
        }
        for glyph in glyphs {
            let key =
                GlyphKey::at_scale(*font_id, glyph.glyph_id, *font_size_px, 0.0, scale_percent);
            if atlas.get_glyph(key).is_none()
                && ensure_background_glyph_in_atlas(atlas, key).is_some()
            {
                inserted += 1;
            }
        }
    }
    inserted
}

/// Pre-rasterizes missing glyphs for [`default_background_font_id`]
/// `NodeKind::GlyphRun` nodes in `evaluated` into `atlas` at `scale_percent`,
/// bounded to [`MAX_NEW_BG_GLYPHS_PER_FRAME`] cache misses per frame.
///
/// Every render tier calls this before vector caching and GPU `sync_atlas`
/// (and before drawing on Tier 0) so decorative background text paints on
/// frame 1 at crisp output scale without mutating the atlas after GPU sync.
pub fn rasterize_evaluated_background_glyphs(
    evaluated: &seeddesk_scene::EvaluatedScene,
    atlas: &mut TextureAtlas,
    scale_percent: u16,
) -> usize {
    atlas.set_background_glyphs_deferred(false);
    let bg_font_id = default_background_font_id();
    let mut inserted = 0usize;
    let mut attempts = 0usize;
    for node in &evaluated.nodes {
        let NodeKind::GlyphRun {
            font_id,
            font_size_px,
            glyphs,
            ..
        } = &node.kind
        else {
            continue;
        };
        if *font_id != bg_font_id {
            continue;
        }
        for glyph in glyphs {
            let key =
                GlyphKey::at_scale(*font_id, glyph.glyph_id, *font_size_px, 0.0, scale_percent);
            if atlas.get_glyph(key).is_none() {
                if attempts >= MAX_NEW_BG_GLYPHS_PER_FRAME {
                    atlas.set_background_glyphs_deferred(inserted > 0);
                    return inserted;
                }
                attempts += 1;
                if ensure_background_glyph_in_atlas(atlas, key).is_some() {
                    inserted += 1;
                }
            }
        }
    }
    inserted
}

#[cfg(test)]
pub(crate) fn default_font_is_sfnt() -> bool {
    default_font_metrics().is_sfnt()
}

fn default_font_metrics() -> &'static FontMetrics {
    static METRICS: OnceLock<FontMetrics> = OnceLock::new();
    METRICS.get_or_init(|| {
        let bytes = seeddesk_appearance::InterfaceFont::Sans.bytes();
        FontMetrics::from_sfnt(bytes).unwrap_or_else(FontMetrics::fallback)
    })
}

#[derive(Debug)]
struct FontMetrics {
    font_id: u32,
    units_per_em: u16,
    ascent: i16,
    descent: i16,
    line_gap: i16,
    advances: Vec<u16>,
    cmap: CmapIndex,
    outlines: Option<GlyfOutlines>,
}

#[derive(Debug)]
struct GlyfOutlines {
    /// Byte offsets into `glyf`, length `num_glyphs + 1`.
    loca: Vec<u32>,
    glyf: &'static [u8],
}

#[derive(Debug)]
enum CmapIndex {
    Format12(Vec<Cmap12Group>),
    Format4 {
        segments: Vec<Cmap4Segment>,
        /// Raw Format-4 subtable bytes, indexed strictly by validated offsets.
        subtable: Vec<u8>,
        id_range_offsets_start: usize,
    },
    Fallback,
}

#[derive(Clone, Copy, Debug)]
struct Cmap12Group {
    start_char: u32,
    end_char: u32,
    start_glyph: u32,
}

#[derive(Clone, Copy, Debug)]
struct Cmap4Segment {
    start_code: u16,
    end_code: u16,
    id_delta: i16,
    id_range_offset: u16,
}

impl FontMetrics {
    #[cfg(test)]
    fn is_sfnt(&self) -> bool {
        !matches!(self.cmap, CmapIndex::Fallback) && self.outlines.is_some()
    }

    fn fallback() -> Self {
        Self {
            font_id: 0x8000_5458,
            units_per_em: 2048,
            ascent: 1901,
            descent: -483,
            line_gap: 0,
            advances: Vec::new(),
            cmap: CmapIndex::Fallback,
            outlines: None,
        }
    }

    fn from_sfnt(bytes: &'static [u8]) -> Option<Self> {
        if bytes.len() < 12 {
            return None;
        }
        let version = read_u32(bytes, 0)?;
        if !matches!(version, 0x0001_0000 | 0x4F54_544F | 0x7472_7565) {
            return None;
        }
        let num_tables = usize::from(read_u16(bytes, 4)?);
        let dir_end = 12usize.checked_add(num_tables.checked_mul(16)?)?;
        if dir_end > bytes.len() {
            return None;
        }

        let mut head = None;
        let mut hhea = None;
        let mut maxp = None;
        let mut hmtx = None;
        let mut cmap = None;
        let mut loca = None;
        let mut glyf = None;

        for idx in 0..num_tables {
            let rec = 12 + idx * 16;
            let tag = &bytes[rec..rec + 4];
            let offset = read_u32(bytes, rec + 8)? as usize;
            let length = read_u32(bytes, rec + 12)? as usize;
            let end = offset.checked_add(length)?;
            if end > bytes.len() {
                continue;
            }
            let slice = &bytes[offset..end];
            match tag {
                b"head" => head = Some(slice),
                b"hhea" => hhea = Some(slice),
                b"maxp" => maxp = Some(slice),
                b"hmtx" => hmtx = Some(slice),
                b"cmap" => cmap = Some(slice),
                b"loca" => loca = Some(slice),
                b"glyf" => glyf = Some(slice),
                _ => {}
            }
        }

        let head = head?;
        let hhea = hhea?;
        let hmtx = hmtx?;
        let cmap_table = cmap?;

        if head.len() < 54 || hhea.len() < 36 {
            return None;
        }
        let units_per_em = read_u16(head, 18)?;
        let index_to_loc_format = read_i16(head, 50)?;
        if units_per_em == 0 {
            return None;
        }
        let ascent = read_i16(hhea, 4)?;
        let descent = read_i16(hhea, 6)?;
        let line_gap = read_i16(hhea, 8)?;
        let num_hmetrics = usize::from(read_u16(hhea, 34)?);
        if ascent <= 0 || num_hmetrics == 0 || hmtx.len() < num_hmetrics.checked_mul(4)? {
            return None;
        }

        let mut advances = Vec::with_capacity(num_hmetrics);
        for idx in 0..num_hmetrics {
            advances.push(read_u16(hmtx, idx * 4)?);
        }

        let outlines = match (maxp, loca, glyf) {
            (Some(maxp_tbl), Some(loca_tbl), Some(glyf_tbl)) => {
                parse_glyf_outlines(maxp_tbl, loca_tbl, glyf_tbl, index_to_loc_format)
            }
            _ => None,
        };

        let cmap_index = parse_cmap(cmap_table)?;
        let font_id = 0x8000_0000 | (fnv1a_32(bytes) & 0x7FFF_FFFF);
        Some(Self {
            font_id,
            units_per_em,
            ascent,
            descent,
            line_gap,
            advances,
            cmap: cmap_index,
            outlines,
        })
    }

    fn line_metrics(&self, font_px: f32) -> (f32, f32, f32) {
        let scale = font_px / f32::from(self.units_per_em);
        let ascent = f32::from(self.ascent.max(1)) * scale;
        let raw_height = (i32::from(self.ascent) - i32::from(self.descent)
            + i32::from(self.line_gap))
        .max(i32::from(self.units_per_em));
        let line_height = raw_height as f32 * scale;
        (scale, ascent, line_height)
    }

    fn map_char(&self, ch: char) -> u32 {
        let cp = ch as u32;
        match &self.cmap {
            CmapIndex::Format12(groups) => {
                let idx = groups.partition_point(|g| g.end_char < cp);
                let Some(group) = groups.get(idx) else {
                    return 0;
                };
                if cp < group.start_char {
                    return 0;
                }
                group.start_glyph.saturating_add(cp - group.start_char)
            }
            CmapIndex::Format4 {
                segments,
                subtable,
                id_range_offsets_start,
            } => {
                let Ok(cp16) = u16::try_from(cp) else {
                    return 0;
                };
                let idx = segments.partition_point(|seg| seg.end_code < cp16);
                let Some(seg) = segments.get(idx) else {
                    return 0;
                };
                if cp16 < seg.start_code {
                    return 0;
                }
                if seg.id_range_offset == 0 {
                    return u32::from(cp16.wrapping_add_signed(seg.id_delta));
                }
                let entry_pos = *id_range_offsets_start + idx * 2;
                let char_offset = usize::from(cp16 - seg.start_code) * 2;
                let Some(glyph_pos) = entry_pos
                    .checked_add(usize::from(seg.id_range_offset))
                    .and_then(|base| base.checked_add(char_offset))
                else {
                    return 0;
                };
                let Some(raw) = read_u16(subtable, glyph_pos) else {
                    return 0;
                };
                if raw == 0 {
                    0
                } else {
                    u32::from(raw.wrapping_add_signed(seg.id_delta))
                }
            }
            CmapIndex::Fallback => cp,
        }
    }

    fn advance_units(&self, ch: char, glyph_id: u32) -> f32 {
        if matches!(self.cmap, CmapIndex::Fallback) || self.advances.is_empty() {
            return fallback_advance_units(ch, self.units_per_em);
        }
        let idx = (glyph_id as usize).min(self.advances.len() - 1);
        f32::from(self.advances[idx])
    }

    fn measure(&self, text: &str, font_px: f32) -> MeasuredBackgroundText {
        let (scale, ascent, height) = self.line_metrics(font_px);
        let mut width = 0.0f32;
        for ch in text.chars() {
            let glyph_id = self.map_char(ch);
            width += self.advance_units(ch, glyph_id) * scale;
        }
        MeasuredBackgroundText {
            width,
            height,
            ascent,
            font_px,
        }
    }

    fn shape(&self, text: &str, font_px: f32) -> ShapedBackgroundText {
        let (scale, ascent, height) = self.line_metrics(font_px);
        let mut glyphs = Vec::with_capacity(text.chars().count());
        let mut pen_x = 0.0f32;
        for ch in text.chars() {
            let glyph_id = self.map_char(ch);
            let advance = self.advance_units(ch, glyph_id) * scale;
            glyphs.push(PositionedGlyph {
                glyph_id,
                x: pen_x,
                y: 0.0,
                advance,
            });
            pen_x += advance;
        }
        ShapedBackgroundText {
            font_id: self.font_id,
            metrics: MeasuredBackgroundText {
                width: pen_x,
                height,
                ascent,
                font_px,
            },
            glyphs,
        }
    }

    fn rasterize_glyph(&self, glyph_id: u32, device_px: f32) -> Option<RasterizedBackgroundGlyph> {
        let outlines = self.outlines.as_ref()?;
        let gid = usize::try_from(glyph_id).ok()?;
        let &start = outlines.loca.get(gid)?;
        let &end = outlines.loca.get(gid + 1)?;
        if start == end {
            return Some(RasterizedBackgroundGlyph::empty());
        }
        let px_scale = f64::from(device_px) / f64::from(self.units_per_em);
        if !px_scale.is_finite() || px_scale <= 0.0 {
            return None;
        }
        // TrueType font space is Y-up; screen space is Y-down from baseline.
        let base_affine = Affine::new([px_scale, 0.0, 0.0, -px_scale, 0.0, 0.0]);
        let mut path = BezPath::new();
        outlines.append_glyph_path(gid, base_affine, 0, &mut path)?;
        let bbox = path.bounding_box();
        if !bbox.x0.is_finite()
            || !bbox.y0.is_finite()
            || !bbox.x1.is_finite()
            || !bbox.y1.is_finite()
            || bbox.width() <= 0.0
            || bbox.height() <= 0.0
        {
            return Some(RasterizedBackgroundGlyph::empty());
        }
        let x0 = bbox.x0.floor() as i32;
        let y0 = bbox.y0.floor() as i32;
        let x1 = bbox.x1.ceil() as i32;
        let y1 = bbox.y1.ceil() as i32;
        let width = (x1 - x0).clamp(1, MAX_RASTER_GLYPH_DIM) as u16;
        let height = (y1 - y0).clamp(1, MAX_RASTER_GLYPH_DIM) as u16;

        let mut context = vello_cpu::RenderContext::new(width, height);
        context.set_transform(Affine::translate((-f64::from(x0), -f64::from(y0))));
        context.set_fill_rule(Fill::NonZero);
        context.set_paint(Color::WHITE);
        context.fill_path(&path);
        context.flush();

        let mut pixmap = vello_cpu::Pixmap::new(width, height);
        context.render(&mut pixmap, &mut vello_cpu::Resources::new());
        let premul = bytemuck::cast_slice::<_, u8>(pixmap.data());
        let mut rgba = vec![0u8; premul.len()];
        for (dst, src) in rgba
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(premul.as_chunks::<4>().0.iter())
        {
            let alpha = src[3];
            if alpha > 0 {
                *dst = [255, 255, 255, alpha];
            }
        }
        Some(RasterizedBackgroundGlyph {
            width: u32::from(width),
            height: u32::from(height),
            bearing_x: x0,
            bearing_y: y0,
            rgba,
        })
    }
}

impl GlyfOutlines {
    fn append_glyph_path(
        &self,
        gid: usize,
        affine: Affine,
        depth: usize,
        path: &mut BezPath,
    ) -> Option<()> {
        if depth > MAX_COMPOSITE_DEPTH {
            return None;
        }
        let start = *self.loca.get(gid)? as usize;
        let end = *self.loca.get(gid + 1)? as usize;
        if start == end {
            return Some(());
        }
        if start > end || end > self.glyf.len() {
            return None;
        }
        let slice = &self.glyf[start..end];
        if slice.len() < 10 {
            return None;
        }
        let num_contours = read_i16(slice, 0)?;
        if num_contours == 0 {
            return Some(());
        }
        if num_contours > 0 {
            append_simple_glyph(slice, num_contours as usize, affine, path)
        } else {
            self.append_composite_glyph(slice, affine, depth, path)
        }
    }

    fn append_composite_glyph(
        &self,
        slice: &[u8],
        affine: Affine,
        depth: usize,
        path: &mut BezPath,
    ) -> Option<()> {
        const ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
        const ARGS_ARE_XY_VALUES: u16 = 0x0002;
        const WE_HAVE_A_SCALE: u16 = 0x0008;
        const MORE_COMPONENTS: u16 = 0x0020;
        const WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
        const WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;

        let mut cursor = 10usize;
        for _ in 0..64 {
            let flags = read_u16(slice, cursor)?;
            let component_gid = usize::from(read_u16(slice, cursor + 2)?);
            cursor += 4;

            let (arg1, arg2) = if (flags & ARG_1_AND_2_ARE_WORDS) != 0 {
                let a = i32::from(read_i16(slice, cursor)?);
                let b = i32::from(read_i16(slice, cursor + 2)?);
                cursor += 4;
                (a, b)
            } else {
                let a = i32::from(*slice.get(cursor)? as i8);
                let b = i32::from(*slice.get(cursor + 1)? as i8);
                cursor += 2;
                (a, b)
            };

            let (mut a, mut b, mut c, mut d) = (1.0f64, 0.0f64, 0.0f64, 1.0f64);
            if (flags & WE_HAVE_A_SCALE) != 0 {
                let s = f64::from(read_i16(slice, cursor)?) / 16384.0;
                cursor += 2;
                a = s;
                d = s;
            } else if (flags & WE_HAVE_AN_X_AND_Y_SCALE) != 0 {
                a = f64::from(read_i16(slice, cursor)?) / 16384.0;
                d = f64::from(read_i16(slice, cursor + 2)?) / 16384.0;
                cursor += 4;
            } else if (flags & WE_HAVE_A_TWO_BY_TWO) != 0 {
                a = f64::from(read_i16(slice, cursor)?) / 16384.0;
                b = f64::from(read_i16(slice, cursor + 2)?) / 16384.0;
                c = f64::from(read_i16(slice, cursor + 4)?) / 16384.0;
                d = f64::from(read_i16(slice, cursor + 6)?) / 16384.0;
                cursor += 8;
            }

            let (dx, dy) = if (flags & ARGS_ARE_XY_VALUES) != 0 {
                (f64::from(arg1), f64::from(arg2))
            } else {
                (0.0, 0.0)
            };
            let child_affine = affine * Affine::new([a, b, c, d, dx, dy]);
            self.append_glyph_path(component_gid, child_affine, depth + 1, path)?;

            if (flags & MORE_COMPONENTS) == 0 {
                break;
            }
        }
        Some(())
    }
}

fn append_simple_glyph(
    slice: &[u8],
    num_contours: usize,
    affine: Affine,
    path: &mut BezPath,
) -> Option<()> {
    if num_contours > MAX_GLYPH_CONTOURS {
        return None;
    }
    let mut end_pts = Vec::with_capacity(num_contours);
    let mut prev_end = None;
    for idx in 0..num_contours {
        let ep = read_u16(slice, 10 + idx * 2)?;
        if let Some(prev) = prev_end {
            if ep <= prev {
                return None;
            }
        }
        prev_end = Some(ep);
        end_pts.push(ep);
    }
    let num_points = usize::from(*end_pts.last()?) + 1;
    if num_points > MAX_GLYPH_POINTS {
        return None;
    }

    let mut cursor = 10 + num_contours * 2;
    let instr_len = usize::from(read_u16(slice, cursor)?);
    cursor = cursor.checked_add(2)?.checked_add(instr_len)?;
    if cursor > slice.len() {
        return None;
    }

    let mut flags = Vec::with_capacity(num_points);
    while flags.len() < num_points {
        let flag = *slice.get(cursor)?;
        cursor += 1;
        flags.push(flag);
        if (flag & 0x08) != 0 {
            let repeat = usize::from(*slice.get(cursor)?);
            cursor += 1;
            if flags.len().checked_add(repeat)? > num_points {
                return None;
            }
            flags.resize(flags.len() + repeat, flag);
        }
    }

    let mut xs = Vec::with_capacity(num_points);
    let mut x = 0i32;
    for &flag in &flags {
        let short = (flag & 0x02) != 0;
        let same_or_pos = (flag & 0x10) != 0;
        let dx = if short {
            let v = i32::from(*slice.get(cursor)?);
            cursor += 1;
            if same_or_pos {
                v
            } else {
                -v
            }
        } else if same_or_pos {
            0
        } else {
            let v = i32::from(read_i16(slice, cursor)?);
            cursor += 2;
            v
        };
        x = x.checked_add(dx)?;
        xs.push(x);
    }

    let mut ys = Vec::with_capacity(num_points);
    let mut y = 0i32;
    for &flag in &flags {
        let short = (flag & 0x04) != 0;
        let same_or_pos = (flag & 0x20) != 0;
        let dy = if short {
            let v = i32::from(*slice.get(cursor)?);
            cursor += 1;
            if same_or_pos {
                v
            } else {
                -v
            }
        } else if same_or_pos {
            0
        } else {
            let v = i32::from(read_i16(slice, cursor)?);
            cursor += 2;
            v
        };
        y = y.checked_add(dy)?;
        ys.push(y);
    }

    let mut contour_start = 0usize;
    for &end_pt in &end_pts {
        let contour_end = usize::from(end_pt);
        if contour_end < contour_start || contour_end >= num_points {
            return None;
        }
        let len = contour_end - contour_start + 1;
        if len >= 2 {
            let pt = |i: usize| -> (Point, bool) {
                let idx = contour_start + (i % len);
                let raw = Point::new(f64::from(xs[idx]), f64::from(ys[idx]));
                (affine * raw, (flags[idx] & 0x01) != 0)
            };
            let (first_pt, first_on) = pt(0);
            let (last_pt, last_on) = pt(len - 1);
            let (start_pt, start_idx) = if first_on {
                (first_pt, 1usize)
            } else if last_on {
                (last_pt, 0usize)
            } else {
                (midpoint(last_pt, first_pt), 0usize)
            };
            path.move_to(start_pt);
            let mut pending_off: Option<Point> = None;
            for i in start_idx..len {
                let (p, on) = pt(i);
                match (pending_off, on) {
                    (None, true) => path.line_to(p),
                    (None, false) => pending_off = Some(p),
                    (Some(ctrl), true) => {
                        path.quad_to(ctrl, p);
                        pending_off = None;
                    }
                    (Some(ctrl), false) => {
                        path.quad_to(ctrl, midpoint(ctrl, p));
                        pending_off = Some(p);
                    }
                }
            }
            if let Some(ctrl) = pending_off {
                path.quad_to(ctrl, start_pt);
            }
            path.close_path();
        }
        contour_start = contour_end + 1;
    }
    Some(())
}

fn midpoint(a: Point, b: Point) -> Point {
    Point::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5)
}

fn parse_glyf_outlines(
    maxp: &[u8],
    loca_tbl: &[u8],
    glyf_tbl: &'static [u8],
    index_to_loc_format: i16,
) -> Option<GlyfOutlines> {
    if maxp.len() < 6 {
        return None;
    }
    let num_glyphs = usize::from(read_u16(maxp, 4)?);
    if num_glyphs == 0 {
        return None;
    }
    let entries = num_glyphs + 1;
    let mut loca = Vec::with_capacity(entries);
    match index_to_loc_format {
        0 => {
            if loca_tbl.len() < entries.checked_mul(2)? {
                return None;
            }
            for idx in 0..entries {
                loca.push(u32::from(read_u16(loca_tbl, idx * 2)?) * 2);
            }
        }
        1 => {
            if loca_tbl.len() < entries.checked_mul(4)? {
                return None;
            }
            for idx in 0..entries {
                loca.push(read_u32(loca_tbl, idx * 4)?);
            }
        }
        _ => return None,
    }
    Some(GlyfOutlines {
        loca,
        glyf: glyf_tbl,
    })
}

fn parse_cmap(cmap: &[u8]) -> Option<CmapIndex> {
    if cmap.len() < 4 {
        return None;
    }
    let num_subtables = usize::from(read_u16(cmap, 2)?);
    let header_end = 4usize.checked_add(num_subtables.checked_mul(8)?)?;
    if header_end > cmap.len() {
        return None;
    }

    let mut best_format12 = None;
    let mut best_format4 = None;

    for idx in 0..num_subtables {
        let rec = 4 + idx * 8;
        let platform_id = read_u16(cmap, rec)?;
        let encoding_id = read_u16(cmap, rec + 2)?;
        let offset = read_u32(cmap, rec + 4)? as usize;
        if offset + 2 > cmap.len() {
            continue;
        }
        let format = read_u16(cmap, offset)?;
        match format {
            12 if (platform_id == 0 && matches!(encoding_id, 4 | 6))
                || (platform_id == 3 && encoding_id == 10) =>
            {
                best_format12.get_or_insert(offset);
            }
            4 if platform_id == 0 || (platform_id == 3 && encoding_id == 1) => {
                best_format4.get_or_insert(offset);
            }
            _ => {}
        }
    }

    if let Some(offset) = best_format12 {
        if let Some(parsed) = parse_cmap_format12(&cmap[offset..]) {
            return Some(parsed);
        }
    }
    if let Some(offset) = best_format4 {
        if let Some(parsed) = parse_cmap_format4(&cmap[offset..]) {
            return Some(parsed);
        }
    }
    None
}

fn parse_cmap_format12(sub: &[u8]) -> Option<CmapIndex> {
    if sub.len() < 16 {
        return None;
    }
    let length = read_u32(sub, 4)? as usize;
    let num_groups = read_u32(sub, 12)? as usize;
    if length > sub.len() || num_groups > MAX_CMAP_GROUPS {
        return None;
    }
    let needed = 16usize.checked_add(num_groups.checked_mul(12)?)?;
    if needed > length {
        return None;
    }
    let mut groups = Vec::with_capacity(num_groups);
    for idx in 0..num_groups {
        let base = 16 + idx * 12;
        let start_char = read_u32(sub, base)?;
        let end_char = read_u32(sub, base + 4)?;
        let start_glyph = read_u32(sub, base + 8)?;
        if start_char <= end_char {
            groups.push(Cmap12Group {
                start_char,
                end_char,
                start_glyph,
            });
        }
    }
    groups.sort_unstable_by_key(|g| g.end_char);
    Some(CmapIndex::Format12(groups))
}

fn parse_cmap_format4(sub: &[u8]) -> Option<CmapIndex> {
    if sub.len() < 14 {
        return None;
    }
    let length = usize::from(read_u16(sub, 2)?);
    if length > sub.len() || length < 16 {
        return None;
    }
    let seg_count_x2 = usize::from(read_u16(sub, 6)?);
    if seg_count_x2 == 0 || seg_count_x2 % 2 != 0 {
        return None;
    }
    let seg_count = seg_count_x2 / 2;
    let end_codes_start = 14usize;
    let start_codes_start = end_codes_start + seg_count_x2 + 2;
    let id_deltas_start = start_codes_start + seg_count_x2;
    let id_range_offsets_start = id_deltas_start + seg_count_x2;
    let tables_end = id_range_offsets_start.checked_add(seg_count_x2)?;
    if tables_end > length {
        return None;
    }

    let mut segments = Vec::with_capacity(seg_count);
    for idx in 0..seg_count {
        let off = idx * 2;
        let end_code = read_u16(sub, end_codes_start + off)?;
        let start_code = read_u16(sub, start_codes_start + off)?;
        let id_delta = read_i16(sub, id_deltas_start + off)?;
        let id_range_offset = read_u16(sub, id_range_offsets_start + off)?;
        segments.push(Cmap4Segment {
            start_code,
            end_code,
            id_delta,
            id_range_offset,
        });
    }
    Some(CmapIndex::Format4 {
        segments,
        subtable: sub[..length].to_vec(),
        id_range_offsets_start,
    })
}

fn fallback_advance_units(ch: char, units_per_em: u16) -> f32 {
    let ratio = match ch {
        ' ' => 0.32,
        'i' | 'l' | 'I' | '.' | ',' | ':' | ';' | '!' | '\'' | '|' => 0.28,
        'f' | 'j' | 'r' | 't' | '(' | ')' | '[' | ']' | '-' => 0.38,
        'm' | 'w' | 'M' | 'W' => 0.86,
        'A'..='Z' => 0.68,
        _ if !ch.is_ascii() => 0.72,
        _ => 0.56,
    };
    f32::from(units_per_em) * ratio
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_i16(bytes: &[u8], offset: usize) -> Option<i16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(i16::from_be_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &byte in bytes {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

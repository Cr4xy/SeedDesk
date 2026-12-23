//! Compiled-in terminal faces (no runtime data dir): DejaVu Sans Mono (or theme monospace face,
//! unless DejaVu Bold is chosen) sets fixed grid cells; Unifont/Upper and JetBrainsMono Nerd Font
//! supply Unicode/PUA fallbacks.
//! Only upright fallback cuts are bundled (saving ~1/3 MB per italic); italic is sheared and
//! fallback/theme bold is synthetically emboldened, shared with window chrome.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use seeddesk_app_drawing::text::{self, monospace_face, Text};
use seeddesk_ui::appearance::theme::{Face as ThemeFace, FaceRole};
use seeddesk_ui::appearance::MonospaceFont;
use seeddesk_ui::text_layout::{color, fonts, raster, FaceId, FontFace};

use crate::grid::character_width;
use seeddesk_app_drawing::canvas::Canvas;

/// Cap marks drawn per cell because all marks stack at the same origin; avoids hundreds of
/// redundant glyph draws per frame from runaway programs.
const MAX_DRAWN_MARKS: usize = 16;

/// Only font tables are parsed at load; individual glyph outlines are decoded lazily on first draw
/// so bundled faces cost only static bytes beforehand.
const UNICODE_BMP: &[u8] = include_bytes!("../third-party/unifont.otf");
const UNICODE_UPPER: &[u8] = include_bytes!("../third-party/unifont_upper.otf");
const TERMINAL_SYMBOLS: &[u8] =
    include_bytes!("../third-party/JetBrainsMonoNerdFontMono-Regular.ttf");

/// Drawn instead of a character the face has no glyph for, so unknown text is
/// visible as unknown rather than as a hole.
const REPLACEMENT: char = '\u{fffd}';

/// Shear slope (tan ~11 deg) matching DejaVu's own oblique cut so synthetic italic matches the
/// family.
const SLANT: f32 = 0.194;

/// Warm history in addition to the latest frame's visible glyphs. Both limits
/// matter: blank masks still have keys, and a large mask can outweigh many
/// ordinary cells. Font outlines themselves are the fixed baseline.
const RECENT_GLYPHS: usize = 2048;
const RECENT_COVERAGE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Weight {
    Regular,
    Bold,
}

/// How one glyph is asked for: at which size, out of which face, and leaning
/// or not. One value rather than three arguments, because every drawing call
/// carries all three and a cell's face is decided once for the whole cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Face {
    pub size: i32,
    pub weight: Weight,
    pub italic: bool,
}

impl Face {
    #[cfg(test)]
    #[must_use]
    pub const fn plain(size: i32) -> Self {
        Self {
            size,
            weight: Weight::Regular,
            italic: false,
        }
    }
}

/// Where a glyph's coverage stands relative to the pen on the baseline.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Metrics {
    pub xmin: i32,
    /// How far above the baseline the coverage's bottom row stands, which for
    /// a descender is a negative number.
    pub ymin: i32,
    pub width: usize,
    pub height: usize,
    pub advance_width: f32,
}

#[derive(Default)]
pub struct Glyph {
    pub metrics: Metrics,
    /// Coverage, one byte per pixel, `metrics.width` across.
    pub coverage: Vec<u8>,
    /// Premultiplied RGBA colour pixels for COLR emoji glyphs, `metrics.width * metrics.height * 4`
    /// bytes. Drawn via [`Canvas::stamp_color`] without tinting or synthetic bold/italic.
    pub color: Option<Vec<u8>>,
}

impl Glyph {
    fn allocated_bytes(&self) -> usize {
        self.coverage
            .capacity()
            .saturating_add(self.color.as_ref().map_or(0, Vec::capacity))
    }
}

/// The measurements one cell of the grid is laid out with, all whole pixels
/// so a column never lands between two of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellMetrics {
    pub advance: i32,
    /// Distance from the top of a cell down to the baseline.
    pub ascent: i32,
    pub height: i32,
    /// How far below the baseline an underline is drawn, and how thick it and
    /// the strikethrough are.
    pub underline: i32,
    pub thickness: i32,
}

/// The face the grid is set in, as the person or the theme chooses it for
/// code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Code {
    /// DejaVu Sans Mono, SeedTerm's own, in both its cuts; every cell in the
    /// bold one when the person chose that.
    Dejavu {
        bold: bool,
    },
    Theme(ThemeFace),
    /// A verified bundled monospace font from the active theme's bundle.
    Bundled(FaceId),
}

impl Code {
    fn chosen() -> Self {
        if let Some(id) =
            seeddesk_ui::appearance::theme::current_bundle_face_id(FaceRole::Monospace)
        {
            return Self::Bundled(id);
        }
        match seeddesk_ui::appearance::face(FaceRole::Monospace) {
            ThemeFace::DejavuSansMonoBold => Self::Dejavu { bold: true },
            ThemeFace::Original | ThemeFace::DejavuSansMono => Self::Dejavu { bold: false },
            face if monospace_face(face).is_some() => Self::Theme(face),
            _ => Self::Dejavu { bold: false },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    code: Code,
    face: Face,
    character: char,
}

struct CachedGlyph {
    glyph: Glyph,
    /// The latest paint that demanded this normalized key.
    demand: u64,
    /// Only the most recent demanding tab owns cache warmth. Hidden tabs do
    /// not pin historic masks; sharing a glyph transfers warmth to its user.
    owner: Option<u64>,
}

/// Which face draws a character. Every face is outlined only for a character
/// that actually reaches the screen; the fallbacks are fitted into the cells
/// the grid gives that character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GlyphSource {
    Primary,
    /// DejaVu Sans Mono, behind a theme's face that lacks the character.
    Own,
    /// Bundled Noto Color Emoji COLRv1 face for full-colour emoji scalars.
    Emoji,
    Fallback(usize),
}

pub struct Fonts {
    /// DejaVu Sans Mono Regular; shared with window chrome for consistent fallback cell measurement
    /// and used behind theme faces for missing characters.
    regular: &'static FontFace<'static>,
    bold: &'static FontFace<'static>,
    fallbacks: Unicode,
    glyphs: HashMap<GlyphKey, CachedGlyph>,
    coverage_bytes: usize,
    demand: u64,
    paint_owner: Option<u64>,
    typography: Option<(Code, i32)>,
    cells: HashMap<(Code, i32), CellMetrics>,
}

/// The broad Unicode faces, in the order a character is looked for in them.
#[derive(Clone)]
struct Unicode {
    faces: [FontFace<'static>; 3],
}

/// One compiled-in face, its tables parsed and none of its outlines.
fn parsed(bytes: &'static [u8], name: &str) -> Result<FontFace<'static>, String> {
    FontFace::from_bytes(fonts::identity(bytes, 0), bytes, 0)
        .ok_or_else(|| format!("SeedTerm's {name} face is invalid"))
}

impl Unicode {
    fn load() -> Result<Self, String> {
        Ok(Self {
            // Prefer the vector Nerd Font face before bitmap-traced Unifont so
            // shared BMP symbols (e.g. Braille spinners, IEC power icons) stay
            // crisp at every size and DPI.
            faces: [
                parsed(TERMINAL_SYMBOLS, "terminal-symbol")?,
                parsed(UNICODE_BMP, "Unicode")?,
                parsed(UNICODE_UPPER, "supplementary Unicode")?,
            ],
        })
    }

    fn face_for(&self, character: char) -> Option<usize> {
        self.faces
            .iter()
            .position(|face| face.glyph_index(character).is_some())
    }

    fn glyph(&self, index: usize, character: char, size: i32, cell: CellMetrics) -> Glyph {
        let columns = i32::try_from(character_width(character))
            .unwrap_or(1)
            .max(1);
        let available = cell.advance.saturating_mul(columns);
        fallback_glyph(&self.faces[index], character, size, available, cell)
    }
}

/// The terminal's Unicode fallbacks, lent to the window's own words. A glyph
/// is fitted into the cells the grid would give the character at that size,
/// so a tab named in Devanagari draws it exactly as the grid would.
struct ChromeFallback {
    regular: &'static FontFace<'static>,
    fallbacks: Unicode,
}

impl text::Fallback for ChromeFallback {
    fn snapshot(&self) -> Option<Arc<dyn text::Fallback + Sync>> {
        Some(Arc::new(Self {
            regular: self.regular,
            fallbacks: self.fallbacks.clone(),
        }))
    }

    fn glyph(&self, character: char, size: f32) -> Option<text::Glyph> {
        if character.is_control() {
            return None;
        }
        let size = pixel_size(whole_pixels(size));
        let cell = measure_cell(self.regular, size);
        let glyph = if self.fallbacks.faces[0].glyph_index(character).is_some() {
            self.fallbacks.glyph(0, character, size, cell)
        } else if let Some((emoji, gid)) = emoji_glyph_id(character) {
            let columns = i32::try_from(character_width(character))
                .unwrap_or(1)
                .max(1);
            emoji_glyph(emoji, gid, size, cell.advance.saturating_mul(columns), cell)
        } else {
            let index = self.fallbacks.face_for(character)?;
            self.fallbacks.glyph(index, character, size, cell)
        };
        let height = i32_of(glyph.metrics.height);
        Some(text::Glyph {
            width: i32_of(glyph.metrics.width),
            height,
            left: glyph.metrics.xmin,
            top: -(glyph.metrics.ymin + height),
            advance: glyph.metrics.advance_width,
            mask: glyph.coverage,
            color: glyph.color,
        })
    }
}

/// Pixel sizes are cache keys, so they are held to the sizes a window can
/// actually ask for.
fn pixel_size(size: i32) -> i32 {
    size.clamp(1, 512)
}

fn whole_pixels(value: f32) -> i32 {
    let rounded = value.ceil().clamp(0.0, 4096.0);
    rounded as i32
}

impl Fonts {
    pub fn load() -> Result<Self, String> {
        Ok(Self {
            regular: monospace_face(ThemeFace::DejavuSansMono)
                .ok_or("SeedTerm's own face is invalid")?,
            bold: monospace_face(ThemeFace::DejavuSansMonoBold)
                .ok_or("SeedTerm's own bold face is invalid")?,
            fallbacks: Unicode::load()?,
            glyphs: HashMap::new(),
            coverage_bytes: 0,
            demand: 0,
            paint_owner: None,
            typography: None,
            cells: HashMap::new(),
        })
    }

    /// Shared window UI text: uses DejaVu Sans Mono under the Original interface font and borrows
    /// the terminal's Unicode fallbacks for missing characters.
    pub fn chrome_text(&self) -> Result<Text, String> {
        Ok(
            Text::with_original(MonospaceFont::Regular.bytes())?.with_fallback(ChromeFallback {
                regular: self.regular,
                fallbacks: self.fallbacks.clone(),
            }),
        )
    }

    /// Start demand collection before painting the grid. Sizes are buffer
    /// pixels, including output scale, just as in [`Self::cell`]. No borrowed
    /// glyph can survive this mutable call or the matching [`Self::end_paint`].
    pub fn begin_paint(&mut self, tab: Option<u64>, size: i32) {
        self.retire_typography(size);
        if self.demand == u64::MAX {
            // Reusing a stamp must not make ancient demand look visible.
            self.retain_glyphs(|_, _| false);
            self.demand = 0;
        }
        self.demand += 1;
        self.paint_owner = tab;
    }

    /// Keep every glyph used by this frame, plus a bounded recent working
    /// set. A miss later rasterizes the same normalized key again. Eviction
    /// happens here, after the painter has finished borrowing masks.
    pub fn end_paint(&mut self) {
        self.paint_owner = None;
        let mut recent_bytes = 0;
        let mut recent_count = 0;
        for entry in self.glyphs.values() {
            if entry.demand != self.demand {
                recent_bytes += entry.glyph.allocated_bytes();
                recent_count += 1;
            }
        }
        if recent_count <= RECENT_GLYPHS && recent_bytes <= RECENT_COVERAGE_BYTES {
            return;
        }
        let mut recent: Vec<_> = self
            .glyphs
            .iter()
            .filter(|(_, entry)| entry.demand != self.demand)
            .map(|(key, entry)| (*key, entry.demand, entry.glyph.allocated_bytes()))
            .collect();
        recent.sort_unstable_by_key(|(_, demand, _)| *demand);
        for (key, _, bytes) in recent {
            if recent_count <= RECENT_GLYPHS && recent_bytes <= RECENT_COVERAGE_BYTES {
                break;
            }
            self.glyphs.remove(&key);
            self.coverage_bytes -= bytes;
            recent_count -= 1;
            recent_bytes -= bytes;
        }
        self.shrink_glyphs();
    }

    /// Retire masks and measurements for code faces or sizes no longer used
    /// by this window. Call on zoom, output-scale or appearance changes, even
    /// if the window has not received a paint yet.
    pub fn retire_typography(&mut self, size: i32) {
        let typography = (Code::chosen(), pixel_size(size));
        if self.typography == Some(typography) {
            return;
        }
        self.retain_glyphs(|key, _| (key.code, key.face.size) == typography);
        self.cells.retain(|key, _| *key == typography);
        self.cells.shrink_to_fit();
        self.typography = Some(typography);
    }

    /// Drop demand owned by tabs that left this window, including dragged
    /// tabs. Terminal contents live in the tabs and are never changed here.
    pub fn reconcile_tabs(&mut self, tabs: impl IntoIterator<Item = u64>) {
        let tabs: HashSet<_> = tabs.into_iter().collect();
        self.retain_glyphs(|_, entry| entry.owner.is_none_or(|tab| tabs.contains(&tab)));
    }

    fn retain_glyphs(&mut self, mut keep: impl FnMut(&GlyphKey, &CachedGlyph) -> bool) {
        let bytes = &mut self.coverage_bytes;
        self.glyphs.retain(|key, entry| {
            if keep(key, entry) {
                true
            } else {
                *bytes -= entry.glyph.allocated_bytes();
                false
            }
        });
        self.shrink_glyphs();
    }

    fn shrink_glyphs(&mut self) {
        // A large former frame must not leave its hash allocation behind
        // after its masks retire. Hysteresis avoids shrinking on every miss.
        if self.glyphs.capacity() > self.glyphs.len().saturating_mul(4).max(64) {
            self.glyphs.shrink_to(self.glyphs.len().saturating_mul(2));
        }
    }

    fn with_grid_face<R>(&self, code: Code, f: impl FnOnce(&FontFace<'_>) -> R) -> R {
        if let Code::Bundled(id) = code {
            if !seeddesk_ui::appearance::TrustedSurface::active() {
                if let Some(bundled) = seeddesk_ui::appearance::theme::cached_bundle_face_by_id(id)
                {
                    if let Some(face) = bundled.face() {
                        return f(&face);
                    }
                }
            }
            return f(self.regular);
        }
        let face = match code {
            Code::Dejavu { .. } | Code::Bundled(_) => self.regular,
            Code::Theme(face) => monospace_face(face).unwrap_or(self.regular),
        };
        f(face)
    }

    #[cfg(test)]
    fn face(&self, weight: Weight) -> &'static FontFace<'static> {
        match (Code::chosen(), weight) {
            (Code::Dejavu { .. }, Weight::Regular) => self.regular,
            (Code::Dejavu { .. }, Weight::Bold) => self.bold,
            (Code::Theme(face), _) => monospace_face(face).unwrap_or(self.regular),
            (Code::Bundled(_), _) => self.regular,
        }
    }

    /// The face a `weight` cell set in `code` is drawn from. A theme's face
    /// has one upright cut, which a bold cell thickens.
    fn with_face_in<R>(&self, code: Code, weight: Weight, f: impl FnOnce(&FontFace<'_>) -> R) -> R {
        match (code, weight) {
            (Code::Dejavu { .. }, Weight::Regular) => f(self.regular),
            (Code::Dejavu { .. }, Weight::Bold) => f(self.bold),
            (Code::Theme(_) | Code::Bundled(_), _) => self.with_grid_face(code, f),
        }
    }

    #[cfg(test)]
    fn source(&self, weight: Weight, character: char) -> (GlyphSource, char) {
        self.source_in(Code::chosen(), weight, character)
    }

    /// Resolve a character before it becomes a cache key. Missing characters
    /// share the primary face's replacement mark; mapped fallback characters
    /// keep their own scalar, so every distinct outline is cached once.
    fn source_in(&self, code: Code, weight: Weight, character: char) -> (GlyphSource, char) {
        let (has_char, has_replacement) = self.with_face_in(code, weight, |primary| {
            (
                character == ' ' || primary.glyph_index(character).is_some(),
                primary.glyph_index(REPLACEMENT).is_some(),
            )
        });
        if has_char {
            return (GlyphSource::Primary, character);
        }
        let behind_theme = matches!(code, Code::Theme(_) | Code::Bundled(_));
        if behind_theme && self.regular.glyph_index(character).is_some() {
            return (GlyphSource::Own, character);
        }
        if self.fallbacks.faces[0].glyph_index(character).is_some() {
            return (GlyphSource::Fallback(0), character);
        }
        if emoji_glyph_id(character).is_some() {
            return (GlyphSource::Emoji, character);
        }
        match self.fallbacks.face_for(character) {
            Some(index) => (GlyphSource::Fallback(index), character),
            None if behind_theme && !has_replacement => (GlyphSource::Own, REPLACEMENT),
            None => (GlyphSource::Primary, REPLACEMENT),
        }
    }

    pub fn cell(&mut self, size: i32) -> CellMetrics {
        let size = pixel_size(size);
        let code = Code::chosen();
        if let Some(metrics) = self.cells.get(&(code, size)) {
            return *metrics;
        }
        let metrics = self.with_grid_face(code, |face| measure_cell(face, size));
        self.cells.insert((code, size), metrics);
        metrics
    }

    pub fn glyph(&mut self, face: Face, character: char) -> &Glyph {
        let code = Code::chosen();
        let face = Face {
            weight: if code == (Code::Dejavu { bold: true }) {
                Weight::Bold
            } else {
                face.weight
            },
            size: pixel_size(face.size),
            ..face
        };
        let (source, character) = self.source_in(code, face.weight, character);
        let key = GlyphKey {
            code,
            face,
            character,
        };
        if self.typography != Some((code, face.size)) {
            self.typography = None;
        }
        if !self.glyphs.contains_key(&key) {
            let mut glyph = match source {
                GlyphSource::Primary => self.with_face_in(code, face.weight, |primary| {
                    primary_glyph(primary, character, face.size)
                }),
                GlyphSource::Own => {
                    let cell = self.cell(face.size);
                    let columns = i32::try_from(character_width(character))
                        .unwrap_or(1)
                        .max(1);
                    fallback_glyph(
                        self.regular,
                        character,
                        face.size,
                        cell.advance.saturating_mul(columns),
                        cell,
                    )
                }
                GlyphSource::Emoji => {
                    let cell = self.cell(face.size);
                    let columns = i32::try_from(character_width(character))
                        .unwrap_or(1)
                        .max(1);
                    emoji_glyph_id(character).map_or_else(Glyph::default, |(emoji, gid)| {
                        emoji_glyph(
                            emoji,
                            gid,
                            face.size,
                            cell.advance.saturating_mul(columns),
                            cell,
                        )
                    })
                }
                GlyphSource::Fallback(index) => {
                    let cell = self.cell(face.size);
                    self.fallbacks.glyph(index, character, face.size, cell)
                }
            };
            // Only DejaVu's own primary face has a bold cut of its own. Colour
            // glyphs (COLR emojis) skip synthetic bold/slant passes so RGBA
            // artwork is never smeared.
            let one_cut = match source {
                GlyphSource::Primary => matches!(code, Code::Theme(_) | Code::Bundled(_)),
                GlyphSource::Own | GlyphSource::Fallback(_) => true,
                GlyphSource::Emoji => false,
            };
            if glyph.color.is_none() {
                if one_cut && face.weight == Weight::Bold {
                    glyph = emboldened(&glyph.metrics, &glyph.coverage, (face.size / 16).max(1));
                }
                if face.italic {
                    glyph = sheared(&glyph.metrics, &glyph.coverage);
                }
            }
            self.coverage_bytes += glyph.allocated_bytes();
            self.glyphs.insert(
                key,
                CachedGlyph {
                    glyph,
                    demand: self.demand,
                    owner: self.paint_owner,
                },
            );
        }
        let entry = self
            .glyphs
            .get_mut(&key)
            .expect("the glyph was just rasterized");
        entry.demand = self.demand;
        entry.owner = self.paint_owner;
        &entry.glyph
    }

    /// Draw zero-width ink at the base pen's end; format scalars retain text only.
    pub fn marks(
        &mut self,
        canvas: &mut Canvas,
        x: i32,
        baseline: i32,
        face: Face,
        cluster: &crate::grid::Cluster<'_>,
        colour: u32,
    ) {
        let mut marks = cluster
            .scalars()
            .filter(|&c| character_width(c) == 0)
            .peekable();
        if marks.peek().is_none() {
            return;
        }
        let advance = self.glyph(face, cluster.base).metrics.advance_width.round() as i32;
        let mut drawn = 0;
        for mark in marks {
            if drawn == MAX_DRAWN_MARKS {
                break;
            }
            if invisible(mark) {
                continue;
            }
            // An unmapped format scalar must never acquire replacement-box ink.
            let primary_has = self.with_face_in(Code::chosen(), face.weight, |primary| {
                primary.glyph_index(mark).is_some()
            });
            if !primary_has && self.fallbacks.face_for(mark).is_none() {
                continue;
            }
            self.draw(canvas, x + advance, baseline, face, mark, colour);
            drawn += 1;
        }
    }

    /// Draw one character of the grid with its left edge at `x` and its
    /// baseline at `baseline`, in buffer pixels.
    pub fn draw(
        &mut self,
        canvas: &mut Canvas,
        x: i32,
        baseline: i32,
        face: Face,
        character: char,
        colour: u32,
    ) {
        if character == ' ' || character.is_control() || invisible(character) {
            return;
        }
        let glyph = self.glyph(face, character);
        let width = i32_of(glyph.metrics.width);
        let height = i32_of(glyph.metrics.height);
        let left = x + glyph.metrics.xmin;
        let top = baseline - glyph.metrics.ymin - height;
        if let Some(rgba) = &glyph.color {
            canvas.stamp_color(left, top, width, rgba, 1.0);
        } else {
            canvas.stamp(left, top, width, &glyph.coverage, colour);
        }
    }
}

fn invisible(c: char) -> bool {
    matches!(c as u32, 0x200b..=0x200f | 0x2028..=0x202e | 0x2060..=0x206f | 0xfe00..=0xfe0f | 0xfeff | 0xe0100..=0xe01ef)
}

/// Measure grid cell metrics from the upright regular face; using bold's advance would widen bold
/// runs across columns (DejaVu's two cuts share one advance).
fn measure_cell(regular: &FontFace<'_>, size: i32) -> CellMetrics {
    let pixels = size as f32;
    let line = regular.line_metrics(pixels);
    let (ascent, descent) = line.map_or((pixels * 0.8, pixels * 0.2), |metrics| {
        (metrics.ascent, -metrics.descent)
    });
    // Sample '0' in font units and round to whole pixels to prevent column drift; scaling from font
    // units avoids a hair-above-integer fixed-point metric making ceil() widen every cell by 1px.
    let zero = regular
        .glyph_index('0')
        .and_then(|glyph| raster::extents(regular, glyph))
        .map_or(pixels * 0.6, |extents| {
            extents.advance * pixels / f32::from(regular.units_per_em().max(1))
        });
    let advance = whole_pixels(zero).max(1);
    let ascent = whole_pixels(ascent);
    // A little air below the descenders, so two lines of a wrapped
    // paragraph are two lines rather than one block.
    let height = (whole_pixels(ascent as f32 + descent) + (size / 8).max(1)).max(ascent + 1);
    let thickness = (size / 12).max(1);
    CellMetrics {
        advance,
        ascent,
        height,
        // Far enough below the baseline to clear the descenders of the
        // glyphs it runs under, and still inside the cell.
        underline: ((size / 7).max(1) + thickness)
            .min(height - ascent - 1)
            .max(1),
        thickness,
    }
}

/// `character` out of a primary face at `size` pixels per em, as the shared
/// rasterizer draws every face. A character the face does not map is drawn
/// as its missing-glyph mark, which only the replacement character reaches.
/// Restrict colour-emoji lookups to Unicode emoji blocks so ordinary ASCII,
/// CJK, Devanagari, and Nerd Font PUA cells never pay for decompressing the
/// bundled COLRv1 emoji face.
fn is_emoji_candidate(character: char) -> bool {
    matches!(character as u32, 0x203c..=0x3299 | 0x1f000..=0x1faff)
}

fn emoji_glyph_id(character: char) -> Option<(&'static FontFace<'static>, u16)> {
    if !is_emoji_candidate(character) {
        return None;
    }
    let face = fonts::face(fonts::EMOJI)?;
    let glyph = face.glyph_index(character)?;
    color::has_color(face, glyph).then_some((face, glyph))
}

/// Rasterize one COLRv1 emoji glyph fitted strictly within `(available_width, cell.height)`
/// and centred inside its cell box so it never bleeds across adjacent cells.
fn emoji_glyph(
    face: &FontFace<'_>,
    glyph: u16,
    size: i32,
    available_width: i32,
    cell: CellMetrics,
) -> Glyph {
    let available_width = available_width.max(1);
    let max_height = cell.height.max(1);
    let mut fit_size = (size as f32)
        .min(available_width as f32)
        .min(max_height as f32)
        .max(1.0);
    let Some(mut image) = color::rasterize_color(face, glyph, fit_size) else {
        return Glyph::default();
    };
    if image.width > available_width || image.height > max_height {
        let ratio = (available_width as f32 / image.width.max(1) as f32)
            .min(max_height as f32 / image.height.max(1) as f32);
        fit_size = (fit_size * ratio * 0.96).max(1.0);
        if let Some(shrunk) = color::rasterize_color(face, glyph, fit_size) {
            image = shrunk;
        }
    }
    if image.width > available_width || image.height > max_height {
        let ratio = (available_width as f32 / image.width.max(1) as f32)
            .min(max_height as f32 / image.height.max(1) as f32);
        fit_size = (fit_size * ratio * 0.9).max(1.0);
        if let Some(shrunk) = color::rasterize_color(face, glyph, fit_size) {
            image = shrunk;
        }
    }
    let width = image.width.max(0);
    let height = image.height.max(0);
    let xmin = ((available_width - width) / 2).max(0);
    let top = -cell.ascent + ((max_height - height) / 2).max(0);
    let ymin = -(top + height);
    let coverage: Vec<u8> = image.rgba.chunks_exact(4).map(|pixel| pixel[3]).collect();
    Glyph {
        metrics: Metrics {
            xmin,
            ymin,
            width: usize::try_from(width).unwrap_or(0),
            height: usize::try_from(height).unwrap_or(0),
            advance_width: available_width as f32,
        },
        coverage,
        color: Some(image.rgba),
    }
}

fn primary_glyph(face: &FontFace<'_>, character: char, size: i32) -> Glyph {
    let glyph = face.glyph_index(character).unwrap_or(0);
    raster::rasterize(face, glyph, size as f32).map_or_else(Glyph::default, |mask| Glyph {
        metrics: Metrics {
            xmin: mask.left,
            ymin: -(mask.top + mask.height),
            width: usize::try_from(mask.width).unwrap_or(0),
            height: usize::try_from(mask.height).unwrap_or(0),
            advance_width: mask.advance,
        },
        coverage: mask.mask,
        color: mask.color,
    })
}

/// Rasterize a fallback glyph at the primary face's baseline and optical size, shrinking
/// overhanging outlines to fit available_width and cell height rather than clipping.
fn fallback_glyph(
    font: &FontFace<'_>,
    character: char,
    size: i32,
    available_width: i32,
    cell: CellMetrics,
) -> Glyph {
    let glyph = font.glyph_index(character).unwrap_or(0);
    let units_per_em = font.units_per_em();
    let Some(extents) = raster::extents(font, glyph) else {
        return Glyph::default();
    };
    let pixels = size as f32;
    let mut scale = raster::Scale {
        x: pixels,
        y: pixels,
        offset: 0.0,
    };
    let per_unit = |scale: &raster::Scale| scale.x / f32::from(units_per_em.max(1));
    let available = available_width as f32;
    let natural_advance = extents.advance * per_unit(&scale);
    if natural_advance > available {
        scale.x *= available / natural_advance;
    }
    if extents.is_empty() {
        return Glyph {
            metrics: Metrics {
                advance_width: extents.advance * per_unit(&scale),
                ..Metrics::default()
            },
            coverage: Vec::new(),
            color: None,
        };
    }

    // A fallback's icons may reach above or below the primary face's row.
    // Keep the baseline fixed and fit the ink to the space on both sides.
    let (_, top, _, bottom) = scale.pixel_box(&extents, units_per_em);
    let mut vertical_fit = 1.0_f32;
    if top < -(cell.ascent as f32) {
        vertical_fit = vertical_fit.min(cell.ascent as f32 / -top);
    }
    if bottom > (cell.height - cell.ascent) as f32 {
        vertical_fit = vertical_fit.min((cell.height - cell.ascent) as f32 / bottom);
    }
    scale.y *= vertical_fit;
    let width = |scale: &raster::Scale| {
        let (left, _, right, _) = scale.pixel_box(&extents, units_per_em);
        right - left
    };
    if width(&scale) > available {
        // An icon can overhang its advance. Align its outline to the pixel
        // edge first, so rounding at both edges does not consume an extra
        // column, then shrink only an outline that still exceeds its cells.
        scale.offset = -extents.x_min * per_unit(&scale);
        let aligned = width(&scale);
        if aligned > available {
            scale.x *= available / aligned;
            scale.offset = -extents.x_min * per_unit(&scale);
        }
    }
    let Some(mask) = raster::rasterize_scaled(font, glyph, scale) else {
        return Glyph {
            metrics: Metrics {
                advance_width: extents.advance * per_unit(&scale),
                ..Metrics::default()
            },
            coverage: Vec::new(),
            color: None,
        };
    };
    // Clamp negative side bearings from symbol fonts inside the cell so they do not bleed left.
    let rightmost_xmin = available_width.saturating_sub(mask.width).max(0);
    Glyph {
        metrics: Metrics {
            xmin: mask.left.clamp(0, rightmost_xmin),
            ymin: -(mask.top + mask.height),
            width: usize::try_from(mask.width).unwrap_or(0),
            height: usize::try_from(mask.height).unwrap_or(0),
            advance_width: mask.advance,
        },
        coverage: mask.mask,
        color: mask.color,
    }
}

/// Thicken a fallback's one upright cut when a terminal cell asks for bold.
/// The real primary bold face remains untouched; this only preserves the
/// attribute for a character whose family has no second cut.
fn emboldened(metrics: &Metrics, coverage: &[u8], amount: i32) -> Glyph {
    let width = metrics.width;
    let height = metrics.height;
    let amount = usize::try_from(amount.max(0)).unwrap_or(0);
    if width == 0 || height == 0 || amount == 0 {
        return Glyph {
            metrics: *metrics,
            coverage: coverage.to_vec(),
            color: None,
        };
    }
    let grown = width.saturating_add(amount);
    let mut bold = vec![0_u8; grown.saturating_mul(height)];
    for row in 0..height {
        for column in 0..width {
            let value = coverage.get(row * width + column).copied().unwrap_or(0);
            for shift in 0..=amount {
                let index = row * grown + column + shift;
                bold[index] = bold[index].max(value);
            }
        }
    }
    let mut thickened = *metrics;
    thickened.width = grown;
    Glyph {
        metrics: thickened,
        coverage: bold,
        color: None,
    }
}

/// Shear an upright glyph with baseline pinned, splitting each row's fractional slant across
/// adjacent columns so stems stay smooth instead of stepped.
fn sheared(metrics: &Metrics, coverage: &[u8]) -> Glyph {
    let width = metrics.width;
    let height = metrics.height;
    if width == 0 || height == 0 {
        return Glyph {
            metrics: *metrics,
            coverage: coverage.to_vec(),
            color: None,
        };
    }
    // The top row leans furthest, and the deepest descender leans back the
    // other way, so the sheared glyph is wider than the upright one at both
    // ends. `ymin` is where the bottom row sits relative to the baseline.
    let top = (metrics.ymin + i32_of(height)) as f32;
    let bottom = metrics.ymin as f32;
    let highest = (top * SLANT).ceil().max(0.0);
    let lowest = (bottom * SLANT).floor().min(0.0);
    let grown = width + ((highest - lowest) as usize) + 1;
    let mut sheared = vec![0_u8; grown * height];
    for row in 0..height {
        // Rows are stored top first; the baseline distance therefore counts
        // down from the top of the mask.
        let above = top - (row as f32) - 1.0;
        let slide = above * SLANT - lowest;
        let whole = slide.floor();
        let fraction = slide - whole;
        let start = whole as usize;
        for column in 0..width {
            let value = f32::from(coverage[row * width + column]);
            let target = start + column;
            if target < grown {
                let index = row * grown + target;
                sheared[index] =
                    saturating_byte(f32::from(sheared[index]) + value * (1.0 - fraction));
            }
            if target + 1 < grown {
                let index = row * grown + target + 1;
                sheared[index] = saturating_byte(f32::from(sheared[index]) + value * fraction);
            }
        }
    }
    let mut leaned = *metrics;
    leaned.width = grown;
    leaned.xmin += lowest as i32;
    Glyph {
        metrics: leaned,
        coverage: sheared,
        color: None,
    }
}

fn i32_of(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn saturating_byte(value: f32) -> u8 {
    let rounded = value.round().clamp(0.0, 255.0);
    rounded as u8
}

#[cfg(test)]
#[path = "font_cache_tests.rs"]
mod cache_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::{Face, Fonts, GlyphSource, Weight, REPLACEMENT};
    use crate::grid::character_width;
    use seeddesk_ui::appearance::theme::{Face as ThemeFace, Faces, Published, Theme, ThemeName};
    use seeddesk_ui::appearance::{self, Accent, MonospaceFont, Snapshot};

    pub(crate) struct Restore(Snapshot);
    impl Drop for Restore {
        fn drop(&mut self) {
            appearance::adopt(self.0.clone());
        }
    }

    /// A theme setting code in `monospace` and its titles and numerals in
    /// Orbitron, chosen by a person who keeps or picks `chosen` for code.
    pub(crate) fn coding_in(monospace: ThemeFace, chosen: MonospaceFont) -> Restore {
        let previous = appearance::current();
        let mut theme = Theme::original();
        theme.name = "coding".to_owned();
        theme.typography.faces = Faces {
            heading: ThemeFace::Orbitron,
            display: ThemeFace::Orbitron,
            monospace,
            ..Faces::ORIGINAL
        };
        let mut snapshot = Snapshot::default();
        snapshot.preferences.theme = ThemeName::new("coding").expect("a theme's name");
        snapshot.preferences.monospace_font = chosen;
        snapshot.theme = Some(std::sync::Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme,
        }));
        appearance::adopt(snapshot);
        Restore(previous)
    }

    fn ink(fonts: &mut Fonts, face: Face, character: char) -> u32 {
        fonts
            .glyph(face, character)
            .coverage
            .iter()
            .map(|s| u32::from(*s))
            .sum()
    }
    fn bold(size: i32) -> Face {
        Face {
            size,
            weight: Weight::Bold,
            italic: false,
        }
    }
    fn italic(size: i32) -> Face {
        Face {
            size,
            weight: Weight::Regular,
            italic: true,
        }
    }
    const FALLBACK_SAMPLES: &[(char, GlyphSource)] = &[
        ('\u{0939}', GlyphSource::Fallback(1)),
        ('\u{4e2d}', GlyphSource::Fallback(1)),
        ('\u{10380}', GlyphSource::Fallback(2)),
        ('\u{16ea0}', GlyphSource::Fallback(2)),
        ('\u{1d11e}', GlyphSource::Fallback(2)),
        ('\u{1f3a8}', GlyphSource::Emoji),
        ('\u{1f680}', GlyphSource::Emoji),
        ('\u{2705}', GlyphSource::Emoji),
        ('\u{274c}', GlyphSource::Emoji),
        ('\u{e0b0}', GlyphSource::Fallback(0)),
        ('\u{f0001}', GlyphSource::Fallback(0)),
        ('\u{280b}', GlyphSource::Fallback(0)),
        ('\u{23fb}', GlyphSource::Fallback(0)),
    ];

    #[test]
    fn theme_code_face_sets_grid_and_dejavu_stands_behind_it() {
        let mut fonts = Fonts::load().expect("the embedded faces are fonts");
        let (orig_cell, orig_g) = {
            let _t = coding_in(ThemeFace::Original, MonospaceFont::Regular);
            (
                fonts.cell(15),
                fonts.glyph(Face::plain(15), 'g').coverage.clone(),
            )
        };
        let bold_cell = {
            let _t = coding_in(ThemeFace::Original, MonospaceFont::Bold);
            fonts.cell(15)
        };
        assert_eq!(bold_cell, orig_cell, "DejaVu's cuts share one grid");

        let theme = coding_in(ThemeFace::JetbrainsMono, MonospaceFont::Regular);
        let cell = fonts.cell(15);
        assert_ne!(cell, orig_cell);
        assert_ne!(fonts.glyph(Face::plain(15), 'g').coverage, orig_g);
        assert!(ink(&mut fonts, bold(15), 'H') > ink(&mut fonts, Face::plain(15), 'H'));
        let bold_w = fonts.glyph(bold(15), 'H').metrics.advance_width;
        assert_eq!(
            bold_w,
            fonts.glyph(Face::plain(15), 'H').metrics.advance_width
        );
        let lacking = ('\u{2000}'..'\u{3000}')
            .find(|&ch| {
                fonts.face(Weight::Regular).glyph_index(ch).is_none()
                    && fonts.regular.glyph_index(ch).is_some()
                    && character_width(ch) == 1
                    && super::primary_glyph(fonts.regular, ch, 15)
                        .coverage
                        .iter()
                        .any(|&s| s > 0)
            })
            .expect("DejaVu Sans Mono maps something JetBrains Mono does not");
        assert_eq!(
            fonts.source(Weight::Regular, lacking),
            (GlyphSource::Own, lacking)
        );
        let own = fonts.glyph(Face::plain(15), lacking);
        assert!(own.coverage.iter().any(|&s| s > 0));
        assert!(
            own.metrics.xmin >= 0
                && own.metrics.xmin + i32::try_from(own.metrics.width).unwrap() <= cell.advance
        );

        drop(theme);
        let _t = coding_in(ThemeFace::JetbrainsMono, MonospaceFont::Bold);
        assert_eq!(fonts.cell(15), orig_cell);
        assert_eq!(
            fonts.source(Weight::Regular, lacking).0,
            GlyphSource::Primary
        );
    }

    #[test]
    fn combining_marks_rasterization_and_drawing_limit() {
        let mut screen = crate::screen::Screen::new(3, 1);
        screen.feed("a ─".as_bytes());
        let mut fonts = Fonts::load().unwrap();
        let mut pixels = vec![0; 96 * 40 * 4];
        for col in 0..3 {
            let mut c = crate::paint::canvas(&mut pixels, 96, 40);
            fonts.marks(
                &mut c,
                10,
                30,
                Face::plain(24),
                &screen.line(0).unwrap().cluster(col),
                0xffffffff,
            );
            assert!(fonts.glyphs.is_empty(), "unmarked column {col}");
        }
        assert!(pixels.iter().all(|&b| b == 0));

        let draw_marks = |marks: usize| {
            let text: String = std::iter::once('e')
                .chain((0..marks).map(|n| char::from_u32(0x300 + n as u32).unwrap()))
                .collect();
            let mut s = crate::screen::Screen::new(2, 1);
            s.feed(text.as_bytes());
            let mut px = vec![0; 96 * 60 * 4];
            let mut c = crate::paint::canvas(&mut px, 96, 60);
            Fonts::load().unwrap().marks(
                &mut c,
                10,
                40,
                Face::plain(24),
                &s.line(0).unwrap().cluster(0),
                0xffffffff,
            );
            px
        };
        let limit = draw_marks(super::MAX_DRAWN_MARKS);
        assert_ne!(limit, draw_marks(super::MAX_DRAWN_MARKS - 1));
        assert_eq!(limit, draw_marks(super::MAX_DRAWN_MARKS + 10));

        let mut screen = crate::screen::Screen::new(4, 1);
        screen.feed("e\u{301}f".as_bytes());
        let (face, mut base) = (Face::plain(24), vec![0; 96 * 40 * 4]);
        fonts.draw(
            &mut crate::paint::canvas(&mut base, 96, 40),
            10,
            30,
            face,
            'e',
            0xffffffff,
        );
        let mut accented = base.clone();
        fonts.marks(
            &mut crate::paint::canvas(&mut accented, 96, 40),
            10,
            30,
            face,
            &screen.line(0).unwrap().cluster(0),
            0xffffffff,
        );
        assert!(accented != base && screen.line(0).unwrap().cell(1).character == 'f');
    }

    #[test]
    fn primary_bold_italic_and_fallback_glyph_properties() {
        let mut fonts = Fonts::load().expect("the embedded faces are fonts");
        let cell = fonts.cell(15);
        assert!(
            cell.advance > 0
                && cell.height > cell.ascent
                && cell.ascent > 0
                && cell.thickness >= 1
                && cell.underline >= 1
        );
        for ch in ['i', 'W', '.', '#'] {
            for face in [Face::plain(15), bold(15)] {
                assert!(
                    (fonts.glyph(face, ch).metrics.advance_width - cell.advance as f32).abs() < 1.0,
                    "{ch:?} {face:?}"
                );
            }
        }
        let (small, large) = (fonts.cell(12), fonts.cell(24));
        assert!(
            large.advance > small.advance && large.height > small.height && fonts.cell(12) == small
        );

        let glyph_a = fonts.glyph(Face::plain(20), 'A');
        assert_eq!(
            glyph_a.coverage.len(),
            glyph_a.metrics.width * glyph_a.metrics.height
        );
        assert!(glyph_a.coverage.iter().any(|&s| s > 0));
        assert!(fonts
            .glyph(Face::plain(20), ' ')
            .coverage
            .iter()
            .all(|&s| s == 0));
        let fallback = fonts.glyph(Face::plain(20), '\u{10fffd}').coverage.clone();
        assert_eq!(fallback, fonts.glyph(Face::plain(20), REPLACEMENT).coverage);

        assert!(ink(&mut fonts, bold(24), 'H') > ink(&mut fonts, Face::plain(24), 'H'));
        let ch = '\u{4e2d}';
        let upright_w = fonts.glyph(Face::plain(24), ch).metrics.width;
        assert!(ink(&mut fonts, bold(24), ch) > ink(&mut fonts, Face::plain(24), ch));
        assert!(fonts.glyph(italic(24), ch).metrics.width > upright_w);
        assert!(fonts
            .glyph(italic(16), ' ')
            .coverage
            .iter()
            .all(|&s| s == 0));

        // Italic shear leans top right of foot without losing height or ink.
        let upright = fonts.glyph(Face::plain(28), 'l');
        let (uw, uh, ucov) = (
            upright.metrics.width,
            upright.metrics.height,
            upright.coverage.clone(),
        );
        let uink = ucov.iter().filter(|&&s| s > 0).count();
        let leaned = fonts.glyph(italic(28), 'l');
        assert!(leaned.metrics.width > uw && leaned.metrics.height == uh);
        assert_eq!(
            leaned.coverage.len(),
            leaned.metrics.width * leaned.metrics.height
        );
        assert!(leaned.coverage.iter().filter(|&&s| s > 0).count() >= uink);
        let centre = |cov: &[u8], w: usize, row: usize| {
            let (wt, m) = (0..w).fold((0.0, 0.0), |(wt, m), col| {
                let s = f64::from(cov[row * w + col]);
                (wt + s, m + s * col as f64)
            });
            if wt == 0.0 {
                0.0
            } else {
                m / wt
            }
        };
        let shift = |r| centre(&leaned.coverage, leaned.metrics.width, r) - centre(&ucov, uw, r);
        assert!(shift(0) > shift(uh - 1) + 2.0);

        for &(ch, source) in FALLBACK_SAMPLES {
            assert_eq!(fonts.face(Weight::Regular).glyph_index(ch), None, "{ch:?}");
            assert_eq!(fonts.source(Weight::Regular, ch), (source, ch), "{ch:?}");
            let g = fonts.glyph(Face::plain(20), ch);
            assert_eq!(
                g.coverage.len(),
                g.metrics.width * g.metrics.height,
                "{ch:?}"
            );
            assert!(g.coverage.iter().any(|&s| s > 0), "{ch:?}");
        }
        let text = fonts.chrome_text().expect("chrome text");
        let paint = |draw: &mut dyn FnMut(&mut seeddesk_app_drawing::canvas::Canvas)| {
            let mut bytes = vec![0_u8; 60 * 40 * 4];
            let mut c = crate::paint::canvas(&mut bytes, 60, 40);
            c.clear(0xff00_0000);
            draw(&mut c);
            bytes
        };
        for ch in ['\u{4e2d}', '\u{0939}', '\u{e0b0}'] {
            let typed = ch.to_string();
            let chrome = paint(&mut |c| {
                text.draw(c, 6, 30, &typed, 20.0, 0xffff_ffff);
            });
            let grid = paint(&mut |c| fonts.draw(c, 6, 30, Face::plain(20), ch, 0xffff_ffff));
            assert!(
                chrome.chunks_exact(4).any(|p| p != [0, 0, 0, 0xff]) && chrome == grid,
                "{ch:?}"
            );
        }
    }

    #[test]
    fn fallback_glyphs_fit_allocated_cells() {
        let mut fonts = Fonts::load().expect("the embedded faces are fonts");
        for size in 7..=48 {
            let cell = fonts.cell(size);
            for &(ch, _) in FALLBACK_SAMPLES {
                let avail = cell.advance * i32::try_from(character_width(ch)).unwrap_or(1);
                let g = fonts.glyph(Face::plain(size), ch);
                let (w, h) = (
                    i32::try_from(g.metrics.width).unwrap_or(i32::MAX),
                    i32::try_from(g.metrics.height).unwrap_or(i32::MAX),
                );
                let (left, right) = (g.metrics.xmin, g.metrics.xmin.saturating_add(w));
                let (top, bottom) = (-g.metrics.ymin - h, -g.metrics.ymin);
                assert!(
                    left >= 0 && right <= avail,
                    "{ch:?}@{size}: {left}..{right} exceeds {avail}"
                );
                assert!(
                    top >= -cell.ascent && bottom <= cell.height - cell.ascent,
                    "{ch:?}@{size}: {top}..{bottom}"
                );
            }
        }
    }

    #[test]
    fn color_emojis_rasterize_multicoloured_rgba_and_skip_synthetic_bold_or_slant() {
        let mut fonts = Fonts::load().expect("the embedded faces are fonts");
        for emoji in [
            '\u{1f680}',
            '\u{1f3a8}',
            '\u{2705}',
            '\u{274c}',
            '\u{1f600}',
        ] {
            assert_eq!(
                fonts.source(Weight::Regular, emoji),
                (GlyphSource::Emoji, emoji)
            );
            let plain = fonts.glyph(Face::plain(24), emoji);
            let plain_metrics = plain.metrics;
            let rgba = plain.color.as_ref().expect("colour RGBA buffer").clone();
            assert_eq!(rgba.len(), plain_metrics.width * plain_metrics.height * 4);
            assert!(
                rgba.chunks_exact(4)
                    .any(|px| px[3] > 0 && (px[0] != px[1] || px[1] != px[2])),
                "{emoji:?} has non-monochrome colour pixels"
            );
            let bold_metrics = fonts.glyph(bold(24), emoji).metrics;
            let italic_metrics = fonts.glyph(italic(24), emoji).metrics;
            assert_eq!(bold_metrics, plain_metrics);
            assert_eq!(italic_metrics, plain_metrics);
        }
    }

    #[test]
    fn bundled_monospace_theme_font_drives_seedterm_grid_and_respects_trusted_surface() {
        use super::Code;
        use seeddesk_ui::appearance::theme::bundle::{
            BundleAsset, BundleAssetKind, BundleFonts, ThemeBundleSpec, BUNDLE_SCHEMA,
        };
        use seeddesk_ui::appearance::theme::{
            bundle_assets, repository, Published, Theme, ThemeName,
        };
        use seeddesk_ui::appearance::{self, Accent, Snapshot, TrustedSurface};
        use seeddesk_ui::text_layout::fonts;
        use std::sync::Arc;

        let home = std::env::temp_dir().join(format!(
            "seeddesk-seedterm-font-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&home);
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let mut custom_bytes = fonts::jetbrains_mono_bytes().to_vec();
        custom_bytes.extend_from_slice(b"TERM");
        let sha = bundle_assets::sha256_hex(&custom_bytes);
        let bundle_root = repository::bundle_dir(&home, "demo", "termfont", commit);
        std::fs::create_dir_all(bundle_root.join("assets")).unwrap();
        seeddesk_atomic_file::write(bundle_root.join("assets/mono.ttf"), &custom_bytes).unwrap();

        let reference = repository::reference("demo", "termfont").unwrap();
        let mut theme = Theme::original();
        theme.name = reference.clone();
        theme.label = "TermFont".into();
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: vec![BundleAsset {
                id: "mono".into(),
                kind: BundleAssetKind::Font,
                path: "assets/mono.ttf".into(),
                sha256: sha,
                max_bytes: custom_bytes.len() as u64,
            }],
            materials: Vec::new(),
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts {
                interface: None,
                heading: None,
                display: None,
                monospace: Some("mono".into()),
            },
        });
        let previous_available = repository::available();
        let previous_home = repository::bundle_home();
        let mut next = (*previous_available).clone();
        next.themes.push(repository::AvailableTheme {
            reference: reference.clone(),
            repository: Some("demo".into()),
            commit: Some(commit.into()),
            preview_owner: None,
            request: None,
            theme: Arc::new(theme.clone()),
        });
        repository::adopt_available(Arc::new(next));
        repository::adopt_bundle_home(Some(home.clone()));

        let mut fonts = Fonts::load().expect("seedterm fonts load");
        let original_glyph = fonts.glyph(Face::plain(20), '0').coverage.clone();

        let mut snap = Snapshot::default();
        snap.preferences.theme = ThemeName::new(&reference).unwrap();
        snap.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme,
        }));
        appearance::adopt(snap);

        assert!(matches!(Code::chosen(), Code::Bundled(_)));
        let bundled_glyph = fonts.glyph(Face::plain(20), '0').coverage.clone();
        assert!(!bundled_glyph.is_empty());
        assert_ne!(bundled_glyph, original_glyph);
        assert!(fonts.cell(20).advance > 0);

        {
            let _trusted = TrustedSurface::enter();
            assert_eq!(Code::chosen(), Code::Dejavu { bold: false });
        }

        appearance::adopt(Snapshot::default());
        repository::adopt_bundle_home(previous_home);
        repository::adopt_available(previous_available);
        let _ = std::fs::remove_dir_all(&home);
    }
}

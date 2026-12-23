use crate::metrics::{measured, SAMPLE_GLYPH_RASTERIZE, SAMPLE_TEXT_RASTERIZE};
use crate::primitives::blend_premultiplied_pixel;
use crate::MUTATOR_FONT_PATH;
use anyhow::{bail, Result};
use seeddesk_core::{
    desktop_protocol::*,
    model::{Point, Rect},
};
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    sync::{Arc, LazyLock, OnceLock},
};

use seeddesk_core::host_repairs::repair;
use seeddesk_ui::appearance::theme::{Face, FaceRole};
use seeddesk_ui::text_layout::{self, fonts, Direction, FaceId, FontFace, LineLayout};

// Shell art is rasterized per display via OutputGrid (so 200% scaling renders finer
// device-resolution glyphs rather than magnifying 100% blocks) as cached images or scene-grid
// horizontal runs.
// Both forms emit premultiplied RGBA for source ONE, destination ONE_MINUS_SRC_ALPHA blending.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputGrid {
    pub output: Rect,
    pub scale_percent: u32,
}

impl OutputGrid {
    pub fn of(state: &DesktopState, index: usize) -> Self {
        let index = state
            .displays
            .get(index)
            .and_then(|display| display.mirror_of.as_ref())
            .and_then(|name| {
                state
                    .displays
                    .iter()
                    .position(|display| &display.name == name)
            })
            .unwrap_or(index);
        Self {
            output: state.outputs.get(index).copied().unwrap_or(Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            }),
            scale_percent: state
                .displays
                .get(index)
                .map_or(MIN_DISPLAY_SCALE_PERCENT, |display| display.scale_percent),
        }
    }

    pub fn under(state: &DesktopState, pointer: Point) -> Self {
        Self::of(
            state,
            state
                .outputs
                .iter()
                .position(|output| output.contains(pointer))
                .unwrap_or(0),
        )
    }

    pub fn scale(self) -> f32 {
        self.scale_percent as f32 / 100.0
    }

    pub fn device_x(self, logical: i32) -> i32 {
        self.device_offset(logical - self.output.x)
    }

    pub fn device_y(self, logical: i32) -> i32 {
        self.device_offset(logical - self.output.y)
    }

    pub fn device_offset(self, logical: i32) -> i32 {
        let units = i64::from(logical) * i64::from(SCENE_UNITS_PER_PIXEL);
        i32::try_from(scene_device_pixel(units, self.scale_percent)).unwrap_or(i32::MAX)
    }

    pub fn device_rect(self, x: i32, y: i32, width: i32, height: i32) -> SceneRect {
        let left = self.output.x * SCENE_UNITS_PER_PIXEL + self.device_units(x);
        let top = self.output.y * SCENE_UNITS_PER_PIXEL + self.device_units(y);
        SceneRect {
            x: left,
            y: top,
            width: self.device_units(x.saturating_add(width)) - self.device_units(x),
            height: self.device_units(y.saturating_add(height)) - self.device_units(y),
        }
    }

    pub fn device_units(self, device: i32) -> i32 {
        device_pixel_scene_units(device, self.scale_percent)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShellFont {
    pub face: Face,
    pub bundle_face: Option<FaceId>,
    pub size: f32,
    /// The room `push_text` fills below its `y`, in logical pixels. Layout
    /// centers labels against this rather than against a face metric, so a
    /// control keeps its height whatever the face reports.
    pub line_height: i32,
}

impl ShellFont {
    pub fn of(role: FaceRole, style: seeddesk_ui::appearance::theme::TextStyle) -> Self {
        Self {
            face: shell_face(role),
            bundle_face: seeddesk_ui::appearance::theme::current_bundle_face_id(role),
            size: seeddesk_ui::appearance::text_pixels(style.size),
            line_height: seeddesk_ui::appearance::metric(style.line_height),
        }
    }

    /// Effective verified bundled face identity, always suppressed on protected
    /// surfaces (`TrustedSurface`) even if a `ShellFont` was built earlier.
    pub(crate) fn effective_bundle_face(self) -> Option<FaceId> {
        if seeddesk_ui::appearance::TrustedSurface::active() {
            None
        } else {
            self.bundle_face
        }
    }
}

/// The face the shell sets `role` text in. DejaVu Sans is the shell's own
/// face, so a theme or a person naming it is drawn from the shell's own copy
/// and shares its glyphs.
fn shell_face(role: FaceRole) -> Face {
    match seeddesk_ui::appearance::face(role) {
        Face::DejavuSans => Face::Original,
        face => face,
    }
}

pub fn body_font() -> ShellFont {
    ShellFont::of(
        FaceRole::Interface,
        seeddesk_ui::appearance::theme::with(|theme| theme.typography.shell.body),
    )
}
pub fn heading_font() -> ShellFont {
    ShellFont::of(
        FaceRole::Heading,
        seeddesk_ui::appearance::theme::with(|theme| theme.typography.shell.body),
    )
}
pub fn detail_font() -> ShellFont {
    ShellFont::of(
        FaceRole::Interface,
        seeddesk_ui::appearance::theme::with(|theme| theme.typography.shell.detail),
    )
}
/// The bar's clock, its time over its date: the detail size, so the pair
/// fits the bar's height, set in the theme's face for numerals.
pub fn bar_clock_font() -> ShellFont {
    ShellFont::of(
        FaceRole::Display,
        seeddesk_ui::appearance::theme::with(|theme| theme.typography.shell.detail),
    )
}
pub fn lock_forecast_reading_font() -> ShellFont {
    ShellFont::of(
        FaceRole::Display,
        seeddesk_ui::appearance::theme::with(|theme| theme.typography.shell.reading),
    )
}
pub fn lock_clock_font() -> ShellFont {
    ShellFont::of(
        FaceRole::Display,
        seeddesk_ui::appearance::theme::with(|theme| theme.typography.shell.clock),
    )
}

/// Shared required font face read once per generation process so SeedDesk and Mutator share one
/// face; missing it is a hard failure reported before answering the broker's first request.
static SHELL_FONT_BYTES: LazyLock<Result<Vec<u8>, String>> = LazyLock::new(|| {
    let font_path = MUTATOR_FONT_PATH.display();
    std::fs::read(&*MUTATOR_FONT_PATH).map_err(|error| {
        format!(
            "required shell font {font_path} is unreadable: {error}. \
             Repair: {repair}. Verify: test -f {font_path}",
            repair = repair(&["interface-fonts"], false)
        )
    })
});

pub struct ShellFace {
    indexed: FontFace<'static>,
}

impl ShellFace {
    #[cfg(any(test, feature = "test-support"))]
    pub fn lookup_glyph_index(&self, character: char) -> u16 {
        self.indexed.glyph_index(character).unwrap_or(0)
    }
}

pub static SHELL_FONT: LazyLock<Result<ShellFace, String>> = LazyLock::new(|| {
    let bytes = SHELL_FONT_BYTES.as_ref().map_err(Clone::clone)?;
    FontFace::from_bytes(fonts::identity(bytes, 0), bytes, 0)
        .map(|indexed| ShellFace { indexed })
        .ok_or_else(|| {
            format!(
                "required shell font {} does not parse",
                MUTATOR_FONT_PATH.display()
            )
        })
});

static BUNDLED_FACES: [OnceLock<Result<ShellFace, String>>; Face::DRAWN.len()] =
    [const { OnceLock::new() }; Face::DRAWN.len()];

fn bundled_face(face: Face) -> Option<&'static Result<ShellFace, String>> {
    let bytes = face.proportional_bytes()?;
    Some(BUNDLED_FACES[face.drawn_index()?].get_or_init(|| {
        FontFace::from_bytes(fonts::identity(bytes, 0), bytes, 0)
            .map(|indexed| ShellFace { indexed })
            .ok_or_else(|| format!("bundled shell font {face:?} does not parse"))
    }))
}

pub fn verify_shell_font() -> Result<()> {
    if let Some(Err(error)) = bundled_face(Face::DejavuSerif) {
        bail!("The bundled DejaVu Serif interface font could not be read: {error}");
    }
    match SHELL_FONT.as_ref() {
        Ok(_) => Ok(()),
        Err(error) => bail!("{error}"),
    }
}

pub fn shell_font_for(face: Face) -> &'static ShellFace {
    bundled_face(face)
        .and_then(|parsed| parsed.as_ref().ok())
        .unwrap_or_else(|| {
            SHELL_FONT
                .as_ref()
                .expect("the shell font is verified before drawing")
        })
}

#[cfg(any(test, feature = "test-support"))]
pub fn shell_font() -> &'static ShellFace {
    shell_font_for(body_font().face)
}

fn with_shell_faces<R>(font: ShellFont, f: impl FnOnce(&[FontFace<'_>]) -> R) -> R {
    let bundled = font
        .effective_bundle_face()
        .and_then(seeddesk_ui::appearance::theme::cached_bundle_face_by_id);
    let selected = &shell_font_for(font.face).indexed;
    let own = &SHELL_FONT
        .as_ref()
        .expect("the shell font is verified")
        .indexed;
    let mut faces: Vec<FontFace<'_>> = Vec::with_capacity(8);
    if let Some(bundled_face) = bundled
        .as_ref()
        .and_then(seeddesk_ui::text_layout::OwnedFace::face)
    {
        faces.push(bundled_face);
    }
    if faces.first().map(|face| face.id) != Some(selected.id) {
        faces.push(selected.clone());
    }
    if !faces.iter().any(|face| face.id == own.id) {
        faces.push(own.clone());
    }
    faces.extend(fonts::fallbacks());
    f(&faces)
}

fn with_builtin_glyph_face<R>(
    face: Face,
    id: FaceId,
    f: impl FnOnce(&FontFace<'_>) -> R,
) -> Option<R> {
    let selected = &shell_font_for(face).indexed;
    let own = &SHELL_FONT
        .as_ref()
        .expect("the shell font is verified")
        .indexed;
    let resolved = if id == selected.id {
        selected
    } else if id == own.id {
        own
    } else {
        fonts::face(id)?
    };
    Some(f(resolved))
}

/// Distinguishes theme-bundled faces from built-in/system faces in the glyph
/// cache so a bundled font can never populate or satisfy a built-in /
/// `TrustedSurface` glyph lookup even under a hypothetical `FaceId` collision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum GlyphOrigin {
    BuiltIn,
    Bundled,
}

/// One glyph rasterized at one device size. Layout supplies its pen position;
/// `left` and `top` place the coverage box relative to that position.
pub struct ShellGlyph {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    /// Row-major coverage, one byte per device pixel, top row first.
    pub coverage: Vec<u8>,
    /// A colour glyph's own premultiplied RGBA over the same box, drawn as it
    /// is rather than in the text's colour. `coverage` then holds its alpha.
    pub color: Option<Vec<u8>>,
}

/// Caches rasterized glyphs by origin, face and device size because scene refreshes run on every
/// pointer motion; distinct sizes remain few (text roles times connected display scales).
#[derive(Default)]
pub struct GlyphCache {
    entries: HashMap<(GlyphOrigin, FaceId, u32, u16), Rc<ShellGlyph>>,
    bytes: usize,
}

impl GlyphCache {
    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// One complete line of text, tightly packed at one device size and color.
/// `left` and `top` place the image relative to the line's logical top-left
/// after that point has been mapped onto the output's device grid.
pub struct TextRaster {
    pub left: i32,
    pub top: i32,
    pub image: Arc<RasterImage>,
}

/// Keep logical size and scale separate; rounding device size can reuse wrong pixels.
pub type TextRasterKey = (Face, Option<FaceId>, u32, u32, [u8; 4]);

#[derive(Default)]
pub struct TextRasterCache {
    pub entries: HashMap<TextRasterKey, HashMap<String, Rc<TextRaster>>>,
    /// Keyed by LineLayout address; holding its Arc prevents address reuse while cached.
    pub lines: HashMap<(TextRasterKey, usize), (Arc<LineLayout>, Rc<TextRaster>)>,
    pub count: usize,
    pub bytes: usize,
}

impl TextRasterCache {
    pub fn clear(&mut self) {
        self.entries.clear();
        self.lines.clear();
        self.count = 0;
        self.bytes = 0;
    }

    fn admit(&mut self, bytes: usize) -> bool {
        if bytes > MAX_CACHED_TEXT_RASTER_BYTES {
            return false;
        }
        if self.count >= MAX_CACHED_TEXT_RASTERS
            || self.bytes.saturating_add(bytes) > MAX_CACHED_TEXT_RASTER_BYTES
        {
            self.clear();
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.count += 1;
        true
    }
}

/// Bounded against unbounded client-chosen menu entries (shell-only labels need a few hundred
/// across role sizes times display scales).
/// Clearing the whole cache at the bound instead of single-entry eviction is deliberate: active
/// desktop glyphs repopulate within the same frame.
pub const MAX_CACHED_GLYPHS: usize = 4096;
pub const MAX_CACHED_GLYPH_BYTES: usize = 16 * 1024 * 1024;
/// Bounded by both count and bytes because client-chosen window titles are unbounded over a
/// session; whole-cache clearing lets visible labels repopulate during the same composition.
pub const MAX_CACHED_TEXT_RASTERS: usize = 1024;
pub const MAX_CACHED_TEXT_RASTER_BYTES: usize = 32 * 1024 * 1024;

/// Caches full-line widths queried on every event (per-character measurement was a third of shell
/// composition cost).
/// Bounded and cleared as one unit against unbounded client window titles; visible labels
/// re-measure in the same composition.
pub const MAX_CACHED_TEXT_WIDTHS: usize = 4096;

/// Face identity and quantized pixel size bucket for [`TextWidthCache`].
pub type TextWidthFaceKey = (Face, Option<FaceId>, u32);

/// Keyed by the face as well as the size, because the faces the shell sets
/// text in write the same words at the same size to different widths and
/// nothing but this key stands between a swapped face and a stale answer.
#[derive(Default)]
pub struct TextWidthCache {
    pub entries: HashMap<TextWidthFaceKey, HashMap<String, Arc<LineLayout>>>,
    pub bytes: usize,
    pub count: usize,
}

impl TextWidthCache {
    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
        self.count = 0;
    }
}

thread_local! {
    pub static GLYPHS: RefCell<GlyphCache> = RefCell::new(GlyphCache::default());
    pub static TEXT_RASTERS: RefCell<TextRasterCache> = RefCell::new(TextRasterCache::default());
    pub static TEXT_WIDTHS: RefCell<TextWidthCache> = RefCell::new(TextWidthCache::default());
}

/// The immutable logical line shared by measurement, painting and editors.
/// Source bytes and cluster indices remain unchanged by visual reordering.
pub fn shell_line(font: ShellFont, text: &str) -> Arc<LineLayout> {
    let key = (font.face, font.effective_bundle_face(), font.size.to_bits());
    if let Some(line) = TEXT_WIDTHS.with(|cache| {
        cache
            .borrow()
            .entries
            .get(&key)
            .and_then(|lines| lines.get(text).cloned())
    }) {
        return line;
    }
    let line = Arc::new(uncached_shell_line(font, text));
    let bytes = text
        .len()
        .saturating_add(
            line.glyphs.capacity() * std::mem::size_of::<text_layout::PositionedGlyph>(),
        )
        .saturating_add(line.clusters.capacity() * std::mem::size_of::<text_layout::Cluster>())
        .saturating_add(line.carets.capacity() * std::mem::size_of::<text_layout::CaretStop>());
    const MAX_LAYOUT_BYTES: usize = 8 * 1024 * 1024;
    if bytes <= MAX_LAYOUT_BYTES {
        TEXT_WIDTHS.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.count >= MAX_CACHED_TEXT_WIDTHS
                || cache.bytes.saturating_add(bytes) > MAX_LAYOUT_BYTES
            {
                cache.clear();
            }
            cache.count += 1;
            cache.bytes += bytes;
            cache
                .entries
                .entry(key)
                .or_default()
                .insert(text.to_owned(), Arc::clone(&line));
        });
    }
    line
}

/// One finalized display row, retaining its original source range. A cut mark
/// belongs to a derived display paragraph whose preceding source is unchanged;
/// it never enters the filename, notification, clipboard or exported state.
pub struct ShellTextRow {
    pub source: std::ops::Range<usize>,
    pub line: Arc<LineLayout>,
    pub marked: bool,
    /// The text `line` was shaped from, which its byte ranges index: the
    /// whole paragraph, or for a marked row the paragraph cut short with the
    /// mark.
    pub text: Arc<str>,
}

impl ShellTextRow {
    /// What a copy of this row takes: a marked row stands for everything of
    /// its paragraph from where it begins.
    pub fn whole<'a>(&self, paragraph: &'a str) -> Option<&'a str> {
        self.marked.then(|| &paragraph[self.source.start..])
    }
}

type RowKey = (Face, Option<FaceId>, u32, i32, usize, Option<usize>);
#[derive(Default)]
struct RowCache {
    entries: HashMap<RowKey, HashMap<String, Arc<Vec<ShellTextRow>>>>,
    count: usize,
    bytes: usize,
}

thread_local! {
    static TEXT_ROWS: RefCell<RowCache> = RefCell::new(RowCache::default());
    /// The person's forms for Chinese characters, from Language & Region.
    static PREFERRED_HAN: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
}

/// Adopt the person's forms for Chinese characters before painting. Every
/// cached layout and text raster was shaped with the previous forms, so a
/// change empties them all.
pub fn adopt_preferred_han(language: Option<&'static str>) {
    if PREFERRED_HAN.with(|preferred| preferred.replace(language)) != language {
        TEXT_WIDTHS.with(|cache| cache.borrow_mut().clear());
        TEXT_RASTERS.with(|cache| cache.borrow_mut().clear());
        TEXT_ROWS.with(|cache| *cache.borrow_mut() = RowCache::default());
    }
}
pub fn shell_language() -> text_layout::Language<'static> {
    text_layout::Language {
        declared: None,
        preferred_han: PREFERRED_HAN.with(std::cell::Cell::get),
    }
}

/// Wrap with original paragraph direction/isolate context, then keep the exact
/// finalized layouts for drawing. Device scale and output origin are placement
/// inputs, so another output reuses these logical rows without reshaping them.
pub fn shell_text_rows(
    font: ShellFont,
    text: &str,
    width: i32,
    lines: usize,
) -> Arc<Vec<ShellTextRow>> {
    text_rows(font, text, width, lines, None)
}

/// Like shell_text_rows, but middle-cuts the last row before text[end..] so file extensions stay
/// visible (or keeps the longest fitting ending if text[end..] exceeds a row); None end cuts at row
/// end.
pub fn shell_text_rows_keeping_end(
    font: ShellFont,
    text: &str,
    width: i32,
    lines: usize,
    end: Option<usize>,
) -> Arc<Vec<ShellTextRow>> {
    let end = end.filter(|&end| end > 0 && end < text.len() && text.is_char_boundary(end));
    text_rows(font, text, width, lines, end)
}

fn row_keeping_end(
    font: ShellFont,
    faces: &[FontFace<'_>],
    text: &str,
    source: std::ops::Range<usize>,
    width: i32,
    end: usize,
) -> Option<(usize, LineLayout, Arc<str>)> {
    let width = width as f32;
    let shape = |head: usize, tail: usize| {
        let display: Arc<str> = Arc::from(format!(
            "{}{LABEL_CUT_MARK}{}",
            &text[..head],
            &text[tail..]
        ));
        let paragraph = text_layout::Paragraph::new(Arc::clone(&display), Direction::Auto);
        let line = paragraph.shape_range(
            source.start..paragraph.text().len(),
            faces,
            font.size,
            shell_language(),
        )?;
        Some((line, display))
    };
    let fits = |head: usize, tail: usize| {
        shape(head, tail).is_some_and(|(line, _)| line.width.round() <= width)
    };
    // The ending begins no earlier than this row, so nothing drawn on the
    // rows above is drawn again after the mark.
    let tail = if end >= source.start && fits(source.start, end) {
        end
    } else {
        let bounds: Vec<usize> = text_layout::grapheme_boundaries(text)
            .into_iter()
            .filter(|&bound| bound > source.start && bound < text.len())
            .collect();
        let (mut lo, mut hi) = (0, bounds.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if fits(source.start, bounds[mid]) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        *bounds.get(lo)?
    };
    let room = source.start..source.end.min(tail);
    let head = text_layout::fitting_prefix(&text[room.clone()], width, |part| {
        shape(room.start + part.len(), tail).map_or(f32::NAN, |(line, _)| line.width.round())
    });
    let head = room.start + head;
    let (line, display) = shape(head, tail)?;
    (line.width.round() <= width).then_some((head, line, display))
}

fn text_rows(
    font: ShellFont,
    text: &str,
    width: i32,
    lines: usize,
    keep_end: Option<usize>,
) -> Arc<Vec<ShellTextRow>> {
    let key = (
        font.face,
        font.effective_bundle_face(),
        font.size.to_bits(),
        width,
        lines,
        keep_end,
    );
    if let Some(rows) = TEXT_ROWS.with(|cache| {
        cache
            .borrow()
            .entries
            .get(&key)
            .and_then(|entries| entries.get(text).cloned())
    }) {
        return rows;
    }
    let mut rows = Vec::new();
    if width > 0 && lines > 0 && !text.is_empty() {
        with_shell_faces(font, |faces| {
            let source_text: Arc<str> = Arc::from(text);
            let paragraph = text_layout::Paragraph::new(Arc::clone(&source_text), Direction::Auto);
            let ranges = paragraph.wrap_ranges(width as f32, |range| {
                paragraph
                    .shape_range(range, faces, font.size, shell_language())
                    .map_or(f32::NAN, |line| line.width.round())
            });
            for (index, mut source) in ranges.into_iter().take(lines).enumerate() {
                let marked = index + 1 == lines && source.end < text.len();
                let line = if let Some(end) = keep_end.filter(|_| marked) {
                    let Some((head, line, display)) =
                        row_keeping_end(font, faces, text, source.clone(), width, end)
                    else {
                        break;
                    };
                    source.end = head;
                    (line, display)
                } else if marked {
                    let mut fitted = None;
                    let end =
                        text_layout::fitting_prefix(&text[source.clone()], width as f32, |part| {
                            let end = source.start + part.len();
                            let display: Arc<str> =
                                Arc::from(format!("{}{LABEL_CUT_MARK}", &text[..end]));
                            let paragraph =
                                text_layout::Paragraph::new(Arc::clone(&display), Direction::Auto);
                            let Some(line) = paragraph.shape_range(
                                source.start..paragraph.text().len(),
                                faces,
                                font.size,
                                shell_language(),
                            ) else {
                                return f32::NAN;
                            };
                            let measured = line.width.round();
                            if measured <= width as f32 {
                                fitted = Some((end, line, display));
                            }
                            measured
                        });
                    if end == 0 {
                        break;
                    }
                    source.end = source.start + end;
                    let Some((end, line, display)) =
                        fitted.filter(|(end, _, _)| *end == source.end)
                    else {
                        break;
                    };
                    debug_assert_eq!(end, source.end);
                    (line, display)
                } else {
                    let Some(line) =
                        paragraph.shape_range(source.clone(), faces, font.size, shell_language())
                    else {
                        break;
                    };
                    if line.width.round() > width as f32 {
                        break;
                    }
                    (line, Arc::clone(&source_text))
                };
                let (line, shaped) = line;
                rows.push(ShellTextRow {
                    source,
                    line: Arc::new(line),
                    marked,
                    text: shaped,
                });
            }
        });
    }
    let bytes = text
        .len()
        .saturating_add(rows.capacity() * std::mem::size_of::<ShellTextRow>())
        .saturating_add(
            rows.iter()
                .map(|row| {
                    row.line.glyphs.capacity() * std::mem::size_of::<text_layout::PositionedGlyph>()
                        + row.line.clusters.capacity() * std::mem::size_of::<text_layout::Cluster>()
                        + row.line.carets.capacity() * std::mem::size_of::<text_layout::CaretStop>()
                })
                .sum::<usize>(),
        );
    let rows = Arc::new(rows);
    const MAX_ROW_BYTES: usize = 8 * 1024 * 1024;
    if bytes <= MAX_ROW_BYTES {
        TEXT_ROWS.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.count >= 1024 || cache.bytes.saturating_add(bytes) > MAX_ROW_BYTES {
                *cache = RowCache::default();
            }
            cache.count += 1;
            cache.bytes += bytes;
            cache
                .entries
                .entry(key)
                .or_default()
                .insert(text.to_owned(), Arc::clone(&rows));
        });
    }
    rows
}

/// Sensitive local responses and transient preedit never enter a text cache.
pub fn uncached_shell_line(font: ShellFont, text: &str) -> LineLayout {
    with_shell_faces(font, |faces| {
        text_layout::shape_line(text, faces, font.size, Direction::Auto, shell_language())
    })
}

pub fn text_width(font: ShellFont, text: &str) -> i32 {
    shell_line(font, text).width.round() as i32
}

/// A mask's top is relative to the common baseline; it is never used to
/// advance the pen. Advances and offsets come exclusively from LineLayout.
pub fn indexed_glyph(face: Face, id: FaceId, glyph: u16, size: f32) -> Option<Rc<ShellGlyph>> {
    let bundled = if seeddesk_ui::appearance::TrustedSurface::active() {
        None
    } else {
        seeddesk_ui::appearance::theme::cached_bundle_face_by_id(id)
    };
    let origin = if bundled.is_some() {
        GlyphOrigin::Bundled
    } else {
        GlyphOrigin::BuiltIn
    };
    let key = (origin, id, size.to_bits(), glyph);
    if let Some(mask) = GLYPHS.with(|cache| cache.borrow().entries.get(&key).cloned()) {
        return Some(mask);
    }
    let _measured = measured(SAMPLE_GLYPH_RASTERIZE);
    let mut mask = match bundled {
        Some(bundled) => {
            let font_face = bundled.face()?;
            text_layout::raster::rasterize(&font_face, glyph, size)?
        }
        None => with_builtin_glyph_face(face, id, |font_face| {
            text_layout::raster::rasterize(font_face, glyph, size)
        })??,
    };
    for sample in &mut mask.mask {
        *sample = quantized_coverage(*sample);
    }
    let glyph = Rc::new(ShellGlyph {
        left: mask.left,
        top: mask.top,
        width: mask.width,
        height: mask.height,
        coverage: mask.mask,
        color: mask
            .color
            .map(|color| color.into_iter().map(quantized_channel).collect()),
    });
    let bytes = glyph.coverage.len() + glyph.color.as_ref().map_or(0, Vec::len);
    GLYPHS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.entries.len() >= MAX_CACHED_GLYPHS
            || cache.bytes.saturating_add(bytes) > MAX_CACHED_GLYPH_BYTES
        {
            cache.clear();
        }
        cache.bytes += bytes;
        cache.entries.insert(key, Rc::clone(&glyph));
    });
    Some(glyph)
}

/// Test adapter for existing scalar mask comparisons. Production painters
/// consume the complete shaped line and its positions.
#[cfg(any(test, feature = "test-support"))]
pub fn shell_glyph(face: Face, size: f32, character: char) -> Rc<ShellGlyph> {
    let font = ShellFont {
        face,
        bundle_face: None,
        size,
        line_height: 0,
    };
    with_shell_faces(font, |faces| {
        let indexed = faces
            .iter()
            .find(|font| font.glyph_index(character).is_some())
            .unwrap_or(&faces[0]);
        let id = indexed.glyph_index(character).unwrap_or(0);
        let mask = indexed_glyph(face, indexed.id, id, size);
        let ascent = indexed
            .line_metrics(size)
            .map_or(0.0, |metrics| metrics.ascent);
        Rc::new(mask.map_or(
            ShellGlyph {
                left: 0,
                top: 0,
                width: 0,
                height: 0,
                coverage: Vec::new(),
                color: None,
            },
            |mask| ShellGlyph {
                left: mask.left,
                top: ascent.round() as i32 + mask.top,
                width: mask.width,
                height: mask.height,
                coverage: mask.coverage.clone(),
                color: mask.color.clone(),
            },
        ))
    })
}

/// Positions a logical shaped line on the output's device grid. Both image
/// and coverage-run painters use this exact adapter, including fallback baselines.
pub fn positioned_shell_glyphs<'a>(
    font: ShellFont,
    line: &'a LineLayout,
    grid: OutputGrid,
) -> impl Iterator<Item = (i32, i32, Rc<ShellGlyph>)> + 'a {
    let scale = grid.scale();
    line.glyphs.iter().filter_map(move |g| {
        let mask = indexed_glyph(font.face, g.face, g.glyph, font.size * scale)?;
        let x = (g.x * scale).round() as i32 + mask.left;
        let y = ((line.ascent + g.y) * scale).round() as i32 + mask.top;
        Some((x, y, mask))
    })
}

/// Rasterizes and caches one line as premultiplied RGBA keyed by pixel-affecting inputs only;
/// placement is intentionally omitted so moving or reusing the line on another same-scale output
/// avoids re-rasterizing or re-uploading.
pub fn text_raster(
    font: ShellFont,
    text: &str,
    rgba: [u8; 4],
    grid: OutputGrid,
) -> Option<Rc<TextRaster>> {
    if text.is_empty() {
        return None;
    }
    let rgba = seeddesk_ui::appearance::presented_rgba(rgba, seeddesk_ui::appearance::Ink::Text);
    let key = (
        font.face,
        font.effective_bundle_face(),
        font.size.to_bits(),
        grid.scale_percent,
        rgba,
    );
    if let Some(raster) = TEXT_RASTERS.with(|cache| {
        cache
            .borrow()
            .entries
            .get(&key)
            .and_then(|entries| entries.get(text))
            .cloned()
    }) {
        return Some(raster);
    }

    let line = shell_line(font, text);
    let raster = rasterized_line(font, &line, rgba, grid)?;
    TEXT_RASTERS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.admit(raster.image.pixels.len().saturating_add(text.len())) {
            cache
                .entries
                .entry(key)
                .or_default()
                .insert(text.to_owned(), Rc::clone(&raster));
        }
    });
    Some(raster)
}

/// Like text_raster for a pre-shaped paragraph row, preserving paragraph glyph order that reshaping
/// the isolated row would break for mixed-direction text; cached by that LineLayout.
pub fn line_raster(
    font: ShellFont,
    line: &Arc<LineLayout>,
    rgba: [u8; 4],
    grid: OutputGrid,
) -> Option<Rc<TextRaster>> {
    if line.glyphs.is_empty() {
        return None;
    }
    let rgba = seeddesk_ui::appearance::presented_rgba(rgba, seeddesk_ui::appearance::Ink::Text);
    let key = (
        (
            font.face,
            font.effective_bundle_face(),
            font.size.to_bits(),
            grid.scale_percent,
            rgba,
        ),
        Arc::as_ptr(line) as usize,
    );
    if let Some(raster) = TEXT_RASTERS.with(|cache| {
        cache
            .borrow()
            .lines
            .get(&key)
            .map(|(_, raster)| Rc::clone(raster))
    }) {
        return Some(raster);
    }
    let raster = rasterized_line(font, line, rgba, grid)?;
    TEXT_RASTERS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.admit(raster.image.pixels.len()) {
            cache
                .lines
                .insert(key, (Arc::clone(line), Rc::clone(&raster)));
        }
    });
    Some(raster)
}

fn rasterized_line(
    font: ShellFont,
    line: &LineLayout,
    rgba: [u8; 4],
    grid: OutputGrid,
) -> Option<Rc<TextRaster>> {
    let _measured = measured(SAMPLE_TEXT_RASTERIZE);
    let mut glyphs = Vec::with_capacity(line.glyphs.len());
    let mut bounds: Option<(i32, i32, i32, i32)> = None;
    for (x, y, glyph) in positioned_shell_glyphs(font, line, grid) {
        if glyph.width <= 0
            || glyph.height <= 0
            || !glyph.coverage.iter().copied().any(|sample| sample != 0)
        {
            continue;
        }
        let right = x.saturating_add(glyph.width);
        let bottom = y.saturating_add(glyph.height);
        bounds = Some(bounds.map_or(
            (x, y, right, bottom),
            |(left, top, old_right, old_bottom)| {
                (
                    left.min(x),
                    top.min(y),
                    old_right.max(right),
                    old_bottom.max(bottom),
                )
            },
        ));
        glyphs.push((x, y, glyph));
    }
    let (left, top, right, bottom) = bounds?;
    let width = right.checked_sub(left)?;
    let height = bottom.checked_sub(top)?;
    let pixel_count = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;
    if width > i32::try_from(MAX_RASTER_IMAGE_EXTENT).expect("raster extent fits i32")
        || height > i32::try_from(MAX_RASTER_IMAGE_EXTENT).expect("raster extent fits i32")
        || pixel_count > MAX_RASTER_IMAGE_PIXELS
    {
        return None;
    }
    let mut pixels = vec![0_u8; pixel_count.checked_mul(4)?];
    let stride = usize::try_from(width).expect("positive raster width fits usize");
    for (glyph_x, glyph_y, glyph) in glyphs {
        let glyph_stride = usize::try_from(glyph.width).expect("positive glyph width fits usize");
        if let Some(color) = &glyph.color {
            for (row, colours) in color.chunks(glyph_stride * 4).enumerate() {
                let row = i32::try_from(row).expect("glyph row fits i32");
                for (column, pixel) in colours.as_chunks::<4>().0.iter().enumerate() {
                    if pixel[3] == 0 {
                        continue;
                    }
                    let column = i32::try_from(column).expect("glyph column fits i32");
                    let image_x = usize::try_from(glyph_x + column - left)
                        .expect("glyph colour stays in raster bounds");
                    let image_y = usize::try_from(glyph_y + row - top)
                        .expect("glyph colour stays in raster bounds");
                    let offset = (image_y * stride + image_x) * 4;
                    blend_premultiplied_pixel(&mut pixels[offset..offset + 4], *pixel);
                }
            }
            continue;
        }
        for (row, samples) in glyph.coverage.chunks(glyph_stride).enumerate() {
            let row = i32::try_from(row).expect("glyph row fits i32");
            for (column, coverage) in samples.iter().copied().enumerate() {
                if coverage == 0 {
                    continue;
                }
                let column = i32::try_from(column).expect("glyph column fits i32");
                let image_x = usize::try_from(glyph_x + column - left)
                    .expect("glyph coverage stays in raster bounds");
                let image_y = usize::try_from(glyph_y + row - top)
                    .expect("glyph coverage stays in raster bounds");
                let offset = (image_y * stride + image_x) * 4;
                blend_premultiplied_pixel(
                    &mut pixels[offset..offset + 4],
                    premultiplied_rgba(rgba, coverage),
                );
            }
        }
    }
    let width = u32::try_from(width).expect("bounded raster width fits u32");
    let height = u32::try_from(height).expect("bounded raster height fits u32");
    let id = raster_image_identity(width, height, &pixels);
    Some(Rc::new(TextRaster {
        left,
        top,
        image: Arc::new(RasterImage {
            id,
            width,
            height,
            pixels: Arc::from(pixels),
        }),
    }))
}

pub fn premultiplied_rgba(rgba: [u8; 4], alpha: u8) -> [u8; 4] {
    let alpha = u16::from(alpha);
    let scale = |channel: u8| {
        u8::try_from((u16::from(channel) * alpha + 127) / 255).expect("scaled channel fits u8")
    };
    [
        scale(rgba[0]),
        scale(rgba[1]),
        scale(rgba[2]),
        u8::try_from(alpha).expect("coverage alpha fits u8"),
    ]
}

/// Quantizes a color glyph channel to 4 bits so neighboring gradient pixels merge into shared runs
/// across both painters; monotonic mapping ensures no channel exceeds its alpha.
fn quantized_channel(channel: u8) -> u8 {
    (channel & 0xf0) | (channel >> 4)
}
#[cfg(any(test, feature = "test-support"))]
pub fn text_row_cache_count() -> usize {
    TEXT_ROWS.with(|cache| cache.borrow().count)
}

/// Samples per pixel axis used by both sampled art and glyph coverage quantization.
pub const COVERAGE_SAMPLES: i32 = 4;
pub const COVERAGE_LEVELS: u32 = (COVERAGE_SAMPLES * COVERAGE_SAMPLES) as u32 + 1;

/// One cut marker shared by fitted and wrapped shell labels.
pub const LABEL_CUT_MARK: &str = "..";

/// Rounds 256-level font/icon coverage onto COVERAGE_LEVELS so anti-aliased edges merge into
/// horizontal runs instead of emitting one scene element per pixel.
/// Preserves 0 and 255 exactly (so nothing disappears or stops being solid) and shifts partial
/// coverage by at most half a level.
pub fn quantized_coverage(coverage: u8) -> u8 {
    let steps = COVERAGE_LEVELS - 1;
    // The same arithmetic `pixel_coverage` performs, so a rounded edge lands
    // on values the shell's own sampled art already produces rather than
    // beside them.
    let level = (u32::from(coverage) * steps + 127) / 255;
    u8::try_from(level * 255 / steps).expect("a coverage level is a fraction of 255")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shell_shaping_keeps_source_graphemes_and_fallback_glyph_indices() {
        let text = "ffi e\u{301} مرحبا नमस्ते 中文 👩\u{200d}🚀";
        let font = body_font();
        let line = shell_line(font, text);
        assert_eq!(line.source_len, text.len());
        let boundaries = text_layout::grapheme_boundaries(text);
        for glyph in &line.glyphs {
            assert!(
                glyph.glyph != 0
                    && boundaries.contains(&glyph.source.start)
                    && boundaries.contains(&glyph.source.end),
                "glyph={glyph:?}; boundaries={boundaries:?}"
            );
        }
        assert!(line
            .clusters
            .iter()
            .all(|cluster| boundaries.contains(&cluster.source.start)
                && boundaries.contains(&cluster.source.end)));
        for id in [fonts::CJK, fonts::DEVANAGARI, fonts::EMOJI] {
            assert!(line.glyphs.iter().any(|glyph| glyph.face == id));
            assert!(
                line.glyphs
                    .iter()
                    .filter(|glyph| glyph.face == id)
                    .any(|glyph| {
                        indexed_glyph(font.face, glyph.face, glyph.glyph, font.size)
                            .is_some_and(|mask| mask.coverage.iter().any(|alpha| *alpha != 0))
                    }),
                "fallback glyph indices actually reach pixels"
            );
        }
        assert!(shell_line(font, "ffi").glyphs.len() < 3);
        assert_eq!(text_width(font, text), line.width.round() as i32);
        assert!(Arc::ptr_eq(&line, &shell_line(font, text)));
    }

    #[test]
    fn shell_text_uses_bundled_font_falls_back_on_bad_bytes_and_isolates_trusted_surfaces() {
        use seeddesk_ui::appearance::theme::bundle::{
            BundleAsset, BundleAssetKind, BundleFonts, ThemeBundleSpec, BUNDLE_SCHEMA,
        };
        use seeddesk_ui::appearance::theme::{
            bundle_assets, repository, Published, Theme, ThemeName,
        };
        use seeddesk_ui::appearance::{adopt, Accent, Snapshot, TrustedSurface};

        let home = std::env::temp_dir().join(format!(
            "seeddesk-shell-paint-font-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&home);
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let mut custom_bytes = fonts::orbitron_bytes().to_vec();
        custom_bytes.extend_from_slice(b"SHLL");
        let sha = bundle_assets::sha256_hex(&custom_bytes);
        let repo = "demo";
        let theme_id = "shellfont";
        let bundle_root = repository::bundle_dir(&home, repo, theme_id, commit);
        std::fs::create_dir_all(bundle_root.join("assets")).unwrap();
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt builds the fixture before anything reads it
        std::fs::write(bundle_root.join("assets/custom.ttf"), &custom_bytes).unwrap();

        let reference = repository::reference(repo, theme_id).unwrap();
        let mut theme = Theme::original();
        theme.name = reference.clone();
        theme.label = "ShellFont".into();
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: vec![BundleAsset {
                id: "ui-font".into(),
                kind: BundleAssetKind::Font,
                path: "assets/custom.ttf".into(),
                sha256: sha,
                max_bytes: custom_bytes.len() as u64,
            }],
            materials: Vec::new(),
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts {
                interface: Some("ui-font".into()),
                heading: None,
                display: None,
                monospace: None,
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

        let mut snap = Snapshot::default();
        snap.preferences.theme = ThemeName::new(&reference).unwrap();
        snap.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme: theme.clone(),
        }));
        adopt(snap.clone());

        let grid = OutputGrid {
            output: Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            },
            scale_percent: 100,
        };
        let font = body_font();
        let bundle_id = font.bundle_face.expect("body_font resolves bundled face");
        let line = shell_line(font, "12345");
        assert!(line.glyphs.iter().all(|g| g.face == bundle_id));
        let bundled_raster = text_raster(font, "12345", [255, 255, 255, 255], grid)
            .expect("bundled font rasterizes");

        // Protected surface (TrustedSurface) MUST ignore bundled fonts even with a pre-built ShellFont.
        assert!(fonts::is_bundle_face_id(bundle_id));
        let builtin_face = &shell_font_for(Face::Original).indexed;
        assert!(!fonts::is_bundle_face_id(builtin_face.id));
        assert_ne!(bundle_id, builtin_face.id);

        // Even if a forged glyph entry were planted in the bundled partition
        // under a built-in face's exact FaceId, built-in / TrustedSurface
        // lookups must never read from the bundled partition.
        let glyph_a = builtin_face.glyph_index('A').expect("built-in 'A' glyph");
        let forged = Rc::new(ShellGlyph {
            left: 77,
            top: 88,
            width: 1,
            height: 1,
            coverage: vec![0xaa],
            color: None,
        });
        GLYPHS.with(|cache| {
            cache.borrow_mut().entries.insert(
                (
                    GlyphOrigin::Bundled,
                    builtin_face.id,
                    16.0_f32.to_bits(),
                    glyph_a,
                ),
                Rc::clone(&forged),
            );
        });
        {
            let _trusted = TrustedSurface::enter();
            let trusted_glyph = indexed_glyph(Face::Original, builtin_face.id, glyph_a, 16.0)
                .expect("built-in glyph");
            assert!(!Rc::ptr_eq(&trusted_glyph, &forged));
            assert_ne!(trusted_glyph.left, 77);
            assert!(body_font().bundle_face.is_none());
            let trusted_line = shell_line(font, "12345");
            assert!(trusted_line.glyphs.iter().all(|g| g.face != bundle_id));
            let trusted_raster = text_raster(font, "12345", [255, 255, 255, 255], grid)
                .expect("trusted surface rasterizes Original");
            assert_ne!(bundled_raster.image.id, trusted_raster.image.id);
        }

        // Corrupt font bytes on disk (SHA mismatch) fall back gracefully to Original without panic.
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt builds the fixture before anything reads it
        std::fs::write(bundle_root.join("assets/custom.ttf"), b"not a font").unwrap();
        let mut bad_theme = theme;
        bad_theme.bundle.as_mut().unwrap().assets[0].sha256 = "f".repeat(64);
        let mut bad_avail = (*previous_available).clone();
        bad_avail.themes.push(repository::AvailableTheme {
            reference: reference.clone(),
            repository: Some("demo".into()),
            commit: Some(commit.into()),
            preview_owner: None,
            request: None,
            theme: Arc::new(bad_theme.clone()),
        });
        repository::adopt_available(Arc::new(bad_avail));
        snap.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme: bad_theme,
        }));
        adopt(snap);
        assert!(body_font().bundle_face.is_none());
        assert!(text_raster(body_font(), "12345", [255, 255, 255, 255], grid).is_some());

        adopt(Snapshot::default());
        repository::adopt_bundle_home(previous_home);
        repository::adopt_available(previous_available);
        let _ = std::fs::remove_dir_all(&home);
    }
}

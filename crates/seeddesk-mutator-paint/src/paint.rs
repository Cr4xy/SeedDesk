use crate::markdown::Emphasis;
use crate::{themed, themed_fraction, themed_metric};
use anyhow::{bail, Context, Result};
use seeddesk_core::icon;
use seeddesk_ui::appearance::theme::{Face, FaceRole};
use seeddesk_ui::appearance::{text_pixels, Ink};
use seeddesk_ui::hover_tint_channel;
use std::sync::Mutex;
use std::{
    ops::{Deref, Range},
    sync::{Arc, OnceLock},
    time::Duration,
};

mod damage;
pub use seeddesk_ui::text_layout::visibility as glyph_bounds;
mod glyph_cache;
mod gpu_glyph;
pub mod gpu_scene;
pub mod shaped;
pub mod shown_text;
pub mod skin_painter;
pub mod text_layout;
pub use damage::*;
use glyph_cache::{GlyphFace, GlyphRasters, Metrics, Run};
pub use skin_painter::CanvasPainter;
#[cfg(any(test, feature = "test-support"))]
pub use skin_painter::{WINDOW_CONTROL_GLYPH, WINDOW_CONTROL_STROKE};

/// The width of the scrollbar beside a scrolled band, whose half also rounds
/// the ends of its track and thumb.
pub fn scrollbar_width() -> i32 {
    themed_metric(|spacing| spacing.window.scrollbar_width)
}
/// The shortest thumb a scrollbar draws, so a long conversation still shows a
/// visible marker rather than a sliver.
pub const SCROLLBAR_MIN_THUMB: i32 = 24;
/// How far past each side of a scrollbar's track a press still takes hold of
/// it. Six pixels is thinner than a hand aims, and the margin a track stands
/// in is drawn empty, so the reach costs nothing behind it.
pub const SCROLLBAR_GRIP: i32 = 4;
pub fn input_line_height() -> i32 {
    caret_height()
}
/// How long the caret stays visible, and then hidden, between blinks.
pub const CARET_BLINK_PHASE: Duration = Duration::from_millis(530);
/// One full thinking bounce (1100ms) quantized into 33 steps (30 Hz). Repaints once per step only
/// while the active conversation is on screen, costing zero frames between steps.
pub const THINKING_CYCLE: Duration = Duration::from_millis(1100);
pub const THINKING_CYCLE_STEPS: u64 = 33;
/// Cycle share each dot spends hopping (0.42) and per-dot takeoff stagger (0.12). Together they
/// leave the last third of each cycle at rest so the bounce reads as a pausing wave rather than a
/// treadmill.
pub const THINKING_HOP_SPAN: f32 = 0.42;
pub const THINKING_DOT_STAGGER: f32 = 0.12;
/// Thinking speech-bubble pill and left-shoulder tail scale with text size so smaller multi-chat
/// transcript panes shrink the dots and tail together with the pill instead of crowding or
/// protruding.
pub fn thinking_bubble_width() -> i32 {
    themed_metric(|spacing| spacing.window.thinking_bubble_width)
}
pub fn thinking_bubble_height() -> i32 {
    themed_metric(|spacing| spacing.window.thinking_bubble_height)
}
pub fn thinking_tail_drop() -> i32 {
    seeddesk_ui::appearance::metric(8)
}
pub fn thinking_tail_rounding() -> f32 {
    text_pixels(themed_fraction(|shape| shape.window.thinking_tail))
}
pub fn thinking_dot_radius() -> f32 {
    text_pixels(themed_fraction(|shape| shape.window.thinking_dot))
}
pub fn thinking_dot_spacing() -> f32 {
    text_pixels(13.0)
}
pub fn thinking_dot_left() -> f32 {
    thinking_bubble_width() as f32 / 2.0 - thinking_dot_spacing()
}
/// How far above its resting row the top of a hop carries a dot's center,
/// and that resting row: the one leaving a dot exactly as much room over its
/// head at the top of the hop as it has under its feet at rest.
pub fn thinking_dot_rise() -> f32 {
    text_pixels(6.0)
}
pub fn thinking_dot_rest() -> f32 {
    (thinking_bubble_height() as f32 + thinking_dot_rise()) / 2.0
}
/// How much of its accent a dot keeps while it rests. It comes to the full
/// color at the top of its hop, so the wave carries light along the bubble as
/// well as motion.
pub const THINKING_DOT_RESTING_TONE: f32 = 0.62;
pub fn thinking_bubble_color() -> Color {
    themed(|palette| palette.window.thinking_bubble)
}
/// Max message-field rows for a picture (3 keeps screenshots recognizable alongside a text line in
/// INPUT_MAX_ROWS). Wide pictures only occupy the rows their aspect ratio needs rather than
/// reserving all three.
pub const PICTURE_ROWS: i32 = 3;
/// The widest a picture is drawn in the field, in logical pixels. A wider
/// picture than this is tall keeps its shape and gives up height instead.
pub const PICTURE_MAX_WIDTH: i32 = 190;
pub const PICTURE_INSET: i32 = 3;
/// What a picture with transparent pixels is drawn over. A thumbnail holds no
/// alpha of its own, so the field's own fill is composited into it once, when
/// the picture is decoded, rather than at every frame.
pub fn picture_backing_color() -> Color {
    themed(|palette| palette.window.picture_backing)
}
/// Structural bound on one-line fitted labels so zero-advance combining marks cannot make huge
/// strings appear to fit and force every redraw to copy and rasterize them.
pub const MAX_FITTED_TEXT_CHARACTERS: usize = 8 * 1024;
pub static PICTURE_DECODE_LOCK: Mutex<()> = Mutex::new(());
/// Decode bounds matching File Explorer previews: refuses oversized PNG headers before allocating
/// row buffers (preventing multi-GB decompression bombs) while keeping QHD, ultrawide, and 4K
/// screenshots unscaled.
pub const CHAT_PICTURE_DECODE_LIMITS: icon::PngLimits = icon::PngLimits {
    max_edge: 16_384,
    max_pixels: 64_000_000,
};

/// Index shared fallback tables without expanding their outlines.
pub fn warm_fallback_faces() {
    let _ = seeddesk_ui::text_layout::fonts::fallbacks();
    let _ = text_layout::theme_shape(Face::DejavuSerif);
}

/// Where a glyph's coverage stands beside the pen on the baseline, in whole
/// device pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GlyphMetrics {
    pub xmin: i32,
    /// How far above the baseline the coverage's bottom row stands, which for
    /// a descender is a negative number.
    pub ymin: i32,
    pub width: usize,
    pub height: usize,
    pub advance_width: f32,
}

enum BundleFaceSource {
    Live,
    Captured(Option<seeddesk_ui::text_layout::OwnedFace>),
}

/// Ordinary text face layered behind the theme/user face and ahead of bundled emoji, math, and CJK
/// fallbacks. Must resolve glyph indices before measuring or drawing so layout and rendering pick
/// the same face instead of .notdef boxes.
pub struct Font {
    shape: seeddesk_ui::text_layout::OwnedFace,
    bundle_source: BundleFaceSource,
    layouts: Mutex<text_layout::Layouts>,
    role: FaceRole,
    rasters: Mutex<GlyphRasters>,
    metrics: Mutex<Metrics>,
    gpu_glyphs: Mutex<gpu_glyph::Cache>,
    heading: OnceLock<Box<Font>>,
    display: OnceLock<Box<Font>>,
    code: OnceLock<Box<Font>>,
}

impl Font {
    pub fn from_bytes<Data: Deref<Target = [u8]>>(data: Data) -> Result<Self, &'static str> {
        let bytes: Arc<[u8]> = data.deref().into();
        let shape =
            seeddesk_ui::text_layout::OwnedFace::new(bytes, 0).ok_or("invalid OpenType face")?;
        Ok(Self::of(shape, FaceRole::Interface))
    }

    fn of(shape: seeddesk_ui::text_layout::OwnedFace, role: FaceRole) -> Self {
        Self::with_bundle_source(shape, role, BundleFaceSource::Live)
    }

    fn of_worker(
        shape: seeddesk_ui::text_layout::OwnedFace,
        role: FaceRole,
        captured: Option<seeddesk_ui::text_layout::OwnedFace>,
    ) -> Self {
        Self::with_bundle_source(shape, role, BundleFaceSource::Captured(captured))
    }

    fn with_bundle_source(
        shape: seeddesk_ui::text_layout::OwnedFace,
        role: FaceRole,
        bundle_source: BundleFaceSource,
    ) -> Self {
        Self {
            shape,
            bundle_source,
            layouts: Mutex::new(text_layout::Layouts::default()),
            role,
            rasters: Mutex::new(GlyphRasters::default()),
            metrics: Mutex::new(Metrics::default()),
            gpu_glyphs: Mutex::new(gpu_glyph::Cache::default()),
            heading: OnceLock::new(),
            display: OnceLock::new(),
            code: OnceLock::new(),
        }
    }

    /// Returns the active verified theme bundle face for this font's role, or
    /// `None` on protected surfaces (`TrustedSurface`), Original, user font
    /// overrides, or themes without a bundled font for this role.
    pub(super) fn active_bundle_face(&self) -> Option<seeddesk_ui::text_layout::OwnedFace> {
        if seeddesk_ui::appearance::TrustedSurface::active() {
            return None;
        }
        match &self.bundle_source {
            BundleFaceSource::Live => {
                seeddesk_ui::appearance::theme::current_bundle_face(self.role)
            }
            BundleFaceSource::Captured(captured) => captured.clone(),
        }
    }

    pub fn heading(&self) -> &Font {
        if self.role == FaceRole::Heading {
            return self;
        }
        self.heading
            .get_or_init(|| Box::new(Self::of(self.shape.clone(), FaceRole::Heading)))
    }

    pub fn display(&self) -> &Font {
        if self.role == FaceRole::Display {
            return self;
        }
        self.display
            .get_or_init(|| Box::new(Self::of(self.shape.clone(), FaceRole::Display)))
    }

    pub fn code(&self) -> &Font {
        if self.role == FaceRole::Monospace {
            return self;
        }
        self.code
            .get_or_init(|| Box::new(Self::of(text_layout::code_shape(), FaceRole::Monospace)))
    }

    pub fn for_line(&self, line: &crate::markdown::Line) -> &Font {
        if line.is_code_block() {
            self.code()
        } else {
            self
        }
    }

    /// Maps FaceRole::Heading and Display to their theme faces while intentionally leaving
    /// Monospace skin labels on the ordinary font; only message code blocks use Font::code.
    pub fn in_role(&self, role: FaceRole) -> &Font {
        match role {
            FaceRole::Heading => self.heading(),
            FaceRole::Display => self.display(),
            FaceRole::Interface | FaceRole::Monospace => self,
        }
    }

    /// The same indexed face selection scalar compatibility paths use.
    pub fn glyph(&self, character: char) -> (seeddesk_ui::text_layout::FontFace<'_>, u16) {
        let chosen = self.chosen_face();
        if let Some(face) = text_layout::theme_shape(chosen) {
            if let Some(glyph) = face.glyph_index(character).filter(|g| *g != 0) {
                return (face.clone(), glyph);
            }
        }
        let ordinary = self.shape.face().expect("validated font");
        if let Some(glyph) = ordinary.glyph_index(character).filter(|g| *g != 0) {
            return (ordinary, glyph);
        }
        for face in seeddesk_ui::text_layout::fonts::fallbacks() {
            if let Some(glyph) = face.glyph_index(character).filter(|g| *g != 0) {
                return (face, glyph);
            }
        }
        (ordinary, 0)
    }
    /// Resolves `(FaceId, glyph)` for `character`, consulting any active
    /// verified theme bundle font first (never on `TrustedSurface`).
    pub fn glyph_id(&self, character: char) -> (seeddesk_ui::text_layout::FaceId, u16) {
        if let Some(bundled) = self.active_bundle_face() {
            if let Some(glyph) = bundled.glyph_index(character).filter(|g| *g != 0) {
                return (bundled.id(), glyph);
            }
        }
        let (face, glyph) = self.glyph(character);
        (face.id, glyph)
    }

    pub fn chosen_face(&self) -> Face {
        seeddesk_ui::appearance::face(self.role)
    }

    pub fn chosen_face_key(&self) -> seeddesk_ui::appearance::theme::FaceKey {
        seeddesk_ui::appearance::theme::FaceKey {
            face: self.chosen_face(),
            bundle: self.active_bundle_face().map(|face| face.id()),
        }
    }
    pub fn line_metrics(&self, size: f32) -> (f32, f32) {
        self.run(size).line()
    }
    pub fn metrics(&self, character: char, size: f32) -> GlyphMetrics {
        self.run(size).character(character)
    }
    /// This font's metrics at `size`, for a run of text: the cache is taken
    /// hold of once for all of them, so nothing else may ask this font for a
    /// metric while the run is alive.
    fn run(&self, size: f32) -> Run<'_> {
        Run::new(self, size)
    }
    fn measure_line(&self, size: f32) -> (f32, f32) {
        self.shape
            .face()
            .and_then(|f| f.line_metrics(size))
            .map_or((size * 0.8, size * 0.2), |m| (m.ascent, m.descent.abs()))
    }
    pub fn rasterize(&self, character: char, size: f32) -> (GlyphMetrics, Arc<[u8]>) {
        let (face, glyph) = self.glyph_id(character);
        self.rasterize_indexed(face, glyph, size)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color(pub u8, pub u8, pub u8);

impl Color {
    /// Applies the high-contrast curve for ink when seeddesk_ui::appearance::contrasted is active;
    /// every pixel write across both canvases must pass through here.
    pub fn presented(self, ink: Ink) -> Self {
        let [red, green, blue, _] =
            seeddesk_ui::appearance::presented_rgba([self.0, self.1, self.2, 255], ink);
        Self(red, green, blue)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Area {
    pub fn contains(self, x: f64, y: f64) -> bool {
        x >= f64::from(self.x)
            && x < f64::from(self.x.saturating_add(self.width))
            && y >= f64::from(self.y)
            && y < f64::from(self.y.saturating_add(self.height))
    }
}

pub fn mixed(color: Color, toward: Color, share: u16) -> Color {
    let blend =
        |from: u8, to: u8| ((u16::from(from) * (255 - share) + u16::from(to) * share) / 255) as u8;
    Color(
        blend(color.0, toward.0),
        blend(color.1, toward.1),
        blend(color.2, toward.2),
    )
}

pub fn scrollbar_thumb(
    track_height: i32,
    total: i64,
    visible: i64,
    offset: i64,
) -> Option<(i32, i32)> {
    if track_height <= 0 || visible <= 0 || total <= visible {
        return None;
    }
    let track = i64::from(track_height);
    let thumb = (track * visible / total)
        .max(i64::from(SCROLLBAR_MIN_THUMB))
        .min(track);
    let held = offset.clamp(0, total - visible);
    let top = (track - thumb) * held / (total - visible);
    Some((top as i32, thumb as i32))
}

/// Scrollable window band whose units match its own view (rows, wrapped lines, or pixels).
/// Scrollbar drags go through the same step path as wheel and keys so clamping, snap-to-newest, and
/// repainting stay identical.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollBand {
    ChatList,
    WindowQuestion,
    FlakeSignOff,
    PreparedChat,
    ChatSettings,
    NewAppDescription,
    TemplateMessage,
    ManagerEvent,
    /// The releases on the Merge Manager's dependency approval card, which
    /// count themselves.
    DependencyApproval,
    /// The harness wishlist, which counts its listed entries or, once one is
    /// opened, that entry's wrapped display rows.
    Wishlist,
    /// The Test Jobs overview, which counts its rows.
    TestJobs,
    /// The Servers page of Settings, which counts pixels.
    SettingsServers,
    SettingsGeneral,
    SettingsPage,
    QuestionUpper,
    ContentSurface,
    SettingsStorage,
    /// The Flake hunt panel, which counts its body's lines.
    FlakeHunt,
    /// The Release Gate page, which counts its cards and kept runs.
    ReleaseGate,
    /// The results of the search over every chat, which count pixels.
    ChatSearch,
    /// The open chat's changed-file card, which stands over the conversation
    /// and takes the wheel from it while it does.
    ChangedFiles,
    /// The whole plan, raised over the open chat's conversation, which counts
    /// its wrapped rows.
    PlanView,
    /// The Flake Gate panel over the open chat's conversation, which counts
    /// its rows.
    FlakeGate,
    /// The body of the open question card, which counts pixels.
    QuestionSheet,
    /// The message field, which counts the rows its draft stands in.
    MessageField,
    /// The opened details of a Quarantine chat's fact sheet card, which
    /// count their wrapped rows.
    QuarantineDetails,
    Transcript,
}

impl ScrollBand {
    /// Hit-test order for scroll bands; Transcript is last because placing its scrollbar requires a
    /// full layout, so cheaper bands decline the press first.
    pub const ALL: [ScrollBand; 27] = [
        ScrollBand::QuestionUpper,
        ScrollBand::ContentSurface,
        ScrollBand::PreparedChat,
        ScrollBand::FlakeSignOff,
        ScrollBand::WindowQuestion,
        ScrollBand::ChatSettings,
        ScrollBand::ChatList,
        ScrollBand::NewAppDescription,
        ScrollBand::TemplateMessage,
        ScrollBand::ManagerEvent,
        ScrollBand::DependencyApproval,
        ScrollBand::Wishlist,
        ScrollBand::TestJobs,
        ScrollBand::SettingsServers,
        ScrollBand::SettingsGeneral,
        ScrollBand::SettingsPage,
        ScrollBand::SettingsStorage,
        ScrollBand::FlakeHunt,
        ScrollBand::ReleaseGate,
        ScrollBand::ChatSearch,
        ScrollBand::ChangedFiles,
        ScrollBand::PlanView,
        ScrollBand::FlakeGate,
        ScrollBand::QuestionSheet,
        ScrollBand::MessageField,
        ScrollBand::QuarantineDetails,
        ScrollBand::Transcript,
    ];
}

/// Shared upright scrollbar geometry (x, track_top, track_height) used by both drawing and
/// hit-testing so the visible thumb matches the hit target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scrollbar {
    pub x: i32,
    pub track_top: i32,
    pub track_height: i32,
    pub total: i64,
    pub visible: i64,
    pub offset: i64,
}

impl Scrollbar {
    pub fn thumb(self) -> Option<(i32, i32)> {
        scrollbar_thumb(self.track_height, self.total, self.visible, self.offset)
    }

    pub fn travel(self) -> i64 {
        self.total.saturating_sub(self.visible).max(0)
    }

    pub fn held(self) -> i64 {
        self.offset.clamp(0, self.travel())
    }

    pub fn grip_area(self) -> Area {
        Area {
            x: self.x.saturating_sub(SCROLLBAR_GRIP),
            y: self.track_top,
            width: scrollbar_width().saturating_add(SCROLLBAR_GRIP * 2),
            height: self.track_height,
        }
    }

    pub fn press(self, position: (f64, f64)) -> Option<ScrollbarPress> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() || !self.grip_area().contains(x, y) {
            return None;
        }
        let (thumb_start, thumb_span) = self.thumb()?;
        let (along, origin) = (y, f64::from(self.track_top.saturating_add(thumb_start)));
        Some(if along < origin {
            ScrollbarPress::Track(-1)
        } else if along >= origin + f64::from(thumb_span) {
            ScrollbarPress::Track(1)
        } else {
            ScrollbarPress::Thumb {
                grip: along - origin,
            }
        })
    }

    pub fn offset_at(self, thumb_start: f64) -> i64 {
        let Some((_, thumb_span)) = self.thumb() else {
            return self.held();
        };
        let track = i64::from(self.track_height.saturating_sub(thumb_span));
        if track <= 0 || !thumb_start.is_finite() {
            return self.held();
        }
        let thumb_start = thumb_start.clamp(0.0, track as f64) as i64;
        // Rounded rather than truncated, so releasing the thumb leaves the
        // content at the place the thumb was let go over.
        thumb_start
            .saturating_mul(self.travel())
            .saturating_add(track / 2)
            / track
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollbarPress {
    /// The thumb, taken hold of `grip` pixels below its top. Carrying it keeps
    /// that grip, so the content follows the hand instead of jumping under it.
    Thumb { grip: f64 },
    /// The track beyond one end of the thumb, which moves the content one
    /// bandful that way: `-1` back toward the start, `1` on toward the end.
    Track(i32),
}

pub fn draw_scrollbar(canvas: &mut Canvas<'_>, bar: Scrollbar) {
    let Some((thumb_start, thumb_span)) = bar.thumb() else {
        return;
    };
    let track = Area {
        x: bar.x,
        y: bar.track_top,
        width: scrollbar_width(),
        height: bar.track_height,
    };
    let thumb = Area {
        x: bar.x,
        y: bar.track_top.saturating_add(thumb_start),
        width: scrollbar_width(),
        height: thumb_span,
    };
    // A press on the bar belongs to it, whatever runs on under it.
    canvas.covers(DeviceRect::new(
        canvas.device(track.x),
        canvas.device(track.y),
        canvas.device(track.x + track.width),
        canvas.device(track.y + track.height),
    ));
    crate::skins::on(canvas).scrollbar(
        track,
        thumb,
        &crate::skins::looks::scrollbar(),
        seeddesk_ui::appearance::skin::State::REST,
    );
}

/// The first of `forms`, longest first, that fits `maximum_width` whole, or
/// the last one cut short with an ellipsis when none does: a narrow control
/// says less rather than stopping mid-word.
pub fn fit_text_forms(font: &Font, forms: &[&str], maximum_width: i32, size: f32) -> String {
    let form = forms
        .iter()
        .copied()
        .find(|form| text_width(font, form, size) <= maximum_width as f32)
        .or_else(|| forms.last().copied())
        .unwrap_or("");
    fit_text_prefix(font, form, maximum_width, size)
}

pub fn fit_text_prefix(font: &Font, text: &str, maximum_width: i32, size: f32) -> String {
    let maximum_width = maximum_width.max(0) as f32;
    // The caller measures the shaped line. A complete short label that fits
    // must not be shortened using a different sum of isolated advances.
    if text.chars().take(MAX_FITTED_TEXT_CHARACTERS + 1).count() <= MAX_FITTED_TEXT_CHARACTERS
        && text_width(font, text, size) <= maximum_width
    {
        return text.to_owned();
    }
    let ellipsis = '…';
    let mut run = font.run(size);
    let ellipsis_width = run.character(ellipsis).advance_width;
    let mut full_width = 0.0_f32;
    let mut truncated_end = 0_usize;
    let mut processed_end = 0_usize;
    let mut truncated = false;
    for (characters, (index, character)) in text.char_indices().enumerate() {
        if characters == MAX_FITTED_TEXT_CHARACTERS {
            truncated = true;
            break;
        }
        let advance = run.character(character).advance_width;
        if full_width + advance + ellipsis_width <= maximum_width {
            truncated_end = index + character.len_utf8();
        }
        full_width += advance;
        processed_end = index + character.len_utf8();
        if full_width > maximum_width {
            truncated = true;
            break;
        }
    }
    drop(run);
    truncated |= processed_end < text.len();
    let (prefix, suffix) = if !truncated {
        (text, None)
    } else if ellipsis_width <= maximum_width {
        (&text[..truncated_end], Some(ellipsis))
    } else {
        ("", None)
    };
    let bytes = prefix
        .len()
        .saturating_add(suffix.map_or(0, char::len_utf8));
    let mut fitted = String::new();
    if fitted.try_reserve_exact(bytes).is_err() {
        return fitted;
    }
    fitted.push_str(prefix);
    if let Some(suffix) = suffix {
        fitted.push(suffix);
    }
    shown_text::fitted(&fitted, text);
    fitted
}

/// Truncates prose at the last whole word boundary with an ellipsis, intentionally falling back to
/// character-level truncation when even the first word overflows so the field never shows a bare
/// ellipsis.
pub fn fit_text_prefix_at_word(font: &Font, text: &str, maximum_width: i32, size: f32) -> String {
    let fitted = fit_text_prefix(font, text, maximum_width, size);
    // A placeholder may end in its own ellipsis; one that fits keeps it.
    if fitted == text {
        return fitted;
    }
    let Some(kept) = fitted.strip_suffix('…') else {
        return fitted;
    };
    // The cut already falls between words when the next character of the
    // whole text is a space; otherwise it goes back to the last space kept.
    let at_boundary = text
        .get(kept.len()..)
        .and_then(|rest| rest.chars().next())
        .is_some_and(char::is_whitespace);
    let words = if at_boundary {
        kept
    } else {
        kept.rfind(char::is_whitespace)
            .map_or("", |space| &kept[..space])
    };
    let words = words.trim_end();
    if words.is_empty() {
        return fitted;
    }
    let mut shown = String::with_capacity(words.len() + '…'.len_utf8());
    shown.push_str(words);
    shown.push('…');
    shown_text::fitted(&shown, text);
    shown
}

pub fn fit_text_suffix(font: &Font, text: &str, maximum_width: i32, size: f32) -> String {
    let maximum_width = maximum_width.max(0) as f32;
    let ellipsis = '…';
    let mut run = font.run(size);
    let ellipsis_width = run.character(ellipsis).advance_width;
    let mut width = 0.0_f32;
    let mut kept_start = text.len();
    for (characters, (index, character)) in text.char_indices().rev().enumerate() {
        if characters == MAX_FITTED_TEXT_CHARACTERS {
            break;
        }
        width += run.character(character).advance_width;
        if width > maximum_width {
            break;
        }
        // Room for the ellipsis is only owed while something is still being
        // dropped, so a tail that fits whole keeps its first character.
        if index == 0 || width + ellipsis_width <= maximum_width {
            kept_start = index;
        }
    }
    drop(run);
    if kept_start == 0 {
        return text.to_owned();
    }
    let kept = &text[kept_start..];
    let mut fitted = String::new();
    if fitted
        .try_reserve_exact(kept.len().saturating_add(ellipsis.len_utf8()))
        .is_err()
    {
        return fitted;
    }
    if ellipsis_width <= maximum_width {
        fitted.push(ellipsis);
        fitted.push_str(kept);
    }
    shown_text::fitted(&fitted, text);
    fitted
}

/// Top-down 8-bit RGB thumbnail and deliberately the only decoded bitmap retained in memory per
/// draft (full screenshots stay on disk to avoid tens of MB of window memory).
#[derive(Clone, Debug)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
    /// Monotonic serial (preserved on clone) identifying a decoded picture for frame damage
    /// tracking, avoiding per-frame pixel hashing overhead.
    pub identity: u64,
    gpu_image: OnceLock<Arc<gpu_scene::Image>>,
}

impl Thumbnail {
    pub fn new(width: u32, height: u32, rgb: Vec<u8>) -> Self {
        static NEXT_IDENTITY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            width,
            height,
            rgb,
            identity: NEXT_IDENTITY.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            gpu_image: OnceLock::new(),
        }
    }

    pub fn gpu_image(&self) -> Arc<gpu_scene::Image> {
        self.gpu_image
            .get_or_init(|| {
                Arc::new(gpu_scene::Image {
                    width: self.width,
                    height: self.height,
                    rgba: self
                        .rgb
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .flat_map(|p| [p[0], p[1], p[2], 255])
                        .collect(),
                })
            })
            .clone()
    }

    pub fn gpu_bytes(&self) -> usize {
        self.gpu_image.get().map_or(0, |image| image.rgba.len())
    }

    /// The pixel at `(x, y)`, or black off the edges — which nothing asks for,
    /// because every sample is taken inside the size this reports.
    pub fn pixel(&self, x: u32, y: u32) -> Color {
        let index = (y as usize)
            .checked_mul(self.width as usize)
            .and_then(|row| row.checked_add(x as usize))
            .and_then(|pixel| pixel.checked_mul(3));
        match index.and_then(|index| self.rgb.get(index..index + 3)) {
            Some(pixel) => Color(pixel[0], pixel[1], pixel[2]),
            None => Color(0, 0, 0), // theme-ratchet: content
        }
    }
}

/// Two thumbnails are the same picture when they hold the same pixels. The
/// serial beside them says which decode they came from, which is how a frame
/// tells whether it has already drawn one, and not part of the picture.
impl PartialEq for Thumbnail {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height && self.rgb == other.rgb
    }
}

impl Eq for Thumbnail {}

/// Returns the thumbnail for a pasted PNG scaled to `PICTURE_SAMPLE` times its logical box.
/// Only `image/png` is drawn here (clipboard readers and the picture portal normalize other forms;
/// unsupported images fall back to path attachment so paste never fails).
pub fn picture_thumbnail(kind: &ClipboardImageKind, bytes: &[u8]) -> Result<DrawnPicture> {
    if kind.mime_type != "image/png" {
        bail!("{} is attached by its path, not drawn", kind.mime_type);
    }
    // Serialize PNG decoding across paste workers: transient compressed, filtered, and
    // reconstructed rows would otherwise cause simultaneous address-space spikes.
    let _decode = PICTURE_DECODE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let box_height = PICTURE_ROWS * input_line_height() - PICTURE_INSET * 2;
    let mut fitted = (0, 0);
    let image = resample_png_rows(
        bytes,
        CHAT_PICTURE_DECODE_LIMITS,
        |source_width, source_height| {
            fitted = fitted_size(source_width, source_height, PICTURE_MAX_WIDTH, box_height)?;
            Ok((
                (fitted.0 * PICTURE_SAMPLE) as u32,
                (fitted.1 * PICTURE_SAMPLE) as u32,
            ))
        },
    )?;
    let (width, height) = fitted;
    Ok(DrawnPicture {
        width,
        height,
        image,
    })
}

/// Draws one thumbnail into the box it stands in, with the thin frame that
/// tells a picture drawn on a dark background from the background around it.
#[allow(clippy::too_many_arguments)]
pub fn draw_picture_thumbnail(
    canvas: &mut Canvas<'_>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    image: &Thumbnail,
    clip_top: i32,
    clip_bottom: i32,
) {
    let (left, top) = (canvas.device(x), canvas.device(y));
    let (right, bottom) = (
        canvas.device(x.saturating_add(width)),
        canvas.device(y.saturating_add(height)),
    );
    let (columns, rows) = ((right - left).max(1), (bottom - top).max(1));
    let (clip_top, clip_bottom) = (canvas.device(clip_top), canvas.device(clip_bottom));
    let drawn = clipped_local_rows(top, rows, clip_top, clip_bottom);
    // The picture is resampled into the box a device pixel at a time, so this
    // is one drawing call to the frame rather than a hundred thousand: the
    // serial says which decoded picture it is, and the box says where.
    if canvas.skip(
        DeviceRect::new(left, top + drawn.start, left + columns, top + drawn.end),
        Signature::of(call::THUMBNAIL)
            .u64(image.identity)
            .u32(image.width)
            .u32(image.height)
            .i32(left)
            .i32(top)
            .i32(columns)
            .i32(rows)
            .i32(drawn.start)
            .i32(drawn.end)
            .value(),
    ) {
        return;
    }
    let gpu = if matches!(canvas.work, crate::CanvasWork::Gpu(_)) {
        canvas.gpu_image(
            DeviceRect::new(left, top, left + columns, top + rows),
            DeviceRect::new(0, clip_top, canvas.device_width, clip_bottom),
            image.gpu_image(),
            Color(255, 255, 255), // theme-ratchet: content
        )
    } else {
        false
    };
    if !gpu {
        for row in drawn.clone() {
            let (source_top, source_bottom) = source_span(row as u32, rows as u32, image.height);
            for column in 0..columns {
                let (source_left, source_right) =
                    source_span(column as u32, columns as u32, image.width);
                // Average every source pixel covered so displays with fewer device pixels than the
                // oversampled thumbnail draw the whole picture instead of dropping pixels.
                let mut totals = [0u32; 3];
                let mut samples = 0u32;
                for source_row in source_top..source_bottom {
                    for source_column in source_left..source_right {
                        let pixel = image.pixel(source_column, source_row);
                        totals[0] += u32::from(pixel.0);
                        totals[1] += u32::from(pixel.1);
                        totals[2] += u32::from(pixel.2);
                        samples += 1;
                    }
                }
                let samples = samples.max(1);
                set_picture_pixel(
                    canvas,
                    left + column,
                    top + row,
                    Color(
                        (totals[0] / samples) as u8,
                        (totals[1] / samples) as u8,
                        (totals[2] / samples) as u8,
                    ),
                );
            }
        }
    }
    let frame = crate::picture_frame_color();
    for column in 0..columns {
        if drawn.contains(&0) {
            set_pixel(canvas, left + column, top, frame);
        }
        if drawn.contains(&(rows - 1)) {
            set_pixel(canvas, left + column, top + rows - 1, frame);
        }
    }
    for row in drawn {
        set_pixel(canvas, left, top + row, frame);
        set_pixel(canvas, left + columns - 1, top + row, frame);
    }
}

/// The largest box of `width` by `height`'s shape that fits inside
/// `maximum_width` by `maximum_height`, never smaller than a single pixel so
/// a picture always has something to draw.
pub fn fitted_size(
    width: u32,
    height: u32,
    maximum_width: i32,
    maximum_height: i32,
) -> Result<(i32, i32)> {
    if width == 0 || height == 0 {
        bail!("a picture {width}x{height} has no pixels to draw");
    }
    let scale = f64::from(maximum_width) / f64::from(width);
    let scale = scale.min(f64::from(maximum_height) / f64::from(height));
    let fitted_width = (f64::from(width) * scale).round() as i32;
    let fitted_height = (f64::from(height) * scale).round() as i32;
    Ok((
        fitted_width.clamp(1, maximum_width),
        fitted_height.clamp(1, maximum_height),
    ))
}

/// Scale `decoded` to `width` by `height` by averaging covered source pixels, keeping shrunken
/// screenshot text legible instead of noisy.
/// Enlarging uses the same walk since every destination pixel covers at least one source pixel.
#[cfg(any(test, feature = "test-support"))]
pub fn resample(decoded: &Thumbnail, width: u32, height: u32) -> Thumbnail {
    let (width, height) = (width.max(1), height.max(1));
    let mut rgb = vec![0u8; (width as usize) * (height as usize) * 3];
    for row in 0..height {
        let (top, bottom) = source_span(row, height, decoded.height);
        for column in 0..width {
            let (left, right) = source_span(column, width, decoded.width);
            let mut totals = [0u32; 3];
            let mut samples = 0u32;
            for y in top..bottom {
                for x in left..right {
                    let pixel = decoded.pixel(x, y);
                    totals[0] += u32::from(pixel.0);
                    totals[1] += u32::from(pixel.1);
                    totals[2] += u32::from(pixel.2);
                    samples += 1;
                }
            }
            let samples = samples.max(1);
            let index = ((row as usize) * (width as usize) + column as usize) * 3;
            for (channel, total) in rgb[index..index + 3].iter_mut().zip(totals) {
                *channel = (total / samples) as u8;
            }
        }
    }
    Thumbnail::new(width, height, rgb)
}

/// The source pixels destination pixel `index` of `count` covers along one
/// axis of a source `source` pixels long: always at least one, so no
/// destination pixel is left without a sample.
pub fn source_span(index: u32, count: u32, source: u32) -> (u32, u32) {
    let start = (u64::from(index) * u64::from(source) / u64::from(count.max(1))) as u32;
    let end = (u64::from(index + 1) * u64::from(source) / u64::from(count.max(1))) as u32;
    let start = start.min(source.saturating_sub(1));
    (start, end.max(start + 1).min(source.max(1)))
}

/// Fit PNG rows directly into the requested destination, with the same spans
/// and compositing integer division as the full decoder followed by resample.
/// A header outside `limits` is refused before any row is reserved.
pub fn resample_png_rows(
    bytes: &[u8],
    limits: icon::PngLimits,
    fit: impl FnOnce(u32, u32) -> Result<(u32, u32)>,
) -> Result<Thumbnail> {
    let mut fit = Some(fit);
    let mut accumulator: Option<PngAccumulator> = None;
    let backing = picture_backing_color();
    let backing = [backing.0, backing.1, backing.2];
    icon::decode_png_rows(bytes, limits, |source_width, source_height, y, pixels| {
        if accumulator.is_none() {
            let (width, height) = fit.take().unwrap()(source_width, source_height)?;
            accumulator = Some(PngAccumulator::new(
                width,
                height,
                source_width,
                source_height,
            )?);
        }
        accumulator.as_mut().unwrap().add_row(y, pixels, backing);
        Ok(())
    })?;
    // Earlier rows can have reached the accumulator before a late checksum or
    // filter failure. Publish a thumbnail only after the decoder succeeds.
    accumulator
        .context("the PNG has no finished rows")?
        .finish()
}

struct PngAccumulator {
    width: u32,
    height: u32,
    columns: Vec<(u32, u32)>,
    rows: Vec<(u32, u32)>,
    first_row: usize,
    end_row: usize,
    // A valid u32-by-u32 source can contribute more than u64::MAX / 255
    // samples to one destination. u128 holds their exact channel totals.
    totals: Vec<[u128; 3]>,
}

impl PngAccumulator {
    fn new(width: u32, height: u32, source_width: u32, source_height: u32) -> Result<Self> {
        fn spans(count: u32, source: u32) -> Result<Vec<(u32, u32)>> {
            let mut spans = Vec::new();
            spans
                .try_reserve_exact(count as usize)
                .context("there is not enough memory to draw this PNG")?;
            spans.extend((0..count).map(|index| source_span(index, count, source)));
            Ok(spans)
        }
        let (width, height) = (width.max(1), height.max(1));
        let count = (width as usize)
            .checked_mul(height as usize)
            .context("the requested PNG drawing area is too large")?;
        let mut totals = Vec::new();
        totals
            .try_reserve_exact(count)
            .context("there is not enough memory to draw this PNG")?;
        totals.resize(count, [0; 3]);
        Ok(Self {
            width,
            height,
            columns: spans(width, source_width)?,
            rows: spans(height, source_height)?,
            first_row: 0,
            end_row: 0,
            totals,
        })
    }

    /// Both ends advance once over the destination. Enlarged rows can share
    /// one source row; reduced rows can span many. Neither revisits unrelated
    /// destination spans for each incoming source row.
    fn active_rows(&mut self, y: u32) -> Range<usize> {
        while self
            .rows
            .get(self.first_row)
            .is_some_and(|&(_, bottom)| bottom <= y)
        {
            self.first_row += 1;
        }
        self.end_row = self.end_row.max(self.first_row);
        while self
            .rows
            .get(self.end_row)
            .is_some_and(|&(top, _)| top <= y)
        {
            self.end_row += 1;
        }
        self.first_row..self.end_row
    }

    fn add_row(&mut self, y: u32, pixels: &[[u8; 4]], backing: [u8; 3]) {
        for row in self.active_rows(y) {
            for (column, &(left, right)) in self.columns.iter().enumerate() {
                let total = &mut self.totals[row * self.width as usize + column];
                for &[red, green, blue, alpha] in &pixels[left as usize..right as usize] {
                    for ((sum, channel), under) in
                        total.iter_mut().zip([red, green, blue]).zip(backing)
                    {
                        let composited = (u16::from(channel) * u16::from(alpha)
                            + u16::from(under) * (255 - u16::from(alpha)))
                            / 255;
                        *sum += u128::from(composited);
                    }
                }
            }
        }
    }

    fn finish(self) -> Result<Thumbnail> {
        let mut rgb = Vec::new();
        rgb.try_reserve_exact(
            self.totals
                .len()
                .checked_mul(3)
                .context("PNG drawing area overflow")?,
        )
        .context("there is not enough memory to draw this PNG")?;
        for (index, total) in self.totals.into_iter().enumerate() {
            let (top, bottom) = self.rows[index / self.width as usize];
            let (left, right) = self.columns[index % self.width as usize];
            let count = u128::from(bottom - top) * u128::from(right - left);
            rgb.extend(total.map(|sum| (sum / count.max(1)) as u8));
        }
        Ok(Thumbnail::new(self.width, self.height, rgb))
    }
}

/// Decode an untrusted clipboard PNG into 8-bit RGB composited onto the message field backing.
/// Refuses headers outside `limits` before allocating, never panics on
/// malformed/interlaced/truncated input, and lets the caller fall back to path attachment.
pub fn decode_png(bytes: &[u8], limits: icon::PngLimits) -> Result<Thumbnail> {
    let decoded = icon::decode_png_within(bytes, limits)?;
    let rgb_len = decoded
        .pixels
        .len()
        .checked_mul(3)
        .context("a PNG that large has no RGB thumbnail buffer")?;
    let mut rgb = Vec::new();
    rgb.try_reserve_exact(rgb_len)
        .context("there is not enough memory to draw this PNG")?;
    let backing = picture_backing_color();
    let backing = [backing.0, backing.1, backing.2];
    for [red, green, blue, alpha] in decoded.pixels {
        for (channel, under) in [red, green, blue].into_iter().zip(backing) {
            let over =
                u16::from(channel) * u16::from(alpha) + u16::from(under) * (255 - u16::from(alpha));
            rgb.push((over / 255) as u8);
        }
    }
    Ok(Thumbnail::new(decoded.width, decoded.height, rgb))
}

pub fn wrap_text(font: &Font, text: &str, maximum_width: i32, size: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let maximum_width = maximum_width.max(0) as f32;
    let space_width = font.metrics(' ', size).advance_width;
    for paragraph in text.split('\n') {
        let mut line = String::new();
        let mut line_width = 0.0_f32;
        for word in paragraph.split_whitespace() {
            let word_width = text_width(font, word, size);
            let candidate_width = if line.is_empty() {
                word_width
            } else {
                line_width + space_width + word_width
            };
            if candidate_width <= maximum_width {
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
                line_width = candidate_width;
            } else {
                if !line.is_empty() {
                    lines.push(std::mem::take(&mut line));
                    line_width = 0.0;
                }
                split_long_word(
                    font,
                    word,
                    maximum_width,
                    size,
                    &mut lines,
                    &mut line,
                    &mut line_width,
                );
            }
        }
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

pub fn split_long_word(
    font: &Font,
    word: &str,
    maximum_width: f32,
    size: f32,
    lines: &mut Vec<String>,
    remainder: &mut String,
    remainder_width: &mut f32,
) {
    let mut run = font.run(size);
    for character in word.chars() {
        let advance = run.character(character).advance_width;
        if !remainder.is_empty() && *remainder_width + advance > maximum_width {
            lines.push(std::mem::take(remainder));
            *remainder_width = 0.0;
        }
        remainder.push(character);
        *remainder_width += advance;
    }
}

pub fn text_width(font: &Font, text: &str, size: f32) -> f32 {
    font.layout_line(text, size).width
}

#[allow(clippy::too_many_arguments)]
pub fn draw_centered_text(
    canvas: &mut Canvas<'_>,
    font: &Font,
    center_x: i32,
    baseline: i32,
    text: &str,
    size: f32,
    color: Color,
) {
    let x = center_x - (text_width(font, text, size) / 2.0).round() as i32;
    draw_text(canvas, font, x, baseline, text, size, color);
}

/// Draw `text` so that it ends at `right_edge`, which is what makes a column
/// of numbers line up on the digit that matters however many digits each of
/// them has.
#[allow(clippy::too_many_arguments)]
pub fn draw_text_right_aligned(
    canvas: &mut Canvas<'_>,
    font: &Font,
    right_edge: i32,
    baseline: i32,
    text: &str,
    size: f32,
    color: Color,
) {
    let x = right_edge - text_width(font, text, size).ceil() as i32;
    draw_text(canvas, font, x, baseline, text, size, color);
}

#[allow(clippy::too_many_arguments)]
pub fn draw_text(
    canvas: &mut Canvas<'_>,
    font: &Font,
    x: i32,
    baseline: i32,
    text: &str,
    size: f32,
    color: Color,
) {
    draw_text_clipped(
        canvas,
        font,
        x,
        baseline,
        text,
        size,
        color,
        i32::MIN,
        i32::MAX,
    );
}

/// `draw_text`, clipped to the rows from `clip_top` up to but not including
/// `clip_bottom`.
///
/// The pen carries the exact fractional advances `text_width` sums and is
/// rounded only when a glyph is placed, so a run of text ends precisely where
/// it was measured to end. Rounding each advance instead would drop a fraction
/// of a pixel per character, and everything positioned from a measurement —
/// the message-field caret above all — would drift further right the longer
/// the text got.
#[allow(clippy::too_many_arguments)]
pub fn draw_text_clipped(
    canvas: &mut Canvas<'_>,
    font: &Font,
    x: i32,
    baseline: i32,
    text: &str,
    size: f32,
    color: Color,
    clip_top: i32,
    clip_bottom: i32,
) {
    canvas.inked(Ink::Text, |canvas| {
        draw_emphasized_text(
            canvas,
            font,
            x,
            baseline,
            text,
            size,
            color,
            Emphasis::default(),
            clip_top,
            clip_bottom,
        );
    });
}

/// How far a bold glyph's coverage is smeared sideways, as a share of the size
/// it is drawn at, and how far an italic one leans, as columns per row above
/// the baseline.
pub const BOLD_SMEAR: f32 = 0.045;
pub const ITALIC_SLANT: f32 = 0.21;

/// `draw_text_clipped`, with the run drawn bold, italic, or both.
///
/// The window carries exactly one face, so weight and slant are synthesized
/// from it: a bold glyph's coverage is widened by taking, for each column, the
/// darkest of the few columns behind it, and an italic one is sheared about
/// its baseline. Neither touches the advance, which is what lets a laid-out
/// line measure the same however it is emphasized — wrapping, selection
/// highlights, and hit-testing all rest on that.
///
/// The shear is a real distance rather than a whole number of pixels, and each
/// leaning row is resampled across the two columns it falls between. Rounding
/// the lean to a pixel instead would hold a stem still for four or five rows
/// and then throw it a whole column sideways, which at reading sizes is a
/// staircase the eye reads as a broken letter rather than a slanted one.
///
/// The device pixels [`draw_emphasized_text`] would touch, without drawing
/// any of them.
///
/// This walks the run exactly as the drawing does, from the same pen and the
/// same per-glyph metrics, so the box it answers is the coverage itself and
/// not an estimate around it. Glyph metrics are the bounding-box arithmetic
/// the layout already does everywhere; only the coverage behind them costs
/// anything to produce, and this asks for none of it.
#[allow(clippy::too_many_arguments)]
fn emphasized_text_bounds(
    font: &Font,
    pen: f32,
    device_baseline: i32,
    layout: &seeddesk_ui::text_layout::LineLayout,
    scale: f32,
    device_size: f32,
    emphasis: Emphasis,
    smear: usize,
    clip_top: i32,
    clip_bottom: i32,
) -> DeviceRect {
    let mut bounds = DeviceRect::EMPTY;
    let mut run = font.run(device_size);
    for glyph in &layout.glyphs {
        let metrics = run.indexed(glyph.face, glyph.glyph);
        let glyph_x = (pen + glyph.x * scale).round() as i32 + metrics.xmin;
        let height = i32::try_from(metrics.height).unwrap_or(i32::MAX);
        let glyph_y = device_baseline + (glyph.y * scale).round() as i32 - height - metrics.ymin;
        if metrics.width == 0 || metrics.height == 0 {
            continue;
        }
        let width = i32::try_from(metrics.width).unwrap_or(i32::MAX);
        // A bold glyph reaches `smear` columns further right, and every row
        // that leans between two columns reaches one further still.
        let reach = i32::try_from(smear).unwrap_or(i32::MAX).saturating_add(1);
        // An italic row is shifted by how far it stands above the baseline,
        // which leans the rows below it the other way.
        let (behind, ahead) = if emphasis.italic {
            let lowest = ITALIC_SLANT * (metrics.ymin as f32 + 1.0);
            let highest = ITALIC_SLANT * height.saturating_add(metrics.ymin) as f32;
            (
                lowest.min(highest).floor() as i32,
                lowest.max(highest).floor() as i32,
            )
        } else {
            (0, 0)
        };
        bounds = bounds.union(DeviceRect::new(
            glyph_x.saturating_add(behind),
            glyph_y.max(clip_top),
            glyph_x
                .saturating_add(ahead)
                .saturating_add(width)
                .saturating_add(reach),
            glyph_y.saturating_add(height).min(clip_bottom),
        ));
    }
    bounds
}

/// A code span's panel and a struck run's rule are boxes rather than glyphs,
/// so the caller draws them around this.
#[allow(clippy::too_many_arguments)]
pub fn draw_emphasized_text(
    canvas: &mut Canvas<'_>,
    font: &Font,
    x: i32,
    baseline: i32,
    text: &str,
    size: f32,
    color: Color,
    emphasis: Emphasis,
    clip_top: i32,
    clip_bottom: i32,
) {
    let layout = font.layout_line(text, size);
    show_line(canvas, text, &layout, x, baseline, clip_top, clip_bottom);
    draw_layout(
        canvas,
        font,
        x,
        baseline,
        &layout,
        0..layout.source_len,
        size,
        color,
        emphasis,
        clip_top,
        clip_bottom,
    );
}

/// Record a line [`draw_emphasized_text`] is about to draw
/// ([`shown_text`]), and lay the person's selection of it, if any, behind
/// where its glyphs go.
fn show_line(
    canvas: &mut Canvas<'_>,
    text: &str,
    layout: &Arc<seeddesk_ui::text_layout::LineLayout>,
    x: i32,
    baseline: i32,
    clip_top: i32,
    clip_bottom: i32,
) {
    let clip = DeviceRect::new(
        0,
        canvas.device(clip_top),
        canvas.device_width,
        canvas.device(clip_bottom),
    )
    .clamped(canvas.bounds());
    let highlight = shown_text::line(
        text,
        layout,
        (
            canvas.device_f32(x as f32),
            (canvas.device(baseline) + canvas.origin_y) as f32,
        ),
        canvas.scale,
        canvas.output_rect(clip),
    );
    if highlight.is_empty() {
        return;
    }
    canvas.inked(Ink::Fill, |canvas| {
        let color = crate::paint::selection_color();
        for area in highlight {
            let top = area.y - canvas.origin_y;
            fill_device_rect(
                canvas,
                DeviceRect::new(area.x, top, area.right(), top + area.height),
                color,
            );
        }
    });
}

/// Fill `bounds`, already in the canvas's own device pixels, without
/// covering anything: the band behind selected text.
fn fill_device_rect(canvas: &mut Canvas<'_>, bounds: DeviceRect, color: Color) {
    let bounds = bounds.clamped(canvas.bounds());
    if canvas.skip(bounds, Signature::of(call::FILL_RECT).color(color).value()) {
        return;
    }
    if canvas.gpu_rect(bounds, canvas.bounds(), color, 255, 0.0) {
        return;
    }
    for y in bounds.top..bounds.bottom {
        fill_device_span(canvas, y, bounds.left, bounds.right, color);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_layout(
    canvas: &mut Canvas<'_>,
    font: &Font,
    x: i32,
    baseline: i32,
    layout: &seeddesk_ui::text_layout::LineLayout,
    source: Range<usize>,
    size: f32,
    color: Color,
    emphasis: Emphasis,
    clip_top: i32,
    clip_bottom: i32,
) {
    canvas.inked(Ink::Text, |canvas| {
        // Rasterize glyphs at device size for crisp HiDPI detail; only the pen and baseline convert
        // to device pixels while caller measurements stay logical.
        let device_size = canvas.device_f32(size);
        let device_baseline = canvas.device(baseline);
        let (clip_top, clip_bottom) = (canvas.device(clip_top), canvas.device(clip_bottom));
        let smear = if emphasis.bold {
            (device_size * BOLD_SMEAR).ceil().max(1.0) as usize
        } else {
            0
        };
        let gpu = matches!(canvas.work, CanvasWork::Gpu(_));
        // The GPU clips glyphs itself and skips frame diffing, so it omits exact bounds and
        // signatures; only coarse line visibility is still checked to avoid rasterizing offscreen
        // glyphs.
        let measured = !gpu || {
            let pen = canvas.device_f32(x as f32);
            let line = DeviceRect::new(
                pen.floor() as i32,
                (device_baseline as f32 - layout.ascent * canvas.scale).floor() as i32,
                (pen + layout.width * canvas.scale).ceil() as i32,
                (device_baseline as f32 + layout.descent * canvas.scale).ceil() as i32,
            );
            line.clamped(DeviceRect::new(
                0,
                clip_top,
                canvas.device_width,
                clip_bottom,
            ))
            .clamped(canvas.bounds())
            .is_empty()
        };
        if measured {
            let bounds = emphasized_text_bounds(
                font,
                canvas.device_f32(x as f32),
                device_baseline,
                layout,
                canvas.scale,
                device_size,
                emphasis,
                smear,
                clip_top,
                clip_bottom,
            );
            let signature = if gpu {
                0
            } else {
                layout
                    .glyphs
                    .iter()
                    .fold(Signature::of(call::TEXT), |signature, glyph| {
                        signature
                            .u64(glyph.face.0)
                            .u64(u64::from(glyph.glyph))
                            .f32(glyph.x)
                            .f32(glyph.y)
                    })
                    .u64(source.start as u64)
                    .u64(source.end as u64)
                    .f32(device_size)
                    .color(color)
                    .bool(emphasis.bold)
                    .bool(emphasis.italic)
                    .i32(device_baseline)
                    .f32(canvas.device_f32(x as f32))
                    .i32(clip_top)
                    .i32(clip_bottom)
                    .value()
            };
            if canvas.skip(bounds, signature) {
                return;
            }
        }
        if gpu {
            let pen = canvas.device_f32(x as f32);
            let clip = DeviceRect::new(0, clip_top, canvas.device_width, clip_bottom)
                .clamped(canvas.bounds());
            for positioned in layout
                .glyphs
                .iter()
                .filter(|g| g.source.start >= source.start && g.source.start < source.end)
            {
                let glyph = font.gpu_indexed_glyph(
                    positioned.face,
                    positioned.glyph,
                    device_size,
                    emphasis,
                );
                let left = (pen + positioned.x * canvas.scale).round() as i32 + glyph.left;
                let top =
                    device_baseline + (positioned.y * canvas.scale).round() as i32 + glyph.top;
                if let Some(image) = glyph.image {
                    canvas.gpu_image(
                        DeviceRect::new(
                            left,
                            top,
                            left + image.width as i32,
                            top + image.height as i32,
                        ),
                        clip,
                        image,
                        // A colour glyph is a picture: white leaves it as it is.
                        if glyph.colored {
                            Color(255, 255, 255) // theme-ratchet: content
                        } else {
                            color
                        },
                    );
                }
            }
            return;
        }
        let pen = canvas.device_f32(x as f32);
        for positioned in layout
            .glyphs
            .iter()
            .filter(|g| g.source.start >= source.start && g.source.start < source.end)
        {
            let (metrics, bitmap, colored) =
                font.rasterize_indexed_colored(positioned.face, positioned.glyph, device_size);
            let glyph_x = (pen + positioned.x * canvas.scale).round() as i32 + metrics.xmin;
            let height = i32::try_from(metrics.height).unwrap_or(i32::MAX);
            let glyph_y = device_baseline + (positioned.y * canvas.scale).round() as i32
                - height
                - metrics.ymin;
            if let Some(rgba) = colored {
                // An emoji is its own picture: drawn upright in its own
                // colours, whatever the text around it is set in.
                for (row, pixels) in rgba.chunks(metrics.width.max(1) * 4).enumerate() {
                    let pixel_y = glyph_y + i32::try_from(row).unwrap_or(i32::MAX);
                    if pixel_y < clip_top || pixel_y >= clip_bottom {
                        continue;
                    }
                    for (column, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                        let Some(straight) = unpremultiplied(pixel) else {
                            continue;
                        };
                        blend_picture_pixel(
                            canvas,
                            glyph_x + i32::try_from(column).unwrap_or(i32::MAX),
                            pixel_y,
                            straight,
                            pixel[3],
                        );
                    }
                }
                continue;
            }
            for row in 0..metrics.height {
                let pixel_y = glyph_y + i32::try_from(row).unwrap_or(i32::MAX);
                if pixel_y < clip_top || pixel_y >= clip_bottom {
                    continue;
                }
                // An italic row leans by how far it stands above the baseline, so
                // the glyph pivots on the line it rests on rather than sliding off
                // it, and a descender leans back the other way.
                let lean = if emphasis.italic {
                    let above = height + metrics.ymin - i32::try_from(row).unwrap_or(i32::MAX);
                    ITALIC_SLANT * above as f32
                } else {
                    0.0
                };
                // The row lands between two columns, so it is split across both in
                // 256ths of a pixel. An upright row falls squarely on its own
                // column and comes through untouched.
                let column_shift = lean.floor();
                let ahead_weight = ((1.0 - (lean - column_shift)) * 256.0).round() as u32;
                let behind_weight = 256 - ahead_weight;
                let column_shift = column_shift as i32;
                let coverage = |column: usize| {
                    u32::from(
                        (0..=smear)
                            .filter_map(|behind| {
                                column
                                    .checked_sub(behind)
                                    .filter(|source| *source < metrics.width)
                                    .map(|source| bitmap[row * metrics.width + source])
                            })
                            .max()
                            .unwrap_or(0),
                    )
                };
                // A row that leans between columns reaches one column further than
                // the glyph it was rasterized from.
                let trailing = usize::from(behind_weight > 0);
                let mut previous = 0;
                for column in 0..metrics.width + smear + trailing {
                    let ahead = coverage(column);
                    let alpha =
                        ((ahead * ahead_weight + previous * behind_weight + 128) / 256) as u8;
                    previous = ahead;
                    if alpha == 0 {
                        continue;
                    }
                    blend_pixel(
                        canvas,
                        glyph_x + column_shift + i32::try_from(column).unwrap_or(i32::MAX),
                        pixel_y,
                        color,
                        alpha,
                    );
                }
            }
        }
    });
}

/// One premultiplied RGBA pixel's colour without its alpha, or `None` where
/// it is wholly transparent.
pub fn unpremultiplied(pixel: &[u8]) -> Option<Color> {
    let alpha = u16::from(*pixel.get(3)?);
    if alpha == 0 {
        return None;
    }
    let channel = |value: u8| ((u16::from(value) * 255 + alpha / 2) / alpha).min(255) as u8;
    Some(Color(
        channel(pixel[0]),
        channel(pixel[1]),
        channel(pixel[2]),
    ))
}

/// Whether the caret is visible at `elapsed` since last movement; phase 0 is solid so typing never
/// blanks it.
pub fn caret_is_visible(elapsed: Duration) -> bool {
    (elapsed.as_millis() / CARET_BLINK_PHASE.as_millis()).is_multiple_of(2)
}

/// Monotonic bounce step at `elapsed` (rises by `THINKING_CYCLE_STEPS` per `THINKING_CYCLE`); never
/// resets so dot rhythm stays continuous across UI updates.
pub fn thinking_step(elapsed: Duration) -> u64 {
    let steps = elapsed
        .as_millis()
        .saturating_mul(u128::from(THINKING_CYCLE_STEPS))
        / THINKING_CYCLE.as_millis();
    u64::try_from(steps).unwrap_or(u64::MAX)
}

/// Normalized dot height from `0.0` to `1.0` at `step`: a parabolic gravity arc staggered
/// left-to-right so hops travel as a wave with every dot resting before the next cycle.
pub fn thinking_dot_lift(step: u64, dot: usize) -> f32 {
    let phase = (step % THINKING_CYCLE_STEPS) as f32 / THINKING_CYCLE_STEPS as f32;
    let hop = (phase - dot as f32 * THINKING_DOT_STAGGER).rem_euclid(1.0);
    if hop >= THINKING_HOP_SPAN {
        return 0.0;
    }
    let travel = hop / THINKING_HOP_SPAN;
    4.0 * travel * (1.0 - travel)
}

/// Draw the thinking indicator with its top-left corner at `(x, y)`: a small
/// speech bubble whose three dots hop, one after another, for as long as the
/// agent is working on the answer it stands in for.
#[allow(clippy::too_many_arguments)]
pub fn draw_thinking_indicator(
    canvas: &mut Canvas<'_>,
    x: i32,
    y: i32,
    accent: Color,
    step: u64,
    clip_top: i32,
    clip_bottom: i32,
) {
    let started = canvas.gpu_commands();
    let mark = gpu_scene::ThinkingMark {
        commands: 0..0,
        x,
        y,
        accent,
        clip_top,
        clip_bottom,
        clip: canvas.clip,
        origin_y: canvas.origin_y,
        ink: canvas.ink,
    };
    let (left, top) = (x as f32, y as f32);
    let radius = thinking_bubble_height() as f32 / 2.0;
    let half_width = thinking_bubble_width() as f32 / 2.0;
    let (center_x, center_y) = (left + half_width, top + radius);
    // Draw body and tail as one shape in one pass to avoid a double-blended seam, and anchor tail
    // corners to `bottom` so pill height rounding preserves tail drop.
    let bottom = top + thinking_bubble_height() as f32;
    let tail = [
        (left + text_pixels(12.0), bottom - text_pixels(8.0)),
        (left + text_pixels(29.0), bottom - text_pixels(2.0)),
        (left + text_pixels(6.0), bottom + text_pixels(6.0)),
    ];
    let tail_rounding = thinking_tail_rounding();
    blend_shape(
        canvas,
        Area {
            x,
            y,
            width: thinking_bubble_width(),
            height: thinking_bubble_height() + thinking_tail_drop(),
        },
        clip_top,
        clip_bottom,
        thinking_bubble_color(),
        &[
            center_x, center_y, half_width, radius, tail[0].0, tail[0].1, tail[1].0, tail[1].1,
            tail[2].0, tail[2].1,
        ],
        |point_x, point_y| {
            rounded_box_distance(
                point_x, point_y, center_x, center_y, half_width, radius, radius,
            )
            .min(triangle_distance(point_x, point_y, tail) - tail_rounding)
        },
    );
    let dot_radius = thinking_dot_radius();
    let (dot_left, dot_spacing) = (thinking_dot_left(), thinking_dot_spacing());
    let (dot_rest, dot_rise) = (thinking_dot_rest(), thinking_dot_rise());
    for dot in 0..3 {
        let lift = thinking_dot_lift(step, dot);
        let dot_x = left + dot_left + dot as f32 * dot_spacing;
        let dot_y = top + dot_rest - lift * dot_rise;
        let color = mix_color(
            thinking_bubble_color(),
            accent,
            THINKING_DOT_RESTING_TONE + (1.0 - THINKING_DOT_RESTING_TONE) * lift,
        );
        let reach = dot_radius.ceil() as i32;
        blend_shape(
            canvas,
            Area {
                x: dot_x.floor() as i32 - reach,
                y: dot_y.floor() as i32 - reach,
                width: reach * 2 + 1,
                height: reach * 2 + 1,
            },
            clip_top,
            clip_bottom,
            color,
            &[dot_x, dot_y, dot_radius],
            |point_x, point_y| circle_distance(point_x, point_y, dot_x, dot_y, dot_radius),
        );
    }
    canvas.mark_thinking(started, mark);
}

/// Blend the shape `distance` describes into `area` in `color`, clipped to the
/// rows from `clip_top` up to but not including `clip_bottom`.
///
/// `distance` answers how far a point lies from the shape's edge in pixels,
/// negative inside it, and each pixel is blended by how much of it that
/// distance covers. Measuring coverage rather than testing pixel centers in or
/// out is what lets these small round shapes move by fractions of a pixel: a
/// dot halfway between two rows is drawn half into each, so a hop reads as
/// smooth flight instead of a stack of jumps.
///
/// The area is the shape's own bounds; the pixel of margin taken around it is
/// where its edge fades out.
///
/// `shape` is every number `distance` measures against — a center, a radius,
/// a corner of a triangle. A frame tells what it has to redraw from what its
/// drawing calls were made with, and a closure says nothing about itself, so
/// the caller states those numbers here. A dot that hopped a third of a pixel
/// keeps the same bounds and very nearly the same color, and this is what
/// makes the window draw it in its new place.
#[allow(clippy::too_many_arguments)]
pub fn blend_shape(
    canvas: &mut Canvas<'_>,
    area: Area,
    clip_top: i32,
    clip_bottom: i32,
    color: Color,
    shape: &[f32],
    distance: impl Fn(f32, f32) -> f32,
) {
    blend_faded_shape(
        canvas,
        area,
        (clip_top, clip_bottom),
        color,
        u8::MAX,
        shape,
        distance,
    );
}

pub fn blend_faded_shape(
    canvas: &mut Canvas<'_>,
    area: Area,
    (clip_top, clip_bottom): (i32, i32),
    color: Color,
    opacity: u8,
    shape: &[f32],
    distance: impl Fn(f32, f32) -> f32,
) {
    if opacity == 0 {
        return;
    }
    canvas.with_default_ink(Ink::Edge, |canvas| {
        // Map device-pixel centers back to the logical space `distance` uses, then scale the
        // returned signed distance to device pixels for crisp HiDPI anti-aliasing.
        let top = canvas
            .device(area.y.saturating_sub(1))
            .max(canvas.device(clip_top));
        let bottom = canvas
            .device(area.y.saturating_add(area.height).saturating_add(1))
            .min(canvas.device(clip_bottom));
        let left = canvas.device(area.x.saturating_sub(1)).max(0);
        let right = canvas.device(area.x.saturating_add(area.width).saturating_add(1));
        let signature = Signature::of(call::BLEND_SHAPE)
            .color(color)
            .area(area)
            .f32s(shape);
        // A whole shape keeps the signature it always had.
        let signature = if opacity == u8::MAX {
            signature
        } else {
            signature.byte(opacity)
        };
        if canvas.skip(DeviceRect::new(left, top, right, bottom), signature.value()) {
            return;
        }
        let scale = canvas.scale.max(f32::MIN_POSITIVE);
        // Nothing off the window is measured, however far a shape reaches past it.
        let shown = DeviceRect::new(left, top, right, bottom).clamped(canvas.bounds());
        for pixel_y in shown.top..shown.bottom {
            let mut start = shown.left;
            let mut held = 0;
            for pixel_x in shown.left..shown.right {
                let logical_x = (pixel_x as f32 + 0.5) / scale;
                let logical_y = (pixel_y as f32 + 0.5) / scale;
                let coverage = shape_coverage(canvas.device_f32(distance(logical_x, logical_y)));
                let coverage = if opacity == u8::MAX {
                    coverage
                } else {
                    ((u16::from(coverage) * u16::from(opacity) + 127) / 255) as u8
                };
                if coverage != held {
                    blend_span(canvas, pixel_y, start, pixel_x, color, held);
                    (start, held) = (pixel_x, coverage);
                }
            }
            blend_span(canvas, pixel_y, start, shown.right, color, held);
        }
    });
}

/// Blends a level run of equally covered device pixels: one rectangle for the graphics card, where
/// a pixel each would fill its scene with thousands.
fn blend_span(canvas: &mut Canvas<'_>, y: i32, left: i32, right: i32, color: Color, alpha: u8) {
    if alpha == 0 || left >= right {
        return;
    }
    let span = DeviceRect::new(left, y, right, y.saturating_add(1));
    if canvas.gpu_rect(span, canvas.bounds(), color, alpha, 0.0) {
        return;
    }
    for x in left..right {
        blend_pixel(canvas, x, y, color, alpha);
    }
}

/// Convert signed edge distance (negative inside, in device pixels from pixel center) to 8-bit
/// coverage over the `[-0.5, 0.5]` AA band.
pub fn shape_coverage(distance: f32) -> u8 {
    ((0.5 - distance).clamp(0.0, 1.0) * 255.0).round() as u8
}

/// The signed distance from `(x, y)` to a circle, negative inside it.
pub fn circle_distance(x: f32, y: f32, center_x: f32, center_y: f32, radius: f32) -> f32 {
    (x - center_x).hypot(y - center_y) - radius
}

/// The signed distance from `(x, y)` to a rounded rectangle, negative inside
/// it. A radius of half the shorter side makes the pill the thinking bubble
/// is.
pub fn rounded_box_distance(
    x: f32,
    y: f32,
    center_x: f32,
    center_y: f32,
    half_width: f32,
    half_height: f32,
    radius: f32,
) -> f32 {
    let corner_x = (x - center_x).abs() - (half_width - radius);
    let corner_y = (y - center_y).abs() - (half_height - radius);
    corner_x.max(0.0).hypot(corner_y.max(0.0)) + corner_x.max(corner_y).min(0.0) - radius
}

/// Signed distance from `(x, y)` to a round-capped stroke of `half_thickness` (negative inside);
/// round caps keep crossed strokes (e.g. close glyph) uniform at every angle.
pub fn segment_distance(
    x: f32,
    y: f32,
    from: (f32, f32),
    to: (f32, f32),
    half_thickness: f32,
) -> f32 {
    let (edge_x, edge_y) = (to.0 - from.0, to.1 - from.1);
    let (point_x, point_y) = (x - from.0, y - from.1);
    let along = ((point_x * edge_x + point_y * edge_y)
        / (edge_x * edge_x + edge_y * edge_y).max(f32::MIN_POSITIVE))
    .clamp(0.0, 1.0);
    (point_x - edge_x * along).hypot(point_y - edge_y * along) - half_thickness
}

/// Signed distance from `(x, y)` to a square outline of side `2 * half_side` centered at
/// `(center_x, center_y)` (negative inside the stroke), computed as the unsigned distance to the
/// square's edge.
pub fn outline_distance(
    x: f32,
    y: f32,
    center_x: f32,
    center_y: f32,
    half_side: f32,
    half_thickness: f32,
) -> f32 {
    let corner_x = (x - center_x).abs() - half_side;
    let corner_y = (y - center_y).abs() - half_side;
    let square = corner_x.max(0.0).hypot(corner_y.max(0.0)) + corner_x.max(corner_y).min(0.0);
    square.abs() - half_thickness
}

/// Draw a chevron centered on `middle` (pointing down if `open`, else right), clipped to
/// `[clip_top, clip_bottom)`.
pub fn draw_chevron(
    canvas: &mut Canvas<'_>,
    x: i32,
    middle: i32,
    open: bool,
    color: Color,
    clip_top: i32,
    clip_bottom: i32,
) {
    canvas.with_default_ink(Ink::Edge, |canvas| {
        let half = seeddesk_ui::appearance::metric(4) as f32;
        let (x, y) = (x as f32, middle as f32);
        let corners = if open {
            [
                (x, y - half / 2.0),
                (x + half * 2.0, y - half / 2.0),
                (x + half, y + half),
            ]
        } else {
            [
                (x + half / 2.0, y - half),
                (x + half / 2.0, y + half),
                (x + half * 2.0, y),
            ]
        };
        blend_shape(
            canvas,
            Area {
                x: x as i32 - 1,
                y: (y - half) as i32 - 1,
                width: (half * 2.0) as i32 + 3,
                height: (half * 2.0) as i32 + 3,
            },
            clip_top,
            clip_bottom,
            color,
            &[x, y, half, f32::from(u8::from(open))],
            |px, py| triangle_distance(px, py, corners),
        );
    });
}

/// Signed distance from `(x, y)` to triangle `corners` (negative inside); subtracting a radius
/// rounds its corners (used for the thinking bubble's tail tip).
pub fn triangle_distance(x: f32, y: f32, corners: [(f32, f32); 3]) -> f32 {
    let winding = ((corners[1].0 - corners[0].0) * (corners[2].1 - corners[0].1)
        - (corners[1].1 - corners[0].1) * (corners[2].0 - corners[0].0))
        .signum();
    let mut nearest = f32::INFINITY;
    let mut inside = true;
    for corner in 0..3 {
        let (from, to) = (corners[corner], corners[(corner + 1) % 3]);
        let (edge_x, edge_y) = (to.0 - from.0, to.1 - from.1);
        let (point_x, point_y) = (x - from.0, y - from.1);
        let along = ((point_x * edge_x + point_y * edge_y)
            / (edge_x * edge_x + edge_y * edge_y).max(f32::MIN_POSITIVE))
        .clamp(0.0, 1.0);
        let (gap_x, gap_y) = (point_x - edge_x * along, point_y - edge_y * along);
        nearest = nearest.min(gap_x.hypot(gap_y));
        inside &= winding * (edge_x * point_y - edge_y * point_x) >= 0.0;
    }
    if inside {
        -nearest
    } else {
        nearest
    }
}

pub fn mix_color(from: Color, to: Color, fraction: f32) -> Color {
    let fraction = fraction.clamp(0.0, 1.0);
    let channel = |from: u8, to: u8| {
        (f32::from(from) + (f32::from(to) - f32::from(from)) * fraction).round() as u8
    };
    Color(
        channel(from.0, to.0),
        channel(from.1, to.1),
        channel(from.2, to.2),
    )
}

pub fn fill(canvas: &mut Canvas<'_>, color: Color) {
    canvas.with_default_ink(Ink::Fill, |canvas| {
        let bounds = canvas.bounds();
        if canvas.skip(bounds, Signature::of(call::FILL).color(color).value()) {
            return;
        }
        if canvas.gpu_rect(bounds, bounds, color, 255, 0.0) {
            return;
        }
        for y in bounds.top..bounds.bottom {
            fill_device_span(canvas, y, bounds.left, bounds.right, color);
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub fn fill_rect(canvas: &mut Canvas<'_>, x: i32, y: i32, width: i32, height: i32, color: Color) {
    canvas.with_default_ink(
        Ink::of_box(i64::from(width), i64::from(height), 2),
        |canvas| {
            let (left, top) = (canvas.device(x), canvas.device(y).max(canvas.bounds().top));
            let (right, bottom) = (
                canvas.device(x.saturating_add(width)),
                canvas
                    .device(y.saturating_add(height))
                    .min(canvas.bounds().bottom),
            );
            let bounds = DeviceRect::new(left, top, right, bottom);
            canvas.covers(bounds);
            if canvas.skip(bounds, Signature::of(call::FILL_RECT).color(color).value()) {
                return;
            }
            if canvas.gpu_rect(bounds, canvas.bounds(), color, 255, 0.0) {
                return;
            }
            for pixel_y in top..bottom {
                fill_device_span(canvas, pixel_y, left, right, color);
            }
        },
    );
}

/// Clip once per opaque row against canvas and dirty-region bounds to enable bulk BGRA fills
/// instead of per-pixel bounds checks.
fn fill_device_span(canvas: &mut Canvas<'_>, y: i32, left: i32, right: i32, color: Color) {
    if y < canvas.bounds().top || y >= canvas.bounds().bottom || canvas.device_width <= 0 {
        return;
    }
    for (clip_left, clip_right) in canvas.row_spans(y).iter() {
        fill_clipped_span(canvas, y, left.max(clip_left), right.min(clip_right), color);
    }
}

/// One contiguous run of a row, already cut against everything that could
/// shorten it.
fn fill_clipped_span(canvas: &mut Canvas<'_>, y: i32, left: i32, right: i32, color: Color) {
    let y = y.saturating_add(canvas.origin_y);
    let left = left.clamp(0, canvas.device_width) as usize;
    let right = right.clamp(0, canvas.device_width) as usize;
    if left >= right {
        return;
    }
    let Some(start) = (y as usize)
        .checked_mul(canvas.device_width as usize)
        .and_then(|row| row.checked_add(left))
        .and_then(|pixel| pixel.checked_mul(4))
    else {
        return;
    };
    let Some(remaining) = canvas.pixels.get_mut(start..) else {
        return;
    };
    let bytes = (right - left).saturating_mul(4).min(remaining.len());
    let pixels = bytes / 4;
    // Copy 16-pixel (64-byte) blocks first so LLVM always lowers to vector stores across multiple
    // codegen units; per-pixel 4-byte stores failed to merge and made full-window redraws 2.5x
    // slower.
    let color = color.presented(canvas.ink.unwrap_or(Ink::Fill));
    let pixel = [color.2, color.1, color.0, 255];
    let block: [u8; 64] = std::array::from_fn(|index| pixel[index % 4]);
    let mut blocks = remaining[..bytes].chunks_exact_mut(block.len());
    for chunk in &mut blocks {
        chunk.copy_from_slice(&block);
    }
    for chunk in blocks.into_remainder().as_chunks_mut::<4>().0 {
        *chunk = pixel;
    }
    if let Some(mask) = canvas.trusted_mask.as_deref_mut() {
        let pixel_start = start / 4;
        if let Some(span) = mask.get_mut(pixel_start..pixel_start + pixels) {
            span.fill(u8::from(seeddesk_ui::appearance::TrustedSurface::active()));
        }
    }
}

fn tint_pixel(canvas: &mut Canvas<'_>, x: i32, y: i32, coverage: u8) {
    if coverage == 0 || !canvas.paints(x, y) {
        return;
    }
    let (Ok(width), Ok(height), Ok(x), Ok(y)) = (
        usize::try_from(canvas.device_width),
        usize::try_from(canvas.device_height),
        usize::try_from(x),
        usize::try_from(y.saturating_add(canvas.origin_y)),
    ) else {
        return;
    };
    if x >= width || y >= height {
        return;
    }
    let Some(index) = y
        .checked_mul(width)
        .and_then(|row| row.checked_add(x))
        .and_then(|pixel| pixel.checked_mul(4))
    else {
        return;
    };
    let Some(pixel) = canvas.pixels.get_mut(index..index + 4) else {
        return;
    };
    let coverage = u16::from(coverage);
    for channel in &mut pixel[..3] {
        let original = u16::from(*channel);
        let tinted = u16::from(hover_tint_channel(*channel));
        *channel = ((tinted * coverage + original * (255 - coverage)) / 255) as u8;
    }
    pixel[3] = 255;
    if let Some(slot) = canvas
        .trusted_mask
        .as_deref_mut()
        .and_then(|mask| mask.get_mut(index / 4))
    {
        *slot = u8::from(seeddesk_ui::appearance::TrustedSurface::active());
    }
}

/// Apply the shared 1/8 hover lift to a rounded logical box matching `radius` without altering its
/// theme or state; clipped edges stay square for partially scrolled controls or adjacent sibling
/// rows.
pub fn tint_rounded_area(canvas: &mut Canvas<'_>, area: Area, radius: i32, clip: Area) {
    if area.width <= 0 || area.height <= 0 || clip.width <= 0 || clip.height <= 0 {
        return;
    }
    let radius = radius.clamp(0, area.width.min(area.height) / 2);
    let left = canvas.device(area.x);
    let top = canvas.device(area.y);
    let width = canvas.device(area.x.saturating_add(area.width)) - left;
    let height = canvas.device(area.y.saturating_add(area.height)) - top;
    let radius = canvas.device(radius);
    // The clip as local columns and rows of the box, in the same device
    // pixels, so a clip edge that shares a logical edge with the box shares
    // the device one too.
    let clip_left = (canvas.device(clip.x) - left).max(0);
    let clip_top = (canvas.device(clip.y) - top).max(0);
    let clip_right = (canvas.device(clip.x.saturating_add(clip.width)) - left).min(width);
    let clip_bottom = (canvas.device(clip.y.saturating_add(clip.height)) - top).min(height);
    if canvas.skip(
        DeviceRect::new(
            left + clip_left,
            top + clip_top,
            left + clip_right,
            top + clip_bottom,
        ),
        Signature::of(call::TINT_ROUNDED_AREA)
            .i32(width)
            .i32(height)
            .i32(radius)
            .i32(clip_left)
            .i32(clip_top)
            .i32(clip_right)
            .i32(clip_bottom)
            .value(),
    ) {
        return;
    }
    // The GPU pass lays the light `hover_tint_channel` lifts each pixel by
    // below, so its white and opacity are that function's and no theme role:
    // a theme reaching only one of the two would light them differently.
    if canvas.gpu_rect(
        DeviceRect::new(left, top, left + width, top + height),
        DeviceRect::new(
            left + clip_left,
            top + clip_top,
            left + clip_right,
            top + clip_bottom,
        ),
        Color(255, 255, 255),
        32,
        radius as f32,
    ) {
        return;
    }
    for local_y in clip_top..clip_bottom {
        let rounded_row = local_y < radius || local_y >= height - radius;
        for local_x in clip_left..clip_right {
            let coverage = if !rounded_row || (local_x >= radius && local_x < width - radius) {
                u8::MAX
            } else {
                corner_coverage(local_x, local_y, width, height, radius)
            };
            if coverage > 0 {
                tint_pixel(canvas, left + local_x, top + local_y, coverage);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn shade_rect(
    canvas: &mut Canvas<'_>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    color: Color,
    alpha: u8,
) {
    canvas.with_default_ink(
        Ink::of_box(i64::from(width), i64::from(height), 2),
        |canvas| {
            let (left, top) = (
                canvas.device(x).max(0),
                canvas.device(y).max(canvas.bounds().top),
            );
            let (right, bottom) = (
                canvas.device(x.saturating_add(width)),
                canvas.device(y.saturating_add(height)),
            );
            let bounds = DeviceRect::new(left, top, right, bottom);
            if canvas.skip(
                bounds,
                Signature::of(call::SHADE_RECT)
                    .color(color)
                    .byte(alpha)
                    .value(),
            ) {
                return;
            }
            if canvas.gpu_rect(bounds, canvas.bounds(), color, alpha, 0.0) {
                return;
            }
            // Blending depends on underlying pixels, which stays valid on partial repaints because
            // damaged regions rebuild back-to-front from the background in full draw order.
            for pixel_y in top..bottom {
                for pixel_x in left..right {
                    blend_pixel(canvas, pixel_x, pixel_y, color, alpha);
                }
            }
        },
    );
}

/// Draw a layered control and composite the result at `opacity` so overlapping fills, outlines, and
/// text act as one surface instead of darkening at overlaps.
pub fn paint_area_with_opacity(
    canvas: &mut Canvas<'_>,
    area: Area,
    opacity: u8,
    paint: impl FnOnce(&mut Canvas<'_>),
) {
    if opacity == u8::MAX {
        paint(canvas);
        return;
    }

    let device_width = canvas.device_width.max(0);
    let device_height = canvas.device_height.max(0);
    let left = canvas.device(area.x).clamp(0, device_width);
    let right = canvas
        .device(area.x.saturating_add(area.width))
        .clamp(left, device_width);
    let top = canvas
        .device(area.y)
        .saturating_add(canvas.origin_y)
        .clamp(0, device_height);
    let bottom = canvas
        .device(area.y.saturating_add(area.height))
        .saturating_add(canvas.origin_y)
        .clamp(top, device_height);
    // Still run the inner drawing calls even when compositing is skipped so plan and paint passes
    // emit identical call sequences in the same order.
    if canvas.skip(
        DeviceRect::new(left, top - canvas.origin_y, right, bottom - canvas.origin_y),
        Signature::of(call::AREA_OPACITY).byte(opacity).value(),
    ) {
        paint(canvas);
        return;
    }
    if let CanvasWork::Gpu(scene) = &mut canvas.work {
        scene.push(gpu_scene::Command::Save(DeviceRect::new(
            left, top, right, bottom,
        )));
        paint(canvas);
        if let CanvasWork::Gpu(scene) = &mut canvas.work {
            scene.push(gpu_scene::Command::Restore(opacity));
        }
        return;
    }
    let Ok(row_bytes) = usize::try_from(right.saturating_sub(left).saturating_mul(4)) else {
        paint(canvas);
        return;
    };
    let Ok(rows) = usize::try_from(bottom.saturating_sub(top)) else {
        paint(canvas);
        return;
    };
    let Some(capacity) = row_bytes.checked_mul(rows) else {
        paint(canvas);
        return;
    };
    if capacity == 0 {
        paint(canvas);
        return;
    }
    // Kept beside the byte offset the rows are read at, because cutting a row
    // against the regions this pass paints is done in device columns.
    let left_column = left;
    let (Ok(device_width), Ok(left)) = (usize::try_from(device_width), usize::try_from(left))
    else {
        paint(canvas);
        return;
    };
    let row_start = |y: i32| {
        usize::try_from(y)
            .ok()
            .and_then(|y| y.checked_mul(device_width))
            .and_then(|row| row.checked_add(left))
            .and_then(|pixel| pixel.checked_mul(4))
    };
    let mut underneath = Vec::with_capacity(capacity);
    for y in top..bottom {
        let Some(start) = row_start(y) else {
            paint(canvas);
            return;
        };
        let Some(row) = canvas.pixels.get(start..start.saturating_add(row_bytes)) else {
            paint(canvas);
            return;
        };
        underneath.extend_from_slice(row);
    }

    paint(canvas);

    // The area is read back whole, which costs nothing but reads, and written
    // back only where this pass paints: outside those regions the buffer
    // already holds the composite the last frame made there.
    let opacity = u16::from(opacity);
    for (row_index, y) in (top..bottom).enumerate() {
        let Some(start) = row_start(y) else {
            continue;
        };
        for (clip_left, clip_right) in canvas.row_spans(y - canvas.origin_y).iter() {
            let from = left_column.max(clip_left).clamp(left_column, right);
            let to = right.min(clip_right).clamp(left_column, right);
            if from >= to {
                continue;
            }
            let offset = ((from - left_column) as usize).saturating_mul(4);
            let length = ((to - from) as usize).saturating_mul(4);
            let Some(drawn) = canvas
                .pixels
                .get_mut(start.saturating_add(offset)..start.saturating_add(offset + length))
            else {
                continue;
            };
            let original_start = row_index * row_bytes + offset;
            let original = &underneath[original_start..original_start + length];
            for (drawn, original) in drawn.iter_mut().zip(original) {
                *drawn = ((u16::from(*drawn) * opacity + u16::from(*original) * (255 - opacity))
                    / 255) as u8;
            }
        }
    }
}

pub fn veil_rect(
    canvas: &mut Canvas<'_>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    (color, alpha): (Color, u8),
) {
    shade_rect(canvas, x, y, width, height, color, alpha);
}

#[allow(clippy::too_many_arguments)]
pub fn rounded_rect(
    canvas: &mut Canvas<'_>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    radius: i32,
    color: Color,
) {
    canvas.with_default_ink(Ink::Fill, |canvas| {
        rounded_rect_clipped(
            canvas,
            x,
            y,
            width,
            height,
            radius,
            color,
            i32::MIN,
            i32::MAX,
        );
    });
}

/// `rounded_rect`, clipped to the rows from `clip_top` up to but not including
/// `clip_bottom`. The rounding stays anchored to the unclipped rectangle, so a
/// bubble that runs off either end of the conversation keeps its real shape
/// where it is still drawn.
///
/// The four straight edges land on whole pixels and stay crisp; only the
/// corner boxes are anti-aliased, and only their pixels pay for the arc
/// measurement.
#[allow(clippy::too_many_arguments)]
pub fn rounded_rect_clipped(
    canvas: &mut Canvas<'_>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    radius: i32,
    color: Color,
    clip_top: i32,
    clip_bottom: i32,
) {
    canvas.with_default_ink(Ink::Fill, |canvas| {
        if width <= 0 || height <= 0 {
            return;
        }
        let radius = radius.clamp(0, width.min(height) / 2);
        // The box and its corner arcs are measured in the device pixels that draw
        // them, so the curve is sampled at the display's own resolution rather
        // than stepped in logical pixels.
        let left = canvas.device(x);
        let top = canvas.device(y);
        let device_width = canvas.device(x.saturating_add(width)) - left;
        let device_height = canvas.device(y.saturating_add(height)) - top;
        let device_radius = canvas.device(radius);
        let (clip_top, clip_bottom) = (
            canvas.device(clip_top).max(canvas.bounds().top),
            canvas.device(clip_bottom).min(canvas.bounds().bottom),
        );
        let columns = clipped_local_rows(left, device_width, 0, canvas.device_width);
        if columns.is_empty() {
            return;
        }
        let rows = clipped_local_rows(top, device_height, clip_top, clip_bottom);
        canvas.covers(DeviceRect::new(
            left + columns.start,
            top + rows.start,
            left + columns.end,
            top + rows.end,
        ));
        if canvas.skip(
            DeviceRect::new(
                left + columns.start,
                top + rows.start,
                left + columns.end,
                top + rows.end,
            ),
            // The rounding is anchored to the whole rectangle rather than the
            // part of it that is drawn, so the shape it cuts depends on the
            // unclipped box as well as on the rows this call reaches.
            Signature::of(call::ROUNDED_RECT)
                .color(color)
                .i32(device_width)
                .i32(device_height)
                .i32(device_radius)
                .i32(columns.start)
                .i32(columns.end)
                .i32(rows.start)
                .i32(rows.end)
                .value(),
        ) {
            return;
        }
        if canvas.gpu_rect(
            DeviceRect::new(left, top, left + device_width, top + device_height),
            DeviceRect::new(0, clip_top, canvas.device_width, clip_bottom),
            color,
            255,
            device_radius as f32,
        ) {
            return;
        }
        for local_y in rows {
            let rounded_row = local_y < device_radius || local_y >= device_height - device_radius;
            if !rounded_row {
                fill_device_span(
                    canvas,
                    top + local_y,
                    left + columns.start,
                    left + columns.end,
                    color,
                );
                continue;
            }
            fill_device_span(
                canvas,
                top + local_y,
                left + columns.start.max(device_radius),
                left + columns.end.min(device_width - device_radius),
                color,
            );
            let left_end = columns.end.min(device_radius);
            let right_start = columns
                .start
                .max(device_width - device_radius)
                .max(left_end);
            for local_x in (columns.start..left_end).chain(right_start..columns.end) {
                let coverage =
                    corner_coverage(local_x, local_y, device_width, device_height, device_radius);
                if coverage > 0 {
                    blend_pixel(canvas, left + local_x, top + local_y, color, coverage);
                }
            }
        }
    });
}

/// Rows of a potentially very tall box that can affect the vertical clip.
/// Use widened subtraction so a block far above the viewport cannot overflow
/// while converting the window-space clip into local coordinates.
pub fn clipped_local_rows(top: i32, height: i32, clip_top: i32, clip_bottom: i32) -> Range<i32> {
    let height = i64::from(height.max(0));
    let start = (i64::from(clip_top) - i64::from(top)).clamp(0, height);
    let end = (i64::from(clip_bottom) - i64::from(top)).clamp(0, height);
    let start = i32::try_from(start).unwrap_or(i32::MAX);
    let end = i32::try_from(end.max(i64::from(start))).unwrap_or(i32::MAX);
    start..end
}

/// Window scanout surface bridging logical layout units and device pixels: callers lay out in
/// logical coordinates, and primitives rasterize directly at device scale for crisp HiDPI
/// rendering.
pub struct Canvas<'a> {
    pub pixels: &'a mut [u8],
    pub device_width: i32,
    pub device_height: i32,
    /// Device pixels per logical pixel, exactly as the compositor reported it.
    pub scale: f32,
    /// Whether this pass paints the whole window, plans the next one, or
    /// repaints only the regions the frame changed. Every drawing call below
    /// asks it before writing a pixel; see [`damage`].
    pub work: CanvasWork<'a>,
    /// What is being drawn, for high contrast: set by the drawing calls that
    /// know, and otherwise read off a box's thickness ([`Ink::of_box`]).
    pub ink: Option<Ink>,
    pub clip: Option<DeviceRect>,
    /// Vertical device translation of a scrolling panel, shared by raster and GPU.
    pub origin_y: i32,
    /// Optional per-pixel `TrustedSurface` mask (`device_width * device_height`),
    /// populated during style-gallery captures so trusted pixels are recorded
    /// without altering production rendering.
    pub trusted_mask: Option<&'a mut [u8]>,
}

impl<'a> Canvas<'a> {
    pub fn with_trusted_mask(mut self, mask: &'a mut [u8]) -> Self {
        self.trusted_mask = Some(mask);
        self
    }
}

impl Canvas<'_> {
    /// Draw a logical panel at a translated vertical origin without allocating
    /// another buffer. The enclosing clip remains in physical window space.
    pub fn translated<T>(&mut self, y: i32, paint: impl FnOnce(&mut Self) -> T) -> T {
        let delta = self.device(y);
        let old_origin = self.origin_y;
        let old_clip = self.clip;
        self.origin_y = old_origin.saturating_add(delta);
        self.clip = old_clip.map(|rect| {
            DeviceRect::new(rect.left, rect.top - delta, rect.right, rect.bottom - delta)
        });
        let result = paint(self);
        self.origin_y = old_origin;
        self.clip = old_clip;
        result
    }

    /// Something opaque is drawn over `bounds`, in this canvas's device
    /// pixels: it covers whatever text was drawn there before it
    /// ([`shown_text::cover`]).
    pub fn covers(&self, bounds: DeviceRect) {
        shown_text::cover(self.output_rect(bounds.clamped(self.bounds())), self.scale);
    }

    pub fn output_rect(&self, rect: DeviceRect) -> DeviceRect {
        DeviceRect::new(
            rect.left,
            rect.top.saturating_add(self.origin_y),
            rect.right,
            rect.bottom.saturating_add(self.origin_y),
        )
    }

    /// Keep a scroll viewport inside the same raster, GPU and inspection bounds.
    pub fn clipped<T>(&mut self, area: Area, paint: impl FnOnce(&mut Self) -> T) -> T {
        let bounds = DeviceRect::new(
            self.device(area.x),
            self.device(area.y),
            self.device(area.x + area.width),
            self.device(area.y + area.height),
        )
        .clamped(self.bounds());
        let outer = self.clip.replace(bounds);
        let result = paint(self);
        self.clip = outer;
        result
    }

    pub fn inked<T>(&mut self, ink: Ink, draw: impl FnOnce(&mut Self) -> T) -> T {
        let outer = self.ink.replace(ink);
        let result = draw(self);
        self.ink = outer;
        result
    }

    pub fn with_default_ink<T>(&mut self, ink: Ink, draw: impl FnOnce(&mut Self) -> T) -> T {
        if self.ink.is_some() {
            draw(self)
        } else {
            self.inked(ink, draw)
        }
    }

    pub fn ink_of(&self, rect: DeviceRect) -> Ink {
        self.ink.unwrap_or_else(|| {
            Ink::of_box(
                i64::from(rect.right - rect.left),
                i64::from(rect.bottom - rect.top),
                (2.0 * self.scale).round() as i64,
            )
        })
    }

    /// The device pixel a logical coordinate lands on. Both edges of a box are
    /// mapped through this and rounded alike, so boxes that share a logical
    /// edge still share a device one.
    pub fn device(&self, logical: i32) -> i32 {
        (logical as f32 * self.scale).round() as i32
    }

    fn device_f32(&self, logical: f32) -> f32 {
        logical * self.scale
    }
}

/// 8-bit corner-arc alpha coverage at pixel `(local_x, local_y)` within `(width, height)`, sampled
/// at pixel centers against a corner circle inset by `radius`.
pub fn corner_coverage(local_x: i32, local_y: i32, width: i32, height: i32, radius: i32) -> u8 {
    let radius = radius as f32;
    let center_x = local_x as f32 + 0.5;
    let center_y = local_y as f32 + 0.5;
    let offset_x = (radius - center_x).max(center_x - (width as f32 - radius));
    let offset_y = (radius - center_y).max(center_y - (height as f32 - radius));
    let distance = offset_x.max(0.0).hypot(offset_y.max(0.0)) - radius;
    let coverage = (0.5 - distance).clamp(0.0, 1.0);
    (coverage * 255.0).round() as u8
}

/// Paints one device pixel, ignoring anything off the buffer or outside the
/// regions this pass repaints.
pub fn set_pixel(canvas: &mut Canvas<'_>, x: i32, y: i32, color: Color) {
    write_pixel(canvas, x, y, color, true);
}

/// One pixel of a picture on the software canvas, as the picture has it:
/// high contrast moves the colours an interface paints with, never a
/// picture's. The GPU canvas draws pictures as images (`gpu_image`).
pub fn set_picture_pixel(canvas: &mut Canvas<'_>, x: i32, y: i32, color: Color) {
    write_pixel(canvas, x, y, color, false);
}

fn write_pixel(canvas: &mut Canvas<'_>, x: i32, y: i32, color: Color, interface: bool) {
    if canvas.gpu_rect(
        DeviceRect::new(x, y, x.saturating_add(1), y.saturating_add(1)),
        canvas.bounds(),
        color,
        255,
        0.0,
    ) {
        return;
    }
    if !canvas.paints(x, y) {
        return;
    }
    let (Ok(width), Ok(height)) = (
        usize::try_from(canvas.device_width),
        usize::try_from(canvas.device_height),
    ) else {
        return;
    };
    let (Ok(x), Ok(y)) = (
        usize::try_from(x),
        usize::try_from(y.saturating_add(canvas.origin_y)),
    ) else {
        return;
    };
    if x >= width || y >= height {
        return;
    }
    let Some(index) = y
        .checked_mul(width)
        .and_then(|row| row.checked_add(x))
        .and_then(|pixel| pixel.checked_mul(4))
    else {
        return;
    };
    let Some(pixel) = canvas.pixels.get_mut(index..index + 4) else {
        return;
    };
    let color = if interface {
        color.presented(canvas.ink.unwrap_or(Ink::Edge))
    } else {
        color
    };
    pixel.copy_from_slice(&[color.2, color.1, color.0, 255]);
    if let Some(slot) = canvas
        .trusted_mask
        .as_deref_mut()
        .and_then(|mask| mask.get_mut(index / 4))
    {
        *slot = u8::from(seeddesk_ui::appearance::TrustedSurface::active());
    }
}

/// Blends one device pixel, ignoring anything off the buffer or outside the
/// regions this pass repaints.
pub fn blend_pixel(canvas: &mut Canvas<'_>, x: i32, y: i32, color: Color, alpha: u8) {
    blend_into(canvas, x, y, color, alpha, true);
}

/// One see-through pixel of a picture on the software canvas, as the
/// picture has it ([`set_picture_pixel`]).
pub fn blend_picture_pixel(canvas: &mut Canvas<'_>, x: i32, y: i32, color: Color, alpha: u8) {
    blend_into(canvas, x, y, color, alpha, false);
}

fn blend_into(canvas: &mut Canvas<'_>, x: i32, y: i32, color: Color, alpha: u8, interface: bool) {
    // Zero coverage leaves every channel untouched, as the glyph painters
    // and the GPU do; it must not make a transparent destination opaque.
    if alpha == 0 {
        return;
    }
    if canvas.gpu_rect(
        DeviceRect::new(x, y, x.saturating_add(1), y.saturating_add(1)),
        canvas.bounds(),
        color,
        alpha,
        0.0,
    ) {
        return;
    }
    if !canvas.paints(x, y) {
        return;
    }
    let (Ok(width), Ok(height)) = (
        usize::try_from(canvas.device_width),
        usize::try_from(canvas.device_height),
    ) else {
        return;
    };
    let (Ok(x), Ok(y)) = (
        usize::try_from(x),
        usize::try_from(y.saturating_add(canvas.origin_y)),
    ) else {
        return;
    };
    if x >= width || y >= height {
        return;
    }
    let Some(index) = y
        .checked_mul(width)
        .and_then(|row| row.checked_add(x))
        .and_then(|pixel| pixel.checked_mul(4))
    else {
        return;
    };
    let Some(pixel) = canvas.pixels.get_mut(index..index + 4) else {
        return;
    };
    let alpha = u16::from(alpha);
    let color = if interface {
        color.presented(canvas.ink.unwrap_or(Ink::Edge))
    } else {
        color
    };
    for (channel, source) in pixel[..3].iter_mut().zip([color.2, color.1, color.0]) {
        let destination = u16::from(*channel);
        let source = u16::from(source);
        *channel = ((source * alpha + destination * (255 - alpha)) / 255) as u8;
    }
    pixel[3] = 255;
    if let Some(slot) = canvas
        .trusted_mask
        .as_deref_mut()
        .and_then(|mask| mask.get_mut(index / 4))
    {
        *slot = u8::from(seeddesk_ui::appearance::TrustedSurface::active());
    }
}

#[cfg(test)]
mod raster_tests;

/// How many samples per logical pixel a pasted picture thumbnail holds.
pub const PICTURE_SAMPLE: i32 = 3;
pub const TRANSCRIPT_JUMP_OUTLINE: i32 = 1;
pub const CODE_COPY_OUTLINE: i32 = 1;
pub const INSTRUCTION_OUTLINE: i32 = 2;

pub fn caret_width() -> i32 {
    themed_metric(|spacing| spacing.transcript.caret_width)
}

pub fn caret_height() -> i32 {
    themed_metric(|spacing| spacing.transcript.caret_height)
}

pub fn selection_color() -> Color {
    themed(|palette| palette.window.selection)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrawnPicture {
    /// The box the picture takes, in logical pixels.
    pub width: i32,
    pub height: i32,
    /// The picture itself, scaled to [`PICTURE_SAMPLE`] times that box.
    pub image: Thumbnail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipboardImageKind {
    pub mime_type: &'static str,
    pub extension: &'static str,
    pub signature: &'static [u8],
}

/// The media types a clipboard picture may be offered as, along with the
/// signature the bytes must actually start with.
pub const CLIPBOARD_IMAGE_KINDS: &[ClipboardImageKind] = &[
    ClipboardImageKind {
        mime_type: "image/png",
        extension: "png",
        signature: b"\x89PNG\r\n\x1a\n",
    },
    ClipboardImageKind {
        mime_type: "image/jpeg",
        extension: "jpg",
        signature: b"\xff\xd8\xff",
    },
    ClipboardImageKind {
        mime_type: "image/gif",
        extension: "gif",
        signature: b"GIF8",
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    /// No bound at all, for tests about the row machinery itself rather than
    /// the size a chat picture may have.
    const UNBOUNDED_PNG: icon::PngLimits = icon::PngLimits {
        max_edge: u32::MAX,
        max_pixels: u64::MAX,
    };

    #[test]
    fn png_active_row_ranges_match_all_enlarged_and_reduced_spans() {
        for source in [1, 2, 3, 5, 8, 17] {
            for destination in [1, 2, 3, 4, 5, 9, 20] {
                let mut accumulator = PngAccumulator::new(1, destination, 1, source).unwrap();
                let mut previous = 0..0;
                for y in 0..source {
                    let expected = (0..destination as usize)
                        .filter(|&i| {
                            let (top, bottom) = source_span(i as u32, destination, source);
                            y >= top && y < bottom
                        })
                        .collect::<Vec<_>>();
                    let active = accumulator.active_rows(y);
                    assert!(active.start >= previous.start && active.end >= previous.end);
                    assert_eq!(active.clone().collect::<Vec<_>>(), expected);
                    previous = active;
                }
                assert_eq!(previous.end, destination as usize);
            }
        }
        assert_eq!(
            source_span(u32::MAX - 1, u32::MAX, u32::MAX),
            (u32::MAX - 1, u32::MAX)
        );
    }

    #[test]
    fn png_channel_totals_preserve_exact_averages_beyond_u64_capacity() {
        // Seed the exact totals of a valid, huge source into a tiny destination;
        // proving arithmetic at this boundary needs no huge image allocation.
        let mut accumulator = PngAccumulator::new(3, 1, u32::MAX, u32::MAX).unwrap();
        for (index, total) in accumulator.totals.iter_mut().enumerate() {
            let (left, right) = accumulator.columns[index];
            let count = u128::from(right - left) * u128::from(u32::MAX);
            assert!(count * 127 > u128::from(u64::MAX));
            *total = [0, count * 127, count * 255];
        }
        assert_eq!(accumulator.finish().unwrap().rgb, [0, 127, 255].repeat(3));
        assert!(PngAccumulator::new(u32::MAX, u32::MAX, 1, 1).is_err());
    }

    #[test]
    fn png_thumbnail_is_discarded_when_later_rows_or_checksum_are_invalid() {
        let rows = vec![0; 258 * 129];
        let mut png = seeddesk_core::png::test_png_rows((257, 129), 8, 0, &rows, &[], &[]);
        let mut position = 8;
        loop {
            let length =
                u32::from_be_bytes(png[position..position + 4].try_into().unwrap()) as usize;
            if &png[position + 4..position + 8] == b"IDAT" {
                png[position + 8 + length - 1] ^= 1; // Final Adler checksum byte.
                break;
            }
            position += length + 12;
        }
        let mut rows = rows;
        rows[258 * 100] = 5;
        let bad_filter = seeddesk_core::png::test_png_rows((257, 129), 8, 0, &rows, &[], &[]);
        for (png, reason) in [(png, "checksum"), (bad_filter, "filters a row")] {
            let mut fitted = false;
            let error = resample_png_rows(&png, CHAT_PICTURE_DECODE_LIMITS, |_, _| {
                fitted = true;
                Ok((2, 2))
            })
            .unwrap_err();
            assert!(fitted, "valid earlier rows must reach the accumulator");
            assert!(format!("{error:#}").contains(reason));
        }
    }

    #[test]
    fn png_thumbnail_fit_errors_stop_before_expanding_a_tall_picture() {
        let png = seeddesk_core::png::test_png_rows((1, u32::MAX), 8, 0, &[0; 8192], &[], &[]);
        let mut fitted = false;
        let error = resample_png_rows(&png, UNBOUNDED_PNG, |width, height| {
            assert_eq!((width, height), (1, u32::MAX));
            fitted = true;
            bail!("thumbnail cancelled")
        })
        .unwrap_err();
        assert!(fitted);
        assert!(format!("{error:#}").contains("thumbnail cancelled"));
    }

    /// Guards against OOM from a tiny PNG header claiming huge dimensions: `limits` must reject the
    /// header before `fit` runs or gigabytes of row buffers are allocated.
    #[test]
    fn chat_pictures_refuse_an_oversized_header_before_any_row_exists() {
        let header_only = |width: u32, height: u32, depth: u8, colour: u8| {
            let mut png = seeddesk_core::png::test_png_rows((1, 1), 8, 0, &[0, 0], &[], &[]);
            png[16..20].copy_from_slice(&width.to_be_bytes());
            png[20..24].copy_from_slice(&height.to_be_bytes());
            png[24] = depth;
            png[25] = colour;
            png
        };
        for (width, height, depth, colour) in [
            (u32::MAX, 1, 16, 6),
            (1, u32::MAX, 8, 0),
            (16_385, 1, 8, 6),
            (1, 16_385, 8, 6),
            (16_000, 4_001, 8, 6),
        ] {
            let png = header_only(width, height, depth, colour);
            assert!(png.len() < 100);
            let mut fitted = false;
            let error = resample_png_rows(&png, CHAT_PICTURE_DECODE_LIMITS, |_, _| {
                fitted = true;
                Ok((1, 1))
            })
            .unwrap_err();
            assert!(!fitted, "{width}x{height}");
            let message = format!("{error:#}");
            assert!(
                message.contains(&format!("a {width}x{height} PNG is outside")),
                "{width}x{height}: {message}"
            );
            assert!(!message.contains("memory"), "{width}x{height}: {message}");
            assert!(picture_thumbnail(png_kind(), &png).is_err());
            let error = decode_png(&png, CHAT_PICTURE_DECODE_LIMITS).unwrap_err();
            assert!(
                format!("{error:#}").contains("is outside"),
                "{width}x{height}"
            );
        }
    }

    /// The bound is a sanity limit, not a downscale target: ordinary
    /// screenshots far larger than the size conversion shrinks pictures to
    /// still draw directly, without ffmpeg.
    #[test]
    fn chat_pictures_of_large_displays_still_draw() {
        for (width, height) in [(2560, 1440), (3440, 1440), (3840, 2160), (7680, 2160)] {
            let raw = vec![0; (width as usize / 8 + 1) * height as usize];
            let png = seeddesk_core::png::test_png_rows((width, height), 1, 0, &raw, &[], &[]);
            let drawn = picture_thumbnail(png_kind(), &png)
                .unwrap_or_else(|error| panic!("{width}x{height}: {error:#}"));
            assert!(drawn.width > 0 && drawn.height > 0);
            let full = resample_png_rows(&png, CHAT_PICTURE_DECODE_LIMITS, |w, h| Ok((w, h)))
                .unwrap_or_else(|error| panic!("{width}x{height}: {error:#}"));
            assert_eq!((full.width, full.height), (width, height));
        }
    }

    #[test]
    fn streamed_png_resampling_matches_all_existing_picture_forms_and_sizes() {
        for png in [SCREEN_PNG, FILTERED_PNG, PALETTE_PNG, GRAY_ALPHA_PNG] {
            let decoded = decode_png(png, CHAT_PICTURE_DECODE_LIMITS).unwrap();
            for (width, height) in [(1, 1), (3, 2), (16, 8), (30, 24)] {
                assert_eq!(
                    resample_png_rows(png, CHAT_PICTURE_DECODE_LIMITS, |_, _| Ok((width, height)))
                        .unwrap(),
                    resample(&decoded, width, height)
                );
            }
        }
    }
    #[test]
    fn streamed_thumbnail_matches_every_colour_depth_filter_and_alpha_form() {
        for (colour, channels, depths) in [
            (0, 1, &[1, 2, 4, 8, 16][..]),
            (2, 3, &[8, 16][..]),
            (3, 1, &[1, 2, 4, 8][..]),
            (4, 2, &[8, 16][..]),
            (6, 4, &[8, 16][..]),
        ] {
            for &depth in depths {
                for filter in 0..5 {
                    let row_bytes = (5usize * channels * depth as usize).div_ceil(8);
                    let mut rows = vec![];
                    for _ in 0..4 {
                        rows.push(filter);
                        rows.extend((0..row_bytes).map(|i| (i * 19 + 7) as u8));
                    }
                    let palette = (0..256)
                        .flat_map(|i| [i as u8, 255 - i as u8, 31])
                        .collect::<Vec<_>>();
                    let alpha = if colour == 3 {
                        vec![128; 256]
                    } else if colour == 0 {
                        vec![0, 7]
                    } else if colour == 2 {
                        vec![0, 7, 0, 26, 0, 45]
                    } else {
                        vec![]
                    };
                    let png = seeddesk_core::png::test_png_rows(
                        (5, 4),
                        depth,
                        colour,
                        &rows,
                        &palette,
                        &alpha,
                    );
                    let decoded = decode_png(&png, CHAT_PICTURE_DECODE_LIMITS).unwrap();
                    for (width, height) in [(1, 1), (3, 2), (5, 4), (9, 8)] {
                        assert_eq!(
                            resample_png_rows(&png, CHAT_PICTURE_DECODE_LIMITS, |_, _| Ok((
                                width, height
                            )))
                            .unwrap(),
                            resample(&decoded, width, height),
                            "colour {colour} depth {depth} filter {filter}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_large_one_bit_picture_draws_without_expanded_picture_buffers() {
        let (width, height) = (16384u32, 16368u32);
        let raw = vec![0; (width as usize / 8 + 1) * height as usize];
        let png = seeddesk_core::png::test_png_rows((width, height), 1, 0, &raw, &[], &[]);
        drop(raw);
        let drawn = resample_png_rows(&png, UNBOUNDED_PNG, |_, _| Ok((190, 190))).unwrap();
        assert_eq!(drawn.rgb.len(), 190 * 190 * 3);
        assert!(drawn.rgb.iter().all(|byte| *byte == 0));
        let mut rows = 0;
        let mut pointer = None;
        icon::decode_png_rows(&png, UNBOUNDED_PNG, |w, h, y, pixels| {
            assert_eq!((w, h), (width, height));
            assert_eq!(y, rows);
            rows += 1;
            assert_eq!(pixels.len(), width as usize);
            assert_eq!(*pointer.get_or_insert(pixels.as_ptr()), pixels.as_ptr());
            Ok(())
        })
        .unwrap();
        assert_eq!(rows, height);
    }

    #[test]
    fn a_path_too_narrow_for_its_row_keeps_the_end_that_names_the_file() {
        let font = test_font();
        let path = "crates/seeddesk-mutator/src/markdown.rs";
        let whole =
            text_width(&font, path, seeddesk_ui::appearance::text_pixels(13.0)).ceil() as i32;
        assert_eq!(
            fit_text_suffix(
                &font,
                path,
                whole + 8,
                seeddesk_ui::appearance::text_pixels(13.0)
            ),
            path
        );
        let fitted = fit_text_suffix(
            &font,
            path,
            whole / 2,
            seeddesk_ui::appearance::text_pixels(13.0),
        );
        assert!(fitted.starts_with('…'), "{fitted}");
        assert!(fitted.ends_with("markdown.rs"), "{fitted}");
        assert!(
            text_width(&font, &fitted, seeddesk_ui::appearance::text_pixels(13.0))
                <= (whole / 2) as f32
        );
        assert_eq!(
            fit_text_suffix(&font, path, 0, seeddesk_ui::appearance::text_pixels(13.0)),
            ""
        );
        assert_eq!(
            fit_text_suffix(&font, "", 100, seeddesk_ui::appearance::text_pixels(13.0)),
            ""
        );
    }

    #[test]
    fn scaling_a_picture_averages_the_pixels_it_drops() {
        let source = Thumbnail::new(
            2,
            2,
            vec![0, 0, 0, 100, 100, 100, 200, 200, 200, 255, 255, 255],
        );
        let one = resample(&source, 1, 1);
        assert_eq!(one.rgb, vec![138, 138, 138]);
        // Enlarging covers every destination pixel from the source pixel it
        // stands on rather than leaving one blank.
        let four = resample(&source, 4, 4);
        assert_eq!((four.width, four.height), (4, 4));
        assert_eq!(&four.rgb[..3], [0, 0, 0]);
        assert_eq!(&four.rgb[45..48], [255, 255, 255]);
        for count in 1..8u32 {
            for source_length in 1..8u32 {
                for index in 0..count {
                    let (start, end) = source_span(index, count, source_length);
                    assert!(
                        start < end && end <= source_length,
                        "{index}/{count} of {source_length}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_caret_alternates_on_a_fixed_phase_and_starts_solid() {
        let phase = CARET_BLINK_PHASE;
        assert!(caret_is_visible(Duration::ZERO));
        assert!(caret_is_visible(phase - Duration::from_millis(1)));
        assert!(!caret_is_visible(phase));
        assert!(!caret_is_visible(phase * 2 - Duration::from_millis(1)));
        assert!(caret_is_visible(phase * 2));
        assert!(!caret_is_visible(phase * 101));
        assert!(caret_is_visible(phase * 200));
    }

    #[test]
    fn every_thinking_dot_hops_once_a_cycle_and_lands_between_hops() {
        for dot in 0..3 {
            let lifts = (0..THINKING_CYCLE_STEPS)
                .map(|step| thinking_dot_lift(step, dot))
                .collect::<Vec<_>>();
            let apex = lifts.iter().copied().fold(f32::MIN, f32::max);
            assert!(
                (0.97..=1.0).contains(&apex),
                "dot {dot} must reach the top of its hop once a cycle, not {apex}"
            );
            assert!(
                lifts.iter().all(|lift| (0.0..=1.0).contains(lift)),
                "dot {dot} must stay between the ground and the top of its hop"
            );
            assert!(
                lifts.iter().filter(|lift| **lift == 0.0).count() >= 8,
                "dot {dot} must rest on the ground between hops"
            );
            // The hop travels along the bubble as a wave: a dot leaves the
            // ground while the one to its left is still up in the air.
            if dot > 0 {
                let takeoff = (dot as f32 * THINKING_DOT_STAGGER * THINKING_CYCLE_STEPS as f32)
                    .round() as u64;
                assert!(
                    thinking_dot_lift(takeoff, dot) < 0.05,
                    "dot {dot} is only just leaving the ground when the wave reaches it"
                );
                assert!(
                    thinking_dot_lift(takeoff, dot - 1) > 0.5,
                    "the dot to the left of {dot} is still in the air when it takes off"
                );
            }
        }
        assert_eq!(
            thinking_dot_lift(0, 0),
            thinking_dot_lift(THINKING_CYCLE_STEPS, 0),
            "the bounce repeats every cycle"
        );
    }

    #[test]
    fn the_bounce_advances_thirty_times_a_second_and_never_restarts() {
        assert_eq!(thinking_step(Duration::ZERO), 0);
        assert_eq!(
            thinking_step(THINKING_CYCLE),
            THINKING_CYCLE_STEPS,
            "one cycle is exactly one round of steps"
        );
        assert_eq!(
            thinking_step(Duration::from_secs(1)) as f32,
            30.0,
            "the window repaints thirty times a second while an agent works"
        );
        assert!(
            thinking_step(Duration::from_secs(3600)) > thinking_step(Duration::from_secs(3599)),
            "the bounce is counted from one clock that never restarts"
        );
    }

    /// The thinking indicator drawn on its own canvas, with `(0, 0)` at the
    /// bubble's top-left corner, as `(red, green, blue)` per pixel.
    fn drawn_thinking_indicator(step: u64, clip_bottom: i32) -> Vec<Vec<(u8, u8, u8)>> {
        let margin = 4;
        let width = thinking_bubble_width() + margin * 2;
        let height = thinking_bubble_height() + thinking_tail_drop() + margin * 2;
        let mut pixels = vec![0_u8; (width * height * 4) as usize];
        let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
        draw_thinking_indicator(
            &mut canvas,
            margin,
            margin,
            themed(|palette| palette.models.claude),
            step,
            i32::MIN,
            clip_bottom,
        );
        (0..height - margin * 2)
            .map(|row| {
                (0..width - margin * 2)
                    .map(|column| {
                        let index = (((row + margin) * width + column + margin) * 4) as usize;
                        (pixels[index + 2], pixels[index + 1], pixels[index])
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn the_thinking_bubble_is_a_pill_with_a_tail_under_its_left_shoulder() {
        let drawn = drawn_thinking_indicator(0, i32::MAX);
        let painted = |row: i32, column: i32| drawn[row as usize][column as usize] != (0, 0, 0);
        let middle = thinking_bubble_height() / 2;
        assert!(
            painted(middle, 0) && painted(middle, thinking_bubble_width() - 1),
            "the pill spans the bubble's full width across its middle"
        );
        assert!(
            !painted(0, 0) && !painted(thinking_bubble_height() - 1, 0),
            "its corners are rounded away"
        );
        let tail = thinking_bubble_height() + thinking_tail_drop() - 1;
        assert!(
            (0..thinking_bubble_width()).any(|column| painted(tail, column)),
            "the tail reaches the bottom of the block the indicator is given"
        );
        assert!(
            (thinking_bubble_width() / 2..thinking_bubble_width())
                .all(|column| !painted(tail, column)),
            "and it hangs under the bubble's left shoulder, not its right"
        );
    }

    #[test]
    fn a_thinking_dot_rides_up_over_the_resting_ones_and_stays_inside_the_bubble() {
        // A fifth of the way into the cycle the first dot is near the top of
        // its hop and the last one has not taken off yet.
        let drawn = drawn_thinking_indicator(THINKING_CYCLE_STEPS / 5, i32::MAX);
        let fill = (
            thinking_bubble_color().0,
            thinking_bubble_color().1,
            thinking_bubble_color().2,
        );
        let top_of = |dot: usize| {
            let column = (thinking_dot_left() + dot as f32 * thinking_dot_spacing()) as usize;
            (0..thinking_bubble_height())
                .find(|row| drawn[*row as usize][column] != fill)
                .expect("every dot column carries a dot")
        };
        let (lifted, resting) = (top_of(0), top_of(2));
        assert!(
            lifted < resting,
            "the dot the wave has reached rides above the one still waiting"
        );
        assert!(
            lifted >= 1,
            "even at the top of its hop a dot stays inside the bubble"
        );
        assert_eq!(
            resting,
            (thinking_dot_rest() - thinking_dot_radius()).floor() as i32,
            "a resting dot sits on the row the bubble's geometry puts it on"
        );
        assert_eq!(
            thinking_bubble_height() - (thinking_dot_rest() + thinking_dot_radius()).ceil() as i32,
            (thinking_dot_rest() - thinking_dot_rise() - thinking_dot_radius()).floor() as i32,
            "a dot has as much room over its head at the top of the hop as under its feet"
        );
    }

    #[test]
    fn the_thinking_bubble_is_cut_off_at_the_edge_of_the_conversation() {
        // The canvas the helper draws on holds the bubble four rows down, so
        // the cut lands on the bubble's own middle row.
        let cut = thinking_bubble_height() / 2;
        let drawn = drawn_thinking_indicator(0, cut + 4);
        assert!(
            drawn[(cut - 1) as usize]
                .iter()
                .any(|pixel| *pixel != (0, 0, 0)),
            "the rows above the cut are drawn"
        );
        assert!(
            drawn[cut as usize].iter().all(|pixel| *pixel == (0, 0, 0)),
            "a bubble that runs past the end of the band is clipped, like the messages"
        );
    }

    #[test]
    fn the_whole_thinking_bubble_follows_the_text_size() {
        // Multi-chat panes and user preferences vary `text_size` across the range; dots and tail
        // must scale with the pill so dots stay centered and the tail stays under its left
        // shoulder.
        use seeddesk_ui::appearance::{self, TextSize};
        let original = appearance::current();
        for percent in [
            TextSize::MINIMUM_PERCENT,
            80,
            90,
            TextSize::DEFAULT_PERCENT,
            TextSize::MAXIMUM_PERCENT,
        ] {
            let mut sized = original.clone();
            sized.preferences.text_size = TextSize::from_percent(percent);
            appearance::adopt(sized);
            // At the end of a cycle every dot has landed.
            let drawn = drawn_thinking_indicator(THINKING_CYCLE_STEPS - 1, i32::MAX);
            let (width, height) = (thinking_bubble_width(), thinking_bubble_height());
            // A dot is tinted toward its accent, which no part of the bubble's
            // own fill or its blended edge is.
            let dot_columns: Vec<i32> = (0..width)
                .filter(|column| {
                    (0..height).any(|row| {
                        drawn[row as usize][*column as usize].0 > thinking_bubble_color().0
                    })
                })
                .collect();
            let (first, last) = (dot_columns[0], dot_columns[dot_columns.len() - 1]);
            let right_clearance = width - 1 - last;
            assert!(
                (first - right_clearance).abs() <= 1,
                "at {percent}% the dots are centered in the bubble: {first} columns clear on \
                 its left, {right_clearance} on its right"
            );
            assert!(
                right_clearance as f32 >= text_pixels(10.0),
                "at {percent}% the dots keep clear of the bubble's rounded ends"
            );
            let tail = height + thinking_tail_drop() - 1;
            assert!(
                (0..width).any(|column| drawn[tail as usize][column as usize] != (0, 0, 0)),
                "at {percent}% the tail reaches the bottom of the block the indicator is given"
            );
            assert!(
                (width / 2..width).all(|column| drawn[tail as usize][column as usize] == (0, 0, 0)),
                "at {percent}% the tail hangs under the bubble's left shoulder"
            );
        }
        appearance::adopt(original);
    }

    fn ink_centre(row: &[u8]) -> Option<f32> {
        let ink: f32 = row.iter().map(|coverage| f32::from(*coverage)).sum();
        (ink > 0.0).then(|| {
            row.iter()
                .enumerate()
                .map(|(column, coverage)| column as f32 * f32::from(*coverage))
                .sum::<f32>()
                / ink
        })
    }

    #[test]
    fn an_italic_stem_leans_by_the_same_step_on_every_row() {
        // Measure per-row stroke center-of-mass to catch integer-rounded slant staircases (flat for
        // 4-5 rows then jumping 1 column) instead of a smooth per-row subpixel lean.
        let rows = drawn_run(
            "l",
            Emphasis {
                italic: true,
                ..Emphasis::default()
            },
        );
        let centres: Vec<f32> = rows.iter().filter_map(|row| ink_centre(row)).collect();
        assert!(
            centres.len() >= 8,
            "the stem must be tall enough to measure a lean along, not {} rows",
            centres.len()
        );
        for (upper, lower) in centres.iter().zip(centres.iter().skip(1)) {
            let step = upper - lower;
            assert!(
                (step - ITALIC_SLANT).abs() < 0.05,
                "every row leans one slant past the row below it, but one stepped by {step}"
            );
        }
    }

    #[test]
    fn one_line_text_fitting_bounds_long_and_zero_advance_input() {
        let font = test_font();
        let ordinary = "abcdefghij".repeat(100_000);
        let fitted = fit_text_prefix(
            &font,
            &ordinary,
            160,
            seeddesk_ui::appearance::text_pixels(12.0),
        );
        assert!(fitted.ends_with('…'));
        assert!(fitted.len() < 128, "a label keeps only what it can draw");

        // Combining accents have no advance in this face. Width alone would
        // therefore accept an unlimited attacker-controlled label.
        let invisible = "\u{301}".repeat(MAX_FITTED_TEXT_CHARACTERS + 1);
        let fitted = fit_text_prefix(
            &font,
            &invisible,
            i32::MAX,
            seeddesk_ui::appearance::text_pixels(12.0),
        );
        assert!(fitted.ends_with('…'));
        assert_eq!(
            fitted.chars().count(),
            MAX_FITTED_TEXT_CHARACTERS + 1,
            "the structural limit includes one visible truncation marker"
        );
    }

    #[test]
    fn prose_fitting_ends_at_a_whole_word_and_leaves_fitting_text_alone() {
        let font = test_font();
        let size = seeddesk_ui::appearance::text_pixels(14.0);
        let placeholder = "Message Claude through its window…";
        let whole = text_width(&font, placeholder, size).ceil() as i32;
        // Text that fits, its own closing ellipsis included, is not touched.
        assert_eq!(
            fit_text_prefix_at_word(&font, placeholder, whole, size),
            placeholder
        );
        let room = text_width(&font, "Message Claude through its wind", size) as i32;
        let fitted = fit_text_prefix_at_word(&font, placeholder, room, size);
        assert_eq!(fitted, "Message Claude through its…");
        assert!(text_width(&font, &fitted, size) <= room as f32);
        let room = text_width(&font, "Message Claude through …", size).ceil() as i32;
        assert_eq!(
            fit_text_prefix_at_word(&font, placeholder, room, size),
            "Message Claude through…"
        );
        // A first word longer than the room is still cut inside it, so the
        // field says something rather than only an ellipsis.
        let room = text_width(&font, "Messa…", size).ceil() as i32;
        let fitted = fit_text_prefix_at_word(&font, placeholder, room, size);
        assert!(fitted.ends_with('…') && fitted.len() > '…'.len_utf8());
        assert!("Message".starts_with(fitted.trim_end_matches('…')));
        assert!(text_width(&font, &fitted, size) <= room as f32);
    }

    #[test]
    fn wrapping_one_very_long_word_is_linear_and_lossless() {
        let font = test_font();
        let word = "x".repeat(64 * 1024);
        let lines = wrap_text(
            &font,
            &word,
            120,
            seeddesk_ui::appearance::text_pixels(12.0),
        );
        assert!(lines.len() > 1);
        assert_eq!(lines.concat(), word);
        assert!(lines.iter().all(|line| text_width(
            &font,
            line,
            seeddesk_ui::appearance::text_pixels(12.0)
        ) <= 120.0));
    }

    #[test]
    fn a_scaled_canvas_lands_box_edges_on_device_pixels() {
        let rows = painted_red_channel_at(10, 6, 2.0, |canvas| {
            fill_rect(canvas, 2, 1, 5, 3, Color(255, 255, 255));
        });
        assert_eq!(rows.len(), 12);
        assert_eq!(rows[0].len(), 20);
        for (index, row) in rows.iter().enumerate() {
            let covered = row.iter().filter(|value| **value > 0).count();
            let expected = if (2..8).contains(&index) { 10 } else { 0 };
            assert_eq!(
                covered, expected,
                "row {index} of a doubled 5x3 box must be {expected} device pixels wide"
            );
        }
    }
}

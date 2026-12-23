//! Document text uses the shared shaped-line and indexed raster engines.
//! Notepad keeps only its code-face metrics and its synthetic Markdown styling;
//! source geometry is supplied by the same shared text used for painting.

use std::collections::HashMap;

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::{monospace_face, Text};
use seeddesk_ui::appearance::theme::{Face as ThemeFace, FaceRole};
use seeddesk_ui::appearance::{InterfaceFont, MonospaceFont};
use seeddesk_ui::text_layout::{fonts, FaceId, FontFace};

/// Drawn instead of a character the face has no glyph for, so unknown text is
/// visible as unknown rather than as a hole.
#[cfg(test)]
const REPLACEMENT: char = '\u{fffd}';

/// How many ems from its pen a glyph's ink may reach, with the lean of a
/// slanted one and the second pass of a bold one: a large row still waiting
/// for its index paints every glyph whose pen stands this near the clip.
const PENDING_REACH: f32 = 4.0;

/// One rasterized glyph, kept for as long as the app runs: its box beside
/// the pen and its coverage, one byte per pixel.
#[cfg(test)]
pub struct Glyph {
    pub metrics: seeddesk_ui::text_layout::raster::GlyphMask,
    pub coverage: Vec<u8>,
}

/// The vertical metrics one pixel size is drawn with, all whole pixels so
/// text never lands between two of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineMetrics {
    pub ascent: i32,
    pub height: i32,
    pub advance: i32,
}

/// One of the faces a piece of text can be asked to be drawn in, whatever
/// the desktop's monospace preference would pick. Rendered Markdown sets its
/// body in the proportional face and its code in the monospaced one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    Mono,
    Sans,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Family {
    Mono,
    MonoBold,
    Sans,
    /// A monospace face a theme names beyond DejaVu Sans Mono's two cuts.
    Code(ThemeFace),
    /// A verified bundled monospace font from the active theme's bundle.
    Bundled(FaceId),
}

pub struct Fonts {
    /// The text the window around the document is drawn and measured with.
    pub text: Text,
    /// Matches the shell's toolbar font so Notepad's button measurements align with the overlaid
    /// shell toolbar.
    pub toolbar: Text,
    document: std::rc::Rc<Text>,
    pinned_mono: Text,
    pinned_sans: Text,
    paint: std::cell::RefCell<crate::paint_layout::Owner>,
    /// A face asked for by name, which wins over the desktop's preference.
    chosen: Option<Face>,
    mono: &'static FontFace<'static>,
    bold: &'static FontFace<'static>,
    sans: FontFace<'static>,
    #[cfg(test)]
    glyphs: HashMap<(Family, i32, char), Glyph>,
    lines: HashMap<(Family, i32), LineMetrics>,
    #[cfg(test)]
    advances: std::cell::Cell<usize>,
}

/// Pixel sizes are cache keys, so they are held to the sizes a window can
/// actually ask for. A text editor asks for the same handful for its life.
fn pixel_size(size: i32) -> i32 {
    size.clamp(1, 512)
}

fn whole_pixels(value: f32) -> i32 {
    let rounded = value.ceil().clamp(0.0, 4096.0);
    rounded as i32
}

impl Fonts {
    /// Load the compiled-in faces. This fails only if the embedded bytes are
    /// not fonts, which the unit tests below rule out for the shipped ones.
    pub fn load() -> Result<Self, String> {
        Ok(Self {
            text: Text::with_original(MonospaceFont::Regular.bytes())?,
            toolbar: Text::new()?,
            document: std::rc::Rc::new(Text::monospace()?),
            pinned_mono: Text::with_original(MonospaceFont::Regular.bytes())?,
            pinned_sans: Text::with_original(InterfaceFont::Sans.bytes())?,
            paint: std::cell::RefCell::new(crate::paint_layout::Owner::new()?),
            mono: monospace_face(ThemeFace::DejavuSansMono)
                .ok_or("the compiled-in monospace face could not be read")?,
            bold: monospace_face(ThemeFace::DejavuSansMonoBold)
                .ok_or("the compiled-in bold monospace face could not be read")?,
            sans: {
                let bytes = InterfaceFont::Sans.bytes();
                FontFace::from_bytes(fonts::identity(bytes, 0), bytes, 0)
                    .ok_or("the compiled-in face could not be read")?
            },
            chosen: None,
            #[cfg(test)]
            glyphs: HashMap::new(),
            lines: HashMap::new(),
            #[cfg(test)]
            advances: std::cell::Cell::new(0),
        })
    }

    pub fn choose(&mut self, face: Option<Face>) {
        self.chosen = face;
    }

    fn family(&self) -> Family {
        match self.chosen {
            Some(Face::Mono) => Family::Mono,
            Some(Face::Sans) => Family::Sans,
            None => {
                if let Some(id) =
                    seeddesk_ui::appearance::theme::current_bundle_face_id(FaceRole::Monospace)
                {
                    return Family::Bundled(id);
                }
                match seeddesk_ui::appearance::face(FaceRole::Monospace) {
                    ThemeFace::DejavuSansMonoBold => Family::MonoBold,
                    ThemeFace::Original | ThemeFace::DejavuSansMono => Family::Mono,
                    face if monospace_face(face).is_some() => Family::Code(face),
                    _ => Family::Mono,
                }
            }
        }
    }

    fn with_family_face<R>(&self, family: Family, f: impl FnOnce(&FontFace<'_>) -> R) -> R {
        if let Family::Bundled(id) = family {
            if !seeddesk_ui::appearance::TrustedSurface::active() {
                if let Some(bundled) = seeddesk_ui::appearance::theme::cached_bundle_face_by_id(id)
                {
                    if let Some(face) = bundled.face() {
                        return f(&face);
                    }
                }
            }
            return f(self.mono);
        }
        let face = match family {
            Family::Mono | Family::Bundled(_) => self.mono,
            Family::MonoBold => self.bold,
            Family::Sans => &self.sans,
            Family::Code(face) => monospace_face(face).unwrap_or(self.mono),
        };
        f(face)
    }

    #[cfg(test)]
    fn with_glyph_face<R>(
        &self,
        family: Family,
        character: char,
        f: impl FnOnce(&FontFace<'_>) -> R,
    ) -> R {
        self.with_family_face(family, |face| {
            if face.glyph_index(character).is_some() {
                f(face)
            } else {
                f(self.mono)
            }
        })
    }

    /// How far one character moves the pen: one cell in a monospaced face,
    /// and the character's own width in the proportional one.
    #[cfg(test)]
    pub fn advance(&mut self, size: i32, character: char) -> i32 {
        #[cfg(test)]
        {
            self.advances.set(self.advances.get() + 1);
        }
        let family = self.family();
        if family == Family::Sans {
            self.with_glyph_face(family, character, |face| {
                whole_pixels(
                    face.glyph_index(character)
                        .and_then(|glyph| face.glyph_metrics(glyph, size as f32))
                        .map_or(0.0, |metrics| metrics.advance),
                )
            })
        } else {
            self.metrics(size).advance
        }
    }

    pub fn metrics(&mut self, size: i32) -> LineMetrics {
        let size = pixel_size(size);
        let family = self.family();
        if let Some(metrics) = self.lines.get(&(family, size)) {
            return *metrics;
        }
        let pixels = size as f32;
        let metrics = self.with_family_face(family, |face| {
            let horizontal = face.line_metrics(pixels);
            let (ascent, descent) = horizontal.map_or((pixels * 0.8, pixels * 0.2), |line| {
                (line.ascent, -line.descent)
            });
            // Measure '0' from unrounded face extents so integer monospace cell advances stay exact.
            let advance = face
                .glyph_index('0')
                .and_then(|glyph| seeddesk_ui::text_layout::raster::extents(face, glyph))
                .map_or(pixels * 0.6, |extents| {
                    extents.advance * pixels / f32::from(face.units_per_em().max(1))
                });
            LineMetrics {
                ascent: whole_pixels(ascent),
                // A little air below the descenders, so two lines of text are two
                // lines rather than one block.
                height: whole_pixels(ascent + descent) + (size / 5).max(1),
                advance: advance.round().max(1.0) as i32,
            }
        });
        if self.lines.len() >= 128 {
            self.lines.clear();
        }
        self.lines.insert((family, size), metrics);
        metrics
    }

    pub fn editor_font(&self) -> crate::editor::EditorFont {
        crate::editor::EditorFont(self.document.clone())
    }
    /// `whole` unless the frame repaints only a part of the window.
    pub fn begin_paint(&self, whole: bool) {
        self.paint.borrow_mut().begin_frame(whole);
    }
    pub fn end_paint(&self, whole: bool) {
        self.paint.borrow_mut().end_frame(whole);
    }
    pub fn set_wake(&self, wake: crate::wake::Wake) {
        self.paint.borrow().set_wake(wake);
    }
    pub fn poll_paint(&self) -> bool {
        self.paint.borrow_mut().poll()
    }
    pub fn paint_pending(&self) -> bool {
        self.paint.borrow().pending()
    }
    pub fn take_paint_failure(&self) -> bool {
        self.paint.borrow_mut().take_failure()
    }
    #[cfg(test)]
    pub fn deny_paint_allocation(&self, stage: crate::paint_layout::Stage) {
        self.paint.borrow_mut().deny_next(stage);
    }
    #[cfg(test)]
    pub fn finish_paint(&self) {
        self.paint.borrow_mut().finish_pending();
    }
    #[cfg(test)]
    pub fn paint_prunes(&self) -> usize {
        self.paint.borrow().prunes()
    }
    #[cfg(test)]
    pub fn paint_work_counts(&self) -> (usize, usize) {
        self.paint.borrow().counts()
    }

    /// Immutable geometry in buffer pixels. Explicit Markdown faces keep
    /// their exported-content semantics, independent of interface preferences.
    pub fn layout(
        &self,
        size: i32,
        text: &str,
    ) -> std::sync::Arc<seeddesk_ui::text_layout::LineLayout> {
        #[cfg(test)]
        self.advances
            .set(self.advances.get() + text.chars().count());
        match self.chosen {
            Some(Face::Mono) => self
                .pinned_mono
                .content_layout_line(text, pixel_size(size) as f32),
            Some(Face::Sans) => self
                .pinned_sans
                .content_layout_line(text, pixel_size(size) as f32),
            None => {
                self.document.set_scale(1);
                self.document.layout_line(text, pixel_size(size) as f32)
            }
        }
    }

    pub fn paragraph(
        &self,
        text: std::sync::Arc<str>,
    ) -> std::sync::Arc<seeddesk_ui::text_layout::Paragraph> {
        self.pinned_sans
            .layout_paragraph(text, seeddesk_ui::text_layout::Direction::Auto)
    }
    pub fn paragraph_line(
        &self,
        face: Face,
        size: i32,
        paragraph: &seeddesk_ui::text_layout::Paragraph,
        range: std::ops::Range<usize>,
    ) -> std::sync::Arc<seeddesk_ui::text_layout::LineLayout> {
        let text = match face {
            Face::Mono => &self.pinned_mono,
            Face::Sans => &self.pinned_sans,
        };
        text.content_paragraph_line(paragraph, range, pixel_size(size) as f32, None)
            .expect("Markdown rows retain paragraph grapheme boundaries")
    }

    pub fn text_width(&mut self, size: i32, text: &str) -> i32 {
        self.layout(size, text).width.round() as i32
    }

    /// Count measurements without depending on elapsed time or host load.
    #[cfg(test)]
    pub fn take_advance_count(&mut self) -> usize {
        self.advances.replace(0)
    }

    /// The glyph for one character, rasterizing it the first time it is asked
    /// for. Characters the face cannot draw fall back to the replacement mark.
    #[cfg(test)]
    pub fn glyph(&mut self, size: i32, character: char) -> &Glyph {
        let size = pixel_size(size);
        let family = self.family();
        let missing = character != ' '
            && self.with_glyph_face(family, character, |face| {
                face.glyph_index(character).is_none()
            });
        let character = if missing { REPLACEMENT } else { character };
        if !self.glyphs.contains_key(&(family, size, character)) {
            let mut metrics = self.with_glyph_face(family, character, |face| {
                let glyph = face.glyph_index(character).unwrap_or(0);
                seeddesk_ui::text_layout::raster::rasterize(face, glyph, size as f32)
                    .unwrap_or_default()
            });
            let coverage = std::mem::take(&mut metrics.mask);
            self.glyphs
                .insert((family, size, character), Glyph { metrics, coverage });
        }
        self.glyphs
            .get(&(family, size, character))
            .expect("the glyph was just rasterized")
    }

    /// Draw `text` with its left edge at `x` and its baseline at `baseline`,
    /// all in the buffer's own pixels, and answer where the next character
    /// would start.
    pub fn draw(
        &mut self,
        canvas: &mut Canvas,
        x: i32,
        baseline: i32,
        size: i32,
        colour: u32,
        text: &str,
    ) -> i32 {
        self.draw_styled(canvas, x, baseline, size, colour, text, false, false)
    }

    /// Draw `text` as [`Fonts::draw`] does, thickened by a second pass one
    /// pixel along when `bold`, and leaning to the right when `slanted`. The
    /// faces a document is set in have no bold proportional or italic cut, so
    /// this is how rendered Markdown shows emphasis. Each character advances
    /// as far as it would upright, so a measured run stays as wide as
    /// measured.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_styled(
        &mut self,
        canvas: &mut Canvas,
        x: i32,
        baseline: i32,
        size: i32,
        colour: u32,
        text: &str,
        bold: bool,
        slanted: bool,
    ) -> i32 {
        let size = pixel_size(size);
        let line = self.layout(size, text);
        self.draw_layout(canvas, x, baseline, size, colour, &line, bold, slanted)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_layout(
        &self,
        canvas: &mut Canvas,
        x: i32,
        baseline: i32,
        size: i32,
        colour: u32,
        line: &std::sync::Arc<seeddesk_ui::text_layout::LineLayout>,
        bold: bool,
        slanted: bool,
    ) -> i32 {
        self.draw_layout_with(canvas, x, baseline, size, line, bold, slanted, |_| colour)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn draw_layout_with(
        &self,
        canvas: &mut Canvas,
        x: i32,
        baseline: i32,
        size: i32,
        line: &std::sync::Arc<seeddesk_ui::text_layout::LineLayout>,
        bold: bool,
        slanted: bool,
        colour: impl Fn(&seeddesk_ui::text_layout::PositionedGlyph) -> u32,
    ) -> i32 {
        let painter = match self.chosen {
            Some(Face::Mono) => &self.pinned_mono,
            Some(Face::Sans) => &self.pinned_sans,
            None => &self.document,
        };
        // Where the row can be seen, rather than where this frame repaints it: a repaint of a part
        // of the window asks for nothing new of a row whose glyphs are already known.
        let seen = canvas.view();
        let view = crate::paint_layout::View {
            x: seen.x.saturating_sub(x),
            y: seen.y.saturating_sub(baseline),
            width: seen.width,
            height: seen.height,
        };
        let indices = self
            .paint
            .borrow_mut()
            .visible(line, size, bold, slanted, view, || {
                painter.owned_layout_faces_snapshot()
            });
        // The index returns original paint order and never replaces the full
        // geometry used for carets, byte mapping and selection.
        let mut paint = |glyph: &seeddesk_ui::text_layout::PositionedGlyph| {
            Self::paint_glyph(
                painter,
                canvas,
                x,
                baseline,
                size,
                glyph,
                colour(glyph),
                bold,
                slanted,
            );
        };
        if let Some(indices) = indices {
            for index in indices.iter() {
                paint(&line.glyphs[*index]);
            }
        } else {
            // While a large row's index is building, paint glyphs near the clip so the row doesn't
            // vanish for 1-2 frames.
            let reach = PENDING_REACH * size as f32;
            let left = view.x as f32 - reach;
            let right = view.x.saturating_add(view.width) as f32 + reach;
            for glyph in &line.glyphs {
                if glyph.x >= left && glyph.x <= right {
                    paint(glyph);
                }
            }
        }
        x.saturating_add(line.width.round() as i32)
    }
    #[allow(clippy::too_many_arguments)]
    fn paint_glyph(
        painter: &Text,
        canvas: &mut Canvas,
        x: i32,
        baseline: i32,
        size: i32,
        glyph: &seeddesk_ui::text_layout::PositionedGlyph,
        colour: u32,
        bold: bool,
        slanted: bool,
    ) {
        let Some(mask) = painter.layout_glyph_mask(glyph, size as f32) else {
            return;
        };
        let left = x
            .saturating_add(glyph.x.round() as i32)
            .saturating_add(mask.left);
        let top = baseline
            .saturating_add(glyph.y.round() as i32)
            .saturating_add(mask.top);
        // Color glyphs (emoji) skip synthetic bold/slant passes, which would smear RGBA bitmaps.
        if let Some(rgba) = &mask.color {
            canvas.stamp_color(left, top, mask.width, rgba, 1.0);
            return;
        }
        for pass in 0..=i32::from(bold) {
            if !slanted {
                canvas.stamp(
                    left.saturating_add(pass),
                    top,
                    mask.width,
                    &mask.mask,
                    colour,
                );
            } else if mask.width > 0 {
                for (row, samples) in mask.mask.chunks(mask.width as usize).enumerate() {
                    let y = top.saturating_add(row as i32);
                    canvas.stamp(
                        left.saturating_add(pass)
                            .saturating_add(baseline.saturating_sub(y) / 5),
                        y,
                        mask.width,
                        samples,
                        colour,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Face, Fonts, REPLACEMENT};
    use seeddesk_app_drawing::canvas::Canvas;
    use seeddesk_app_drawing::geom::Rect;
    use seeddesk_ui::appearance::theme::{Face as ThemeFace, Faces, Published, Theme, ThemeName};
    use seeddesk_ui::appearance::{self, Accent, MonospaceFont, Snapshot};

    #[test]
    fn retained_viewport_indices_match_all_styled_mask_pixels_and_idle_does_no_work() {
        let mut fonts = Fonts::load().unwrap();
        fonts.choose(Some(Face::Sans));
        let source = "Wi a\u{301} אבג سلم 界👩‍💻 ".repeat(90);
        for size in [24, 48] {
            let line = fonts.layout(size, &source);
            assert!(line.glyphs.len() > 128);
            for (bold, slanted) in [(false, false), (true, false), (true, true)] {
                for clip in [Rect::new(17, 0, 73, 58), Rect::new(3, 32, 92, 9)] {
                    let draw = |fonts: &Fonts| {
                        let mut bytes = canvas_bytes(100, 64);
                        let mut canvas = Canvas::new(&mut bytes, 100, 64, 1);
                        canvas.clipped(clip, |canvas| {
                            fonts.draw_layout_with(
                                canvas,
                                -713,
                                45,
                                size,
                                &line,
                                bold,
                                slanted,
                                |g| {
                                    if g.source.start % 2 == 0 {
                                        0xff00_ccff
                                    } else {
                                        0xffff_8844
                                    }
                                },
                            );
                        });
                        bytes
                    };
                    let pending = draw(&fonts);
                    assert!(fonts.paint_pending(), "the large row waits for its index");
                    fonts.finish_paint();
                    let actual = draw(&fonts);
                    let work = fonts.paint_work_counts();
                    assert_eq!(draw(&fonts), actual);
                    assert_eq!(
                        fonts.paint_work_counts(),
                        work,
                        "idle paint rebuilds and queries no geometry"
                    );
                    let mut expected = canvas_bytes(100, 64);
                    let mut canvas = Canvas::new(&mut expected, 100, 64, 1);
                    canvas.clipped(clip, |canvas| {
                        for glyph in &line.glyphs {
                            Fonts::paint_glyph(
                                &fonts.pinned_sans,
                                canvas,
                                -713,
                                45,
                                size,
                                glyph,
                                if glyph.source.start % 2 == 0 {
                                    0xff00_ccff
                                } else {
                                    0xffff_8844
                                },
                                bold,
                                slanted,
                            );
                        }
                    });
                    assert_eq!(
                        actual, expected,
                        "size={size} bold={bold} slanted={slanted} clip={clip:?}"
                    );
                    assert_eq!(
                        pending, expected,
                        "a row waiting for its index is drawn whole: \
                         size={size} bold={bold} slanted={slanted} clip={clip:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn changed_view_coalesces_and_source_retirement_releases_queued_and_finished_rows() {
        let fonts = Fonts::load().unwrap();
        let line =
            std::sync::Arc::new((*fonts.layout(24, &"אבג a\u{301} 界 ".repeat(800))).clone());
        let weak = std::sync::Arc::downgrade(&line);
        let mut bytes = canvas_bytes(100, 64);
        let mut canvas = Canvas::new(&mut bytes, 100, 64, 1);
        fonts.begin_paint(true);
        fonts.draw_layout(&mut canvas, -200, 40, 24, 0xffff_ffff, &line, false, false);
        fonts.draw_layout(&mut canvas, -700, 40, 24, 0xffff_ffff, &line, false, false);
        fonts.end_paint(true);
        fonts.finish_paint();
        assert_eq!(
            fonts.paint_work_counts().0,
            1,
            "only the latest viewport builds the row"
        );
        fonts.begin_paint(true);
        fonts.end_paint(true);
        fonts.finish_paint();
        drop(line);
        assert!(
            weak.upgrade().is_none(),
            "finished metadata retires with its source row"
        );

        let line = std::sync::Arc::new((*fonts.layout(48, &"new 界 ".repeat(500))).clone());
        let weak = std::sync::Arc::downgrade(&line);
        fonts.begin_paint(true);
        fonts.draw_layout(&mut canvas, 0, 40, 48, 0xffff_ffff, &line, true, true);
        fonts.end_paint(true);
        fonts.begin_paint(true);
        fonts.end_paint(true);
        drop(line);
        assert!(
            weak.upgrade().is_none(),
            "obsolete queued work releases its row before preparation"
        );
        fonts.finish_paint();
    }

    use crate::test_support::{count_pixels, rgba_buffer as canvas_bytes, AppearanceGuard};

    /// A theme setting code in `monospace` and numerals and titles in
    /// Orbitron, chosen by a person who keeps or picks `chosen` for code.
    fn coding_in(monospace: ThemeFace, chosen: MonospaceFont) -> AppearanceGuard {
        let guard = AppearanceGuard::new();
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
        guard
    }

    fn editor(fonts: &mut Fonts) -> (super::LineMetrics, Vec<u8>) {
        (fonts.metrics(18), fonts.glyph(18, 'g').coverage.clone())
    }

    /// A theme naming a code face sets the document in it, in a grid as
    /// even as DejaVu Sans Mono's; the person's own bold choice still wins,
    /// and a face asked for by name keeps its own.
    #[test]
    fn a_document_is_set_in_the_theme_s_code_face_unless_the_person_chose_bold() {
        let mut fonts = Fonts::load().expect("the embedded faces are fonts");
        let original = {
            let _theme = coding_in(ThemeFace::Original, MonospaceFont::Regular);
            editor(&mut fonts)
        };
        let bold = {
            let _theme = coding_in(ThemeFace::Original, MonospaceFont::Bold);
            editor(&mut fonts)
        };
        assert_ne!(bold.1, original.1, "the bold cut is drawn while chosen");

        let theme = coding_in(ThemeFace::JetbrainsMono, MonospaceFont::Regular);
        let jetbrains = editor(&mut fonts);
        assert_ne!(
            jetbrains.0, original.0,
            "JetBrains Mono measures its own grid"
        );
        assert_ne!(jetbrains.1, original.1, "and draws its own letters");
        let advance = jetbrains.0.advance;
        for character in ['i', 'W', '.', '#', 'ü'] {
            assert_eq!(
                fonts.text_width(18, &character.to_string()),
                advance,
                "{character} keeps to the grid"
            );
        }
        fonts.choose(Some(Face::Mono));
        assert_eq!(editor(&mut fonts), original, "a face named keeps its own");
        fonts.choose(None);

        drop(theme);
        let _theme = coding_in(ThemeFace::JetbrainsMono, MonospaceFont::Bold);
        assert_eq!(editor(&mut fonts), bold, "the person's bold choice wins");
    }

    #[test]
    fn the_compiled_in_face_loads_and_is_monospaced() {
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let metrics = fonts.metrics(15);
        assert!(metrics.advance > 0);
        assert!(metrics.height > metrics.ascent);
        assert!(metrics.ascent > 0);
        for character in ['i', 'W', '.', '#'] {
            let width = fonts.text_width(15, &character.to_string());
            assert_eq!(
                width, metrics.advance,
                "{character} does not advance like the rest of the grid"
            );
        }
    }

    #[test]
    fn a_size_is_measured_once_and_scales_with_the_size_asked_for() {
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let small = fonts.metrics(12);
        let large = fonts.metrics(24);
        assert!(large.advance > small.advance);
        assert!(large.height > small.height);
        assert_eq!(fonts.metrics(12), small, "the cached metrics are the same");
    }

    #[test]
    fn glyphs_carry_coverage_and_unknown_characters_fall_back() {
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let glyph = fonts.glyph(20, 'A');
        assert_eq!(
            Ok(glyph.coverage.len()),
            usize::try_from(glyph.metrics.width * glyph.metrics.height)
        );
        assert!(
            glyph.coverage.iter().any(|&sample| sample > 0),
            "A is blank"
        );
        assert!(
            fonts
                .glyph(20, ' ')
                .coverage
                .iter()
                .all(|&sample| sample == 0),
            "a space draws nothing"
        );

        // A character no face covers must still be visible as something.
        let exotic = '\u{10fffd}';
        let fallback = fonts.glyph(20, exotic).coverage.clone();
        let replacement = fonts.glyph(20, REPLACEMENT).coverage.clone();
        assert_eq!(fallback, replacement);
    }

    #[test]
    fn a_run_of_text_is_as_wide_as_its_characters() {
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let advance = fonts.metrics(15).advance;
        assert_eq!(fonts.text_width(15, ""), 0);
        assert_eq!(fonts.text_width(15, "abcd"), advance * 4);
        assert_eq!(
            fonts.text_width(15, "über"),
            advance * 4,
            "multi-byte characters are one cell each"
        );
    }

    #[test]
    fn the_proportional_face_measures_each_character_by_its_own_width() {
        let mut fonts = Fonts::load().expect("the embedded faces are fonts");
        fonts.choose(Some(Face::Sans));
        assert!(fonts.text_width(15, "W") > fonts.text_width(15, "i"));
        fonts.choose(None);
        assert_eq!(fonts.text_width(15, "W"), fonts.text_width(15, "i"));
    }

    #[test]
    fn text_advances_one_cell_at_a_time_and_marks_the_pixels() {
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let mut bytes = canvas_bytes(200, 40);
        let mut canvas = Canvas::new(&mut bytes, 200, 40, 1);
        canvas.clear(0xff00_0000);
        let layout = fonts.layout(16, "Hi");
        assert_eq!(
            layout.clusters[0].width, layout.clusters[1].width,
            "monospaced advances stay equal before pixel rounding"
        );
        let end = fonts.draw(&mut canvas, 10, 28, 16, 0xffff_ffff, "Hi");
        assert_eq!(
            end,
            10 + layout.width.round() as i32,
            "painting and measurement share the full line's rounding"
        );
        let marked = count_pixels(&canvas, Rect::new(0, 0, 200, 40), |p| p != 0xff00_0000);
        assert!(marked > 0, "the text left no pixels");
        assert!(
            (0..40).all(|y| canvas.pixel(9, y) == 0xff00_0000),
            "and nothing was drawn to the left of where it started"
        );
    }

    #[test]
    fn text_outside_the_clip_is_not_drawn() {
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let mut bytes = canvas_bytes(200, 40);
        let mut canvas = Canvas::new(&mut bytes, 200, 40, 1);
        canvas.clear(0xff00_0000);
        canvas.clipped(Rect::new(0, 0, 40, 40), |canvas| {
            fonts.draw(canvas, 4, 28, 16, 0xffff_ffff, "WWWWWWWWWWWW");
        });
        assert!(
            (0..40).all(|y| (40..200).all(|x| canvas.pixel(x, y) == 0xff00_0000)),
            "a long label reached past its clip"
        );
    }

    #[test]
    fn emphasis_thickens_and_leans_a_run_without_making_it_wider() {
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let draw = |fonts: &mut Fonts, bold: bool, slanted: bool| {
            let mut bytes = canvas_bytes(120, 40);
            let mut canvas = Canvas::new(&mut bytes, 120, 40, 1);
            canvas.clear(0xff00_0000);
            let end = fonts.draw_styled(&mut canvas, 10, 30, 20, 0xffff_ffff, "Il", bold, slanted);
            let marked = bytes
                .chunks_exact(4)
                .filter(|pixel| *pixel != 0xff00_0000_u32.to_le_bytes())
                .count();
            (end, marked, bytes)
        };
        let (plain_end, plain, plain_bytes) = draw(&mut fonts, false, false);
        let (bold_end, bold, _) = draw(&mut fonts, true, false);
        let (slanted_end, _, slanted_bytes) = draw(&mut fonts, false, true);
        assert_eq!(bold_end, plain_end, "a bold run advances as far");
        assert_eq!(slanted_end, plain_end, "and so does a slanted one");
        assert!(bold > plain, "bold covers more pixels");
        assert_ne!(slanted_bytes, plain_bytes, "a slanted run leans");
    }

    #[test]
    fn bundled_monospace_theme_font_drives_notepad_metrics_and_drawing() {
        use super::Family;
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
            "seeddesk-notepad-font-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&home);
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let mut custom_bytes = fonts::jetbrains_mono_bytes().to_vec();
        custom_bytes.extend_from_slice(b"NPAD");
        let sha = bundle_assets::sha256_hex(&custom_bytes);
        let bundle_root = repository::bundle_dir(&home, "demo", "notefont", commit);
        std::fs::create_dir_all(bundle_root.join("assets")).unwrap();
        seeddesk_atomic_file::write(bundle_root.join("assets/mono.ttf"), &custom_bytes).unwrap();

        let reference = repository::reference("demo", "notefont").unwrap();
        let mut theme = Theme::original();
        theme.name = reference.clone();
        theme.label = "NoteFont".into();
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

        let mut snap = Snapshot::default();
        snap.preferences.theme = ThemeName::new(&reference).unwrap();
        snap.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme,
        }));
        appearance::adopt(snap);

        let mut fonts = Fonts::load().expect("notepad fonts load");
        let Family::Bundled(bundle_id) = fonts.family() else {
            panic!("expected Family::Bundled, got {:?}", fonts.family());
        };
        let line = fonts.layout(16, "0123");
        assert!(line.glyphs.iter().all(|g| g.face == bundle_id));
        let mut bytes = canvas_bytes(120, 40);
        let mut canvas = Canvas::new(&mut bytes, 120, 40, 1);
        canvas.clear(0xff00_0000);
        fonts.draw(&mut canvas, 4, 28, 16, 0xffff_ffff, "0123");
        assert!(count_pixels(&canvas, Rect::new(0, 0, 120, 40), |p| p != 0xff00_0000) > 0);
        assert!(fonts.metrics(16).advance > 0);

        {
            let _trusted = TrustedSurface::enter();
            assert_eq!(fonts.family(), Family::Mono);
        }

        appearance::adopt(Snapshot::default());
        repository::adopt_bundle_home(previous_home);
        repository::adopt_available(previous_available);
        let _ = std::fs::remove_dir_all(&home);
    }
}

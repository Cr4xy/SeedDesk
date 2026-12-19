//! Wraps [`Document`] into [`Layout`] lines, breaking oversized words, indenting quotes, and
//! reserving stable picture boxes before images load.
//! Wrapping measures every word, so callers cache the [`Layout`] until text, width, or [`Look`]
//! changes.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{Document, Style};
use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::picture::Picture;
use crate::text::{Align, Text, Voice};
use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Face {
    pub size: f32,
    pub colour: u32,
    pub above: i32,
    pub below: i32,
}

impl Face {
    #[must_use]
    pub const fn new(size: f32, colour: u32) -> Self {
        Self {
            size,
            colour,
            above: 0,
            below: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub body: Face,
    pub title: Face,
    pub heading: Face,
    pub caption: Face,
    pub byline: Face,
    pub signature: Face,
    pub note: Face,
    /// A rule's line is drawn in this face's colour, across a line as tall
    /// as one of its size.
    pub rule: Face,
    /// A picture's box: the room around it, and the size and colour of the
    /// words standing in for a picture that has not arrived.
    pub picture: Face,
    /// The colour of body text inside a quote.
    pub quoted: u32,
    pub link: u32,
    pub link_hovered: u32,
    pub quote_bar: u32,
    pub quote_indent: i32,
    /// Room added to every line beyond its letters' own line height.
    pub leading: i32,
    pub minimum_line: i32,
    /// The face of a picture's box, and how round its corners are.
    pub picture_tile: u32,
    pub picture_radius: i32,
    /// The tallest a picture's box is. Its height is otherwise nine
    /// sixteenths of its width.
    pub picture_limit: i32,
    /// How far the words standing in for a picture keep from its box's sides.
    pub picture_inset: i32,
}

impl Look {
    #[must_use]
    pub fn standard() -> Self {
        let text = theme::text_size();
        let small = theme::small_text_size();
        let heading = theme::heading_text_size();
        Self {
            body: Face::new(text, theme::role_text()),
            title: Face::new(heading, theme::role_text_strong()),
            heading: Face::new(heading, theme::role_text_strong()),
            caption: Face::new(small, theme::role_text_muted()),
            byline: Face::new(small, theme::role_text_muted()),
            signature: Face::new(text, theme::role_text_muted()),
            note: Face::new(small, theme::role_text_muted()),
            rule: Face::new(text, theme::role_divider()),
            picture: Face::new(small, theme::role_text_muted()),
            quoted: theme::role_text_muted(),
            link: theme::role_link(),
            link_hovered: theme::role_text_strong(),
            quote_bar: theme::role_quote_bar(),
            quote_indent: seeddesk_ui::appearance::metric(14),
            leading: 0,
            minimum_line: seeddesk_ui::appearance::metric(20),
            picture_tile: theme::role_tile(),
            picture_radius: theme::role_radius(),
            picture_limit: seeddesk_ui::appearance::metric(420),
            picture_inset: seeddesk_ui::appearance::metric(14),
        }
    }

    #[must_use]
    pub const fn face(&self, style: Style) -> &Face {
        match style {
            Style::Body => &self.body,
            Style::Title => &self.title,
            Style::Heading => &self.heading,
            Style::Caption => &self.caption,
            Style::Byline => &self.byline,
            Style::Signature => &self.signature,
            Style::Note => &self.note,
            Style::Rule => &self.rule,
            Style::Picture(_) => &self.picture,
        }
    }
}

/// One stretch of a line, drawn at `x` from the line's indented left edge.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Segment {
    pub x: i32,
    pub width: i32,
    pub text: String,
    pub link: Option<usize>,
}

/// One drawn line, `y` below the top of the text. A picture's line is its
/// box, and its one segment says in words what the picture shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    pub y: i32,
    pub height: i32,
    pub quote: u8,
    pub style: Style,
    pub segments: Vec<Segment>,
    /// Which of the document's blocks this line is part of, so the lines of
    /// one paragraph can be read back together.
    pub block: usize,
    /// Paragraph-level language inferred from kana/Hangul, kept when a wrapped line holds only Han
    /// characters.
    pub han_language: Option<&'static str>,
}

impl Line {
    #[must_use]
    pub fn text(&self) -> String {
        let text: String = self
            .segments
            .iter()
            .map(|segment| segment.text.as_str())
            .collect();
        text.trim_end().to_owned()
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Shown<'a> {
    Loading,
    Unavailable,
    Ready(&'a Picture),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub lines: Vec<Line>,
    /// How tall all the lines are together, with the room around them.
    pub height: i32,
    /// The language the document declares, which its words were measured
    /// in and are painted in.
    pub language: Option<String>,
}

impl Layout {
    /// Wrap an owned document on a background thread using the shared default
    /// text face. Poll the returned task on the window tick; a newer request
    /// replaces the task so an old width or document never replaces the new one.
    pub fn wrap_async(
        text: &Text,
        document: Document,
        width: i32,
        look: Look,
    ) -> Result<crate::saved::ReadTask<Self>, String> {
        let scale = text.scale();
        crate::saved::ReadTask::start_cancellable(move |cancelled| {
            let text = Text::new()?;
            text.set_scale(scale);
            let layout = Self::wrap_until(&text, &document, width, &look, Some(cancelled));
            if cancelled.load(Ordering::Relaxed) {
                Err("Wrapping was superseded.".into())
            } else {
                Ok(layout)
            }
        })
    }

    #[must_use]
    pub fn wrap(text: &Text, document: &Document, width: i32, look: &Look) -> Self {
        Self::wrap_until(text, document, width, look, None)
    }

    fn wrap_until(
        text: &Text,
        document: &Document,
        width: i32,
        look: &Look,
        cancelled: Option<&AtomicBool>,
    ) -> Self {
        let mut lines = Vec::new();
        let mut y = 0;
        let language = document.language.clone();
        for (index, block) in document.blocks.iter().enumerate() {
            if cancelled.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                break;
            }
            let face = look.face(block.style);
            y += face.above;
            let indent = i32::from(block.quote) * look.quote_indent;
            let available = (width - indent).max(24);
            let han_language = block
                .runs
                .iter()
                .find_map(|run| seeddesk_ui::text_layout::implied_language(&run.text));
            let voice = text
                .declared(document.language.as_deref())
                .with_han_language(han_language);
            let fresh = |y: i32, height: i32| Line {
                y,
                height,
                quote: block.quote,
                style: block.style,
                segments: Vec::new(),
                block: index,
                han_language,
            };
            if let Style::Picture(index) = block.style {
                let height = (available * 9 / 16).min(look.picture_limit).max(1);
                let mut line = fresh(y, height);
                line.segments.push(Segment {
                    x: 0,
                    width: available,
                    text: document
                        .figures
                        .get(index)
                        .map(|figure| figure.alt.clone())
                        .unwrap_or_default(),
                    link: None,
                });
                lines.push(line);
                y += height + face.below;
                continue;
            }
            let height = (text.line_height(face.size) + look.leading).max(look.minimum_line);
            let size = face.size;
            let mut line = fresh(y, height);
            if block.style == Style::Rule || block.is_blank() {
                lines.push(line);
                y += height + face.below;
                continue;
            }
            let mut x = 0;
            for run in &block.runs {
                for piece in pieces(&run.text) {
                    if cancelled.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                        return Self {
                            lines,
                            height: y,
                            language,
                        };
                    }
                    let measured = voice.measure(piece, size);
                    // Exclude trailing space from line-fit check since it is not drawn.
                    let visible = voice.measure(piece.trim_end(), size);
                    if x > 0 && x + visible > available {
                        y += height;
                        lines.push(std::mem::replace(&mut line, fresh(y, height)));
                        x = 0;
                        if piece.trim().is_empty() {
                            continue;
                        }
                    }
                    if visible > available {
                        for part in broken(voice, piece, size, available, cancelled) {
                            let part_width = voice.measure(&part, size);
                            if x > 0 && x + part_width > available {
                                y += height;
                                lines.push(std::mem::replace(&mut line, fresh(y, height)));
                                x = 0;
                            }
                            push(&mut line, x, part_width, &part, run.link);
                            x += part_width;
                        }
                        continue;
                    }
                    push(&mut line, x, measured, piece, run.link);
                    x += measured;
                }
            }
            lines.push(line);
            y += height + face.below;
        }
        Self {
            lines,
            height: y,
            language,
        }
    }

    /// The lines that show inside `visible` when the text's top left corner
    /// is at `origin`, each with the box it is drawn in.
    fn shown(
        &self,
        origin: (i32, i32),
        width: i32,
        quote_indent: i32,
        visible: Rect,
    ) -> impl Iterator<Item = (&Line, Rect)> {
        self.lines
            .iter()
            .skip_while(move |line| origin.1 + line.y + line.height < visible.y)
            .take_while(move |line| origin.1 + line.y < visible.bottom())
            .map(move |line| {
                let indent = i32::from(line.quote) * quote_indent;
                let area = Rect::new(
                    origin.0 + indent,
                    origin.1 + line.y,
                    width - indent,
                    line.height,
                );
                (line, area)
            })
    }

    /// Every stretch of a link that shows inside `visible`, with the link it
    /// leads to: where a press or a hover finds it.
    #[must_use]
    pub fn links(
        &self,
        origin: (i32, i32),
        width: i32,
        look: &Look,
        visible: Rect,
    ) -> Vec<(usize, Rect)> {
        let mut links = Vec::new();
        for (line, area) in self.shown(origin, width, look.quote_indent, visible) {
            for segment in &line.segments {
                if let Some(link) = segment.link {
                    let rect = Rect::new(area.x + segment.x, area.y, segment.width, line.height)
                        .intersect(visible);
                    if !rect.is_empty() {
                        links.push((link, rect));
                    }
                }
            }
        }
        links
    }

    /// The line drawn at `(x, y)` inside `visible`, and the part of its box
    /// that shows.
    #[must_use]
    pub fn line_at(
        &self,
        origin: (i32, i32),
        width: i32,
        look: &Look,
        visible: Rect,
        (x, y): (f64, f64),
    ) -> Option<(&Line, Rect)> {
        self.shown(origin, width, look.quote_indent, visible)
            .map(|(line, area)| (line, area.intersect(visible)))
            .find(move |(_, area)| area.holds(x, y))
    }

    /// Paint the lines that show inside `visible`. `hovered` is the link the
    /// pointer is over, and `pictures` says what each picture's box shows.
    #[allow(clippy::too_many_arguments)]
    pub fn paint<'a>(
        &self,
        canvas: &mut Canvas,
        text: &Text,
        origin: (i32, i32),
        width: i32,
        look: &Look,
        visible: Rect,
        hovered: Option<usize>,
        pictures: impl Fn(usize) -> Shown<'a>,
    ) {
        for (line, area) in self.shown(origin, width, look.quote_indent, visible) {
            let voice = text
                .declared(self.language.as_deref())
                .with_han_language(line.han_language);
            for level in 0..line.quote {
                let x = origin.0 + i32::from(level) * look.quote_indent + 2;
                canvas.fill(Rect::new(x, area.y, 2, line.height), look.quote_bar);
            }
            let face = look.face(line.style);
            match line.style {
                Style::Rule => canvas.fill(
                    Rect::new(area.x, area.y + line.height / 2, area.width, 1),
                    face.colour,
                ),
                Style::Picture(index) => {
                    let alt = line
                        .segments
                        .first()
                        .map_or("", |segment| segment.text.as_str());
                    paint_picture(canvas, text, area, look, alt, pictures(index));
                }
                _ => {
                    let baseline = text.centred_baseline(area, face.size);
                    for segment in &line.segments {
                        let colour = match segment.link {
                            Some(link) if hovered == Some(link) => look.link_hovered,
                            Some(_) => look.link,
                            None if line.style == Style::Body && line.quote > 0 => look.quoted,
                            None => face.colour,
                        };
                        let _link = segment.link.map(|_| crate::shown_text::control());
                        voice.draw(
                            canvas,
                            area.x + segment.x,
                            baseline,
                            &segment.text,
                            face.size,
                            colour,
                        );
                        if segment.link.is_some() {
                            let underline = voice.measure(segment.text.trim_end(), face.size);
                            canvas.fill(
                                Rect::new(area.x + segment.x, baseline + 2, underline, 1),
                                colour,
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Search index for a [`Layout`]: rejoins wrapped lines per block (separated by `\n`) and maps
/// ranges to drawn segments.
/// Excludes rule lines and picture alt text because neither is rendered as document prose.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Findable {
    pub text: String,
    /// Where each segment's words start in `text`, oldest first.
    stretches: Vec<Stretch>,
}

/// Where one segment's words start in a [`Findable`]'s text, and which line
/// and segment they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stretch {
    at: usize,
    line: usize,
    segment: usize,
}

impl Layout {
    #[must_use]
    pub fn findable(&self) -> Findable {
        let mut text = String::new();
        let mut stretches = Vec::new();
        let mut block = None;
        for (index, line) in self.lines.iter().enumerate() {
            if matches!(line.style, Style::Picture(_) | Style::Rule) {
                continue;
            }
            if block.is_some_and(|block| block != line.block) {
                text.push('\n');
            }
            block = Some(line.block);
            for (segment, piece) in line.segments.iter().enumerate() {
                stretches.push(Stretch {
                    at: text.len(),
                    line: index,
                    segment,
                });
                text.push_str(&piece.text);
            }
        }
        Findable { text, stretches }
    }

    /// The stretches of segments the words at `range` of `findable` cover:
    /// each line, segment, and the part of its words they take.
    fn covered<'a>(
        &'a self,
        findable: &'a Findable,
        range: &Range<usize>,
    ) -> impl Iterator<Item = (&'a Line, &'a Segment, Range<usize>)> + 'a {
        let first = findable
            .stretches
            .partition_point(|stretch| stretch.at <= range.start)
            .saturating_sub(1);
        let range = range.clone();
        findable.stretches[first..]
            .iter()
            .take_while(move |stretch| stretch.at < range.end)
            .filter_map(move |stretch| {
                let line = self.lines.get(stretch.line)?;
                let segment = line.segments.get(stretch.segment)?;
                let end = stretch.at + segment.text.len();
                let (from, to) = (range.start.max(stretch.at), range.end.min(end));
                (from < to).then(|| (line, segment, from - stretch.at..to - stretch.at))
            })
    }

    /// The boxes the words at `range` of `findable` are drawn in when the
    /// text's top left corner is at `origin`: one for each stretch of a line
    /// they cover.
    #[must_use]
    pub fn found_boxes(
        &self,
        text: &Text,
        look: &Look,
        findable: &Findable,
        range: &Range<usize>,
        origin: (i32, i32),
    ) -> Vec<Rect> {
        self.covered(findable, range)
            .map(|(line, segment, part)| {
                let size = look.face(line.style).size;
                let from = text.caret_offset(&segment.text, size, part.start);
                let to = text.caret_offset(&segment.text, size, part.end);
                let indent = i32::from(line.quote) * look.quote_indent;
                Rect::new(
                    origin.0 + indent + segment.x + from,
                    origin.1 + line.y,
                    to - from,
                    line.height,
                )
            })
            .collect()
    }

    /// The top and the height of the first line the words at `range` stand
    /// on, below the top of the text: what a reader scrolls to show them.
    #[must_use]
    pub fn found_line(&self, findable: &Findable, range: &Range<usize>) -> Option<(i32, i32)> {
        self.covered(findable, range)
            .next()
            .map(|(line, _, _)| (line.y, line.height))
    }

    /// Where in `findable` the first words at or below `y`, measured from
    /// the top of the text, start: where a reader scrolled to `y` is, for a
    /// search to start from.
    #[must_use]
    pub fn found_offset_at(&self, findable: &Findable, y: i32) -> usize {
        findable
            .stretches
            .iter()
            .find(|stretch| {
                self.lines
                    .get(stretch.line)
                    .is_some_and(|line| line.y + line.height > y)
            })
            .map_or(findable.text.len(), |stretch| stretch.at)
    }

    /// Wash over every one of `found` that shows inside `visible` when the
    /// text's top left corner is at `origin`, and the one at `current` more
    /// strongly, in the find bar's colours. Painted before the words, which
    /// stand on it.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_found(
        &self,
        canvas: &mut Canvas,
        text: &Text,
        look: &Look,
        findable: &Findable,
        found: &[Range<usize>],
        current: Option<usize>,
        origin: (i32, i32),
        visible: Rect,
    ) {
        for (index, range) in found.iter().enumerate() {
            let Some((top, height)) = self.found_line(findable, range) else {
                continue;
            };
            // Past the bottom of what shows, so is every place after it.
            if origin.1 + top >= visible.bottom() {
                break;
            }
            if origin.1 + top + height < visible.y
                && !self.runs_past(findable, range, origin, visible)
            {
                continue;
            }
            let colour = if current == Some(index) {
                crate::find_bar::role_match_current()
            } else {
                crate::find_bar::role_match()
            };
            for area in self.found_boxes(text, look, findable, range, origin) {
                canvas.fill(area.intersect(visible), colour);
            }
        }
    }

    /// Whether a place whose first line is above `visible` runs on into it.
    fn runs_past(
        &self,
        findable: &Findable,
        range: &Range<usize>,
        origin: (i32, i32),
        visible: Rect,
    ) -> bool {
        self.covered(findable, range)
            .any(|(line, _, _)| origin.1 + line.y + line.height >= visible.y)
    }
}

/// A picture's box: the picture fitted into it, and never made larger than
/// the picture is, because a small one enlarged is only a blur; or, until it
/// arrives, words saying so.
fn paint_picture(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    look: &Look,
    alt: &str,
    shown: Shown<'_>,
) {
    canvas.fill_rounded(area, look.picture_radius, look.picture_tile);
    let message = match shown {
        Shown::Ready(picture) => {
            let scale = (f64::from(area.width) / f64::from(picture.width()))
                .min(f64::from(area.height) / f64::from(picture.height()))
                .min(1.0);
            let width = crate::geom::whole_pixel(f64::from(picture.width()) * scale);
            let height = crate::geom::whole_pixel(f64::from(picture.height()) * scale);
            canvas.picture(Rect::centred_in(area, width, height), picture);
            return;
        }
        Shown::Loading => "Loading picture\u{2026}",
        Shown::Unavailable => "Picture unavailable",
    };
    let label = if alt.is_empty() {
        message.to_owned()
    } else {
        format!("{message} \u{2014} {alt}")
    };
    text.draw_in(
        canvas,
        area.inset_xy(look.picture_inset, 0),
        Align::Centre,
        &label,
        look.picture.size,
        look.picture.colour,
    );
}

fn push(line: &mut Line, x: i32, width: i32, text: &str, link: Option<usize>) {
    match line.segments.last_mut() {
        Some(last) if last.link == link && last.x + last.width == x => {
            last.text.push_str(text);
            last.width += width;
        }
        _ => line.segments.push(Segment {
            x,
            width,
            text: text.to_owned(),
            link,
        }),
    }
}

/// The words of a run, each with the spaces that follow it.
fn pieces(text: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut in_space = false;
    for (at, character) in text.char_indices() {
        let space = character == ' ' || character == '\t';
        if in_space && !space {
            pieces.push(&text[start..at]);
            start = at;
        }
        in_space = space;
    }
    if start < text.len() {
        pieces.push(&text[start..]);
    }
    pieces
}

fn broken(
    text: Voice<'_>,
    word: &str,
    size: f32,
    available: i32,
    cancelled: Option<&AtomicBool>,
) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    for character in word.chars() {
        if cancelled.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            break;
        }
        current.push(character);
        if text.measure(&current, size) > available && current.chars().count() > 1 {
            current.pop();
            parts.push(std::mem::take(&mut current));
            current.push(character);
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::super::{Block, Document, Style};
    use super::{pieces, Face, Layout, Look, Shown};
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::picture::Picture;
    use crate::text::Text;

    fn text() -> Text {
        Text::new().expect("the shared font")
    }

    fn paragraph(words: &str) -> Document {
        let mut document = Document::default();
        document.push_text(words, 0, Style::Body);
        document
    }

    #[test]
    fn words_keep_the_spaces_that_follow_them() {
        assert_eq!(pieces("one two  three"), ["one ", "two  ", "three"]);
        assert_eq!(pieces("  lead"), ["  ", "lead"]);
    }

    #[test]
    fn a_paragraph_wraps_at_the_width_and_never_beyond_it() {
        let text = text();
        let look = Look::standard();
        let document =
            paragraph("The quick brown fox jumps over the lazy dog, again and again and again.");
        let layout = Layout::wrap(&text, &document, 160, &look);
        assert!(layout.lines.len() > 1, "it wrapped");
        for line in &layout.lines {
            let right = line.segments.last().map_or(0, |segment| {
                segment.x + text.measure(segment.text.trim_end(), look.body.size)
            });
            assert!(right <= 160, "{line:?} runs past the edge");
        }
        assert_eq!(
            layout.height,
            layout.lines.iter().map(|line| line.height).sum::<i32>()
        );
    }

    #[test]
    fn wrapped_han_words_keep_the_language_implied_by_their_paragraph() {
        let text = text();
        let mut look = Look::standard();
        look.body.size = 32.0;
        let width = 64;
        let render = |layout: &Layout| {
            let mut bytes = vec![0_u8; (width * layout.height * 4) as usize];
            let mut canvas = Canvas::new(&mut bytes, width, layout.height, 1);
            layout.paint(
                &mut canvas,
                &text,
                (0, 0),
                width,
                &look,
                Rect::new(0, 0, width, layout.height),
                None,
                |_| Shown::Unavailable,
            );
            bytes
        };
        for (letters, language) in [("り", "ja"), ("한", "ko")] {
            // Kana/Hangul is beyond the first link and the first wrapped row.
            let mut document = Document::from_html(
                &format!("<p><a href='https://example.com'>誤</a>誤誤誤誤{letters}</p>"),
                16,
            );
            let inferred = Layout::wrap(&text, &document, width, &look);
            assert!(inferred.lines.len() > 1);
            assert!(!inferred.lines[0].text().contains(letters));
            document.language = Some(language.into());
            let declared = Layout::wrap(&text, &document, width, &look);
            assert!(
                render(&inferred) == render(&declared),
                "{language}: the paragraph's inferred forms match its declared forms"
            );

            document.language = Some("zh-CN".into());
            let mainland = Layout::wrap(&text, &document, width, &look);
            assert!(
                render(&inferred) != render(&mainland),
                "{language}: mainland forms differ"
            );
            let mut without_hint = mainland.clone();
            for line in &mut without_hint.lines {
                line.han_language = None;
            }
            assert!(
                render(&mainland) == render(&without_hint),
                "a declared language wins over inference"
            );

            document.language = None;
            document.blocks.push(Block::line("誤", Style::Body));
            let separate = Layout::wrap(&text, &document, width, &look);
            assert_eq!(separate.lines.last().unwrap().han_language, None);
        }
    }

    #[test]
    fn a_long_address_is_broken_and_keeps_its_link_on_every_part() {
        let text = text();
        let document = paragraph(
            "https://example.com/an/extremely/long/path/that/cannot/possibly/fit/on/one/line",
        );
        let layout = Layout::wrap(&text, &document, 120, &Look::standard());
        assert!(layout.lines.len() > 1);
        for line in &layout.lines {
            for segment in &line.segments {
                assert_eq!(segment.link, Some(0));
            }
        }
        let joined: String = layout.lines.iter().map(super::Line::text).collect();
        assert_eq!(
            joined,
            "https://example.com/an/extremely/long/path/that/cannot/possibly/fit/on/one/line"
        );
    }

    #[test]
    fn quotes_are_indented_and_blank_lines_keep_their_place() {
        let text = text();
        let mut document = paragraph("Reply");
        document.blocks.push(Block::default());
        document.push_text("quoted text", 1, Style::Body);
        let look = Look::standard();
        let layout = Layout::wrap(&text, &document, 400, &look);
        assert_eq!(layout.lines.len(), 3);
        assert!(layout.lines[1].segments.is_empty());
        assert_eq!(layout.lines[2].quote, 1);
        assert_eq!(layout.lines[0].style, Style::Body);
        let links = Layout::wrap(
            &text,
            &paragraph("See https://example.com today"),
            400,
            &look,
        )
        .links((10, 20), 400, &look, Rect::new(0, 0, 500, 500));
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].0, 0);
        assert!(links[0].1.x > 10 && links[0].1.y == 20);
    }

    #[test]
    fn faces_space_blocks_and_pictures_keep_their_place() {
        let text = text();
        let look = Look {
            heading: Face {
                above: 9,
                below: 5,
                ..Look::standard().heading
            },
            picture: Face {
                below: 7,
                ..Look::standard().picture
            },
            ..Look::standard()
        };
        let mut document = paragraph("First");
        document.blocks.push(Block::line("Heading", Style::Heading));
        document.push_picture("https://example.com/a.png", "A river");
        document.push_text("After", 0, Style::Body);
        let layout = Layout::wrap(&text, &document, 320, &look);
        let [first, heading, picture, after] = &layout.lines[..] else {
            panic!("four lines: {layout:?}");
        };
        assert_eq!(heading.y, first.y + first.height + 9);
        assert_eq!(picture.y, heading.y + heading.height + 5);
        assert_eq!(picture.height, 320 * 9 / 16);
        assert_eq!(picture.text(), "A river");
        assert_eq!(after.y, picture.y + picture.height + 7);
        assert_eq!(layout.height, after.y + after.height);
        assert!(
            text.line_height(look.heading.size) > text.line_height(look.body.size)
                || heading.height == look.minimum_line
        );
        let wide = Layout::wrap(&text, &document, 4000, &look);
        assert_eq!(wide.lines[2].height, look.picture_limit);
    }

    #[test]
    fn a_reading_is_painted_in_its_look() {
        let text = text();
        let look = Look::standard();
        let mut document = paragraph("Read https://example.com now");
        document.push_text("quoted", 1, Style::Body);
        document.blocks.push(Block::line("", Style::Rule));
        document.push_picture("https://example.com/a.png", "");
        document.push_picture("https://example.com/b.png", "Late");
        let width = 300;
        let layout = Layout::wrap(&text, &document, width, &look);
        let height = layout.height;
        let mut bytes = vec![0_u8; usize::try_from(width * height * 4).unwrap()];
        let picture = Picture::new(4, 2, vec![0xff_20_c0_40; 8]).expect("a picture");
        {
            let mut canvas = Canvas::new(&mut bytes, width, height, 1);
            canvas.fill(Rect::new(0, 0, width, height), 0xff00_0000);
            layout.paint(
                &mut canvas,
                &text,
                (0, 0),
                width,
                &look,
                Rect::new(0, 0, width, height),
                Some(0),
                |index| {
                    if index == 0 {
                        Shown::Ready(&picture)
                    } else {
                        Shown::Loading
                    }
                },
            );
        }
        crate::frame_png::keep(&bytes, width, height, 1);
        let pixel = |x: i32, y: i32| {
            let at = usize::try_from((y * width + x) * 4).unwrap();
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let quoted = &layout.lines[1];
        assert_eq!(pixel(2, quoted.y + 1) & 0xffffff, look.quote_bar & 0xffffff);
        let rule = &layout.lines[2];
        assert_eq!(
            pixel(width / 2, rule.y + rule.height / 2) & 0xffffff,
            look.rule.colour & 0xffffff
        );
        let shown = &layout.lines[3];
        let centre = (width / 2, shown.y + shown.height / 2);
        assert_eq!(pixel(centre.0, centre.1) & 0xffffff, 0x20_c0_40);
        assert_eq!(
            pixel(centre.0 + 10, centre.1) & 0xffffff,
            look.picture_tile & 0xffffff,
            "a four-pixel picture is not enlarged"
        );
        let link = &layout.lines[0].segments[1];
        let underline = (link.x..link.x + link.width)
            .flat_map(|x| (0..layout.lines[0].height).map(move |y| (x, y)))
            .any(|(x, y)| pixel(x, y) & 0xffffff == look.link_hovered & 0xffffff);
        assert!(underline, "the hovered link is drawn in its hovered colour");
    }

    #[test]
    fn a_wrapped_paragraph_is_found_whole_and_drawn_where_it_stands() {
        let text = text();
        let look = Look::standard();
        let mut document =
            paragraph("The quick brown fox jumps over the lazy dog, again and again and again.");
        document.push_picture("https://example.com/a.png", "A fox");
        document.push_text("Second paragraph", 1, Style::Body);
        let layout = Layout::wrap(&text, &document, 160, &look);
        assert!(layout.lines.len() > 3, "the paragraph wrapped");
        let findable = layout.findable();
        assert_eq!(
            findable.text,
            "The quick brown fox jumps over the lazy dog, again and again and again.\nSecond paragraph",
            "lines of one block run together, blocks are lines, a picture's words are not shown"
        );

        let first_line = layout.lines[0].text();
        let across = first_line.len() - 3..first_line.len() + 4;
        let boxes = layout.found_boxes(&text, &look, &findable, &across, (10, 20));
        assert_eq!(boxes.len(), 2, "{boxes:?}");
        assert_eq!(boxes[0].y, 20 + layout.lines[0].y);
        assert_eq!(boxes[1].y, 20 + layout.lines[1].y);
        assert_eq!(boxes[1].x, 10, "the second part starts the line");
        assert!(boxes.iter().all(|area| area.width > 0));
        assert_eq!(
            layout.found_line(&findable, &across),
            Some((layout.lines[0].y, layout.lines[0].height))
        );

        let second = findable.text.find("Second").expect("found");
        let quoted = layout.found_boxes(&text, &look, &findable, &(second..second + 6), (0, 0));
        assert_eq!(quoted.len(), 1);
        assert_eq!(quoted[0].x, look.quote_indent);

        let second_line = layout.lines[1].y;
        assert_eq!(
            layout.found_offset_at(&findable, second_line),
            layout.lines[0]
                .segments
                .iter()
                .map(|s| s.text.len())
                .sum::<usize>()
        );
        assert_eq!(layout.found_offset_at(&findable, 0), 0);
        assert_eq!(
            layout.found_offset_at(&findable, layout.height + 10),
            findable.text.len()
        );
    }

    #[test]
    fn every_place_found_is_washed_over_and_the_one_shown_more_strongly() {
        let text = text();
        let look = Look::standard();
        let document = paragraph("fox and fox");
        let width = 300;
        let layout = Layout::wrap(&text, &document, width, &look);
        let findable = layout.findable();
        let found = [0..3, 8..11];
        let height = layout.height;
        let mut bytes = vec![0_u8; usize::try_from(width * height * 4).unwrap()];
        {
            let mut canvas = Canvas::new(&mut bytes, width, height, 1);
            canvas.fill(Rect::new(0, 0, width, height), 0xff00_0000);
            layout.paint_found(
                &mut canvas,
                &text,
                &look,
                &findable,
                &found,
                Some(1),
                (0, 0),
                Rect::new(0, 0, width, height),
            );
        }
        let pixel = |area: Rect| {
            let (x, y) = (area.x + 1, area.y + 1);
            let at = usize::try_from((y * width + x) * 4).unwrap();
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let first = layout.found_boxes(&text, &look, &findable, &found[0], (0, 0))[0];
        let second = layout.found_boxes(&text, &look, &findable, &found[1], (0, 0))[0];
        assert_eq!(pixel(first), crate::find_bar::role_match());
        assert_eq!(pixel(second), crate::find_bar::role_match_current());
    }
}

#[cfg(test)]
mod asynchronous_regressions {
    use super::*;
    #[test]
    fn background_wrapping_keeps_all_text_and_matches_the_shared_layout() {
        let document =
            Document::from_html(&format!("<p>{}</p><p>last</p>", "word ".repeat(10_000)), 16);
        let look = Look::standard();
        let expected = Layout::wrap(&Text::new().unwrap(), &document, 320, &look);
        let actual = Layout::wrap_async(&Text::new().unwrap(), document, 320, look)
            .unwrap()
            .finish()
            .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(actual.lines.last().unwrap().text(), "last");
    }
}

//! Logical-pixel geometry shared by shaping and painters; source ranges stay original UTF-8 bytes
//! (never reordered).
//! Painter-specific masks and GPU resources stay with their owning painter, keyed by face, glyph,
//! and size.

use std::ops::Range;

/// Stable identity of the face whose glyph index a painter must use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FaceId(pub u64);

/// Paragraph direction, independent of the interface language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    Auto,
    LeftToRight,
    RightToLeft,
}

/// BCP 47 language for CJK regional glyph forms: takes declared language (all text), else kana->ja
/// / Hangul->ko, else preferred_han.
/// Only Han, kana, Hangul, and Bopomofo runs use the inferred/preferred language; other scripts
/// ignore it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Language<'a> {
    /// The language the text itself says it is in, such as a document's
    /// `lang` or a message's `Content-Language`.
    pub declared: Option<&'a str>,
    /// The person's preferred forms for Chinese characters whose text neither
    /// declares a language nor shows one through kana or Hangul.
    pub preferred_han: Option<&'a str>,
}
impl<'a> From<Option<&'a str>> for Language<'a> {
    fn from(declared: Option<&'a str>) -> Self {
        Self {
            declared,
            preferred_han: None,
        }
    }
}

/// Which side of a logical boundary a caret occupies. Bidi transitions and
/// line breaks can give one source byte two distinct visual positions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Affinity {
    #[default]
    Leading,
    Trailing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Caret {
    pub byte: usize,
    pub affinity: Affinity,
}

/// One glyph positioned relative to the line's left edge and baseline.
/// Screen coordinates: x increases rightward, y increases downward from the baseline.
#[derive(Clone, Debug, PartialEq)]
pub struct PositionedGlyph {
    pub face: FaceId,
    pub glyph: u16,
    pub source: Range<usize>,
    pub x: f32,
    pub y: f32,
    pub advance: f32,
}

/// One source cluster's visual extent. Several clusters can share a ligature;
/// a logical selection can intersect several nonadjacent visual extents.
#[derive(Clone, Debug, PartialEq)]
pub struct Cluster {
    pub source: Range<usize>,
    pub x: f32,
    pub width: f32,
    pub level: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaretStop {
    pub caret: Caret,
    pub x: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SelectionRectangle {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// The immutable line shared by measuring, painting, caret placement and hit
/// testing. Glyphs are in paint order; clusters and carets retain source bytes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineLayout {
    pub glyphs: Vec<PositionedGlyph>,
    pub clusters: Vec<Cluster>,
    pub carets: Vec<CaretStop>,
    pub width: f32,
    pub ascent: f32,
    pub descent: f32,
    /// Byte length of the original source passed to shaping. Paragraph rows
    /// retain the complete paragraph length and absolute source/caret offsets;
    /// their first stop may be nonzero while positions remain row-local.
    pub source_len: usize,
}

pub mod color;
mod emoji;
pub mod fonts;
pub mod raster;
mod shaping;
pub mod visibility;
pub use emoji::presented_as_emoji;
pub use shaping::{
    font_family_name, implied_language, sanitize_font_family_name, shape_line, FontFace,
    GlyphMetrics, LineMetrics, OwnedFace, Paragraph,
};

use unicode_segmentation::UnicodeSegmentation;

/// Original UTF-8 byte boundaries of extended grapheme clusters, including
/// zero and the end. No normalization or source rewriting takes place.
pub fn grapheme_boundaries(text: &str) -> Vec<usize> {
    text.grapheme_indices(true)
        .map(|(i, _)| i)
        .chain(std::iter::once(text.len()))
        .collect()
}
fn utf8_floor(text: &str, byte: usize) -> usize {
    let mut byte = byte.min(text.len());
    while !text.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}
fn utf8_ceil(text: &str, byte: usize) -> usize {
    let mut byte = byte.min(text.len());
    while !text.is_char_boundary(byte) {
        byte += 1;
    }
    byte
}
#[derive(Clone, Copy)]
enum BoundaryQuery {
    Check,
    Previous,
    Next,
}
fn query_boundary(text: &str, byte: usize, query: BoundaryQuery) -> Option<usize> {
    use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};
    let mut start = utf8_floor(text, byte.saturating_sub(8));
    let mut end = utf8_ceil(text, byte.saturating_add(8));
    loop {
        // Supply contiguous context on every retry. Restarting with a growing
        // window avoids fragmented GB11 lookback state in segmentation 1.12;
        // exponential growth bounds rescanning by the context actually needed.
        let mut cursor = GraphemeCursor::new(byte, text.len(), true);
        let chunk = &text[start..end];
        count_cursor_bytes(chunk.len());
        let result = match query {
            BoundaryQuery::Check => cursor.is_boundary(chunk, start).map(|b| b.then_some(byte)),
            BoundaryQuery::Previous => cursor.prev_boundary(chunk, start),
            BoundaryQuery::Next => cursor.next_boundary(chunk, start),
        };
        let grow = (end - start).max(64);
        match result {
            Ok(boundary) => return boundary,
            Err(GraphemeIncomplete::PreContext(_) | GraphemeIncomplete::PrevChunk) => {
                start = utf8_floor(text, start.saturating_sub(grow))
            }
            Err(GraphemeIncomplete::NextChunk) => end = utf8_ceil(text, end.saturating_add(grow)),
            Err(GraphemeIncomplete::InvalidOffset) => return None,
        }
    }
}
/// Check an original UTF-8 byte boundary using only the context Unicode needs.
/// Invalid or stale offsets return false rather than indexing inside a scalar.
pub fn is_grapheme_boundary(text: &str, byte: usize) -> bool {
    text.is_char_boundary(byte) && query_boundary(text, byte, BoundaryQuery::Check).is_some()
}
pub fn floor_grapheme_boundary(text: &str, byte: usize) -> usize {
    let byte = utf8_floor(text, byte);
    if is_grapheme_boundary(text, byte) {
        byte
    } else {
        query_boundary(text, byte, BoundaryQuery::Previous).unwrap_or(0)
    }
}
pub fn ceil_grapheme_boundary(text: &str, byte: usize) -> usize {
    let byte = utf8_ceil(text, byte);
    if is_grapheme_boundary(text, byte) {
        byte
    } else {
        query_boundary(text, byte, BoundaryQuery::Next).unwrap_or(text.len())
    }
}
pub fn previous_grapheme_boundary(text: &str, byte: usize) -> usize {
    query_boundary(text, utf8_ceil(text, byte), BoundaryQuery::Previous).unwrap_or(0)
}
pub fn next_grapheme_boundary(text: &str, byte: usize) -> usize {
    query_boundary(text, utf8_floor(text, byte), BoundaryQuery::Next).unwrap_or(text.len())
}
#[cfg(test)]
thread_local! {static CURSOR_BYTES:std::cell::Cell<usize>=const {std::cell::Cell::new(0)};}
fn count_cursor_bytes(bytes: usize) {
    let _ = bytes;
    #[cfg(test)]
    CURSOR_BYTES.with(|c| c.set(c.get() + bytes));
}
#[cfg(test)]
fn take_cursor_bytes() -> usize {
    CURSOR_BYTES.with(|c| c.replace(0))
}

/// UAX #9 P2/P3 direction of the first paragraph: first strong char outside isolates, or LTR if
/// none.
/// ASCII is classified without table lookup so long runs of digits and operators scan fast.
pub fn paragraph_direction(text: &str) -> Direction {
    paragraph_direction_or(text, Direction::LeftToRight)
}

/// [`paragraph_direction`], with `fallback` for text that has no strong
/// character: a number or a symbol in a right-to-left interface stands
/// right to left, as rule HL1 lets a higher protocol decide.
pub fn paragraph_direction_or(text: &str, fallback: Direction) -> Direction {
    use unicode_bidi::BidiClass::{AL, B, FSI, L, LRI, PDI, R, RLI};
    let mut isolates = 0usize;
    for c in text.chars() {
        if c.is_ascii() {
            match c {
                'A'..='Z' | 'a'..='z' if isolates == 0 => return Direction::LeftToRight,
                '\n' | '\r' | '\u{1c}'..='\u{1e}' => break,
                _ => continue,
            }
        }
        match unicode_bidi::bidi_class(c) {
            LRI | RLI | FSI => isolates += 1,
            PDI => isolates = isolates.saturating_sub(1),
            L if isolates == 0 => return Direction::LeftToRight,
            R | AL if isolates == 0 => return Direction::RightToLeft,
            B => break,
            _ => {}
        }
    }
    fallback
}

impl LineLayout {
    /// Shift source ranges and caret bytes by start within source_len so paragraph rows carry
    /// absolute offsets,
    /// while visual positions stay relative to this row's own left edge.
    pub fn offset_source(&mut self, start: usize, source_len: usize) {
        for glyph in &mut self.glyphs {
            glyph.source = glyph.source.start + start..glyph.source.end + start;
        }
        for cluster in &mut self.clusters {
            cluster.source = cluster.source.start + start..cluster.source.end + start;
        }
        for stop in &mut self.carets {
            stop.caret.byte += start;
        }
        self.source_len = source_len;
    }
    /// Both positions at a bidi boundary remain addressable by affinity.
    pub fn caret_x(&self, caret: Caret) -> Option<f32> {
        self.carets
            .iter()
            .find(|s| s.caret == caret)
            .or_else(|| self.carets.iter().find(|s| s.caret.byte == caret.byte))
            .map(|s| s.x)
    }
    /// Nearest visual stop. Ties prefer Leading, then the smaller source byte;
    /// hit testing cannot distinguish two coincident logical positions.
    pub fn hit_test(&self, x: f32) -> Caret {
        let x = if x.is_nan() {
            0.0
        } else {
            x.clamp(0.0, self.width.max(0.0))
        };
        self.carets
            .iter()
            .min_by(|a, b| {
                (a.x - x)
                    .abs()
                    .total_cmp(&(b.x - x).abs())
                    .then_with(|| {
                        (a.caret.affinity == Affinity::Trailing)
                            .cmp(&(b.caret.affinity == Affinity::Trailing))
                    })
                    .then_with(|| a.caret.byte.cmp(&b.caret.byte))
            })
            .map(|s| s.caret)
            .unwrap_or_default()
    }
    /// Move through visual stops, retaining affinity at direction transitions.
    pub fn visual_move(&self, caret: Caret, right: bool) -> Caret {
        let at = self
            .carets
            .iter()
            .position(|s| s.caret == caret)
            .or_else(|| self.carets.iter().position(|s| s.caret.byte == caret.byte));
        let Some(at) = at else {
            return self.hit_test(if right { 0.0 } else { self.width });
        };
        let next = if right {
            (at + 1).min(self.carets.len() - 1)
        } else {
            at.saturating_sub(1)
        };
        self.carets[next].caret
    }
    /// Collapse a logical selection to its left/right visual edge, selecting intersecting graphemes
    /// whole and
    /// preserving cluster bidi affinity rather than hit-testing coincident boundaries;
    /// invalid/empty/nonintersecting return None.
    pub fn selection_edge(&self, selection: Range<usize>, right: bool) -> Option<Caret> {
        if selection.start >= selection.end || selection.end > self.source_len {
            return None;
        }
        let (x, caret) = self
            .clusters
            .iter()
            .filter(|c| c.source.start < selection.end && c.source.end > selection.start)
            .map(|c| {
                let trailing = right == (c.level % 2 == 0);
                (
                    if right { c.x + c.width } else { c.x },
                    Caret {
                        byte: if trailing {
                            c.source.end
                        } else {
                            c.source.start
                        },
                        affinity: if trailing {
                            Affinity::Trailing
                        } else {
                            Affinity::Leading
                        },
                    },
                )
            })
            .min_by(|a, b| {
                (if right {
                    b.0.total_cmp(&a.0)
                } else {
                    a.0.total_cmp(&b.0)
                })
                .then_with(|| {
                    (a.1.affinity == Affinity::Trailing).cmp(&(b.1.affinity == Affinity::Trailing))
                })
                .then_with(|| a.1.byte.cmp(&b.1.byte))
            })?;
        // Ordinary adjacent graphemes share one canonical stop after dedup.
        Some(
            self.carets
                .iter()
                .find(|stop| stop.caret == caret)
                .or_else(|| {
                    self.carets
                        .iter()
                        .find(|stop| stop.caret.byte == caret.byte && (stop.x - x).abs() < 0.001)
                })
                .map_or(caret, |stop| stop.caret),
        )
    }
    /// Intersect a logical selection with its visual grapheme extents. Invalid
    /// or reversed ranges select nothing; partial graphemes select them whole.
    pub fn selection_rectangles(&self, selection: Range<usize>) -> Vec<SelectionRectangle> {
        if selection.start >= selection.end || selection.end > self.source_len {
            return Vec::new();
        }
        let mut spans: Vec<_> = self
            .clusters
            .iter()
            .filter(|c| {
                c.source.start < selection.end && c.source.end > selection.start && c.width > 0.0
            })
            .map(|c| (c.x, c.x + c.width))
            .collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut result: Vec<SelectionRectangle> = Vec::new();
        for (x, end) in spans {
            if let Some(last) = result.last_mut() {
                if x <= last.x + last.width + 0.001 {
                    last.width = (end - last.x).max(last.width);
                    continue;
                }
            }
            result.push(SelectionRectangle {
                x,
                y: -self.ascent,
                width: end - x,
                height: self.ascent + self.descent,
            });
        }
        result
    }
    /// Rebuild stops after a painter supplies scalar fallback advances. This
    /// uses the same grapheme extents as shaping and is also useful for fixed
    /// cell adapters; it does not alter source bytes or glyph order.
    pub fn rebuild_carets(&mut self) {
        self.carets.clear();
        self.carets
            .reserve_exact(self.clusters.len().saturating_mul(2));
        for c in &self.clusters {
            let (leading, trailing) = if c.level % 2 == 0 {
                (c.x, c.x + c.width)
            } else {
                (c.x + c.width, c.x)
            };
            self.carets.push(CaretStop {
                caret: Caret {
                    byte: c.source.start,
                    affinity: Affinity::Leading,
                },
                x: leading,
            });
            self.carets.push(CaretStop {
                caret: Caret {
                    byte: c.source.end,
                    affinity: Affinity::Trailing,
                },
                x: trailing,
            });
        }
        // The complete stop is the key; equal keys are identical values.
        self.carets.sort_unstable_by(|a, b| {
            a.x.total_cmp(&b.x)
                .then_with(|| a.caret.byte.cmp(&b.caret.byte))
                .then_with(|| {
                    (a.caret.affinity == Affinity::Trailing)
                        .cmp(&(b.caret.affinity == Affinity::Trailing))
                })
        });
        // At an ordinary boundary the two affinities coincide. Prefer Leading
        // there, but never discard the second visual position of a bidi byte.
        self.carets
            .dedup_by(|a, b| a.caret.byte == b.caret.byte && (a.x - b.x).abs() < 0.001);
        if self.carets.is_empty() {
            self.carets.push(CaretStop {
                caret: Caret::default(),
                x: 0.0,
            });
        }
    }
}

#[cfg(test)]
mod tests;

/// Incremental extended-grapheme segmentation over an append-only UTF-8
/// buffer. The cursor resumes where it stopped instead of rescanning earlier
/// scalars. A caller may stop reading as soon as a boundary is returned.
pub struct IncrementalGrapheme {
    cursor: unicode_segmentation::GraphemeCursor,
}
impl Default for IncrementalGrapheme {
    fn default() -> Self {
        Self::new()
    }
}
impl IncrementalGrapheme {
    pub fn new() -> Self {
        Self {
            cursor: unicode_segmentation::GraphemeCursor::new(0, usize::MAX, true),
        }
    }
    pub fn boundary(&mut self, buffer: &str) -> Option<usize> {
        use unicode_segmentation::GraphemeIncomplete;
        loop {
            match self.cursor.next_boundary(buffer, 0) {
                Ok(boundary) => return boundary,
                Err(GraphemeIncomplete::PreContext(end)) => {
                    self.cursor.provide_context(buffer.get(..end)?, 0)
                }
                Err(_) => return None,
            }
        }
    }
}

/// Largest probed original grapheme prefix whose final shaped measurement
/// fits. Exponential probes stop without measuring the entire remaining
/// input; binary refinement bounds callback work for unusually wide lines.
pub fn fitting_prefix(text: &str, width: f32, mut measure: impl FnMut(&str) -> f32) -> usize {
    if width.is_nan() || width <= 0.0 || text.is_empty() {
        return 0;
    }
    let mut input = text.grapheme_indices(true);
    let mut bounds = vec![0];
    let (mut target, mut known_fit) = (1usize, 0usize);
    loop {
        let mut ended = false;
        while bounds.len() - 1 < target {
            if let Some((i, g)) = input.next() {
                bounds.push(i + g.len());
            } else {
                ended = true;
                break;
            }
        }
        let count = bounds.len() - 1;
        let measured = measure(&text[..bounds[count]]);
        if measured.is_finite() && measured <= width {
            known_fit = count;
            if ended {
                return bounds[count];
            }
            target = target.saturating_mul(2);
        } else {
            let (mut lo, mut hi) = (known_fit, count);
            while lo + 1 < hi {
                let mid = lo + (hi - lo) / 2;
                let measured = measure(&text[..bounds[mid]]);
                if measured.is_finite() && measured <= width {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            return bounds[lo];
        }
    }
}
/// Wrap into grapheme chunks retaining source bytes, empty paragraphs, and trailing whitespace;
/// breaks at last
/// fitting whitespace (or keeps an oversized first grapheme whole), while measure owns
/// bidi/language context.
pub fn wrap_ranges(
    text: &str,
    width: f32,
    mut measure: impl FnMut(&str) -> f32,
) -> Vec<Range<usize>> {
    wrap_ranges_at(text, width, |range| measure(&text[range]))
}
/// Range-callback form of wrapping for retained paragraph bidi analysis.
/// Measurements receive original source offsets; word breaks and source
/// preservation follow [`wrap_ranges`].
pub fn wrap_ranges_at(
    text: &str,
    width: f32,
    mut measure: impl FnMut(Range<usize>) -> f32,
) -> Vec<Range<usize>> {
    let mut result = Vec::new();
    for source in hard_line_ranges(text) {
        let origin = source.start;
        let paragraph = &text[source];
        if paragraph.is_empty() {
            result.push(origin..origin);
        }
        let mut start = 0;
        while start < paragraph.len() {
            let remaining = &paragraph[start..];
            let fit = fitting_prefix(remaining, width, |part| {
                measure(origin + start..origin + start + part.len())
            });
            let fit = if fit > 0 && fit < remaining.len() {
                remaining[..fit]
                    .grapheme_indices(true)
                    .filter(|(_, g)| g.chars().all(char::is_whitespace))
                    .map(|(i, g)| i + g.len())
                    .next_back()
                    .unwrap_or(fit)
            } else {
                fit
            };
            let end = start
                + if fit == 0 {
                    next_grapheme_boundary(remaining, 0)
                } else {
                    fit
                };
            result.push(origin + start..origin + end);
            start = end;
        }
    }
    result
}

/// Logical bidi paragraph content, excluding B-class separators. CRLF is one
/// break; empty and trailing paragraphs remain present. U+2028 stays within
/// its paragraph so an owner can retain embedding/isolate context across rows.
pub fn paragraph_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + Clone + '_ {
    source_ranges(text, false)
}

/// Hard display lines, excluding paragraph and line separators. Each range
/// retains its original UTF-8 offsets; source bytes are never normalized.
pub fn hard_line_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + Clone + '_ {
    source_ranges(text, true)
}

fn source_ranges(
    text: &str,
    line_separators: bool,
) -> impl Iterator<Item = Range<usize>> + Clone + '_ {
    let mut chars = text.char_indices().peekable();
    let mut start = 0;
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        while let Some((at, c)) = chars.next() {
            if unicode_bidi::bidi_class(c) == unicode_bidi::BidiClass::B
                || (line_separators && matches!(c, '\u{000b}' | '\u{000c}' | '\u{2028}'))
            {
                let range = start..at;
                start = at + c.len_utf8();
                if c == '\r' && chars.peek().is_some_and(|(_, c)| *c == '\n') {
                    let (at, c) = chars.next().unwrap();
                    start = at + c.len_utf8();
                }
                return Some(range);
            }
        }
        done = true;
        Some(start..text.len())
    })
}

//! Source-byte adapters for retained shared paragraph/row geometry. Tabs and
//! bidi order affect display data only; the document stays byte for byte owned.
use crate::{app::App, view::Layout};
use seeddesk_app_drawing::geom::Rect;
use seeddesk_ui::text_layout::{self, Affinity, Caret, Direction, LineLayout, Paragraph};
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone)]
pub struct EditorFont(pub std::rc::Rc<seeddesk_app_drawing::text::Text>);
impl std::fmt::Debug for EditorFont {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EditorFont")
    }
}
#[derive(Clone, Copy, Debug)]
struct Boundary {
    source: usize,
    display: usize,
    column: usize,
}
pub struct Expanded {
    paragraph: Arc<Paragraph>,
    boundaries: Vec<Boundary>,
    source_len: usize,
}
impl std::fmt::Debug for Expanded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Expanded")
            .field("source_len", &self.source_len)
            .finish()
    }
}
impl Expanded {
    pub fn new(source: &str, column: usize, font: &EditorFont) -> Arc<Self> {
        #[cfg(test)]
        crate::view::note_expanded(source.len());
        let mut text = String::new();
        let mut boundaries = Vec::new();
        let mut column = column;
        for pair in text_layout::grapheme_boundaries(source).windows(2) {
            boundaries.push(Boundary {
                source: pair[0],
                display: text.len(),
                column,
            });
            let grapheme = &source[pair[0]..pair[1]];
            if grapheme == "\t" {
                let next = crate::document::advance_column(column, '\t');
                text.extend(std::iter::repeat_n(' ', next - column));
                column = next;
            } else {
                text.push_str(grapheme);
                column += grapheme.chars().count();
            }
        }
        boundaries.push(Boundary {
            source: source.len(),
            display: text.len(),
            column,
        });
        let paragraph = font.0.layout_paragraph(Arc::from(text), Direction::Auto);
        Arc::new(Self {
            paragraph,
            boundaries,
            source_len: source.len(),
        })
    }
    fn display_byte(&self, source: usize) -> usize {
        self.boundaries[self
            .boundaries
            .partition_point(|b| b.source <= source)
            .saturating_sub(1)]
        .display
    }
    fn display_ceil_byte(&self, source: usize) -> usize {
        self.boundaries[self
            .boundaries
            .partition_point(|b| b.source < source)
            .min(self.boundaries.len() - 1)]
        .display
    }
    fn source_byte(&self, display: usize) -> usize {
        let at = self.boundaries.partition_point(|b| b.display < display);
        let a = self.boundaries[at.saturating_sub(1)];
        let b = self.boundaries[at.min(self.boundaries.len() - 1)];
        if display.saturating_sub(a.display) < b.display.saturating_sub(display) {
            a.source
        } else {
            b.source
        }
    }
    pub fn column(&self, source: usize) -> usize {
        self.boundaries[self
            .boundaries
            .partition_point(|b| b.source <= source)
            .saturating_sub(1)]
        .column
    }
    /// Whether laying `source` out again would only make this again: the same characters at the
    /// same places, with every tab reaching the same stop.
    fn is_of(&self, source: &str) -> bool {
        let shown = self.paragraph.text();
        source.len() == self.source_len
            && if shown.len() == source.len() && !source.contains('\t') {
                shown == source
            } else {
                self.boundaries.windows(2).all(|pair| {
                    let shown = &shown[pair[0].display..pair[1].display];
                    source
                        .get(pair[0].source..pair[1].source)
                        .is_some_and(|source| {
                            source == shown
                                || (source == "\t" && shown.bytes().all(|byte| byte == b' '))
                        })
                })
            }
    }
    fn retained_bytes(&self) -> usize {
        self.paragraph.retained_bytes()
            + self.boundaries.capacity() * std::mem::size_of::<Boundary>()
    }
    fn line(&self, font: &EditorFont, size: i32, range: Range<usize>) -> Arc<LineLayout> {
        font.0.set_scale(1);
        font.0
            .layout_paragraph_line(
                &self.paragraph,
                self.display_byte(range.start)..self.display_byte(range.end),
                size as f32,
                None,
            )
            .unwrap_or_else(|| {
                // Multi-bidi-paragraph physical lines fall back to layout_line across the full
                // source range.
                assert_eq!(range, 0..self.source_len);
                font.0.layout_line(self.paragraph.text(), size as f32)
            })
    }
    pub fn wrap(
        &self,
        source: &str,
        font: &EditorFont,
        size: i32,
        width: i32,
        indent: usize,
        cell: i32,
    ) -> Vec<Range<usize>> {
        AsciiGrid::of(font, size)
            .and_then(|grid| grid.wrap(source, width, indent, cell))
            .unwrap_or_else(|| self.wrap_shaped(source, font, size, width, indent, cell))
    }
    /// Break a line by shaping every probed row, which is what text needs whose
    /// characters do not all take one cell.
    fn wrap_shaped(
        &self,
        source: &str,
        font: &EditorFont,
        size: i32,
        width: i32,
        indent: usize,
        cell: i32,
    ) -> Vec<Range<usize>> {
        let mut rows = Vec::new();
        for hard in self.paragraph.wrap_ranges(f32::MAX, |_| 0.0) {
            let hard = self.source_byte(hard.start)..self.source_byte(hard.end);
            rows.extend(
                text_layout::wrap_ranges_at(&source[hard.clone()], width.max(1) as f32, |part| {
                    #[cfg(test)]
                    WRAP_PROBES.with(|probes| probes.set(probes.get() + 1));
                    let range = hard.start + part.start..hard.start + part.end;
                    let extra = if range.start == 0 {
                        0.0
                    } else {
                        indent as f32 * cell as f32
                    };
                    self.line(font, size, range).width + extra
                })
                .into_iter()
                .map(|part| hard.start + part.start..hard.start + part.end),
            );
        }
        rows
    }
}

#[cfg(test)]
thread_local! { static WRAP_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
/// How many rows breaking lines has shaped on this thread since last asked.
#[cfg(test)]
pub(crate) fn take_wrap_probes() -> usize {
    WRAP_PROBES.with(|probes| probes.replace(0))
}

/// Every printable ASCII character, then the runs a code face may draw as one sign, so a face
/// that gives such a sign another width is found out.
const GRID_PROBE: &str = concat!(
    " !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~",
    " -> <- => <= >= == != === !== && || :: := ++ -- ** // /* */ <!-- --> |> <| ... .. ?? ?. ## www fi fl ffi 0x"
);

/// The one advance a face gives every printable ASCII character at one size. Lines of nothing but
/// those characters are broken by counting cells, exactly where shaping each row would break them.
#[derive(Clone, Copy, Debug)]
pub struct AsciiGrid {
    cell: f32,
}
impl AsciiGrid {
    /// Nothing for a face that does not keep its ASCII to one advance. The probe is one line the
    /// shared text keeps shaped, so asking again costs a lookup.
    pub fn of(font: &EditorFont, size: i32) -> Option<Self> {
        font.0.set_scale(1);
        let line = font.0.layout_line(GRID_PROBE, size as f32);
        let cell = line.glyphs.first()?.advance;
        (cell.is_finite()
            && cell > 0.0
            && line.glyphs.len() == GRID_PROBE.len()
            && line.glyphs.iter().enumerate().all(|(at, glyph)| {
                glyph.source == (at..at + 1) && glyph.advance.to_bits() == cell.to_bits()
            }))
        .then_some(Self { cell })
    }

    /// How many cells fit in `width` beside `extra`. A shaped row's width is its advances added
    /// up one after the other, so they are added the same way here to round the same way.
    fn fit(self, width: f32, extra: f32) -> usize {
        let (mut cells, mut taken) = (0, 0.0_f32);
        loop {
            taken += self.cell;
            if !taken.is_finite() || taken + extra > width {
                return cells;
            }
            cells += 1;
        }
    }

    /// The rows of one line, or nothing when it holds anything but printable ASCII.
    pub fn wrap(
        self,
        source: &str,
        width: i32,
        indent: usize,
        cell: i32,
    ) -> Option<Vec<Range<usize>>> {
        let bytes = source.as_bytes();
        if !bytes.iter().copied().all(printable_ascii) {
            return None;
        }
        let width = width.max(1) as f32;
        let first = self.fit(width, 0.0);
        if bytes.len() <= first.max(1) {
            return Some(std::iter::once(0..bytes.len()).collect());
        }
        let rest = self.fit(width, indent as f32 * cell as f32);
        let mut rows = Vec::with_capacity(bytes.len() / rest.max(1) + 1);
        let mut start = 0;
        while start < bytes.len() {
            let left = &bytes[start..];
            let fit = if start == 0 { first } else { rest };
            let taken = if fit >= left.len() {
                left.len()
            } else {
                left[..fit]
                    .iter()
                    .rposition(|byte| *byte == b' ')
                    .map_or(fit, |space| space + 1)
                    .max(1)
            };
            rows.push(start..start + taken);
            start += taken;
        }
        Some(rows)
    }
}

/// Max bytes (held + transient) to lay out one line whole, counted from builder code rather than
/// measured: overestimates refuse files early, underestimates risk swapping. Pushed Vecs are
/// counted 2x for growth capacity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutBytes {
    pub paragraph_held: u64,
    pub paragraph_building: u64,
    pub row_held: u64,
    pub row_building: u64,
}

impl LayoutBytes {
    pub fn held(self) -> u64 {
        self.paragraph_held.saturating_add(self.row_held)
    }

    pub fn building(self) -> u64 {
        self.paragraph_building.saturating_add(self.row_building)
    }

    /// The paragraph alone, kept and while it is built: what wrapping a line
    /// lays out.
    pub fn paragraph(self) -> u64 {
        self.paragraph_held.saturating_add(self.paragraph_building)
    }
}

/// Bytes of the paragraph analysis per displayed byte that no type here
/// reaches: a bidi class, a bidi level and a script, one byte each.
const BIDI_CLASS_BYTES: u64 = 1;
const BIDI_LEVEL_BYTES: u64 = 1;
const SCRIPT_BYTES: u64 = 1;
/// What harfrust's buffer holds per character while it shapes: a glyph
/// info and a glyph position of 20 bytes each
/// (harfrust's `src/buffer.rs`).
const SHAPING_BUFFER_BYTES: u64 = 40;
/// One bidi paragraph's record (`unicode_bidi::ParagraphInfo`), pushed: a
/// line of several paragraphs holds up to one per displayed byte.
const BIDI_PARAGRAPH_BYTES: u64 = 2 * 24;
/// What one line's structures take whatever their length: the paragraph,
/// the expanded line and the row themselves, their shared headers and the
/// allocator's smallest blocks.
const LINE_BYTES: u64 = 4096;
/// One shaping run per character, for text that changes script, direction
/// or face at every one: the run and its share of the visual order.
const RUN_BYTES: u64 = 40;

/// Upper bound in bytes to analyse and shape a line whole after [`Expanded::new`] expands tabs.
/// When `paragraphs` is true (e.g. a lone CR), [`Expanded::line`] calls `layout_line` to analyse
/// and shape the whole line a second time.
pub fn layout_bytes(source_len: u64, display_len: u64, paragraphs: bool) -> LayoutBytes {
    use std::mem::size_of;
    let usize_bytes = size_of::<usize>() as u64;
    // Expanded::new: one Boundary per grapheme, pushed, and the grapheme
    // boundaries collected first.
    let source_held = 2 * size_of::<Boundary>() as u64;
    let source_building = 2 * usize_bytes;
    // Paragraph::new keeps shared text, bidi classes/levels, collected grapheme boundaries, and
    // scripts; transient build cost adds pushed expanded text before sharing and bidi analysis's
    // copy of classes.
    let display_held = 1 + BIDI_CLASS_BYTES + BIDI_LEVEL_BYTES + 2 * usize_bytes + SCRIPT_BYTES;
    let display_building = 2 + BIDI_CLASS_BYTES;
    // A whole-line shaped row reserves one glyph, cluster, and two caret stops per char exactly;
    // building adds harfrust's buffer, row copies of bidi classes/levels, reordered levels, glyph
    // starts, and runs.
    let row_held = (size_of::<text_layout::PositionedGlyph>()
        + size_of::<text_layout::Cluster>()
        + 2 * size_of::<text_layout::CaretStop>()) as u64;
    let row_building =
        SHAPING_BUFFER_BYTES + BIDI_CLASS_BYTES + 2 * BIDI_LEVEL_BYTES + usize_bytes + RUN_BYTES;
    let display_held = display_held + if paragraphs { BIDI_PARAGRAPH_BYTES } else { 0 };
    let paragraph_held = source_len
        .saturating_mul(source_held)
        .saturating_add(display_len.saturating_mul(display_held))
        .saturating_add(LINE_BYTES);
    let paragraph_building = source_len
        .saturating_mul(source_building)
        .saturating_add(display_len.saturating_mul(display_building));
    let mut row_building = display_len.saturating_mul(row_building);
    if paragraphs {
        row_building = row_building
            .saturating_add(display_len.saturating_mul(display_held + display_building));
    }
    LayoutBytes {
        paragraph_held,
        paragraph_building,
        row_held: display_len.saturating_mul(row_held),
        row_building,
    }
}

/// While lines are unbroken, a printable-ASCII line longer than this is drawn
/// a window-wide piece at a time ([`document_row`]): no tab, bidi context or
/// combining cluster crosses such a piece. Every other line is laid out whole.
pub const PIECE_LINE_BYTES: usize = 16 * 1024;

fn printable_ascii(byte: u8) -> bool {
    (b' '..=b'~').contains(&byte)
}

pub fn drawn_in_pieces(line: &str) -> bool {
    line.len() > PIECE_LINE_BYTES && line.bytes().all(printable_ascii)
}

/// Layout bytes from one pass counting tabs and checking for multiple bidi paragraphs (ended by CR,
/// U+001C..=U+001E, U+0085, or U+2029).
pub fn line_layout_bytes(line: &str) -> LayoutBytes {
    let mut tabs = 0_u64;
    let mut paragraphs = false;
    let mut previous = [0_u8; 2];
    for &byte in line.as_bytes() {
        match byte {
            b'\t' => tabs += 1,
            b'\r' | 0x1c..=0x1e => paragraphs = true,
            0x85 if previous[1] == 0xc2 => paragraphs = true,
            0xa9 if previous == [0xe2, 0x80] => paragraphs = true,
            _ => {}
        }
        previous = [previous[1], byte];
    }
    let length = line.len() as u64;
    let tab = crate::document::TAB_WIDTH as u64;
    layout_bytes(length, length + tabs * (tab - 1), paragraphs)
}

/// A row whose layout keeps more than this is kept by the cache for as long
/// as it is shown, outside the cache's budget ([`Cache::retain_row`]).
pub const LARGE_ROW_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq)]
struct Key {
    revision: u64,
    line: usize,
    span: Range<usize>,
    viewport: bool,
    size: i32,
    face: u64,
}
#[derive(Default)]
pub struct Cache {
    paragraphs: VecDeque<(u64, usize, Arc<Expanded>, usize)>,
    paragraph_bytes: usize,
    large_paragraph: Option<(u64, usize, Arc<Expanded>)>,
    rows: VecDeque<(Key, RowText, usize)>,
    row_bytes: usize,
    large_rows: VecDeque<(Key, RowText, u64)>,
    frame: u64,
    in_frame: bool,
    candidate: Option<Key>,
    /// The lines the document had when the rows were laid out, which says how far an edit moved
    /// the ones below it.
    lines: usize,
    #[cfg(test)]
    pub builds: usize,
}
impl Cache {
    /// Keep what was laid out of every line an edit left as it was, under the revision and the
    /// place it has now. Each is compared with the text it is kept for, so nothing is drawn from
    /// a line that changed. A kept row is the same row, which is what its glyph index is kept by.
    pub fn carry(&mut self, document: &crate::document::Document) {
        let revision = document.revision();
        let before = std::mem::replace(&mut self.lines, document.line_count());
        let moved = document.line_count() as isize - before as isize;
        // A line above the edit is still where it was, and one below it moved with the rest.
        let places = move |line: usize| {
            [Some(line), line.checked_add_signed(moved)]
                .into_iter()
                .flatten()
                .filter(move |line| *line < document.line_count())
        };
        // The rows of one wrapped line share its paragraph, so it is compared once.
        let mut compared: Vec<(*const Expanded, usize, Option<usize>)> = Vec::new();
        let mut place = |expanded: &Arc<Expanded>, line: usize| {
            let identity = Arc::as_ptr(expanded);
            if let Some((_, _, now)) = compared
                .iter()
                .rev()
                .find(|(known, at, _)| std::ptr::eq(*known, identity) && *at == line)
            {
                return *now;
            }
            let now = places(line).find(|line| expanded.is_of(document.line(*line)));
            compared.push((identity, line, now));
            now
        };
        let mut rekey = |key: &mut Key, row: &mut RowText| {
            let line = if key.viewport {
                // A piece of a long line stands only for that piece. Whether the line is still
                // drawn in pieces is asked where it is drawn, before any piece is looked for.
                let Some(line) = places(key.line).find(|line| {
                    document
                        .line(*line)
                        .get(key.span.clone())
                        .is_some_and(|piece| row.expanded.is_of(piece))
                }) else {
                    return false;
                };
                let start = document.line_start(line);
                if let Some((full, _)) = &mut row.ascii_line {
                    *full = start..document.line_end(line);
                }
                row.origin = start + key.span.start;
                row.source = row.origin..row.origin + key.span.len();
                line
            } else {
                let Some(line) = place(&row.expanded, key.line) else {
                    return false;
                };
                row.origin = document.line_start(line);
                row.source = row.origin + key.span.start..row.origin + key.span.end;
                line
            };
            key.revision = revision;
            key.line = line;
            true
        };
        let mut rows: VecDeque<(Key, RowText, usize)> = VecDeque::with_capacity(self.rows.len());
        for (mut key, mut row, bytes) in self.rows.drain(..) {
            if rekey(&mut key, &mut row) && !rows.iter().any(|(kept, _, _)| *kept == key) {
                rows.push_back((key, row, bytes));
            }
        }
        self.row_bytes = rows.iter().map(|(_, _, bytes)| bytes).sum();
        self.rows = rows;
        self.large_rows.retain_mut(|(key, row, _)| rekey(key, row));
        let mut paragraphs: VecDeque<(u64, usize, Arc<Expanded>, usize)> =
            VecDeque::with_capacity(self.paragraphs.len());
        for (_, line, paragraph, bytes) in self.paragraphs.drain(..) {
            if let Some(line) = place(&paragraph, line) {
                if !paragraphs.iter().any(|(_, kept, _, _)| *kept == line) {
                    paragraphs.push_back((revision, line, paragraph, bytes));
                }
            }
        }
        self.paragraph_bytes = paragraphs.iter().map(|(_, _, _, bytes)| bytes).sum();
        self.paragraphs = paragraphs;
        self.large_paragraph = self
            .large_paragraph
            .take()
            .and_then(|(_, line, paragraph)| {
                place(&paragraph, line).map(|line| (revision, line, paragraph))
            });
        // The caret's row is shaped again wherever the edit left it.
        self.candidate = None;
    }
    pub fn paragraph(
        &mut self,
        revision: u64,
        line: usize,
        source: &str,
        font: &EditorFont,
    ) -> Arc<Expanded> {
        if let Some((r, l, p)) = &self.large_paragraph {
            if (*r, *l) == (revision, line) {
                return p.clone();
            }
        }
        if let Some(at) = self
            .paragraphs
            .iter()
            .position(|(r, l, _, _)| (*r, *l) == (revision, line))
        {
            let entry = self.paragraphs.remove(at).unwrap();
            let p = entry.2.clone();
            self.paragraphs.push_back(entry);
            return p;
        }
        let p = Expanded::new(source, 0, font);
        let bytes = p.retained_bytes();
        if bytes > 4 * 1024 * 1024 {
            self.large_paragraph = Some((revision, line, p.clone()));
        } else {
            while self.paragraphs.len() >= 32 || self.paragraph_bytes + bytes > 4 * 1024 * 1024 {
                if let Some((_, _, _, bytes)) = self.paragraphs.pop_front() {
                    self.paragraph_bytes -= bytes;
                } else {
                    break;
                }
            }
            self.paragraph_bytes += bytes;
            self.paragraphs
                .push_back((revision, line, p.clone(), bytes));
        }
        p
    }
    fn row(
        &mut self,
        key: Key,
        expanded: Arc<Expanded>,
        font: &EditorFont,
        origin: usize,
    ) -> RowText {
        if let Some(row) = self.cached_row(&key) {
            return row;
        }
        let line = expanded.line(font, key.size, key.span.clone());
        let row = RowText {
            line,
            expanded,
            origin,
            source: origin + key.span.start..origin + key.span.end,
            x: 0,
            y: 0,
            end_of_line: false,
            ascii_line: None,
        };
        #[cfg(test)]
        {
            self.builds += 1;
        }
        self.retain_row(key, &row);
        row
    }
    fn retain_row(&mut self, key: Key, row: &RowText) {
        let bytes = row.line.glyphs.len() * std::mem::size_of::<text_layout::PositionedGlyph>()
            + row.line.clusters.len() * std::mem::size_of::<text_layout::Cluster>()
            + row.line.carets.len() * std::mem::size_of::<text_layout::CaretStop>();
        if bytes as u64 > LARGE_ROW_BYTES {
            if !self.in_frame {
                self.candidate = Some(key.clone());
            }
            self.large_rows.push_back((key, row.clone(), self.frame));
        } else {
            while self.rows.len() >= 128 || self.row_bytes + bytes > 2 * 1024 * 1024 || {
                let mut paragraphs = vec![row.expanded.clone()];
                for (_, old, _) in &self.rows {
                    if !paragraphs.iter().any(|p| Arc::ptr_eq(p, &old.expanded)) {
                        paragraphs.push(old.expanded.clone());
                    }
                }
                paragraphs
                    .iter()
                    .map(|p| p.retained_bytes().min(4 * 1024 * 1024))
                    .sum::<usize>()
                    > 4 * 1024 * 1024
            } {
                if let Some((_, _, bytes)) = self.rows.pop_front() {
                    self.row_bytes -= bytes;
                } else {
                    break;
                }
            }
            self.row_bytes += bytes;
            self.rows.push_back((key, row.clone(), bytes));
        }
    }
    fn cached_row(&mut self, key: &Key) -> Option<RowText> {
        if let Some(at) = self.large_rows.iter().position(|(old, _, _)| old == key) {
            let (old, row, _) = self.large_rows.remove(at).unwrap();
            if !self.in_frame {
                self.candidate = Some(old.clone());
            }
            self.large_rows.push_back((old, row.clone(), self.frame));
            return Some(row);
        }
        if let Some(at) = self.rows.iter().position(|(old, _, _)| old == key) {
            let entry = self.rows.remove(at).unwrap();
            let row = entry.1.clone();
            self.rows.push_back(entry);
            return Some(row);
        }
        None
    }
    /// Historical rows stay budgeted; visible oversized rows and the candidate
    /// caret retain complete geometry until the viewport/source replaces them.
    pub fn begin_frame(&mut self, active: bool) {
        self.frame = self.frame.wrapping_add(1);
        self.in_frame = true;
        if !active {
            self.large_rows.clear();
            self.large_paragraph = None;
            self.candidate = None;
        }
    }
    pub fn end_frame(&mut self) {
        self.large_rows
            .retain(|(key, _, seen)| *seen == self.frame || self.candidate.as_ref() == Some(key));
        self.in_frame = false;
    }
    pub fn clear(&mut self) {
        self.paragraphs.clear();
        self.paragraph_bytes = 0;
        self.large_paragraph = None;
        self.rows.clear();
        self.row_bytes = 0;
        self.large_rows.clear();
        self.candidate = None;
    }
}

#[derive(Clone, Debug)]
pub struct RowText {
    pub line: Arc<LineLayout>,
    expanded: Arc<Expanded>,
    origin: usize,
    source: Range<usize>,
    pub x: i32,
    pub y: i32,
    end_of_line: bool,
    // Printable ASCII in the editor's monospace grid needs only a viewport
    // fragment shaped, while navigation still addresses the complete line.
    ascii_line: Option<(Range<usize>, f32)>,
}
impl RowText {
    fn display_byte(&self, byte: usize) -> usize {
        self.expanded.display_byte(
            byte.saturating_sub(self.origin)
                .min(self.expanded.source_len),
        )
    }
    pub fn source_byte(&self, display: usize) -> usize {
        self.origin + self.expanded.source_byte(display)
    }
    pub fn selection_edge(&self, range: Range<usize>, right: bool) -> Option<Caret> {
        if let Some((full, _)) = &self.ascii_line {
            let start = range.start.max(full.start);
            let end = range.end.min(full.end);
            return (start < end).then_some(Caret {
                byte: if right { end } else { start },
                affinity: Affinity::Leading,
            });
        }
        let start = range.start.max(self.source.start);
        let end = range.end.min(self.source.end);
        if start >= end {
            return None;
        }
        let caret = self.line.selection_edge(
            self.display_byte(start)
                ..self
                    .expanded
                    .display_ceil_byte(end.saturating_sub(self.origin)),
            right,
        )?;
        Some(Caret {
            byte: self.source_byte(caret.byte),
            ..caret
        })
    }
    pub fn caret_x(&self, byte: usize, affinity: Affinity) -> i32 {
        if let Some((full, cell)) = &self.ascii_line {
            return self.x.saturating_add(
                ((byte.clamp(full.start, full.end) as f64 - self.source.start as f64)
                    * f64::from(*cell))
                .round() as i32,
            );
        }
        self.x
            + self
                .line
                .caret_x(Caret {
                    byte: self.display_byte(byte),
                    affinity,
                })
                .unwrap_or(0.0)
                .round() as i32
    }
    pub fn hit(&self, x: f64) -> usize {
        self.hit_caret(x).byte
    }
    fn hit_caret(&self, x: f64) -> Caret {
        if let Some((full, cell)) = &self.ascii_line {
            let offset = ((x - f64::from(self.x)) / f64::from(*cell)).round();
            let byte = (self.source.start as f64 + offset).clamp(full.start as f64, full.end as f64)
                as usize;
            return Caret {
                byte,
                affinity: Affinity::Leading,
            };
        }
        let caret = self.line.hit_test((x - f64::from(self.x)) as f32);
        Caret {
            byte: self.source_byte(caret.byte),
            affinity: caret.affinity,
        }
    }
    fn edge(&self, right: bool) -> Caret {
        if let Some((full, _)) = &self.ascii_line {
            return Caret {
                byte: if right { full.end } else { full.start },
                affinity: Affinity::Leading,
            };
        }
        self.hit_caret(
            f64::from(self.x)
                + if right {
                    f64::from(self.line.width)
                } else {
                    0.0
                },
        )
    }
    fn logical_column(&self, byte: usize, affinity: Affinity, advance: i32) -> usize {
        if let Some((full, cell)) = &self.ascii_line {
            return (((byte.clamp(full.start, full.end) - full.start) as f64 * f64::from(*cell))
                / f64::from(advance.max(1))) as usize;
        }
        (self.caret_x(byte, affinity) - self.x).max(0) as usize / advance.max(1) as usize
    }
    pub fn character_at(&self, x: f64) -> Option<usize> {
        let relative = (x - self.x as f64) as f32;
        self.line
            .clusters
            .iter()
            .find(|c| relative >= c.x && relative < c.x + c.width)
            .map(|c| self.source_byte(c.source.start))
    }
    pub fn move_caret(&self, byte: usize, affinity: Affinity, right: bool) -> Caret {
        if let Some((full, _)) = &self.ascii_line {
            return Caret {
                byte: if right {
                    byte.saturating_add(1).min(full.end)
                } else {
                    byte.saturating_sub(1).max(full.start)
                },
                affinity,
            };
        }
        let original = Caret {
            byte: self.display_byte(byte),
            affinity,
        };
        let mut current = original;
        for _ in 0..=self.line.carets.len() {
            let next = self.line.visual_move(current, right);
            if next == current {
                break;
            }
            current = next;
            if self
                .expanded
                .boundaries
                .binary_search_by_key(&current.byte, |boundary| boundary.display)
                .is_ok()
            {
                return Caret {
                    byte: self.source_byte(current.byte),
                    affinity: current.affinity,
                };
            }
        }
        Caret { byte, affinity }
    }
    pub fn rectangles(&self, range: Range<usize>, height: i32) -> Vec<Rect> {
        let from = range.start.max(self.source.start);
        let to = range.end.min(self.source.end);
        let mut rects = if from < to {
            self.line
                .selection_rectangles(
                    self.display_byte(from)
                        ..self
                            .expanded
                            .display_ceil_byte(to.saturating_sub(self.origin)),
                )
                .iter()
                .map(|r| {
                    Rect::new(
                        self.x + r.x.floor() as i32,
                        self.y,
                        r.width.ceil() as i32,
                        height,
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        if self.end_of_line && range.start <= self.source.end && range.end > self.source.end {
            rects.push(Rect::new(
                self.x + self.line.width.round() as i32,
                self.y,
                (height / 2).max(1),
                height,
            ));
        }
        rects
    }
}
/// Retain rows of an affected transient source region using the same native
/// paragraph analysis and tab map as committed document rows.
pub fn snapshot_rows(
    source: &str,
    cache: &std::cell::RefCell<Cache>,
    layout: &Layout,
    wrapping: bool,
) -> Vec<RowText> {
    let mut rows = Vec::new();
    let mut origin = 0;
    layout.editor_font.0.set_scale(1);
    let face = layout.editor_font.0.layout_key();
    let mut cache = cache.borrow_mut();
    cache.begin_frame(true);
    for (index, line) in source.split('\n').enumerate() {
        let expanded = cache.paragraph(0, index, line, &layout.editor_font);
        let indent = crate::wrap::hanging_indent(line, layout.visible_columns().max(1));
        let ranges = if wrapping {
            expanded.wrap(
                line,
                &layout.editor_font,
                layout.editor_size,
                layout.text.width,
                indent,
                layout.advance,
            )
        } else {
            std::iter::once(0..line.len()).collect()
        };
        for range in ranges {
            let key = Key {
                revision: 0,
                line: index,
                span: range.clone(),
                viewport: false,
                size: layout.editor_size,
                face,
            };
            let mut row = cache.row(key, expanded.clone(), &layout.editor_font, origin);
            row.x = if range.start == 0 {
                0
            } else {
                indent as i32 * layout.advance
            };
            row.end_of_line = range.end == line.len();
            rows.push(row);
        }
        origin += line.len() + 1;
    }
    cache.end_frame();
    rows
}
impl RowText {
    pub fn source_start(&self) -> usize {
        self.source.start
    }
    pub fn source_end(&self) -> usize {
        self.source.end
    }
    pub fn line_origin(&self) -> usize {
        self.origin
    }
}

pub fn row_text(app: &App, layout: &Layout, index: usize) -> Option<RowText> {
    let tab = app.active_tab()?;
    document_row(
        &tab.document,
        &tab.editor_cache,
        layout,
        index,
        tab.row(index),
        tab.row_bytes(tab.row(index)),
        app.scroll_row.offset(),
        app.scroll_column.offset(),
    )
}
#[allow(clippy::too_many_arguments)]
pub fn document_row(
    document: &crate::document::Document,
    cache: &std::cell::RefCell<Cache>,
    layout: &Layout,
    index: usize,
    row: crate::wrap::Row,
    span: Range<usize>,
    scroll_row: usize,
    scroll_column: usize,
) -> Option<RowText> {
    if row.filler {
        return None;
    }
    layout.editor_font.0.set_scale(1);
    let source = document.line(row.line);
    // No tabs, bidi context or combining clusters cross a printable ASCII
    // fragment. Keep those richer lines on the full shared paragraph path.
    if span == (0..source.len()) && drawn_in_pieces(source) {
        let cell = layout
            .editor_font
            .0
            .layout_line("0", layout.editor_size as f32)
            .width
            .max(1.0);
        let visible_start =
            (scroll_column as f64 * f64::from(layout.advance) / f64::from(cell)) as usize;
        let start = visible_start.saturating_sub(32).min(source.len());
        let end = (visible_start + (layout.text.width.max(1) as f32 / cell).ceil() as usize + 33)
            .min(source.len())
            .max(start);
        let key = Key {
            revision: document.revision(),
            line: row.line,
            span: start..end,
            viewport: true,
            size: layout.editor_size,
            face: layout.editor_font.0.layout_key(),
        };
        let mut cache = cache.borrow_mut();
        let mut text = cache.cached_row(&key).unwrap_or_else(|| {
            let expanded = Expanded::new(&source[start..end], start, &layout.editor_font);
            let line = expanded.line(&layout.editor_font, layout.editor_size, 0..end - start);
            let origin = document.line_start(row.line) + start;
            let result = RowText {
                line,
                expanded,
                origin,
                source: origin..origin + end - start,
                x: 0,
                y: 0,
                end_of_line: end == source.len(),
                ascii_line: Some((
                    document.line_start(row.line)..document.line_end(row.line),
                    cell,
                )),
            };
            cache.retain_row(key.clone(), &result);
            result
        });
        text.x = layout
            .text
            .x
            .saturating_add((start as f64 * f64::from(cell)).round() as i32)
            .saturating_sub((scroll_column as i32).saturating_mul(layout.advance));
        text.y = layout.text.y + (index as i32 - scroll_row as i32) * layout.line_height;
        text.end_of_line = end == source.len();
        return Some(text);
    }
    let key = Key {
        revision: document.revision(),
        line: row.line,
        span: span.clone(),
        viewport: false,
        size: layout.editor_size,
        face: layout.editor_font.0.layout_key(),
    };
    let mut cache = cache.borrow_mut();
    let mut text = cache.cached_row(&key).unwrap_or_else(|| {
        let expanded = cache.paragraph(
            document.revision(),
            row.line,
            document.line(row.line),
            &layout.editor_font,
        );
        cache.row(
            key,
            expanded,
            &layout.editor_font,
            document.line_start(row.line),
        )
    });
    text.x =
        layout.text.x + row.indent as i32 * layout.advance - scroll_column as i32 * layout.advance;
    text.y = layout.text.y + (index as i32 - scroll_row as i32) * layout.line_height;
    text.end_of_line = span.end == document.line(row.line).len();
    Some(text)
}
pub(crate) fn editor_affinity(app: &App, byte: usize) -> Affinity {
    app.editor_affinities
        .iter()
        .find(|(at, _)| *at == byte)
        .map_or(Affinity::Leading, |(_, affinity)| *affinity)
}

pub fn caret_point(app: &App, layout: &Layout, byte: usize) -> (i32, i32) {
    let Some(tab) = app.active_tab() else {
        return (layout.text.x, layout.text.y);
    };
    let affinity = editor_affinity(app, byte);
    let index = caret_row(tab, Caret { byte, affinity });
    row_text(app, layout, index).map_or((layout.text.x, layout.text.y), |row| {
        (row.caret_x(byte, affinity), row.y)
    })
}

fn ends_hard_row(source: &str, byte: usize) -> bool {
    source[..byte]
        .char_indices()
        .next_back()
        .is_some_and(|(at, _)| {
            text_layout::hard_line_ranges(&source[at..byte])
                .next()
                .is_some_and(|range| range.is_empty())
        })
}
fn caret_row(tab: &crate::app::Tab, caret: Caret) -> usize {
    let index = tab.row_of(caret.byte);
    if caret.affinity == Affinity::Trailing
        && index > 0
        && !ends_hard_row(tab.document.text(), caret.byte)
    {
        let previous = tab.row(index - 1);
        if !previous.filler
            && tab.document.line_start(previous.line) + tab.row_bytes(previous).end == caret.byte
        {
            return index - 1;
        }
    }
    index
}

/// Which text of the window the arrow keys move through.
#[derive(Clone, Copy)]
enum Side {
    /// The tab's own text, which is the right side of a comparison.
    Draft,
    /// The left side of a comparison.
    Reference,
}

impl Side {
    fn row_of(self, tab: &crate::app::Tab, byte: usize) -> usize {
        match (self, &tab.comparison) {
            (Self::Reference, Some(comparison)) => {
                let line = comparison.left.position_of(byte).line;
                comparison
                    .rows()
                    .iter()
                    .position(|row| row.left == Some(line))
                    .unwrap_or(0)
            }
            _ => tab.row_of(byte),
        }
    }

    /// The nearest row from `from` on, down or up, that shows a line of this side. A comparison
    /// leaves rows empty beside lines only the other side has, and a caret never stands there.
    fn text_row(self, tab: &crate::app::Tab, from: usize, down: bool) -> Option<usize> {
        let Some(comparison) = &tab.comparison else {
            return (from < tab.row_count()).then_some(from);
        };
        let rows = comparison.rows();
        let shows = |index: &usize| {
            let row = &rows[*index];
            match self {
                Self::Draft => row.right.is_some(),
                Self::Reference => row.left.is_some(),
            }
        };
        if down {
            (from..rows.len()).find(shows)
        } else {
            (0..rows.len().min(from + 1)).rev().find(shows)
        }
    }
}

impl App {
    /// Reveal the actual shaped primary caret after an edit or key action.
    /// Ordinary scrolling never invokes this, so reading away from it stays put.
    pub fn reveal_shaped(&mut self, layout: &Layout) {
        if self.shows_stepped_change() {
            return;
        }
        if self.reference_has_focus() {
            self.reveal_reference_shaped(layout);
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.rendering() {
            return;
        }
        let caret = tab.document.caret();
        let affinity = editor_affinity(self, caret);
        let index = caret_row(
            tab,
            Caret {
                byte: caret,
                affinity,
            },
        );
        let Some(row) = row_text(self, layout, index) else {
            return;
        };
        let column = row.logical_column(caret, affinity, layout.advance) + tab.row(index).indent;
        let whole_width = row
            .ascii_line
            .as_ref()
            .map_or(row.line.width, |(full, cell)| full.len() as f32 * cell);
        let width = (whole_width.ceil() as usize).div_ceil(layout.advance.max(1) as usize);
        if !self.wrapping() {
            if let Some(tab) = self.active_tab_mut() {
                tab.longest = tab.longest.max(width);
            }
        }
        self.scroll_row.reveal(index, 1, self.rows_extent());
        self.scroll_column.reveal(column, 1, self.columns_extent());
    }

    pub fn visual_key(
        &mut self,
        layout: &Layout,
        key: &seeddesk_app_window::shell::Key<'_>,
    ) -> bool {
        let press = key.press();
        use seeddesk_app_widgets::keys::Key;
        let Some(
            named @ (Key::Left | Key::Right | Key::Up | Key::Down | Key::PageUp | Key::PageDown),
        ) = press.named
        else {
            return false;
        };
        if press.modifiers.control
            || press.modifiers.alt
            || press.modifiers.logo
            || !self.text_has_keys()
        {
            return false;
        }
        // Moving through a text needs no leave to change it, so viewers, captured text and the
        // reference side of a comparison move as the draft does.
        let Some(tab) = self
            .active_tab()
            .filter(|tab| !tab.rendering() && !self.local_note_deletion_blocks(&tab.record.id))
        else {
            return false;
        };
        let reference = tab
            .comparison
            .as_ref()
            .filter(|_| self.reference_has_focus())
            .map(|comparison| &comparison.left);
        let side = if reference.is_some() {
            Side::Reference
        } else {
            Side::Draft
        };
        let document = reference.unwrap_or(&tab.document);
        let row_text = |index| match side {
            Side::Draft => row_text(self, layout, index),
            Side::Reference => crate::view::reference_row(self, layout, index),
        };
        let mut cursors = document.cursors();

        let right = named == Key::Right;
        let horizontal = matches!(named, Key::Left | Key::Right);
        let mut affinities = Vec::new();
        let mut goals = Vec::new();
        for cursor in &mut cursors {
            let affinity = editor_affinity(self, cursor.caret);
            if horizontal && !press.modifiers.shift && cursor.caret != cursor.anchor {
                let range = cursor.range();
                let first = side.row_of(tab, range.start);
                let last = side.row_of(
                    tab,
                    if ends_hard_row(document.text(), range.end) {
                        range.end
                    } else {
                        range.end - 1
                    },
                );
                let Some(row) = row_text(if right { last } else { first }) else {
                    return false;
                };
                let moved = row.selection_edge(range.clone(), right).unwrap_or(Caret {
                    byte: if right { range.end } else { range.start },
                    affinity: Affinity::Leading,
                });
                cursor.caret = moved.byte;
                cursor.anchor = moved.byte;
                affinities.push((moved.byte, moved.affinity));
                continue;
            }
            let row = match side {
                Side::Draft => caret_row(
                    tab,
                    Caret {
                        byte: cursor.caret,
                        affinity,
                    },
                ),
                Side::Reference => side.row_of(tab, cursor.caret),
            };
            let Some(text) = row_text(row) else {
                return false;
            };
            let forward = matches!(named, Key::Right | Key::Down | Key::PageDown);
            let neighbor = if forward {
                side.text_row(tab, row + 1, true)
            } else {
                row.checked_sub(1)
                    .and_then(|above| side.text_row(tab, above, false))
            };
            let boundary = match named {
                Key::Up if neighbor.is_none() => Some(0),
                Key::Down if neighbor.is_none() => Some(document.text().len()),
                _ => None,
            };
            let moved = if horizontal {
                let moved = text.move_caret(cursor.caret, affinity, right);
                if moved.byte == cursor.caret && moved.affinity == affinity {
                    neighbor
                        .and_then(&row_text)
                        .map_or(moved, |neighbor| neighbor.edge(!right))
                } else {
                    moved
                }
            } else if let Some(byte) = boundary {
                // Beyond the outermost row, reach the source endpoint. Leave
                // its column goal behind so reversing direction starts here.
                Caret {
                    byte,
                    affinity: Affinity::Leading,
                }
            } else {
                let goal = self
                    .editor_goals
                    .iter()
                    .find(|(at, _)| *at == cursor.caret)
                    .map_or(
                        text.caret_x(cursor.caret, affinity) - layout.text.x
                            + self.scroll_column.offset() as i32 * layout.advance,
                        |(_, x)| *x,
                    );
                let next = if matches!(named, Key::PageUp | Key::PageDown) {
                    let step = layout.visible_rows().saturating_sub(1).max(1);
                    let next = if forward {
                        row.saturating_add(step)
                            .min(tab.row_count().saturating_sub(1))
                    } else {
                        row.saturating_sub(step)
                    };
                    side.text_row(tab, next, forward)
                        .or_else(|| side.text_row(tab, next, !forward))
                } else {
                    neighbor
                };
                let target = next.and_then(&row_text).unwrap_or_else(|| text.clone());
                let caret = target.hit_caret(f64::from(
                    layout.text.x + goal - self.scroll_column.offset() as i32 * layout.advance,
                ));
                goals.push((caret.byte, goal));
                caret
            };
            cursor.caret = moved.byte;
            if !press.modifiers.shift {
                cursor.anchor = moved.byte;
            }
            affinities.push((moved.byte, moved.affinity));
        }

        let tab = self.active_tab_mut().unwrap();
        match (side, tab.comparison.as_mut()) {
            (Side::Reference, Some(comparison)) => comparison.left.set_cursors(cursors),
            _ => tab.document.set_cursors(cursors),
        }
        self.editor_affinities = affinities;
        self.editor_goals = goals;
        self.ensure_caret_visible();
        self.redraw = true;
        true
    }
}

#[cfg(test)]
mod large_ascii_tests {
    use super::*;
    #[test]
    fn viewport_fragments_keep_full_line_navigation_and_source_offsets() {
        let (mut app, _scratch) = App::scratch("ascii-viewport");
        let original = format!("[{}]", "{\"value\":123},".repeat(8000));
        app.active_tab_mut()
            .unwrap()
            .document
            .replace_all(&original, crate::document::LineEnding::Lf);
        app.wrap = false;
        let mut fonts = crate::font::Fonts::load().unwrap();
        let layout = crate::view::layout(&mut app, &mut fonts);
        let document = &app.active_tab().unwrap().document;
        for scroll in [0, 3000, original.len() - 100] {
            let row = document_row(
                document,
                &app.active_tab().unwrap().editor_cache,
                &layout,
                0,
                crate::wrap::Row::default(),
                0..original.len(),
                0,
                scroll,
            )
            .unwrap();
            assert!(
                row.expanded.source_len < 2048,
                "retain a viewport, not the whole line"
            );
            let byte = scroll + 2;
            let x = row.caret_x(byte, Affinity::Leading);
            assert_eq!(row.hit(f64::from(x)), byte);
            assert_eq!(
                row.move_caret(original.len() - 1, Affinity::Leading, true)
                    .byte,
                original.len()
            );
            assert_eq!(row.move_caret(0, Affinity::Leading, false).byte, 0);
            assert_eq!(row.edge(true).byte, original.len());
            assert_eq!(
                row.selection_edge(3..original.len(), true).unwrap().byte,
                original.len()
            );
            assert!(!row
                .rectangles(0..original.len(), layout.line_height)
                .is_empty());
            assert!(
                row.caret_x(original.len(), Affinity::Leading) > row.caret_x(0, Affinity::Leading)
            );
        }
    }
    #[test]
    fn long_unicode_lines_keep_the_complete_paragraph_context() {
        let (mut app, _scratch) = App::scratch("unicode-full-paragraph");
        let text = format!("{}אבג", "plain ".repeat(3000));
        app.active_tab_mut()
            .unwrap()
            .document
            .replace_all(&text, crate::document::LineEnding::Lf);
        app.wrap = false;
        let mut fonts = crate::font::Fonts::load().unwrap();
        let layout = crate::view::layout(&mut app, &mut fonts);
        let row = row_text(&app, &layout, 0).unwrap();
        assert!(row.ascii_line.is_none());
        assert_eq!(row.expanded.source_len, text.len());
    }
}

#[cfg(test)]
mod estimate_tests {
    use super::*;

    #[test]
    fn a_line_keeps_at_most_the_held_part_of_its_estimate() {
        let fonts = crate::font::Fonts::load().unwrap();
        let font = fonts.editor_font();
        let fill = |unit: &str| unit.repeat(4096 / unit.len());
        for line in [
            fill("\0"),
            fill("\t"),
            fill("é"),
            fill("中"),
            fill("\u{200b}"),
            fill("aא"),
            fill("a\r"),
        ] {
            let expanded = Expanded::new(&line, 0, &font);
            let row = expanded.line(&font, 15, 0..line.len());
            let kept = expanded.retained_bytes()
                + row.glyphs.capacity() * std::mem::size_of::<text_layout::PositionedGlyph>()
                + row.clusters.capacity() * std::mem::size_of::<text_layout::Cluster>()
                + row.carets.capacity() * std::mem::size_of::<text_layout::CaretStop>();
            let estimate = line_layout_bytes(&line).held();
            assert!(
                kept as u64 <= estimate,
                "{:?}: keeps {kept}, estimated {estimate}",
                &line[..line.char_indices().nth(2).map_or(line.len(), |(at, _)| at)]
            );
        }
    }
}

#[cfg(test)]
mod ascii_wrap_tests {
    use super::*;
    use crate::test_support::AppearanceGuard;
    use seeddesk_ui::appearance::{theme, MonospaceFont};

    /// Every face Notepad sets a document in, at sizes whose advances are no whole number of
    /// pixels: counting cells breaks a line exactly where shaping every row of it does.
    #[test]
    fn printable_ascii_is_broken_where_shaping_would_break_it() {
        let lines = [
            String::new(),
            " ".to_owned(),
            "x".to_owned(),
            " ".repeat(300),
            "word".to_owned(),
            "    an indented line of ordinary prose, long enough to take several rows. ".repeat(4),
            "averyveryverylongwordthatneverendsandfitsnowhereatall".repeat(5),
            "{\"name\":\"sample\",\"value\":123,\"nested\":{\"a\":[1,2,3]}},".repeat(6),
            "let x = a -> b => c != d <= e >= f && g || h :: i /* j */ // k ffi fl www ".repeat(4),
            "   trailing spaces      and    runs    of     them        ".repeat(5),
            (b' '..=b'~').map(char::from).collect::<String>().repeat(3),
        ];
        let guard = AppearanceGuard::new();
        let mut grids = 0;
        for shipped in theme::SHIPPED {
            for face in MonospaceFont::ALL {
                guard.adopt_with(|next| {
                    next.theme = None;
                    next.preferences.theme = theme::ThemeName::new(shipped.name).unwrap();
                    next.preferences.monospace_font = face;
                });
                let fonts = crate::font::Fonts::load().unwrap();
                let font = fonts.editor_font();
                for size in [11, 15, 23, 30] {
                    let Some(grid) = AsciiGrid::of(&font, size) else {
                        continue;
                    };
                    grids += 1;
                    let cell = font.0.layout_line("0", size as f32).width.round() as i32;
                    for line in &lines {
                        let expanded = Expanded::new(line, 0, &font);
                        for (width, indent) in [
                            (1, 0),
                            (cell, 0),
                            (cell * 7 + 3, 3),
                            (cell * 40, 4),
                            (cell * 41 - 1, 0),
                        ] {
                            assert_eq!(
                                grid.wrap(line, width, indent, cell).unwrap(),
                                expanded.wrap_shaped(line, &font, size, width, indent, cell),
                                "{} {face:?} {size} px, {width} wide, {indent} in: {line:?}",
                                shipped.name
                            );
                        }
                    }
                }
            }
        }
        assert!(grids >= 8, "the faces Notepad ships keep ASCII to one cell");
    }

    #[test]
    fn ascii_lines_are_broken_without_shaping_a_row_and_others_are_not() {
        let fonts = crate::font::Fonts::load().unwrap();
        let font = fonts.editor_font();
        let grid = AsciiGrid::of(&font, 15).unwrap();
        for other in ["tab\there", "é", "line\rend", "\u{7f}", "x\u{301}"] {
            assert!(grid.wrap(other, 100, 0, 9).is_none(), "{other:?}");
        }
        take_wrap_probes();
        let ascii = "ordinary words ".repeat(30);
        Expanded::new(&ascii, 0, &font).wrap(&ascii, &font, 15, 200, 0, 9);
        assert_eq!(take_wrap_probes(), 0);
        let other = "ordinary wörds ".repeat(30);
        Expanded::new(&other, 0, &font).wrap(&other, &font, 15, 200, 0, 9);
        assert!(take_wrap_probes() > 0);
    }
}

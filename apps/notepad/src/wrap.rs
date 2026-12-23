//! Line wrapping is a view-only index rebuilt only when text or width changes; file contents keep
//! original line breaks.
//! Continuation rows draw a hanging indent (narrowing their measured width) without inserting
//! spaces into text or clipboard copies.

use std::collections::HashMap;
use std::sync::Arc;

use crate::document::{advance_column, display_width, Document};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Row {
    pub line: usize,
    /// The display column this row starts at, which is always 0 while lines
    /// are drawn whole.
    pub start: usize,
    pub start_byte: usize,
    /// One past the display column this row ends at.
    pub end: usize,
    /// Display width of leading whitespace to indent continuation rows during drawing (0 on the
    /// first row).
    /// Only affects rendering: no extra whitespace is stored in the text.
    pub indent: usize,
    /// True for diff-comparison filler rows with no own line; still names the nearest line for
    /// click targeting, though nothing of that line is drawn.
    pub filler: bool,
}

#[derive(Clone, Copy, Debug)]
struct Aligned {
    line: usize,
    filler: bool,
    /// Whether a filler row stands after the line it names rather than
    /// before it, which decides which end of that line a click on it finds.
    after: bool,
}

/// The text size, the width in pixels, the face and the width in columns lines were broken at.
type LinesKey = (i32, i32, u64, usize);

struct ShapedLine {
    rows: Vec<Row>,
    /// The last pass that found this line in the document.
    seen: u64,
}

/// How many rows each line takes at a width the rows are not kept at: whether a short document
/// overflows the window is asked of the text's whole width, while the text is drawn beside the
/// scrollbar that answer brings out. Only a document with fewer lines than the window has rows is
/// ever counted, and the lines are shared with the ones kept for drawing.
struct Counted {
    key: LinesKey,
    revision: u64,
    rows: usize,
    lines: HashMap<Arc<str>, (usize, u64)>,
}

/// What breaking lines takes: where the text is drawn, and what it is drawn with.
#[derive(Clone, Debug)]
pub struct Fit {
    pub columns: usize,
    pub pixels: i32,
    pub size: i32,
    pub font: crate::editor::EditorFont,
}

impl Fit {
    fn key(&self) -> LinesKey {
        self.font.0.set_scale(1);
        (
            self.size,
            self.pixels,
            self.font.0.layout_key(),
            self.columns.max(1),
        )
    }
}

/// Breaks single lines for one pass over a document.
struct Breaker<'a> {
    fit: &'a Fit,
    document: &'a Document,
    cache: &'a std::cell::RefCell<crate::editor::Cache>,
    grid: Option<crate::editor::AsciiGrid>,
    cell: i32,
}

impl<'a> Breaker<'a> {
    fn new(
        fit: &'a Fit,
        document: &'a Document,
        cache: &'a std::cell::RefCell<crate::editor::Cache>,
    ) -> Self {
        fit.font.0.set_scale(1);
        Self {
            fit,
            document,
            cache,
            grid: crate::editor::AsciiGrid::of(&fit.font, fit.size),
            cell: fit
                .font
                .0
                .layout_line("0", fit.size as f32)
                .width
                .round()
                .max(1.0) as i32,
        }
    }

    fn rows(&self, index: usize) -> Vec<Row> {
        let source = self.document.line(index);
        let Fit {
            columns,
            pixels,
            size,
            font,
        } = self.fit;
        let indent = hanging_indent(source, (*columns).max(1));
        let row = |span: std::ops::Range<usize>, start, end| Row {
            line: 0,
            start,
            start_byte: span.start,
            end,
            indent: if span.start == 0 { 0 } else { indent },
            filler: false,
        };
        // A printable ASCII line has one column to a byte, so it needs no
        // paragraph analysis at all.
        if let Some(spans) = self
            .grid
            .and_then(|grid| grid.wrap(source, *pixels, indent, self.cell))
        {
            return spans
                .into_iter()
                .map(|span| row(span.clone(), span.start, span.end))
                .collect();
        }
        let paragraph =
            self.cache
                .borrow_mut()
                .paragraph(self.document.revision(), index, source, font);
        paragraph
            .wrap(source, font, *size, *pixels, indent, self.cell)
            .into_iter()
            .map(|span| {
                row(
                    span.clone(),
                    paragraph.column(span.start),
                    paragraph.column(span.end),
                )
            })
            .collect()
    }
}

pub struct Rows {
    /// The width, in display columns, the lines were broken at. Nothing while
    /// they are drawn whole.
    width: Option<usize>,
    shaped: Option<(u64, i32, i32, u64)>,
    /// What the document held when this was measured, so nothing is measured
    /// twice for the same text at the same width.
    measured: Option<(u64, Option<usize>)>,
    /// Every row, while the lines are broken. Empty otherwise, because a whole
    /// line is its own row and needs nothing remembered about it.
    broken: Vec<Row>,
    // Retain only row breaks and source text, not every shaped paragraph.
    // Unchanged lines (including repeated lines) need no shaping after an edit.
    shaped_lines: HashMap<Arc<str>, ShapedLine>,
    shaped_lines_key: Option<LinesKey>,
    /// Which pass over the document is under way, to tell the lines it still
    /// holds from those an edit took away.
    pass: u64,
    counted: Option<Counted>,
    #[cfg(test)]
    pub(crate) shaped_line_builds: usize,
    aligned: Vec<Aligned>,
    line_rows: Vec<usize>,
}

impl Rows {
    pub fn new() -> Self {
        Self {
            width: None,
            shaped: None,
            measured: None,
            broken: Vec::new(),
            shaped_lines: HashMap::new(),
            shaped_lines_key: None,
            pass: 0,
            counted: None,
            #[cfg(test)]
            shaped_line_builds: 0,
            aligned: Vec::new(),
            line_rows: Vec::new(),
        }
    }

    pub fn measure(&mut self, document: &Document, width: Option<usize>) {
        if self.shaped.is_some()
            && self.width == width
            && self
                .measured
                .is_some_and(|(revision, _)| revision == document.revision())
            && !self.aligning()
        {
            return;
        }
        self.shaped = None;
        if self.measured == Some((document.revision(), width)) && !self.aligning() {
            return;
        }
        self.aligned = Vec::new();
        self.line_rows = Vec::new();
        self.measured = Some((document.revision(), width));
        self.width = width;
        self.broken.clear();
        let Some(width) = width.filter(|width| *width > 0) else {
            self.width = None;
            self.forget_lines();
            self.broken.shrink_to_fit();
            return;
        };
        let reuse = self
            .shaped_lines_key
            .is_some_and(|(_, _, _, columns)| columns == width);
        for index in 0..document.line_count() {
            if let Some(kept) = reuse
                .then(|| self.shaped_lines.get(document.line(index)))
                .flatten()
            {
                self.broken.extend(kept.rows.iter().map(|row| Row {
                    line: index,
                    ..*row
                }));
            } else {
                break_line(document.line(index), index, width, &mut self.broken);
            }
        }
    }

    /// Fit source graphemes to the shared face's actual advances, retaining
    /// tab stops and source-byte ranges. Paragraph analysis is retained while
    /// each row is measured with its full direction and isolate context.
    pub fn measure_shaped(
        &mut self,
        document: &Document,
        fit: &Fit,
        cache: &std::cell::RefCell<crate::editor::Cache>,
    ) {
        let lines_key = fit.key();
        let (size, pixels, face, columns) = lines_key;
        let key = (document.revision(), size, pixels, face);
        if self.shaped == Some(key) && self.width == Some(columns) && !self.aligning() {
            return;
        }
        if self.shaped_lines_key != Some(lines_key) {
            self.shaped_lines.clear();
            self.shaped_lines_key = Some(lines_key);
        }
        self.aligned.clear();
        self.line_rows.clear();
        self.broken.clear();
        self.shaped = Some(key);
        self.width = Some(columns);
        self.measured = Some((document.revision(), self.width));
        self.pass = self.pass.wrapping_add(1);
        let breaker = Breaker::new(fit, document, cache);
        let mut held = 0;
        for index in 0..document.line_count() {
            let source = document.line(index);
            let place = |row: &Row| Row {
                line: index,
                ..*row
            };
            if let Some(kept) = self.shaped_lines.get_mut(source) {
                held += usize::from(kept.seen != self.pass);
                kept.seen = self.pass;
                self.broken.extend(kept.rows.iter().map(place));
                continue;
            }
            #[cfg(test)]
            {
                self.shaped_line_builds += 1;
            }
            let rows = breaker.rows(index);
            self.broken.extend(rows.iter().map(place));
            let line = self
                .counted
                .as_ref()
                .and_then(|counted| counted.lines.get_key_value(source))
                .map_or_else(|| Arc::from(source), |(line, _)| line.clone());
            self.shaped_lines.insert(
                line,
                ShapedLine {
                    rows,
                    seen: self.pass,
                },
            );
            held += 1;
        }
        if held < self.shaped_lines.len() {
            let pass = self.pass;
            self.shaped_lines.retain(|_, kept| kept.seen == pass);
        }
        if self.shaped_lines.capacity() / 4 > held {
            self.shaped_lines.shrink_to_fit();
        }
    }

    /// How many rows the document takes at `fit`, leaving the rows kept for drawing at whatever
    /// width they are kept at.
    ///
    /// Rows already kept at `fit` are measured as they are. Once they turn out to be more than
    /// `fits`, the text will be drawn narrower, so what they counted stays known here: neither
    /// width is then broken again until a line changes, and then only that line is.
    pub fn count_shaped(
        &mut self,
        document: &Document,
        fit: &Fit,
        fits: usize,
        cache: &std::cell::RefCell<crate::editor::Cache>,
    ) -> usize {
        let key = fit.key();
        let revision = document.revision();
        if let Some(counted) = self
            .counted
            .as_ref()
            .filter(|counted| counted.key == key && counted.revision == revision)
        {
            return counted.rows;
        }
        if self.shaped_lines_key.is_none_or(|kept| kept == key) {
            self.measure_shaped(document, fit, cache);
            let rows = self.count(document);
            self.counted = (rows > fits).then(|| Counted {
                key,
                revision,
                rows,
                lines: self
                    .shaped_lines
                    .iter()
                    .map(|(line, kept)| (line.clone(), (kept.rows.len(), kept.seen)))
                    .collect(),
            });
            return rows;
        }
        self.pass = self.pass.wrapping_add(1);
        let mut lines = self
            .counted
            .take()
            .filter(|counted| counted.key == key)
            .map(|counted| counted.lines)
            .unwrap_or_default();
        let breaker = Breaker::new(fit, document, cache);
        let mut rows = 0;
        for index in 0..document.line_count() {
            let source = document.line(index);
            if let Some((count, seen)) = lines.get_mut(source) {
                *seen = self.pass;
                rows += *count;
                continue;
            }
            #[cfg(test)]
            {
                self.shaped_line_builds += 1;
            }
            let count = breaker.rows(index).len();
            let line = self
                .shaped_lines
                .get_key_value(source)
                .map_or_else(|| Arc::from(source), |(line, _)| line.clone());
            lines.insert(line, (count, self.pass));
            rows += count;
        }
        lines.retain(|_, (_, seen)| *seen == self.pass);
        // A count that fits is drawn at this very width next, whose own rows then answer.
        self.counted = (rows > fits).then_some(Counted {
            key,
            revision,
            rows,
            lines,
        });
        rows
    }

    /// Give back the row counts of a document whose lines alone fill the window.
    pub fn forget_counts(&mut self) {
        self.counted = None;
    }

    fn forget_lines(&mut self) {
        self.shaped_lines = HashMap::new();
        self.shaped_lines_key = None;
        self.counted = None;
    }

    /// What this index keeps of what [`index_bytes`] counts: `broken` and the
    /// per-line cache, each at its capacity.
    #[cfg(test)]
    pub fn kept_bytes(&self) -> u64 {
        let row = std::mem::size_of::<Row>();
        let cached: usize = self
            .shaped_lines
            .iter()
            .map(|(line, kept)| line.len() + kept.rows.capacity() * row)
            .sum();
        // The lines counted are the same ones, held once.
        let counted = self.counted.as_ref().map_or(0, |counted| {
            counted.lines.capacity() * std::mem::size_of::<(Arc<str>, (usize, u64))>()
        });
        (self.broken.capacity() * row
            + cached
            + counted
            + self.shaped_lines.capacity() * std::mem::size_of::<(Arc<str>, ShapedLine)>())
            as u64
    }

    /// `lines[r]` maps row `r` to its document line, or `None` for a filler row beside the other
    /// text.
    /// Lines are drawn whole because both comparison sides scroll together.
    pub fn align(&mut self, document: &Document, lines: &[Option<usize>]) {
        self.measured = None;
        self.shaped = None;
        self.width = None;
        self.broken = Vec::new();
        self.forget_lines();
        self.aligned = Vec::with_capacity(lines.len().max(1));
        self.line_rows = vec![0; document.line_count()];
        let first_real = lines.iter().flatten().next().copied().unwrap_or(0);
        let mut previous = None;
        for (row, line) in lines.iter().enumerate() {
            match line {
                Some(line) => {
                    if let Some(slot) = self.line_rows.get_mut(*line) {
                        *slot = row;
                    }
                    previous = Some(*line);
                    self.aligned.push(Aligned {
                        line: *line,
                        filler: false,
                        after: false,
                    });
                }
                None => {
                    // A filler row names the line above it, or the one below
                    // when it stands before every line of this side.
                    let (line, after) = match previous {
                        Some(line) => (line, true),
                        None => (first_real, false),
                    };
                    self.aligned.push(Aligned {
                        line,
                        filler: true,
                        after,
                    });
                }
            }
        }
        if self.aligned.is_empty() {
            self.aligned.push(Aligned {
                line: 0,
                filler: false,
                after: false,
            });
        }
    }

    pub fn aligning(&self) -> bool {
        !self.aligned.is_empty()
    }

    /// Give back everything that was measured. A tab that is not in front is
    /// not drawn, so it has no rows to hold on to.
    pub fn forget(&mut self) {
        self.measured = None;
        self.shaped = None;
        self.width = None;
        self.broken = Vec::new();
        self.forget_lines();
        self.aligned = Vec::new();
        self.line_rows = Vec::new();
    }

    pub const fn breaking(&self) -> bool {
        self.width.is_some()
    }

    pub fn count(&self, document: &Document) -> usize {
        if self.aligning() {
            return self.aligned.len();
        }
        if self.breaking() {
            self.broken.len()
        } else {
            document.line_count()
        }
    }

    /// One row by its place on screen. An index past the end answers with the
    /// last row, so a stale click can never name a row that is not there.
    pub fn row(&self, document: &Document, index: usize) -> Row {
        if let Some(aligned) = self
            .aligned
            .get(index.min(self.aligned.len().saturating_sub(1)))
        {
            let line = aligned.line.min(document.line_count().saturating_sub(1));
            let width = display_width(document.line(line));
            let (start, end) = match (aligned.filler, aligned.after) {
                (false, _) => (0, width),
                (true, true) => (width, width),
                (true, false) => (0, 0),
            };
            return Row {
                line,
                start,
                end,
                start_byte: if aligned.filler && aligned.after {
                    document.line(line).len()
                } else {
                    0
                },
                indent: 0,
                filler: aligned.filler,
            };
        }
        if self.breaking() {
            let index = index.min(self.broken.len().saturating_sub(1));
            return self.broken.get(index).copied().unwrap_or_default();
        }
        let line = index.min(document.line_count().saturating_sub(1));
        Row {
            line,
            start: 0,
            end: display_width(document.line(line)),
            start_byte: 0,
            indent: 0,
            filler: false,
        }
    }

    /// Source bytes of a row, without walking the physical line's prefix.
    pub fn source_span(&self, document: &Document, row: Row) -> std::ops::Range<usize> {
        let end = if self.breaking() {
            let next = self.broken.partition_point(|other| {
                (other.line, other.start_byte) <= (row.line, row.start_byte)
            });
            self.broken
                .get(next)
                .filter(|next| next.line == row.line)
                .map_or(document.line(row.line).len(), |next| next.start_byte)
        } else {
            document.line(row.line).len()
        };
        row.start_byte..end
    }

    pub fn row_at_byte(&self, document: &Document, line: usize, byte: usize) -> usize {
        if !self.breaking() {
            return self.row_at(document, line, 0);
        }
        self.broken
            .partition_point(|row| (row.line, row.start_byte) <= (line, byte))
            .saturating_sub(1)
    }

    /// The row one place in the text falls on. A place standing exactly where
    /// a line was broken belongs to the row that carries on from it, which is
    /// where the caret is seen after typing up to the break.
    pub fn row_at(&self, document: &Document, line: usize, column: usize) -> usize {
        if self.aligning() {
            return self.line_rows.get(line).copied().unwrap_or(0);
        }
        if !self.breaking() {
            return line.min(document.line_count().saturating_sub(1));
        }
        let first = self.broken.partition_point(|row| row.line < line);
        let within =
            self.broken[first..].partition_point(|row| row.line == line && row.start <= column);
        (first + within.saturating_sub(1)).min(self.broken.len().saturating_sub(1))
    }
}

/// Must match Rows::measure/measure_shaped memory layout (128B/line overhead, max 2x rows from
/// half-row hanging indent) to avoid premature wrap refusal or swapping.
pub fn index_bytes(text_len: u64, lines: u64, longest: u64, columns: usize) -> u64 {
    use std::mem::size_of;
    let columns = columns.max(1) as u64;
    let tab = crate::document::TAB_WIDTH as u64;
    let rows = lines.saturating_add(text_len.saturating_mul(2 * tab) / columns);
    let per_row = (2 * size_of::<Row>() + size_of::<std::ops::Range<usize>>()) as u64;
    text_len
        .saturating_add(lines.saturating_mul(128))
        .saturating_add(rows.saturating_mul(per_row))
        .saturating_add(longest.saturating_mul(size_of::<usize>() as u64))
}

/// Greedily break at the last space that fits, cutting a word only when wider than a single row.
/// Continuation rows shrink by the hanging indent.
fn break_line(line: &str, index: usize, width: usize, rows: &mut Vec<Row>) {
    let indent = hanging_indent(line, width);
    let row = |start: usize, start_byte: usize, end: usize| Row {
        line: index,
        start,
        start_byte,
        end,
        indent: if start == 0 { 0 } else { indent },
        filler: false,
    };
    let mut start = 0;
    let mut start_byte = 0;
    let mut column = 0;
    let mut opportunity = None;
    let boundaries = seeddesk_ui::text_layout::grapheme_boundaries(line);
    for pair in boundaries.windows(2) {
        let byte = pair[0];
        let grapheme = &line[pair[0]..pair[1]];
        let character = grapheme.chars().next().unwrap_or(' ');
        let next = if character == '\t' {
            advance_column(column, character)
        } else {
            column + grapheme.chars().count()
        };
        while next > start + if start == 0 { width } else { width - indent } && column > start {
            let (end, end_byte) = opportunity
                .filter(|(column, _)| *column > start)
                .unwrap_or((column, byte));
            rows.push(row(start, start_byte, end));
            start = end;
            start_byte = end_byte;
            opportunity = None;
        }
        if character.is_whitespace() {
            opportunity = Some((next, pair[1]));
        }
        column = next;
    }
    rows.push(row(start, start_byte, column.max(start)));
}

/// Continuation-row indent equals leading whitespace width, capped at half the window width (0 when
/// width is 1) so deeply indented lines still have room for words.
pub(crate) fn hanging_indent(line: &str, width: usize) -> usize {
    let mut column = 0;
    for character in line.chars() {
        if !character.is_whitespace() {
            break;
        }
        column = advance_column(column, character);
    }
    column.min(width / 2)
}

#[cfg(test)]
mod tests {
    #[test]
    fn wrapped_byte_spans_cover_exactly_the_source_at_every_width() {
        for source in [
            "ascii words here",
            "é界 combining é",
            " a\tb\tlast",
            "\t\t",
            "",
        ] {
            let mut document = document(source);
            for width in [1, 3, 8, 20] {
                let mut rows = rows(&document, Some(width));
                let reconstructed = (0..rows.count(&document))
                    .map(|index| {
                        let row = rows.row(&document, index);
                        let span = rows.source_span(&document, row);
                        assert_eq!(
                            crate::document::display_column(source, span.start),
                            row.start
                        );
                        &source[span]
                    })
                    .collect::<String>();
                assert_eq!(reconstructed, source);
                document.place_caret(document.text().len(), false);
                document.insert("界");
                rows.measure(&document, Some(width + 1));
                let reconstructed = (0..rows.count(&document))
                    .map(|index| {
                        &document.text()[rows.source_span(&document, rows.row(&document, index))]
                    })
                    .collect::<String>();
                assert_eq!(reconstructed, document.text());
                document.undo();
            }
        }
    }

    #[test]
    fn an_indented_long_first_word_fits_every_continuation_row() {
        let document = document("    abcdefghijklm");
        let rows = rows(&document, Some(8));
        assert_eq!(
            spans(&rows, &document),
            vec![(0, 0, 4), (0, 4, 8), (0, 8, 12), (0, 12, 16), (0, 16, 17)]
        );
        for index in 0..rows.count(&document) {
            let row = rows.row(&document, index);
            assert!(row.end - row.start + row.indent <= 8, "{row:?}");
        }
    }

    use super::{Row, Rows};
    use crate::document::{Document, LineEnding};

    fn document(text: &str) -> Document {
        Document::new(text, LineEnding::Lf)
    }

    fn rows(document: &Document, width: Option<usize>) -> Rows {
        let mut rows = Rows::new();
        rows.measure(document, width);
        rows
    }

    fn spans(rows: &Rows, document: &Document) -> Vec<(usize, usize, usize)> {
        (0..rows.count(document))
            .map(|index| {
                let row = rows.row(document, index);
                (row.line, row.start, row.end)
            })
            .collect()
    }

    #[test]
    fn whole_lines_are_one_row_each_and_cost_nothing_to_index() {
        let document = document("one\ntwo\n\nfour");
        let rows = rows(&document, None);
        assert!(!rows.breaking());
        assert_eq!(rows.count(&document), 4);
        assert_eq!(
            rows.row(&document, 3),
            Row {
                line: 3,
                start: 0,
                end: 4,
                start_byte: 0,
                indent: 0,
                filler: false,
            }
        );
        assert_eq!(rows.row_at(&document, 2, 0), 2);
    }

    #[test]
    fn a_line_is_broken_after_the_last_space_that_still_fits() {
        let document = document("alpha beta gamma");
        let rows = rows(&document, Some(11));
        assert_eq!(spans(&rows, &document), vec![(0, 0, 11), (0, 11, 16)]);
        assert!(rows.breaking());
    }

    #[test]
    fn a_word_longer_than_the_window_is_cut_where_the_window_ends() {
        let document = document("aaaaaaaaaa");
        let rows = rows(&document, Some(4));
        assert_eq!(
            spans(&rows, &document),
            vec![(0, 0, 4), (0, 4, 8), (0, 8, 10)]
        );
    }

    #[test]
    fn a_line_that_fits_is_left_as_one_row_and_an_empty_line_is_still_a_row() {
        let document = document("short\n\nalso short");
        let rows = rows(&document, Some(40));
        assert_eq!(
            spans(&rows, &document),
            vec![(0, 0, 5), (1, 0, 0), (2, 0, 10)]
        );
    }

    #[test]
    fn tabs_are_broken_by_the_columns_they_reach_not_the_characters_they_are() {
        let document = document("\t\tword");
        let rows = rows(&document, Some(8));
        assert_eq!(spans(&rows, &document), vec![(0, 0, 8), (0, 8, 12)]);
    }

    fn indents(rows: &Rows, document: &Document) -> Vec<usize> {
        (0..rows.count(document))
            .map(|index| rows.row(document, index).indent)
            .collect()
    }

    #[test]
    fn the_rows_a_line_carries_on_into_hang_under_its_first_word() {
        let document = document("    alpha beta gamma delta");
        let rows = rows(&document, Some(12));
        assert_eq!(
            spans(&rows, &document),
            vec![(0, 0, 10), (0, 10, 15), (0, 15, 21), (0, 21, 26)]
        );
        assert_eq!(indents(&rows, &document), vec![0, 4, 4, 4]);
    }

    #[test]
    fn a_line_that_starts_at_the_first_column_hangs_nothing() {
        let document = document("alpha beta gamma");
        let rows = rows(&document, Some(11));
        assert_eq!(indents(&rows, &document), vec![0, 0]);
    }

    #[test]
    fn a_hanging_indent_counts_tabs_by_the_columns_they_reach() {
        let document = document("\t\tone two three four");
        let rows = rows(&document, Some(16));
        assert_eq!(indents(&rows, &document), vec![0, 8, 8]);
        assert_eq!(
            spans(&rows, &document),
            vec![(0, 0, 16), (0, 16, 22), (0, 22, 26)],
            "each row after the first has eight columns left to it"
        );
    }

    #[test]
    fn a_hanging_indent_is_held_to_half_the_window() {
        let document = document("          deep alpha beta");
        let rows = rows(&document, Some(12));
        assert_eq!(rows.row(&document, 1).indent, 6);
        for index in 1..rows.count(&document) {
            let row = rows.row(&document, index);
            assert!(
                row.end - row.start <= 6,
                "row {index} fits beside its indent"
            );
        }
        assert_eq!(super::hanging_indent("  x", 1), 0);
        assert_eq!(super::hanging_indent("  x", 3), 1);
        assert_eq!(super::hanging_indent("  x", 8), 2);
    }

    #[test]
    fn the_hanging_indent_moves_nothing_in_the_text() {
        let document = document("    alpha beta gamma delta");
        let rows = rows(&document, Some(12));
        let mut covered = 0;
        for index in 0..rows.count(&document) {
            let row = rows.row(&document, index);
            assert_eq!(row.start, covered, "rows abut in the line's own columns");
            covered = row.end;
        }
        assert_eq!(
            covered, 26,
            "every column of the line is drawn exactly once"
        );
        assert_eq!(rows.row_at(&document, 0, 10), 1);
    }

    #[test]
    fn a_window_too_narrow_for_one_tab_still_makes_progress() {
        let document = document("\tx\ty");
        let rows = rows(&document, Some(1));
        assert!(rows.count(&document) >= 2);
        let last = rows.row(&document, rows.count(&document) - 1);
        assert_eq!(last.end, 9, "every column of the line was covered");
    }

    #[test]
    fn a_place_in_the_text_finds_the_row_it_is_drawn_on() {
        let document = document("alpha beta gamma\nshort");
        let rows = rows(&document, Some(11));
        assert_eq!(rows.row_at(&document, 0, 0), 0);
        assert_eq!(rows.row_at(&document, 0, 10), 0);
        assert_eq!(
            rows.row_at(&document, 0, 11),
            1,
            "the caret at a break stands on the row that carries on"
        );
        assert_eq!(rows.row_at(&document, 0, 99), 1);
        assert_eq!(rows.row_at(&document, 1, 0), 2);
    }

    #[test]
    fn rows_are_measured_again_only_when_the_text_or_the_width_has_moved() {
        let mut document = document("alpha beta gamma");
        let mut rows = Rows::new();
        rows.measure(&document, Some(11));
        assert_eq!(rows.count(&document), 2);

        // Asking for the same text at the same width does no work again,
        // which is what lets every frame measure the rows it draws.
        rows.broken.clear();
        rows.measure(&document, Some(11));
        assert!(rows.broken.is_empty(), "the same rows were measured twice");

        rows.measure(&document, Some(6));
        assert_eq!(rows.count(&document), 3);
        document.insert("x");
        rows.measure(&document, Some(6));
        assert_eq!(rows.row(&document, 0).end, 6);
        rows.forget();
        assert!(!rows.breaking());
    }

    #[test]
    fn leading_interior_and_trailing_fillers_keep_their_click_endpoints() {
        let document = document("zero\none\ntwo\nthree");
        let mut rows = Rows::new();
        rows.align(
            &document,
            &[None, None, None, Some(2), None, Some(3), None, None],
        );
        let mapping: Vec<_> = rows
            .aligned
            .iter()
            .map(|row| (row.line, row.filler, row.after))
            .collect();
        assert_eq!(
            mapping,
            vec![
                (2, true, false),
                (2, true, false),
                (2, true, false),
                (2, false, false),
                (2, true, true),
                (3, false, false),
                (3, true, true),
                (3, true, true),
            ]
        );
        for row in 0..3 {
            let row = rows.row(&document, row);
            assert_eq!((row.line, row.start, row.end), (2, 0, 0));
        }
        let row = rows.row(&document, 4);
        assert_eq!((row.line, row.start, row.end), (2, 3, 3));
        rows.align(&document, &[None, None, None]);
        assert!(rows
            .aligned
            .iter()
            .all(|row| (row.line, row.filler, row.after) == (0, true, false)));
        rows.align(&document, &[]);
        assert_eq!(rows.aligned.len(), 1);
        let row = &rows.aligned[0];
        assert_eq!((row.line, row.filler, row.after), (0, false, false));
    }

    #[test]
    fn rows_laid_out_beside_another_text_leave_room_for_its_lines() {
        let document = document("one\ntwo\nthree");
        let mut rows = Rows::new();
        rows.align(&document, &[None, Some(0), Some(1), None, None, Some(2)]);
        assert!(rows.aligning());
        assert!(!rows.breaking());
        assert_eq!(rows.count(&document), 6);
        let first = rows.row(&document, 0);
        assert!(first.filler);
        assert_eq!(
            (first.line, first.start),
            (0, 0),
            "a filler before every line names the first"
        );
        let after = rows.row(&document, 3);
        assert!(after.filler);
        assert_eq!(
            (after.line, after.start, after.end),
            (1, 3, 3),
            "and one after a line names its end"
        );
        assert!(!rows.row(&document, 5).filler);
        assert_eq!(rows.row_at(&document, 2, 0), 5);
        assert_eq!(rows.row_at(&document, 0, 2), 1);

        rows.measure(&document, None);
        assert!(!rows.aligning(), "measuring again lays the lines out alone");
        assert_eq!(rows.count(&document), 3);
    }
}

#[cfg(test)]
mod shaped_reuse_tests {
    #[test]
    fn edits_reuse_only_unchanged_rows_and_width_changes_rebuild_them() {
        let fonts = crate::font::Fonts::load().unwrap();
        let fit = |columns: usize| super::Fit {
            columns,
            pixels: columns as i32 * 8,
            size: 15,
            font: fonts.editor_font(),
        };
        let cache = std::cell::RefCell::new(crate::editor::Cache::default());
        let mut document = crate::document::Document::new(
            &"ordinary prose that wraps around the edge\n".repeat(2048),
            crate::document::LineEnding::Lf,
        );
        let mut rows = super::Rows::new();
        rows.measure_shaped(&document, &fit(20), &cache);
        assert_eq!(
            rows.shaped_line_builds, 2,
            "identical lines share their break measurements"
        );
        document.insert("x");
        rows.measure(&document, Some(20));
        rows.measure_shaped(&document, &fit(20), &cache);
        assert_eq!(
            rows.shaped_line_builds, 3,
            "only the edited line is shaped again"
        );
        let mut cold = super::Rows::new();
        cold.measure_shaped(&document, &fit(20), &cache);
        assert_eq!(rows.broken, cold.broken);
        rows.measure_shaped(&document, &fit(40), &cache);
        assert_eq!(
            rows.shaped_line_builds, 6,
            "a different width invalidates all retained breaks"
        );
        document.insert("\n");
        rows.measure_shaped(&document, &fit(40), &cache);
        cold.measure_shaped(&document, &fit(40), &cache);
        assert_eq!(
            rows.broken, cold.broken,
            "line numbers are reapplied after inserting a line"
        );
    }
}

#[cfg(test)]
mod estimate_tests {
    #[test]
    fn a_wrap_index_keeps_at_most_its_estimate() {
        let fonts = crate::font::Fonts::load().unwrap();
        let fit = |columns: usize| super::Fit {
            columns,
            pixels: columns as i32 * 8,
            size: 15,
            font: fonts.editor_font(),
        };
        let cache = std::cell::RefCell::new(crate::editor::Cache::default());
        let mut text = String::new();
        for line in 0..500 {
            text.push_str(&format!(
                "\tline {line} of ordinary prose that wraps é 中\n"
            ));
            text.push_str(&"word ".repeat(line % 40));
            text.push('\n');
        }
        let document = crate::document::Document::new(&text, crate::document::LineEnding::Lf);
        let longest = text.split('\n').map(str::len).max().unwrap_or(0) as u64;
        for columns in [20, 80] {
            let mut rows = super::Rows::new();
            rows.measure_shaped(&document, &fit(columns), &cache);
            let estimate = super::index_bytes(
                text.len() as u64,
                document.line_count() as u64,
                longest,
                columns,
            );
            assert!(
                rows.kept_bytes() <= estimate,
                "{columns} columns: keeps {}, estimated {estimate}",
                rows.kept_bytes()
            );
        }
    }
}

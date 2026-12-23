//! The markdown a conversation message is laid out from.
//!
//! Agents answer in markdown, and a message drawn as the source it arrived as
//! reads as punctuation the writer never meant to say. This module turns that
//! source into the visual lines a bubble draws: the emphasis punctuation is
//! gone, a table's cells stand in columns with every other row on a band of
//! its own, and everything the reader can still see is still in the line's own
//! text, so a selection swept across it copies what is on screen. The one
//! break on screen that nobody wrote is the one a long row is wrapped at, and
//! every line says whether it stands under one, so a sweep across a wrapped
//! row copies the row as it was written rather than as it was fitted.
//!
//! Like [`seeddesk_ui::text_edit`], nothing here draws and nothing here knows about
//! fonts. The application supplies the two measurements a layout needs — how
//! wide a character is at a point size, and how tall a line of that size
//! is — through [`Metrics`], and gets back [`Line`]s carrying the columns and
//! rows its renderer puts glyphs at. That is what lets one laid-out line serve
//! drawing, hit-testing, and the clipboard at once.
//!
//! Mathematics written in TeX is read as the symbols it means rather than
//! left as the backslashes it was typed as: `$v$` or `\(v\)` inside a
//! sentence, and `\[ … \]`, `$$ … $$` or top-level math environments such as
//! `\begin{align} … \end{align}` on rows of their own, become the formula they
//! spell, set apart from the prose when the writer displayed them. [`math`] is
//! where that reading lives.
//!
//! What is understood is the part of markdown an answer actually uses:
//! `*emphasis*`, `**strong**`, `***both***`, their `_` spellings,
//! `` `code` ``, `~~struck~~`, links and backslash escapes inside
//! a line; and
//! headings, bullet and numbered lists, block quotes, fenced code blocks,
//! thematic breaks and pipe tables across lines. A Markdown link whose target
//! is an absolute local `path` or `path:line`, or a worktree-relative
//! `path#Lline`, is drawn as its label and keeps that target for the Mutator's
//! file viewer (pictures open in the picture viewer, other files read only in
//! Notepad), one whose target is `chat:IDENTITY` keeps that chat's
//! durable identity for the Mutator itself, and one whose target is an `http`
//! or `https` address keeps that address for the machine's own browser. An
//! address written on its own, with or without the `<>` markdown wraps one in,
//! is the same link with itself as its label.
//! Anything else — an image, a footnote, a link to something none of those can
//! open — is left standing as the text the writer typed, which is the reading
//! that loses nothing.
//!
//! Inside [`outside_text`], for a conversation whose writer must not steer the
//! reader, such as one held in Quarantine, nothing becomes a link, a Mermaid
//! fence stays code and every hidden or control character is shown by its
//! code point, so each line holds exactly what is drawn.
//!
//! Closed Mermaid fences may carry a bounded local flowchart instead of text
//! lines. Its labels are display-only; the panel's Copy control retains the
//! exact fenced source. The supported grammar lives in
//! `docs/agents/reference/MUTATOR_MERMAID.md`.
//!
//! One source line stays one paragraph. Markdown would join consecutive lines
//! into a single flowed paragraph, but a chat message is written with the
//! breaks the writer pressed Enter for, and honoring them is both what the
//! writer meant and what the transcript stores.

use std::{
    borrow::Cow,
    cell::Cell,
    fmt::Write as _,
    mem,
    ops::Range,
    path::{Component, Path},
    sync::Arc,
};

use seeddesk_ui::text_edit::{byte_offset_at_x, wrap_offsets};

mod math;
pub mod mermaid;

/// Glyph-level formatting properties of a text run rather than a background box, so any combination
/// can apply simultaneously.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Emphasis {
    pub bold: bool,
    pub italic: bool,
    /// A code span, and every line of a fenced code block.
    pub code: bool,
    pub struck: bool,
    /// Text inside a block quote, which is drawn back rather than differently.
    pub quoted: bool,
}

impl Emphasis {
    fn with(self, added: Self) -> Self {
        Self {
            bold: self.bold || added.bold,
            italic: self.italic || added.italic,
            code: self.code || added.code,
            struck: self.struck || added.struck,
            quoted: self.quoted || added.quoted,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    /// Absolute `path`/`path:line`, or chat-relative `path`/`path#Lline`. Images open in the
    /// picture viewer, text opens read-only in Notepad at the line if given, and anything else
    /// (e.g., videos, folders) is selected in File Explorer.
    Source,
    /// A Mutator chat's durable identity written as `chat:IDENTITY`, which
    /// opens that retained conversation in this window whether it is working
    /// or archived.
    Chat,
    /// A harness wishlist entry written as `seeddesk-wishlist:ID`, the word
    /// an entry is copied as, which opens that entry in Harness wishlist.
    Wishlist,
    /// An `http` or `https` address, which the machine's own default browser
    /// opens.
    Web,
}

/// Where a link in a message sends the reader, kept exactly as the writer
/// spelled it. One destination is shared by every run it labels, so a link
/// broken across wrapped lines costs one allocation rather than one per piece.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub kind: LinkKind,
    pub destination: Arc<str>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    /// The bytes of [`Line::text`] this run draws. Runs are in reading order
    /// and never overlap.
    pub range: Range<usize>,
    pub emphasis: Emphasis,
    /// Destination this run labels; links to targets neither Notepad nor a browser can open remain
    /// literal source text so unactionable links never render as clickable.
    pub link: Option<Link>,
    /// Logical column where the renderer places the pen. Ordinary runs abut, whereas table runs
    /// jump to column offsets and `Line::text` carries undrawn separator bytes between them.
    pub x: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decoration {
    /// A rule `width` columns wide across the middle of an otherwise empty
    /// line: a thematic break.
    Break(i32),
    /// A rule `width` columns wide along the bottom of the line: the rule
    /// under a table's heading row, which is why that row is given the rows to
    /// hold it.
    Underline(i32),
    /// Alternating row band behind every other table body row; all wrapped lines of a row carry it
    /// and meet seamlessly so multi-line rows read as one.
    Band(i32),
    /// A panel `width` columns wide behind the whole line: one line of a
    /// fenced code block. Consecutive panels meet, so a block reads as one.
    Panel(i32),
    /// A bar down the left of the line: one line of a block quote.
    Quote,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub shaped: Option<Arc<seeddesk_ui::text_layout::LineLayout>>,
    /// Visible and clipboard text with styling markdown stripped; retains rendered elements
    /// including list bullets and the `|` table column separators.
    pub text: String,
    pub runs: Vec<Run>,
    /// The point size every run of this line is drawn at.
    pub size: f32,
    /// The rows the line occupies: what the line below it stands under.
    pub height: i32,
    /// The rows from the top of the line down to the baseline its glyphs rest
    /// on.
    pub baseline: i32,
    /// The columns the line fills, decoration included, which is what a bubble
    /// is made wide enough for.
    pub width: i32,
    pub decoration: Option<Decoration>,
    /// Source byte range between a fenced code block's fences (`None` otherwise), unique per block
    /// to group lines and preserve verbatim copy (unwrapped long lines, `\t` instead of 4-column
    /// expansion).
    pub code: Option<Range<usize>>,
    /// A complete local flowchart. Its source remains available through `code`;
    /// diagram labels create no links or executable actions.
    pub diagram: Option<Arc<mermaid::Diagram>>,
    /// Set on every line of a fenced code block, as `code` is.
    pub fence: Option<FenceLine>,
    /// True when soft-wrapped from the previous line rather than separated by `\n`, so copy joins
    /// them directly (trailing space stays on the line above); always `false` for first lines and
    /// table lines.
    pub continuation: bool,
    /// True for table lines whose cells are already column-wrapped and positioned; must never be
    /// reflowed as prose, even when only one cell has text past earlier separators.
    pub table: bool,
}

/// What one fenced code block is, shared by every line it draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeFence {
    /// The language its opening fence names, as the writer spelled it.
    pub language: Option<String>,
    /// The height of the bar the block stands over its code, and the width of
    /// the Copy control in it. Both are zero where a surface stands no bar.
    pub bar: i32,
    pub control: i32,
}

/// What a line of a fenced block is beyond its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FenceLine {
    pub fence: Arc<CodeFence>,
    /// The rows kept clear above this line's text for the block's bar, which
    /// only the block's first line keeps. They are part of [`Line::height`]
    /// and [`Line::baseline`].
    pub head: i32,
    pub tone: DiffTone,
}

/// What a line of a `diff` or `patch` block says about the file it changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiffTone {
    #[default]
    Plain,
    Added,
    Removed,
    Hunk,
}

impl DiffTone {
    /// The tone of one row of a diff. The `+++` and `---` rows name the files
    /// compared rather than a change to them.
    fn of(row: &str) -> Self {
        if row.starts_with("@@") {
            Self::Hunk
        } else if row.starts_with('+') && !row.starts_with("+++") {
            Self::Added
        } else if row.starts_with('-') && !row.starts_with("---") {
            Self::Removed
        } else {
            Self::Plain
        }
    }
}

/// How a surface stands its fenced blocks. The default stands no bar.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FenceStyle {
    pub bar: i32,
    pub control: i32,
    /// The size the language is written in, and the clear columns the bar
    /// keeps on either side of it.
    pub label_size: f32,
    pub label_inset: i32,
}

/// What a layout says in its own words rather than the writer's, in the
/// person's language. The default is English.
#[derive(Clone, Copy, Debug)]
pub struct Captions<'a> {
    /// Over the source of a flowchart whose fence is still open, and of one
    /// the supported syntax cannot draw.
    pub unclosed_chart: &'a str,
    pub undrawable_chart: &'a str,
    /// In place of a message whose layout is still being prepared.
    pub loading: &'a str,
}

impl Default for Captions<'_> {
    fn default() -> Self {
        Self {
            unclosed_chart: "Mermaid source · waiting for the closing fence",
            undrawable_chart: "Mermaid source · this diagram could not be drawn with the supported flowchart syntax at this width",
            loading: "Loading message\u{2026}",
        }
    }
}

/// The longest language name a block carries: what a bar has room to show,
/// and far more than any language is called.
const MAX_FENCE_LANGUAGE_CHARACTERS: usize = 40;

/// The language an opening fence's info string names: its first word, without
/// the attributes some writers add to it.
fn fence_language(info: &str) -> Option<String> {
    let word = info
        .trim()
        .trim_start_matches(['{', '.'])
        .split([' ', '\t', ',', '{', '}'])
        .next()
        .unwrap_or_default();
    (!word.is_empty()).then(|| word.chars().take(MAX_FENCE_LANGUAGE_CHARACTERS).collect())
}

impl Line {
    /// The rows above this line's text that its block's bar stands in.
    pub fn head(&self) -> i32 {
        self.fence.as_ref().map_or(0, |fence| fence.head)
    }

    /// Whether this is a line of a fenced code block's text, which is set in
    /// the monospace face its columns were written for and measured by
    /// [`Metrics::code_advance`]. A flowchart drawn from a fence is not.
    pub fn is_code_block(&self) -> bool {
        self.code.is_some() && self.diagram.is_none()
    }

    /// Pen column position of `byte` for selection highlight measurement; bytes inside undrawn
    /// table ` | ` gaps clamp to the end of the preceding run so selection sweeps across gaps.
    pub fn column_at(&self, byte: usize, measure: impl Fn(&str) -> f32) -> f32 {
        if let Some(layout) = &self.shaped {
            return layout
                .caret_x(seeddesk_ui::text_layout::Caret {
                    byte,
                    ..Default::default()
                })
                .unwrap_or(0.0);
        }
        let mut column = 0.0;
        for run in &self.runs {
            if byte < run.range.start {
                return column;
            }
            column = run.x as f32;
            if byte < run.range.end {
                return column + measure(&self.text[run.range.start..byte]);
            }
            column += measure(&self.text[run.range.clone()]);
        }
        column
    }

    /// Byte index addressed by pointer column `x`; hits inside a gap between runs snap to the
    /// nearer edge so table drags resolve to the closer cell.
    pub fn byte_at_column(&self, x: f32, advance: impl Fn(char) -> f32) -> usize {
        if let Some(layout) = &self.shaped {
            return layout.hit_test(x).byte;
        }
        let Some(first) = self.runs.first() else {
            return 0;
        };
        if x < first.x as f32 {
            return first.range.start;
        }
        let mut previous: Option<(f32, usize)> = None;
        for run in &self.runs {
            let start = run.x as f32;
            if let Some((end_column, end_byte)) = previous {
                if x < start {
                    return if x - end_column <= start - x {
                        end_byte
                    } else {
                        run.range.start
                    };
                }
            }
            let text = &self.text[run.range.clone()];
            let width: f32 = text.chars().map(&advance).sum();
            if x < start + width {
                return run.range.start + byte_offset_at_x(text, x - start, &advance);
            }
            previous = Some((start + width, run.range.end));
        }
        self.text.len()
    }
}

pub struct Metrics<'a> {
    /// The point size ordinary body text is drawn at. Headings are sized from
    /// it, so the whole message scales with this one number.
    pub size: f32,
    pub advance: &'a dyn Fn(char, f32) -> f32,
    /// The same in the monospace face a fenced code block is set in, so a
    /// block keeps the columns it was written in.
    pub code_advance: &'a dyn Fn(char, f32) -> f32,
    /// The rows a line drawn at a point size occupies, and the rows from its
    /// top down to its baseline.
    pub line_box: &'a dyn Fn(f32) -> (i32, i32),
    pub fences: FenceStyle,
    pub captions: Captions<'a>,
}

impl Metrics<'_> {
    fn measure(&self, text: &str, size: f32) -> f32 {
        text.chars()
            .map(|character| (self.advance)(character, size))
            .sum()
    }

    fn measure_code(&self, text: &str, size: f32) -> f32 {
        text.chars()
            .map(|character| (self.code_advance)(character, size))
            .sum()
    }
}

/// Layout width constraints: prose wraps to `text` for readability, while tables expand up to
/// `table` to avoid needless cell wrapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    /// The columns a paragraph, heading, list item, quotation or fenced block
    /// wraps to.
    pub text: i32,
    /// The columns a table may spread to. Room narrower than the text's is
    /// simply the text's, so no caller has to order the two.
    pub table: i32,
}

impl Room {
    /// One measure for both. The window itself always has a wider room to
    /// offer a table, so this is what a test that is measuring something else
    /// hands in.
    #[cfg(any(test, feature = "test-support"))]
    pub fn of(width: i32) -> Self {
        Self {
            text: width,
            table: width,
        }
    }

    fn for_a_table(self) -> i32 {
        self.table.max(self.text)
    }
}

/// How much larger than body text each heading level is drawn. Levels past the
/// last share it, which is where markdown's own headings stop being a size and
/// start being only a weight.
const HEADING_SCALE: [f32; 6] = [1.45, 1.3, 1.15, 1.0, 1.0, 1.0];

/// The columns one step of list nesting, or one level of block quote, moves
/// its text in by.
const INDENT_STEP: i32 = 18;

/// The columns between two of a table's columns. Wide enough that the end of
/// a wrapped cell is never mistaken for the start of the cell beside it.
const COLUMN_GAP: i32 = 24;

/// The columns of clear space a table keeps between its cells and the ends of
/// the band a row is drawn on, so text is never flush against the band's edge.
const CELL_PADDING: i32 = 8;

/// Vertical padding rows around a table row: applied above the first line and below the last so
/// wrapped lines within one cell stay tight while rows separate.
const CELL_ROOM: i32 = 4;

/// The narrowest a table column is squeezed to before the table simply
/// overflows what it was given. Below this a cell wraps one character per
/// line, which reads worse than a table that is slightly too wide.
const MINIMUM_COLUMN: i32 = 34;

/// The columns of clear space a fenced code block's panel keeps around its
/// text on each side.
const PANEL_PADDING: i32 = 7;

/// The rows added to a table's heading row to hold the rule drawn under it.
const UNDERLINE_ROOM: i32 = 6;

/// How deep emphasis is followed into itself before the rest of a span is
/// taken as the plain text it very probably is.
const MAXIMUM_NESTING: u8 = 6;

/// Delimiter-search work budget factor relative to source bytes; once adversarial punctuation
/// spends it, remaining text renders literally to prevent quadratic redraws.
const INLINE_PARSE_WORK_FACTOR: usize = 16;

/// Source destinations are navigation metadata, not transcript content. A
/// path longer than this stays visible as literal markdown instead of being
/// duplicated into layout state.
const MAX_LINK_TARGET_BYTES: usize = 4096;

/// Left indent in columns for displayed formulas to set them apart from surrounding prose.
const MATH_INDENT: i32 = 18;

/// How many source rows a displayed formula may be written across before what
/// opened it is taken for the escaped bracket it also spells. Bounding the
/// search is what keeps a message of nothing but `\[` linear to lay out.
const MAX_MATH_ROWS: usize = 64;

/// Very wide pipe tables have multiplicative row/column expansion at narrow
/// widths. Beyond this presentation cap the row remains ordinary readable
/// text, keeping layout and retained output linear in message size.
const MAX_TABLE_COLUMNS: usize = 32;

/// The plain-text safety projection used when one visible message is too
/// adversarial for the richer Markdown allowance. Ordinary rows keep their
/// breaks up to this generous bound. Beyond it, whitespace is flowed as
/// whitespace so every word remains in the bubble without allocating one
/// object for every newline in a hostile input.
const MAX_LITERAL_LAYOUT_LINES: usize = 96 * 1024;

/// A zero-advance run must not become one enormous draw call. This is a soft
/// visual break only; it does not remove any source text.
const MAX_LITERAL_LINE_CHARACTERS: usize = 4 * 1024;

/// Conversation-wide layout pass budget across cache misses (cached projections cost nothing);
/// un-admitted messages draw [`Captions::loading`] until a later pass.
const TRANSCRIPT_LAYOUT_WORK_BYTES: usize = 32 * 1024 * 1024;
const TRANSCRIPT_LAYOUT_OUTPUT_BYTES: usize = 20 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct LayoutCost {
    work: usize,
    output: usize,
}
#[derive(Clone, Copy, Debug)]
pub struct LayoutBudget {
    work: usize,
    output: usize,
}

impl LayoutBudget {
    pub fn transcript() -> Self {
        Self {
            work: TRANSCRIPT_LAYOUT_WORK_BYTES,
            output: TRANSCRIPT_LAYOUT_OUTPUT_BYTES,
        }
    }

    /// Reserves worst-case parser and projection budget; callers may admit out of display order
    /// (e.g., scroll anchor first) when a cold cache cannot project every message in one frame.
    pub fn try_admit(&mut self, source: &str) -> bool {
        self.try_admit_cost(Self::cost(source))
    }
    pub fn cost(source: &str) -> LayoutCost {
        let minimum_characters = source.len().div_ceil(4).saturating_add(1);
        let cell = mem::size_of::<Line>()
            .saturating_add(mem::size_of::<Run>())
            .saturating_add(mem::size_of::<Range<usize>>());
        if minimum_characters
            .saturating_mul(cell)
            .saturating_add(source.len().saturating_mul(MAX_TABLE_COLUMNS))
            > TRANSCRIPT_LAYOUT_OUTPUT_BYTES
        {
            return LayoutCost {
                work: usize::MAX,
                output: usize::MAX,
            };
        }
        let characters = source.chars().count().saturating_add(1);
        let work = source
            .len()
            .saturating_mul(INLINE_PARSE_WORK_FACTOR)
            .saturating_add(characters);
        let drawn = projected_characters(source, characters);
        let structural = drawn.saturating_mul(
            mem::size_of::<Line>()
                .saturating_add(mem::size_of::<Run>())
                .saturating_add(mem::size_of::<Range<usize>>()),
        );
        // Charge table-grade text expansion for every source. Detecting
        // whether an arbitrary row will become a table would itself duplicate
        // parser work, and a conservative factor keeps admission simple.
        let output = structural.saturating_add(source.len().saturating_mul(MAX_TABLE_COLUMNS));
        LayoutCost { work, output }
    }
    pub fn try_admit_cost(&mut self, cost: LayoutCost) -> bool {
        let LayoutCost { work, output } = cost;
        if work > self.work || output > self.output {
            return false;
        }
        self.work -= work;
        self.output -= output;
        true
    }
}

/// The most characters `source` can draw as, where `characters` counts its own and one more. Math
/// can expand characters via operator spacing, and `math` refuses expansion past
/// [`math::EXPANSION`] so the bound holds. An inline formula closes in the row it opened in, so it
/// charges that row alone; a displayed one runs on over later rows, so it charges the whole
/// message. Charging the message for any `$` would draw a long answer naming `$PATH` as source.
fn projected_characters(source: &str, characters: usize) -> usize {
    let in_tex = math::is_written_in_tex(source);
    let mut projected = characters;
    for row in source.split('\n') {
        let opening = row
            .trim_start_matches(|character: char| character == '>' || character.is_whitespace())
            .trim_end();
        // A bare bracket opens a formula only around TeX, and most are code.
        if may_open_display_math(opening) && (opening != "[" || in_tex) {
            return characters.saturating_mul(math::EXPANSION);
        }
        if math::may_hold_inline(row) {
            projected = projected.saturating_add(
                row.chars()
                    .count()
                    .saturating_add(1)
                    .saturating_mul(math::EXPANSION - 1),
            );
        }
    }
    projected
}

/// Lays `source` out into bubble lines wrapped to `room`, always returning at least one line so
/// empty messages keep one row of height.
pub fn layout(source: &str, room: Room, metrics: &Metrics<'_>) -> Vec<Line> {
    // Where each row began in the source as well as what it reads as: a
    // fenced block is drawn from the cleaned rows and copied from the bytes
    // they were written as, and only the source still has both.
    let mut starts = Vec::with_capacity(source.len() / 32 + 1);
    let mut at = 0;
    let rows: Vec<String> = source
        .split('\n')
        .map(|row| {
            starts.push(at);
            at += row.len() + 1;
            clean(row)
        })
        .collect();
    let mut lines = Vec::new();
    let mut index = 0;
    // Shared lookahead budget (`source.len()`) across the message keeps unmatched `\[` openers
    // linear instead of rescanning trailing rows per opener.
    let mut lookahead = source.len();
    while index < rows.len() {
        if let Some(fence) = opening_fence(&rows[index]) {
            index = lay_code_block(
                &rows, &starts, source, index, fence, room, metrics, &mut lines,
            );
            continue;
        }
        if let Some(formula) = display_math(&rows, index, &mut lookahead) {
            lay_display_math(
                &formula.pieces,
                Emphasis::default(),
                MATH_INDENT,
                room.text,
                metrics,
                &mut lines,
            );
            if !formula.tail.is_empty() {
                lay_paragraph(&formula.tail, room.text, metrics, &mut lines);
            }
            index = formula.after;
            continue;
        }
        if let Some((quote_depth, formula)) = quoted_display_math(&rows, index, &mut lookahead) {
            let emphasis = Emphasis {
                quoted: true,
                ..Emphasis::default()
            };
            let first = lines.len();
            lay_display_math(
                &formula.pieces,
                emphasis,
                quote_depth * INDENT_STEP + MATH_INDENT,
                room.text,
                metrics,
                &mut lines,
            );
            if !formula.tail.is_empty() {
                flow(
                    &formula.tail,
                    emphasis,
                    metrics.size,
                    quote_depth * INDENT_STEP,
                    room.text,
                    None,
                    metrics,
                    &mut lines,
                );
            }
            for line in &mut lines[first..] {
                line.decoration = Some(Decoration::Quote);
            }
            index = formula.after;
            continue;
        }
        if let Some(columns) = table_columns(&rows, index) {
            index = lay_table(
                &rows,
                index,
                columns,
                room.for_a_table(),
                metrics,
                &mut lines,
            );
            continue;
        }
        lay_paragraph(&rows[index], room.text, metrics, &mut lines);
        index += 1;
    }
    if lines.is_empty() {
        lines.push(blank_line(metrics, metrics.size));
    }
    lines
}

/// Admits and lays out one message under the shared budget; charges worst-case 1-char-per-line and
/// `MAX_TABLE_COLUMNS` separator expansion upfront so fallback stays cheap and deterministic.
#[cfg(any(test, feature = "test-support"))]
pub fn layout_bounded(
    source: &str,
    room: Room,
    metrics: &Metrics<'_>,
    budget: &mut LayoutBudget,
) -> Vec<Line> {
    let admitted = budget.try_admit(source);
    layout_admitted(source, room, metrics, admitted)
}

/// Lays out a pre-admitted source, decoupling visible-neighborhood admission order from
/// reading-order construction and caching.
pub fn layout_admitted(
    source: &str,
    room: Room,
    metrics: &Metrics<'_>,
    admitted: bool,
) -> Vec<Line> {
    if admitted {
        layout(source, room, metrics)
    } else {
        fallback_layout(metrics)
    }
}

fn fallback_layout(metrics: &Metrics<'_>) -> Vec<Line> {
    let loading = metrics.captions.loading;
    let (height, baseline) = (metrics.line_box)(metrics.size);
    let width = metrics.measure(loading, metrics.size).ceil() as i32;
    vec![Line {
        shaped: None,
        text: loading.to_owned(),
        runs: vec![Run {
            range: 0..loading.len(),
            emphasis: Emphasis::default(),
            link: None,
            x: 0,
        }],
        size: metrics.size,
        height,
        baseline,
        width,
        decoration: None,
        code: None,
        diagram: None,
        fence: None,
        continuation: false,
        table: false,
    }]
}

/// Lay every visible character of an oversized message out as bounded plain
/// text. This is the safety lane for a message whose worst-case Markdown
/// expansion does not fit the shared rich-layout allowance: presentation may
/// become literal, but the conversation never substitutes a refusal for what
/// the person is trying to read.
pub fn layout_literal(source: &str, room: Room, metrics: &Metrics<'_>) -> Vec<Line> {
    if let Some(lines) = literal_rows(source, room.text, metrics) {
        return lines;
    }

    // Collapses whitespace to prevent newline-flood per-break allocations while preserving
    // non-whitespace order and normalizing `\r`/`\t` as ordinary rows do.
    let mut flowed = String::new();
    if flowed.try_reserve_exact(source.len()).is_ok() {
        for character in source.chars() {
            flowed.push(match character {
                '\n' | '\r' | '\t' => ' ',
                character => character,
            });
        }
        if let Some(lines) = literal_rows(&flowed, room.text.max(128), metrics) {
            return lines;
        }
    }

    // Fallback when `flowed` fails or metrics are corrupt: fixed character chunks preserve the
    // entire message without omitting text.
    fixed_literal_chunks(source, metrics)
}

fn literal_rows(source: &str, maximum_width: i32, metrics: &Metrics<'_>) -> Option<Vec<Line>> {
    if source
        .bytes()
        .filter(|byte| *byte == b'\n')
        .take(MAX_LITERAL_LAYOUT_LINES)
        .count()
        >= MAX_LITERAL_LAYOUT_LINES
    {
        return None;
    }
    let mut lines = Vec::new();
    for row in source.split('\n') {
        let row = clean(row);
        if row.is_empty() {
            if lines.len() >= MAX_LITERAL_LAYOUT_LINES {
                return None;
            }
            lines.push(blank_line(metrics, metrics.size));
            continue;
        }
        let mut rest = row.as_str();
        // The row is one row however many pieces it is cut into: the chunks
        // are consecutive bytes of it and the lines within a chunk meet, so
        // every line after its first continues it.
        let mut continuation = false;
        while !rest.is_empty() {
            let end = rest
                .char_indices()
                .nth(MAX_LITERAL_LINE_CHARACTERS)
                .map_or(rest.len(), |(index, _)| index);
            let chunk = &rest[..end];
            for range in wrap_offsets(chunk, maximum_width.max(1) as f32, |character| {
                (metrics.advance)(character, metrics.size)
            }) {
                if lines.len() >= MAX_LITERAL_LAYOUT_LINES {
                    return None;
                }
                lines.push(literal_line(&chunk[range], metrics, continuation));
                continuation = true;
            }
            rest = &rest[end..];
        }
    }
    if lines.is_empty() {
        lines.push(blank_line(metrics, metrics.size));
    }
    Some(lines)
}

fn fixed_literal_chunks(source: &str, metrics: &Metrics<'_>) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut rest = source;
    while !rest.is_empty() {
        let end = rest
            .char_indices()
            .nth(MAX_LITERAL_LINE_CHARACTERS)
            .map_or(rest.len(), |(index, _)| index);
        let outside = is_outside_text();
        let mut visible = String::with_capacity(end);
        for character in rest[..end].chars() {
            match character {
                '\n' | '\t' => visible.push(' '),
                character if outside && is_named_in_outside_text(character) => {
                    write!(visible, "{}", character.escape_unicode()).expect("writing to a string");
                }
                '\r' => visible.push(' '),
                character => visible.push(character),
            }
        }
        // The chunks are consecutive bytes of one message whose breaks were
        // just flattened, so each continues the one before it; the cut
        // between two is a place this fence chose, not one the writer did.
        let continuation = !lines.is_empty();
        lines.push(literal_line(&visible, metrics, continuation));
        rest = &rest[end..];
    }
    if lines.is_empty() {
        lines.push(blank_line(metrics, metrics.size));
    }
    lines
}

fn literal_line(text: &str, metrics: &Metrics<'_>, continuation: bool) -> Line {
    let (height, baseline) = (metrics.line_box)(metrics.size);
    let width = metrics.measure(text, metrics.size).ceil() as i32;
    Line {
        shaped: None,
        text: text.to_owned(),
        runs: (!text.is_empty())
            .then(|| Run {
                range: 0..text.len(),
                emphasis: Emphasis::default(),
                link: None,
                x: 0,
            })
            .into_iter()
            .collect(),
        size: metrics.size,
        height,
        baseline,
        width,
        decoration: None,
        code: None,
        diagram: None,
        fence: None,
        continuation,
        table: false,
    }
}

/// Strips trailing `\r` and expands `\t` so proportional fonts do not draw missing-glyph boxes;
/// inside [`outside_text`], hidden/control chars are first escaped as code points.
fn clean(row: &str) -> String {
    let row = row.strip_suffix('\r').unwrap_or(row);
    let row = if is_outside_text() {
        name_hidden_characters(row)
    } else {
        Cow::Borrowed(row)
    };
    if !row.contains('\t') {
        return row.into_owned();
    }
    row.replace('\t', "    ")
}

/// Whether `character` is written as its code point in outside text: every
/// hidden character and every control character except the line feed and the
/// tab, which the layout already turns into a row break and spaces.
fn is_named_in_outside_text(character: char) -> bool {
    (character.is_control() && !matches!(character, '\n' | '\t'))
        || seeddesk_ui::hidden_characters::is_hidden(character)
}

/// Replaces hidden/control characters (except `\n` and `\t`) with `\u{202e}` code points for
/// [`outside_text`]; borrows `text` unchanged when clean so copied text matches drawn text.
pub fn name_hidden_characters(text: &str) -> Cow<'_, str> {
    if !text.chars().any(is_named_in_outside_text) {
        return Cow::Borrowed(text);
    }
    let mut named = String::with_capacity(text.len() + 16);
    for character in text.chars() {
        if is_named_in_outside_text(character) {
            write!(named, "{}", character.escape_unicode()).expect("writing to a string");
        } else {
            named.push(character);
        }
    }
    Cow::Owned(named)
}

/// An empty line of `size` text: the height a blank source line keeps, so the
/// gaps a writer left between paragraphs survive being drawn.
fn blank_line(metrics: &Metrics<'_>, size: f32) -> Line {
    let (height, baseline) = (metrics.line_box)(size);
    Line {
        shaped: None,
        text: String::new(),
        runs: Vec::new(),
        size,
        height,
        baseline,
        width: 0,
        decoration: None,
        code: None,
        diagram: None,
        fence: None,
        continuation: false,
        table: false,
    }
}

fn lay_paragraph(row: &str, maximum_width: i32, metrics: &Metrics<'_>, lines: &mut Vec<Line>) {
    if is_thematic_break(row) {
        let (height, baseline) = (metrics.line_box)(metrics.size);
        lines.push(Line {
            shaped: None,
            text: String::new(),
            runs: Vec::new(),
            size: metrics.size,
            height,
            baseline,
            width: maximum_width,
            decoration: Some(Decoration::Break(maximum_width)),
            code: None,
            diagram: None,
            fence: None,
            continuation: false,
            table: false,
        });
        return;
    }
    if let Some((level, body)) = heading(row) {
        let size = metrics.size * HEADING_SCALE[usize::from(level - 1)];
        let emphasis = Emphasis {
            bold: true,
            ..Emphasis::default()
        };
        flow(body, emphasis, size, 0, maximum_width, None, metrics, lines);
        return;
    }
    let (quote_depth, row) = block_quote(row);
    let emphasis = Emphasis {
        quoted: quote_depth > 0,
        ..Emphasis::default()
    };
    let quote_indent = quote_depth * INDENT_STEP;
    let first = lines.len();
    if let Some(item) = list_item(&row) {
        let marker = format!("{} ", item.marker);
        let hanging = metrics.measure(&marker, metrics.size).ceil() as i32;
        let left = quote_indent + item.level * INDENT_STEP;
        flow(
            &item.body,
            emphasis,
            metrics.size,
            left + hanging,
            maximum_width,
            Some(Marker {
                text: marker,
                x: left,
                emphasis,
            }),
            metrics,
            lines,
        );
    } else {
        flow(
            &row,
            emphasis,
            metrics.size,
            quote_indent,
            maximum_width,
            None,
            metrics,
            lines,
        );
    }
    if quote_depth > 0 {
        for line in &mut lines[first..] {
            line.decoration = Some(Decoration::Quote);
        }
    }
}

/// The bullet or number a list item is drawn with, standing to the left of the
/// text it belongs to. It carries the emphasis of the block it opens, so a
/// bullet inside a quotation is drawn back exactly as its words are.
struct Marker {
    text: String,
    x: i32,
    emphasis: Emphasis,
}

/// Lay `source` out as inline markdown, wrapped so its text runs from column
/// `left` to `maximum_width`, and append the visual lines to `lines`.
///
/// A `marker` is put on the front of the first line and nowhere else, which is
/// what makes a list item's second line hang under its first word instead of
/// under its bullet.
#[allow(clippy::too_many_arguments)]
fn flow(
    source: &str,
    emphasis: Emphasis,
    size: f32,
    left: i32,
    maximum_width: i32,
    marker: Option<Marker>,
    metrics: &Metrics<'_>,
    lines: &mut Vec<Line>,
) {
    let (text, spans) = inline(source, emphasis);
    flow_spans(
        &text,
        &spans,
        size,
        left,
        maximum_width,
        marker,
        metrics,
        lines,
    );
}

/// Wrap text whose spans are already known and append the visual lines to
/// `lines`, exactly as [`flow`] does for text still written as markdown. A
/// displayed formula arrives here already read, so this is where the two meet.
///
/// A newline in the text starts a new line, which is what an explicit row
/// break inside a formula spends.
#[allow(clippy::too_many_arguments)]
fn flow_spans(
    text: &str,
    spans: &[Span],
    size: f32,
    left: i32,
    maximum_width: i32,
    marker: Option<Marker>,
    metrics: &Metrics<'_>,
    lines: &mut Vec<Line>,
) {
    let (height, baseline) = (metrics.line_box)(size);
    let room = (maximum_width - left).max(1) as f32;
    let wrapped = wrap_offsets(text, room, |character| (metrics.advance)(character, size));
    let first = lines.len();
    let mut span_cursor = 0;
    let mut previous: Option<Range<usize>> = None;
    for line in wrapped {
        let mut placed = Line {
            shaped: None,
            text: text[line.clone()].to_owned(),
            runs: Vec::new(),
            size,
            height,
            baseline,
            width: 0,
            decoration: None,
            code: None,
            diagram: None,
            fence: None,
            continuation: continues(previous.as_ref(), &line),
            table: false,
        };
        // Accumulate fractional widths and round only per run to avoid drift across small spans.
        let mut column = left as f32;
        visit_sliced_spans(spans, &line, &mut span_cursor, |span| {
            let range = span.range;
            let width = metrics.measure(&placed.text[range.clone()], size);
            placed.runs.push(Run {
                range,
                emphasis: span.emphasis,
                link: span.link,
                x: column.round() as i32,
            });
            column += width;
        });
        placed.width = column.ceil() as i32;
        lines.push(placed);
        previous = Some(line);
    }
    let Some(marker) = marker else {
        return;
    };
    let Some(line) = lines.get_mut(first) else {
        return;
    };
    for run in &mut line.runs {
        run.range.start += marker.text.len();
        run.range.end += marker.text.len();
    }
    line.runs.insert(
        0,
        Run {
            range: 0..marker.text.len(),
            emphasis: marker.emphasis,
            link: None,
            x: marker.x,
        },
    );
    line.text.insert_str(0, &marker.text);
}

/// True when `line` soft-wrap continues `previous`; [`wrap_offsets`] abuts consecutive ranges only
/// on wraps and omits `\n`, making `previous.end == line.start` exact.
fn continues(previous: Option<&Range<usize>>, line: &Range<usize>) -> bool {
    previous.is_some_and(|previous| previous.end == line.start)
}

/// Rebases non-overlapping, reading-order spans onto `line`, yielding a complete ordered partition
/// so callers can lay out runs in one pass.
fn visit_sliced_spans(
    spans: &[Span],
    line: &Range<usize>,
    cursor: &mut usize,
    mut visit: impl FnMut(Span),
) {
    while spans
        .get(*cursor)
        .is_some_and(|span| span.range.end <= line.start)
    {
        *cursor += 1;
    }
    for span in &spans[*cursor..] {
        if span.range.start >= line.end {
            break;
        }
        let start = span.range.start.max(line.start);
        let end = span.range.end.min(line.end);
        if start < end {
            visit(Span {
                range: start - line.start..end - line.start,
                emphasis: span.emphasis,
                link: span.link.clone(),
            });
        }
    }
}

struct DisplayMath {
    pieces: Vec<math::Piece>,
    /// Whatever the row that closed the formula still carried after it, which
    /// is prose and is laid out as prose. A formula must not eat the sentence
    /// somebody wrote on the same line as its closing delimiter.
    tail: String,
    after: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fence<'a> {
    /// `\[ … \]` or `$$ … $$`, the two ways a writer declares a formula. The
    /// closing mark may stand anywhere on its row, and whatever follows it
    /// there is prose again.
    Marked(&'static str),
    /// A `$$` opener carrying content on its opening row without closing on
    /// that row (such as `$$\begin{aligned} … \end{aligned}$$`): closes only
    /// where `$$` ends its closing row, keeping shell/Makefile `$$` lines out.
    MultilineDollar,
    /// A top-level math environment (`\begin{align} … \end{align}`) written
    /// without outer `\[` or `$$` delimiters.
    Environment(&'a str),
    /// `[` and `]` alone on separate rows with TeX between them; handles formulas copied after a
    /// renderer unescaped `\[`/`\]` and requires inner TeX to avoid matching prose.
    Bare,
}

/// Whether `text` is only trailing sentence punctuation after a closing
/// display-math delimiter (e.g. `\[a = b\].`), which belongs at the end of the
/// formula rather than orphaned on a new line.
fn is_bare_trailing_punctuation(text: &str) -> bool {
    matches!(text, "." | "," | ";" | ":" | "!" | "?")
}

/// Find the first `$$` in `source` that is neither preceded by an odd run of
/// `\` nor part of a longer `$$$` run.
fn find_double_dollar(source: &str) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut index = 0;
    let mut backslashes = 0usize;
    while index + 1 < bytes.len() {
        if bytes[index] == b'\\' {
            backslashes += 1;
            index += 1;
            continue;
        }
        let escaped = backslashes % 2 == 1;
        backslashes = 0;
        if !escaped && bytes[index] == b'$' {
            let mut run = 0;
            while index + run < bytes.len() && bytes[index + run] == b'$' {
                run += 1;
            }
            if run == 2 {
                return Some(index);
            }
            index += run;
            continue;
        }
        index += 1;
    }
    None
}

fn find_display_bracket_close(source: &str) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut index = 0;
    let mut backslashes = 0usize;
    while index + 1 < bytes.len() {
        if bytes[index] == b'\\' {
            if bytes[index + 1] == b']' && backslashes.is_multiple_of(2) {
                return Some(index);
            }
            backslashes += 1;
        } else {
            backslashes = 0;
        }
        index += 1;
    }
    None
}

fn opening_display_environment(opening: &str) -> Option<&str> {
    let rest = opening.strip_prefix("\\begin{")?;
    let close = rest.find('}')?;
    let name = &rest[..close];
    math::is_display_environment(name).then_some(name)
}

/// Whether a row's trimmed text could open a displayed formula at all, used to
/// avoid copying blockquote lines that contain no display math.
fn may_open_display_math(trimmed: &str) -> bool {
    trimmed.starts_with("\\[")
        || trimmed == "["
        || trimmed.starts_with("$$")
        || opening_display_environment(trimmed).is_some()
}

/// A displayed formula inside a block quote (`> \[ ... \]`, `> $$ ... $$`,
/// `> \begin{align} ... \end{align}`), when consecutive rows at the same quote
/// depth form one.
fn quoted_display_math(
    rows: &[String],
    start: usize,
    lookahead: &mut usize,
) -> Option<(i32, DisplayMath)> {
    let first = rows.get(start)?;
    if !first.trim_start().starts_with('>') {
        return None;
    }
    let (depth, body) = block_quote(first);
    if depth == 0 || !may_open_display_math(body.trim()) {
        return None;
    }
    let mut stripped = vec![body];
    let limit = (start + MAX_MATH_ROWS + 1).min(rows.len());
    for row in &rows[start + 1..limit] {
        let (row_depth, row_body) = block_quote(row);
        if row_depth != depth {
            break;
        }
        stripped.push(row_body);
    }
    let mut formula = display_math(&stripped, 0, lookahead)?;
    formula.after += start;
    Some((depth, formula))
}

/// Parses display math opening at `rows[start]` if closed in reach (unclosed `\[`/`$$` reverts to
/// prose); newlines act as TeX whitespace, with only `\\` breaking rows.
fn display_math(rows: &[String], start: usize, lookahead: &mut usize) -> Option<DisplayMath> {
    let opening = rows.get(start)?.trim();
    let (mut rest, fence) = if let Some(rest) = opening.strip_prefix("\\[") {
        (rest, Fence::Marked("\\]"))
    } else if opening == "[" {
        ("", Fence::Bare)
    } else if let Some(env) = opening_display_environment(opening) {
        (opening, Fence::Environment(env))
    } else {
        let rest = opening.strip_prefix("$$")?;
        if rest.starts_with('$') {
            return None;
        }
        if rest.trim().is_empty() {
            (rest, Fence::Marked("$$"))
        } else if let Some(end) = find_double_dollar(rest) {
            // Single-line `$$...$$`: if prose follows on the same line, let
            // inline layout render it in place (e.g. `$$x=1$$ and $$y=2$$`),
            // and refuse `$$ prose $$` shell/Makefile mentions.
            let inside = &rest[..end];
            let after = rest[end + 2..].trim();
            if inside.trim().is_empty()
                || (!after.is_empty() && !is_bare_trailing_punctuation(after))
                || (inside.starts_with(char::is_whitespace)
                    && inside.ends_with(char::is_whitespace)
                    && !math::is_written_in_tex(inside))
            {
                return None;
            }
            (rest, Fence::Marked("$$"))
        } else {
            // Multiline `$$` with content on the opening row (such as
            // `$$\begin{aligned}`): reject leading whitespace so prose like
            // `$$ is the shell's own process id` never opens a formula.
            if rest.starts_with(char::is_whitespace) {
                return None;
            }
            (rest, Fence::MultilineDollar)
        }
    };
    let mut source = String::new();
    let mut index = start;
    let mut env_depth = 0usize;
    let mut tail = loop {
        if *lookahead < rest.len() {
            *lookahead = 0;
            return None;
        }
        *lookahead -= rest.len();
        match fence {
            Fence::Marked("\\]") => {
                if let Some(end) = find_display_bracket_close(rest) {
                    source.push_str(&rest[..end]);
                    break rest[end + 2..].trim().to_owned();
                }
            }
            Fence::Marked("$$") => {
                if let Some(end) = find_double_dollar(rest) {
                    source.push_str(&rest[..end]);
                    break rest[end + 2..].trim().to_owned();
                }
            }
            Fence::Marked(_) => {}
            Fence::MultilineDollar => {
                if index > start {
                    if let Some(end) = find_double_dollar(rest) {
                        let after = rest[end + 2..].trim();
                        if !after.is_empty() && !is_bare_trailing_punctuation(after) {
                            return None;
                        }
                        source.push_str(&rest[..end]);
                        break after.to_owned();
                    }
                }
            }
            Fence::Environment(env) => {
                let begin_marker = format!("\\begin{{{env}}}");
                let end_marker = format!("\\end{{{env}}}");
                let mut scan = 0usize;
                let mut closed = None;
                while scan < rest.len() {
                    let next_begin = rest[scan..].find(&begin_marker).map(|at| scan + at);
                    let next_end = rest[scan..].find(&end_marker).map(|at| scan + at);
                    match (next_begin, next_end) {
                        (Some(b), Some(e)) if b < e => {
                            env_depth += 1;
                            scan = b + begin_marker.len();
                        }
                        (_, Some(e)) => {
                            env_depth = env_depth.saturating_sub(1);
                            scan = e + end_marker.len();
                            if env_depth == 0 {
                                closed = Some(scan);
                                break;
                            }
                        }
                        (Some(b), None) => {
                            env_depth += 1;
                            scan = b + begin_marker.len();
                        }
                        (None, None) => break,
                    }
                }
                if let Some(end) = closed {
                    source.push_str(&rest[..end]);
                    break rest[end..].trim().to_owned();
                }
            }
            Fence::Bare if index > start => {
                if let Some(after) = rest.trim().strip_prefix(']') {
                    let after = after.trim();
                    if after.is_empty() || is_bare_trailing_punctuation(after) {
                        break after.to_owned();
                    }
                }
            }
            Fence::Bare => {}
        }
        source.push_str(rest);
        source.push('\n');
        index += 1;
        if index > start.saturating_add(MAX_MATH_ROWS) {
            return None;
        }
        rest = rows.get(index)?;
    };
    // What a writer marked is a formula because they said so, even one holding
    // nothing but `x=y`. What nothing marked has only the mathematics to say
    // it, so a pair of brackets around ordinary prose stays the prose it is.
    if fence == Fence::Bare && !math::is_written_in_tex(&source) {
        return None;
    }
    let mut pieces = math::render(&source, math::Rows::Broken)?;
    if is_bare_trailing_punctuation(&tail) && !pieces.is_empty() {
        pieces.push(math::Piece {
            text: mem::take(&mut tail),
            emphasis: Emphasis::default(),
        });
    }
    Some(DisplayMath {
        pieces,
        tail,
        after: index + 1,
    })
}

/// Lay a displayed formula out: a block of its own, stepped in from the prose,
/// wrapping at the spaces its own spacing rule put between its operators.
fn lay_display_math(
    pieces: &[math::Piece],
    base: Emphasis,
    left: i32,
    maximum_width: i32,
    metrics: &Metrics<'_>,
    lines: &mut Vec<Line>,
) {
    let mut text = String::new();
    let mut spans = Vec::new();
    for piece in pieces {
        push(
            &mut text,
            &mut spans,
            &piece.text,
            base.with(piece.emphasis),
            None,
        );
    }
    if text.is_empty() {
        lines.push(blank_line(metrics, metrics.size));
        return;
    }
    flow_spans(
        &text,
        &spans,
        metrics.size,
        left,
        maximum_width,
        None,
        metrics,
        lines,
    );
}

fn heading(row: &str) -> Option<(u8, &str)> {
    let hashes = row.len() - row.trim_start_matches('#').len();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &row[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    // A closing run is separated from the content by a space or tab.
    // Attached hashes, including escaped ones, belong to the heading text.
    let rest = rest.trim_end();
    let before_hashes = rest.trim_end_matches('#');
    let body = if before_hashes.is_empty() || before_hashes.ends_with([' ', '\t']) {
        before_hashes
    } else {
        rest
    };
    Some((hashes as u8, body.trim()))
}

fn is_thematic_break(row: &str) -> bool {
    let row = row.trim();
    let Some(mark) = row.chars().next().filter(|mark| "-*_".contains(*mark)) else {
        return false;
    };
    row.chars().filter(|character| *character == mark).count() >= 3
        && row
            .chars()
            .all(|character| character == mark || character == ' ')
}

fn block_quote(row: &str) -> (i32, String) {
    let mut depth = 0;
    let mut rest = row;
    while let Some(quoted) = rest.trim_start().strip_prefix('>') {
        depth += 1;
        rest = quoted.strip_prefix(' ').unwrap_or(quoted);
        if depth >= 4 {
            break;
        }
    }
    (depth, rest.to_owned())
}

struct ListItem {
    level: i32,
    marker: String,
    body: String,
}

/// Parses a list item; indent divides by 2 (capped at 6) so both 2-space and 4-space lists produce
/// consistent nesting levels.
fn list_item(row: &str) -> Option<ListItem> {
    let indent = row.len() - row.trim_start_matches(' ').len();
    let level = (indent as i32 / 2).min(6);
    let rest = &row[indent..];
    if let Some(body) = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))
    {
        return Some(ListItem {
            level,
            marker: "\u{2022}".to_owned(),
            body: body.trim_start().to_owned(),
        });
    }
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 || digits > 9 {
        return None;
    }
    let after = &rest[digits..];
    let body = after
        .strip_prefix(". ")
        .or_else(|| after.strip_prefix(") "))?;
    Some(ListItem {
        level,
        marker: format!("{}.", &rest[..digits]),
        body: body.trim_start().to_owned(),
    })
}

fn opening_fence(row: &str) -> Option<char> {
    let row = row.trim_start();
    ['`', '~']
        .into_iter()
        .find(|mark| row.starts_with(&mark.to_string().repeat(3)))
}

fn closes_fence(row: &str, mark: char) -> bool {
    let row = row.trim();
    row.chars().filter(|character| *character == mark).count() >= 3
        && row.chars().all(|character| character == mark)
}

/// Lay the fenced code block opening at `rows[start]` out and answer the row
/// the message continues at.
///
/// A code block keeps its text exactly as it was written — no emphasis is read
/// out of it, and its indentation stands — because that is the whole reason
/// the writer fenced it.
///
/// `starts` says where in the source of `source_len` bytes each row began, so
/// every line of the block can carry the source its whole block was written
/// as. That is what a copy of the block hands over, and it is the source
/// rather than these drawn lines because wrapping has spent the line breaks a
/// paste needs.
#[allow(clippy::too_many_arguments)]
fn lay_code_block(
    rows: &[String],
    starts: &[usize],
    source: &str,
    start: usize,
    mark: char,
    room: Room,
    metrics: &Metrics<'_>,
    lines: &mut Vec<Line>,
) -> usize {
    let source_len = source.len();
    let maximum_width = room.text;
    let opening = rows[start].trim_start();
    let fence_length = opening.chars().take_while(|c| *c == mark).count();
    let is_close = |row: &str| closes_fence(row, mark) && row.trim().len() >= fence_length;
    let info = &opening[fence_length..];
    let is_mermaid = !is_outside_text() && info.trim() == "mermaid";
    let style = metrics.fences;
    let fence = Arc::new(CodeFence {
        language: fence_language(info),
        bar: style.bar,
        control: style.control,
    });
    // The bar's own width: the language and the control beside it, so that a
    // block of one short line is still wide enough to carry them.
    let bar_width = if style.bar > 0 {
        let label = fence.language.as_deref().map_or(0, |language| {
            metrics.measure(language, style.label_size).ceil() as i32 + style.label_inset
        });
        label + style.label_inset * 2 + style.control
    } else {
        0
    };
    let end = (start + 1..rows.len())
        .find(|&row| is_close(&rows[row]))
        .unwrap_or(rows.len());
    let opened = starts
        .get(start + 1)
        .copied()
        .unwrap_or(source_len)
        .min(source_len);
    let closed = starts
        .get(end)
        .map_or(source_len, |at| at.saturating_sub(1))
        .clamp(opened, source_len);
    if is_mermaid {
        if end < rows.len() {
            if let Some(diagram) =
                mermaid::layout(&source[opened..closed], room.for_a_table(), metrics)
            {
                let mut line = blank_line(metrics, metrics.size);
                line.width = diagram.width.max(bar_width.min(room.for_a_table()));
                line.height = diagram.height + style.bar;
                line.decoration = Some(Decoration::Panel(line.width));
                line.code = Some(opened..closed);
                line.fence = Some(FenceLine {
                    fence,
                    head: style.bar,
                    tone: DiffTone::Plain,
                });
                line.diagram = Some(Arc::new(diagram));
                lines.push(line);
                return end + 1;
            }
        }
        let detail = if end == rows.len() {
            metrics.captions.unclosed_chart
        } else {
            metrics.captions.undrawable_chart
        };
        flow(
            detail,
            Emphasis::default(),
            metrics.size,
            0,
            maximum_width,
            None,
            metrics,
            lines,
        );
    }
    let emphasis = Emphasis {
        code: true,
        ..Emphasis::default()
    };
    let (height, baseline) = (metrics.line_box)(metrics.size);
    let room = (maximum_width - PANEL_PADDING * 2).max(1) as f32;
    let is_diff = fence.language.as_deref().is_some_and(|language| {
        ["diff", "patch"]
            .iter()
            .any(|name| language.eq_ignore_ascii_case(name))
    });
    let first = lines.len();
    let mut index = start + 1;
    while index < end {
        let text = &rows[index];
        let tone = if is_diff {
            DiffTone::of(text)
        } else {
            DiffTone::Plain
        };
        let mut previous: Option<Range<usize>> = None;
        for line in wrap_offsets(text, room, |character| {
            (metrics.code_advance)(character, metrics.size)
        }) {
            let drawn = text[line.clone()].to_owned();
            let continuation = continues(previous.as_ref(), &line);
            previous = Some(line);
            let width = metrics.measure_code(&drawn, metrics.size).ceil() as i32;
            let runs = if drawn.is_empty() {
                Vec::new()
            } else {
                vec![Run {
                    range: 0..drawn.len(),
                    emphasis,
                    link: None,
                    x: PANEL_PADDING,
                }]
            };
            lines.push(Line {
                shaped: None,
                runs,
                text: drawn,
                size: metrics.size,
                height,
                baseline,
                width,
                decoration: None,
                code: None,
                diagram: None,
                fence: Some(FenceLine {
                    fence: fence.clone(),
                    head: 0,
                    tone,
                }),
                continuation,
                table: false,
            });
        }
        index += 1;
    }
    // An empty fence still draws its panel, so an answer that opened one does
    // not simply vanish.
    if lines.len() == first {
        lines.push(Line {
            fence: Some(FenceLine {
                fence: fence.clone(),
                head: 0,
                tone: DiffTone::Plain,
            }),
            ..blank_line(metrics, metrics.size)
        });
    }
    // The bar stands in rows the block's first line keeps above its text, so
    // it covers none of the code and adds no line a selection would copy.
    let head = &mut lines[first];
    head.height += style.bar;
    head.baseline += style.bar;
    if let Some(line) = &mut head.fence {
        line.head = style.bar;
    }
    let panel = lines[first..]
        .iter()
        .map(|line| line.width)
        .max()
        .unwrap_or(0)
        .saturating_add(PANEL_PADDING * 2)
        .max(bar_width)
        .min(maximum_width);
    for line in &mut lines[first..] {
        line.width = panel;
        line.decoration = Some(Decoration::Panel(panel));
        line.code = Some(opened..closed);
    }
    // The closing fence belongs to the block; a block left unclosed ends with
    // the message.
    (index + 1).min(rows.len()).max(start + 1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Alignment {
    Left,
    Center,
    Right,
}

fn table_columns(rows: &[String], start: usize) -> Option<Vec<Alignment>> {
    let heading = rows.get(start).filter(|row| row.contains('|'))?;
    let ruled = rows.get(start + 1)?;
    let alignments: Option<Vec<Alignment>> = split_cells(ruled)
        .iter()
        .map(|cell| {
            let cell = cell.trim();
            let dashes = cell.trim_start_matches(':').trim_end_matches(':');
            (!dashes.is_empty() && dashes.chars().all(|character| character == '-')).then(
                || match (cell.starts_with(':'), cell.ends_with(':')) {
                    (true, true) => Alignment::Center,
                    (false, true) => Alignment::Right,
                    _ => Alignment::Left,
                },
            )
        })
        .collect();
    let alignments = alignments?;
    (!alignments.is_empty()
        && alignments.len() <= MAX_TABLE_COLUMNS
        && alignments.len() == split_cells(heading).len())
    .then_some(alignments)
}

/// Splits a table row into cells without outer pipes, keeping `\|` for the inline pass to unescape
/// and ignoring pipes inside inline code spans or inline math.
fn split_cells(row: &str) -> Vec<String> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let row = row.strip_suffix('|').unwrap_or(row);
    let bytes = row.as_bytes();
    let mut cells = vec![String::new()];
    let mut work = row.len().saturating_mul(4).saturating_add(32);
    let mut index = 0;
    while index < row.len() {
        let byte = bytes[index];
        if byte == b'\\' {
            if let Some(end) = backslash_math_end(row, index, &mut work) {
                cells
                    .last_mut()
                    .expect("a cell is always open")
                    .push_str(&row[index..end]);
                index = end;
                continue;
            }
            let step = 1 + row
                .get(index + 1..)
                .and_then(|rest| rest.chars().next())
                .map_or(0, char::len_utf8);
            cells
                .last_mut()
                .expect("a cell is always open")
                .push_str(&row[index..index + step]);
            index += step;
            continue;
        }
        if byte == b'`' {
            if let Some(opening) = run_length(row, index, b'`', &mut work) {
                if let Some(close) = find_run(row, index + opening, b'`', opening, true, &mut work)
                {
                    let end = close + opening;
                    cells
                        .last_mut()
                        .expect("a cell is always open")
                        .push_str(&row[index..end]);
                    index = end;
                    continue;
                }
            }
        }
        if byte == b'$' {
            if let Some((_, end)) = dollar_math_bounds(row, index, &mut work) {
                cells
                    .last_mut()
                    .expect("a cell is always open")
                    .push_str(&row[index..end]);
                index = end;
                continue;
            }
        }
        if byte == b'|' {
            cells.push(String::new());
            index += 1;
            continue;
        }
        let step = next_boundary(row, index);
        cells
            .last_mut()
            .expect("a cell is always open")
            .push_str(&row[index..index + step]);
        index += step;
    }
    cells.iter().map(|cell| cell.trim().to_owned()).collect()
}

/// The text a table's cells are copied apart by. The drawn columns say the
/// same thing in space, but space is not what lands on the clipboard.
const CELL_SEPARATOR: &str = " | ";

fn lay_table(
    rows: &[String],
    start: usize,
    alignments: Vec<Alignment>,
    maximum_width: i32,
    metrics: &Metrics<'_>,
    lines: &mut Vec<Line>,
) -> usize {
    let mut source = vec![split_cells(&rows[start])];
    let mut index = start + 2;
    // Ends the table at the first line without `|` instead of scanning to a blank line, preventing
    // prose immediately following a table from being swallowed into it.
    while index < rows.len() && rows[index].contains('|') {
        source.push(split_cells(&rows[index]));
        index += 1;
    }
    // Every row is read as the heading's own width: a short row leaves its
    // last columns empty and a long one has its overflow folded into the last
    // column it fits, so no cell is silently dropped.
    let count = alignments.len();
    let cells: Vec<Vec<String>> = source
        .into_iter()
        .map(|row| {
            let mut row = row;
            if row.len() > count {
                let folded = row.split_off(count).join(CELL_SEPARATOR);
                if let Some(last) = row.last_mut() {
                    last.push_str(CELL_SEPARATOR);
                    last.push_str(&folded);
                }
            }
            row.resize(count, String::new());
            row
        })
        .collect();
    let widths = column_widths(&cells, maximum_width, metrics);
    let table = widths.iter().sum::<i32>() + COLUMN_GAP * (count as i32 - 1) + CELL_PADDING * 2;
    let mut x = Vec::with_capacity(count);
    let mut column = CELL_PADDING;
    for width in &widths {
        x.push(column);
        column += width + COLUMN_GAP;
    }
    for (row, cells) in cells.iter().enumerate() {
        let heading = row == 0;
        let laid = lay_table_row(cells, &widths, &x, &alignments, heading, metrics);
        let last = laid.len().saturating_sub(1);
        for (offset, mut line) in laid.into_iter().enumerate() {
            line.width = table;
            // The space over a row goes to its first line and the space under
            // it to its last, so a cell that wrapped keeps its own lines
            // tight while the row stands clear of the rows around it.
            if offset == 0 {
                line.height += CELL_ROOM;
                line.baseline += CELL_ROOM;
            }
            if offset == last {
                line.height += CELL_ROOM;
            }
            if heading && offset == last {
                line.height += UNDERLINE_ROOM;
                line.decoration = Some(Decoration::Underline(table));
            } else if row % 2 == 1 {
                // Alternating row bands (`row % 2 == 1` after the underlined heading row 0)
                // visually bind wrapped multi-line cells without drawing rules between every row.
                line.decoration = Some(Decoration::Band(table));
            }
            lines.push(line);
        }
    }
    index
}

/// Fair-share column sizing: narrow columns keep their natural width while wider ones share
/// remaining space equally, floored at [`MINIMUM_COLUMN`] (overflowing rather than wrapping 1
/// char/line).
fn column_widths(cells: &[Vec<String>], maximum_width: i32, metrics: &Metrics<'_>) -> Vec<i32> {
    let count = cells.first().map_or(0, Vec::len);
    let mut natural: Vec<i32> = (0..count)
        .map(|column| {
            cells
                .iter()
                .map(|row| {
                    let (text, _) = inline(&row[column], Emphasis::default());
                    metrics.measure(&text, metrics.size).ceil() as i32
                })
                .max()
                .unwrap_or(0)
                .max(1)
        })
        .collect();
    let gaps = COLUMN_GAP * (count as i32 - 1).max(0) + CELL_PADDING * 2;
    let room = (maximum_width - gaps).max(count as i32);
    if natural.iter().sum::<i32>() <= room {
        return natural;
    }
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by_key(|column| natural[*column]);
    let mut free = room;
    let mut sharing = count as i32;
    for column in order {
        // Once the floor is what columns are being given, there is no free
        // room left to divide and every share left is that floor.
        let share = (free / sharing).max(MINIMUM_COLUMN);
        natural[column] = natural[column].min(share);
        free -= natural[column];
        sharing -= 1;
    }
    natural
}

struct WrappedCell {
    text: String,
    spans: Vec<Span>,
    lines: Vec<Range<usize>>,
}

fn lay_table_row(
    cells: &[String],
    widths: &[i32],
    x: &[i32],
    alignments: &[Alignment],
    heading: bool,
    metrics: &Metrics<'_>,
) -> Vec<Line> {
    let base = Emphasis {
        bold: heading,
        ..Emphasis::default()
    };
    let (height, baseline) = (metrics.line_box)(metrics.size);
    let wrapped: Vec<WrappedCell> = cells
        .iter()
        .zip(widths)
        .map(|(cell, width)| {
            let (text, spans) = inline(cell, base);
            let lines = wrap_offsets(&text, *width as f32, |character| {
                (metrics.advance)(character, metrics.size)
            });
            WrappedCell { text, spans, lines }
        })
        .collect();
    let depth = wrapped
        .iter()
        .map(|cell| cell.lines.len())
        .max()
        .unwrap_or(1);
    let mut span_cursors = vec![0; wrapped.len()];
    let mut output = Vec::with_capacity(depth);
    for offset in 0..depth {
        let mut line = Line {
            shaped: None,
            text: String::new(),
            runs: Vec::new(),
            size: metrics.size,
            height,
            baseline,
            width: 0,
            decoration: None,
            code: None,
            diagram: None,
            fence: None,
            continuation: false,
            table: true,
        };
        for (column, cell) in wrapped.iter().enumerate() {
            if column > 0 {
                line.text.push_str(CELL_SEPARATOR);
            }
            let Some(range) = cell.lines.get(offset) else {
                continue;
            };
            let drawn = &cell.text[range.clone()];
            let indent = match alignments.get(column).copied().unwrap_or(Alignment::Left) {
                Alignment::Left => 0,
                Alignment::Center => {
                    (widths[column] - metrics.measure(drawn, metrics.size).ceil() as i32).max(0) / 2
                }
                Alignment::Right => {
                    (widths[column] - metrics.measure(drawn, metrics.size).ceil() as i32).max(0)
                }
            };
            let start = line.text.len();
            line.text.push_str(drawn);
            let mut pen = (x[column] + indent) as f32;
            visit_sliced_spans(&cell.spans, range, &mut span_cursors[column], |span| {
                let range = start + span.range.start..start + span.range.end;
                let width = metrics.measure(&line.text[range.clone()], metrics.size);
                line.runs.push(Run {
                    range,
                    emphasis: span.emphasis,
                    link: span.link,
                    x: pen.round() as i32,
                });
                pen += width;
            });
        }
        output.push(line);
    }
    output
}

/// Parses inline markdown into plain text plus ordered, non-overlapping spans covering the entire
/// output so callers can walk them directly.
fn inline(source: &str, base: Emphasis) -> (String, Vec<Span>) {
    let limit = source
        .len()
        .saturating_mul(INLINE_PARSE_WORK_FACTOR)
        .saturating_add(64);
    inline_with_work_limit(source, base, limit).0
}

fn inline_with_work_limit(
    source: &str,
    base: Emphasis,
    limit: usize,
) -> ((String, Vec<Span>), usize) {
    let mut text = String::with_capacity(source.len());
    let mut spans = Vec::new();
    let mut remaining = limit;
    write_inline(source, base, None, 0, &mut remaining, &mut text, &mut spans);
    ((text, spans), limit.saturating_sub(remaining))
}

/// One piece of visible inline text and everything the renderer needs to know
/// about it. Link destinations live beside emphasis rather than inside it:
/// they describe an action over the glyphs, not a way those glyphs are shaped.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Span {
    range: Range<usize>,
    emphasis: Emphasis,
    link: Option<Link>,
}

fn write_inline(
    source: &str,
    base: Emphasis,
    link: Option<Link>,
    depth: u8,
    work: &mut usize,
    text: &mut String,
    spans: &mut Vec<Span>,
) {
    let bytes = source.as_bytes();
    let mut plain = 0;
    let mut index = 0;
    while index < source.len() {
        let mark = bytes[index];
        let taken = match mark {
            b'\\' => inline_math(source, index, work).or_else(|| escape(source, index)),
            b'$' => dollar_math(source, index, work),
            b'`' => code_span(source, index, work),
            b'~' | b'*' | b'_' => emphasized(source, index, depth, work),
            b'[' => inline_link(source, index, depth, work),
            // An address inside a link labels that link's destination rather
            // than itself, so the two spellings of a bare address are read
            // only where there is no link around them to disagree with.
            b'<' if link.is_none() => angle_address(source, index, work),
            b'h' | b'H' if link.is_none() => bare_address(source, index, work),
            _ => None,
        };
        let Some(taken) = taken else {
            index += next_boundary(source, index);
            continue;
        };
        push(text, spans, &source[plain..index], base, link.as_ref());
        let emphasis = base.with(taken.emphasis);
        let link = taken
            .link
            .map(|(kind, destination)| Link {
                kind,
                destination: Arc::from(destination),
            })
            .or_else(|| link.clone());
        match taken.content {
            Content::Literal(literal) => push(text, spans, literal, emphasis, link.as_ref()),
            Content::Nested(nested) => {
                write_inline(nested, emphasis, link, depth + 1, work, text, spans)
            }
            Content::Math(pieces) => {
                for piece in &pieces {
                    push(
                        text,
                        spans,
                        &piece.text,
                        emphasis.with(piece.emphasis),
                        link.as_ref(),
                    );
                }
            }
        }
        index = taken.end;
        plain = index;
    }
    push(text, spans, &source[plain..], base, link.as_ref());
}

struct Taken<'a> {
    content: Content<'a>,
    emphasis: Emphasis,
    /// The destination this piece labels, or `None` when it inherits the link
    /// around it (which ordinary emphasis inside a link does).
    link: Option<(LinkKind, &'a str)>,
    /// The byte of the source just past everything this piece consumed.
    end: usize,
}

enum Content<'a> {
    /// Text that carries no further markdown: an escaped character, or a code
    /// span, inside which markdown is exactly the text it looks like.
    Literal(&'a str),
    Nested(&'a str),
    /// Mathematics, already read into the pieces it draws as. Each piece says
    /// how it is drawn, so a formula inside a bold sentence is bold as well as
    /// slanted where it names something.
    Math(Vec<math::Piece>),
}

/// Parses inline `\(...\)` or `\[...\]` before `escape` since `\(v\)` is normally math; unclosed
/// openers fall back to `escape` so lone `\[` stays a literal bracket.
fn inline_math<'a>(source: &'a str, index: usize, work: &mut usize) -> Option<Taken<'a>> {
    let end = backslash_math_end(source, index, work)?;
    Some(Taken {
        content: Content::Math(math::render(
            &source[index + 2..end - 2],
            math::Rows::Joined,
        )?),
        emphasis: Emphasis::default(),
        link: None,
        end,
    })
}

/// Past-the-end byte of an inline `\(...\)` or `\[...\]` span opening at
/// `index`, skipping `\\)` / `\\]` where the backslash belongs to `\\`.
fn backslash_math_end(source: &str, index: usize, work: &mut usize) -> Option<usize> {
    let close_char = match source.as_bytes().get(index + 1)? {
        b'(' => b')',
        b'[' => b']',
        _ => return None,
    };
    let close = find_math_closing(source, index + 2, close_char, work)?;
    Some(close + 2)
}

/// Find the first unescaped `\)` or `\]` at or after `from`, debiting every
/// inspected byte from `work`.
fn find_math_closing(source: &str, from: usize, close_char: u8, work: &mut usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut index = from;
    let mut backslashes = 0usize;
    while index + 1 < bytes.len() {
        if *work == 0 {
            return None;
        }
        *work -= 1;
        if bytes[index] == b'\\' {
            if bytes[index + 1] == close_char && backslashes.is_multiple_of(2) {
                return Some(index);
            }
            backslashes += 1;
        } else {
            backslashes = 0;
        }
        index += 1;
    }
    None
}

/// Parses inline `$ ... $` or `$$ ... $$`; if [`math::render`] refuses a valid span (e.g.,
/// `$\sqrt[q]{x}$`), keeps it literal so Markdown does not unescape or italicize the TeX.
fn dollar_math<'a>(source: &'a str, index: usize, work: &mut usize) -> Option<Taken<'a>> {
    let (inside, end) = dollar_math_bounds(source, index, work)?;
    let content = match math::render(inside, math::Rows::Joined) {
        Some(pieces) => Content::Math(pieces),
        None => Content::Literal(&source[index..end]),
    };
    Some(Taken {
        content,
        emphasis: Emphasis::default(),
        link: None,
        end,
    })
}

fn dollar_math_bounds<'a>(
    source: &'a str,
    index: usize,
    work: &mut usize,
) -> Option<(&'a str, usize)> {
    let bytes = source.as_bytes();
    if index > 0 && bytes[index - 1] == b'$' {
        return None;
    }
    let run = run_length(source, index, b'$', work)?;
    if run > 2 {
        return None;
    }
    if run == 2 {
        return inline_double_dollar_bounds(source, index, work);
    }
    if source[..index]
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric)
    {
        return None;
    }
    let after_open = source.get(index + 1..)?.chars().next()?;
    if after_open.is_whitespace() {
        return None;
    }
    let mut pos = index + 1;
    let mut backslashes = 0usize;
    while pos < bytes.len() {
        let step = next_boundary(source, pos);
        if *work < step {
            *work = 0;
            return None;
        }
        *work -= step;
        let byte = bytes[pos];
        if byte == b'\\' {
            backslashes += 1;
            pos += 1;
            continue;
        }
        let escaped = backslashes % 2 == 1;
        backslashes = 0;
        if !escaped && byte == b'`' {
            return None;
        }
        if !escaped && byte == b'$' {
            if bytes.get(pos + 1) == Some(&b'$') {
                return None;
            }
            let before_close = source[..pos].chars().next_back();
            let after_close = source[pos + 1..].chars().next();
            let valid_close = before_close.is_some_and(|character| !character.is_whitespace())
                && !after_close.is_some_and(char::is_alphanumeric);
            if !valid_close {
                return None;
            }
            let inside = &source[index + 1..pos];
            if looks_like_prose_between_dollars(inside) {
                return None;
            }
            return Some((inside, pos + 1));
        }
        pos += step;
    }
    None
}

fn inline_double_dollar_bounds<'a>(
    source: &'a str,
    index: usize,
    work: &mut usize,
) -> Option<(&'a str, usize)> {
    let bytes = source.as_bytes();
    let mut pos = index + 2;
    let mut backslashes = 0usize;
    while pos < bytes.len() {
        let step = next_boundary(source, pos);
        if *work < step {
            *work = 0;
            return None;
        }
        *work -= step;
        let byte = bytes[pos];
        if byte == b'\\' {
            backslashes += 1;
            pos += 1;
            continue;
        }
        let escaped = backslashes % 2 == 1;
        backslashes = 0;
        if !escaped && byte == b'`' {
            return None;
        }
        if !escaped && byte == b'$' {
            let mut run = 1;
            while pos + run < bytes.len() && bytes[pos + run] == b'$' {
                if *work == 0 {
                    return None;
                }
                *work -= 1;
                run += 1;
            }
            if run == 2 {
                let inside = &source[index + 2..pos];
                if inside.trim().is_empty() {
                    return None;
                }
                if inside.starts_with(char::is_whitespace)
                    && inside.ends_with(char::is_whitespace)
                    && !math::is_written_in_tex(inside)
                {
                    return None;
                }
                return Some((inside, pos + 2));
            }
            pos += run;
            continue;
        }
        pos += step;
    }
    None
}

/// Whether `inside` is multi-word plain prose with no mathematical notation at
/// all (for instance `echo $HOME matches foo$`), which should stay literal.
fn looks_like_prose_between_dollars(inside: &str) -> bool {
    if !inside.chars().any(char::is_whitespace) {
        return false;
    }
    if inside
        .chars()
        .any(|character| !character.is_ascii_alphabetic() && !character.is_whitespace())
    {
        return false;
    }
    inside.split_whitespace().any(|word| word.len() > 1)
}

/// The backslash escape at `index`, while there is one. Only punctuation can
/// be escaped, so a backslash in front of a word stays the backslash it is.
fn escape(source: &str, index: usize) -> Option<Taken<'_>> {
    let rest = source.get(index + 1..)?;
    let escaped = rest.chars().next().filter(char::is_ascii_punctuation)?;
    Some(Taken {
        content: Content::Literal(&rest[..escaped.len_utf8()]),
        emphasis: Emphasis::default(),
        link: None,
        end: index + 1 + escaped.len_utf8(),
    })
}

/// The code span opening at `index`, while it is closed by a backtick run of
/// its own length — which is how a span holds a backtick of its own.
fn code_span<'a>(source: &'a str, index: usize, work: &mut usize) -> Option<Taken<'a>> {
    let opening = run_length(source, index, b'`', work)?;
    let close = find_run(source, index + opening, b'`', opening, true, work)?;
    let inside = &source[index + opening..close];
    // A span padded with one space on both sides gives them up, which is how
    // markdown writes a span that starts or ends with a backtick.
    let inside = inside
        .strip_prefix(' ')
        .and_then(|inside| inside.strip_suffix(' '))
        .filter(|inside| !inside.trim().is_empty())
        .unwrap_or(inside);
    Some(Taken {
        content: Content::Literal(inside),
        emphasis: Emphasis {
            code: true,
            ..Emphasis::default()
        },
        link: None,
        end: close + opening,
    })
}

/// Matches an inline emphasis span on the same line, preferring an exact closing-run length before
/// a longer one so `*a **b** c*` does not stop early at `**`.
fn emphasized<'a>(source: &'a str, index: usize, depth: u8, work: &mut usize) -> Option<Taken<'a>> {
    if depth >= MAXIMUM_NESTING {
        return None;
    }
    let bytes = source.as_bytes();
    let mark = bytes[index];
    let run = run_length(source, index, mark, work)?;
    let length = if mark == b'~' {
        // Only `~~` strikes text out; a single `~` is the character it looks
        // like, which is what a path or an approximation is written with.
        if run < 2 {
            return None;
        }
        2
    } else {
        run.min(3)
    };
    let after = source[index + length..].chars().next()?;
    if after.is_whitespace() {
        return None;
    }
    // `_` binds only at the edges of a word, so `snake_case_names` keep their
    // underscores instead of becoming emphasis.
    if mark == b'_'
        && source[..index]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
    {
        return None;
    }
    let close = find_run(source, index + length, mark, length, mark != b'_', work)?;
    let inside = &source[index + length..close];
    if inside.is_empty() {
        return None;
    }
    let emphasis = match (mark, length) {
        (b'~', _) => Emphasis {
            struck: true,
            ..Emphasis::default()
        },
        (_, 1) => Emphasis {
            italic: true,
            ..Emphasis::default()
        },
        (_, 2) => Emphasis {
            bold: true,
            ..Emphasis::default()
        },
        _ => Emphasis {
            bold: true,
            italic: true,
            ..Emphasis::default()
        },
    };
    Some(Taken {
        content: Content::Nested(inside),
        emphasis,
        link: None,
        end: close + length,
    })
}

/// Parses an inline link on the same row, keeping unsupported destinations literal so unactionable
/// links never look clickable; allows `<...>` destinations for paths with spaces.
fn inline_link<'a>(
    source: &'a str,
    index: usize,
    depth: u8,
    work: &mut usize,
) -> Option<Taken<'a>> {
    if depth >= MAXIMUM_NESTING || source[..index].ends_with('!') {
        return None;
    }
    let label_end = find_inline_pattern(source, index + 1, b"](", work)?;
    let destination_start = label_end + 2;
    let destination_end = inline_destination_end(source, destination_start, work)?;
    let label = &source[index + 1..label_end];
    if label.is_empty() {
        return None;
    }
    let raw = source[destination_start..destination_end].trim();
    let destination = match (raw.strip_prefix('<'), raw.strip_suffix('>')) {
        (Some(without_left), Some(_)) => without_left.strip_suffix('>')?,
        (None, None) => raw,
        _ => return None,
    };
    let kind = link_kind(destination)?;
    Some(Taken {
        content: Content::Nested(label),
        emphasis: Emphasis::default(),
        link: Some((kind, destination)),
        end: destination_end + 1,
    })
}

/// Scan a destination once, charging every inspected byte to the inline budget.
/// Keep the first close for malformed, unbalanced bare addresses, as before.
fn inline_destination_end(source: &str, from: usize, work: &mut usize) -> Option<usize> {
    let mut started = false;
    let mut angle = false;
    let mut angle_closed = false;
    let mut trailing_whitespace = false;
    let mut parentheses = 0usize;
    let mut first_close = None;
    for (offset, character) in source[from..].char_indices() {
        let bytes = character.len_utf8();
        if *work < bytes {
            *work = 0;
            return None;
        }
        *work -= bytes;
        let index = from + offset;
        if !started {
            if character.is_whitespace() {
                continue;
            }
            started = true;
            angle = character == '<';
            if angle {
                continue;
            }
        }
        if angle {
            if !angle_closed {
                angle_closed = character == '>';
            } else if character == ')' {
                return Some(index);
            } else if !character.is_whitespace() {
                return None;
            }
            continue;
        }
        if character.is_whitespace() {
            trailing_whitespace = true;
            continue;
        }
        if trailing_whitespace {
            return if character == ')' && parentheses == 0 {
                Some(index)
            } else {
                first_close
            };
        }
        match character {
            '(' => parentheses += 1,
            ')' => {
                first_close.get_or_insert(index);
                if parentheses == 0 {
                    return Some(index);
                }
                parentheses -= 1;
            }
            _ => {}
        }
    }
    if angle {
        None
    } else {
        first_close
    }
}

fn angle_address<'a>(source: &'a str, index: usize, work: &mut usize) -> Option<Taken<'a>> {
    // Prose is full of `<`, and a scan for the `>` that may not be there is
    // the one thing this must not spend on every one of them. What opens no
    // scheme is the character it looks like, decided from the bytes at hand.
    web_address_body(source.get(index + 1..)?)?;
    let close = find_inline_byte(source, index + 1, b'>', work)?;
    let address = &source[index + 1..close];
    if !matches!(link_kind(address), Some(LinkKind::Web)) {
        return None;
    }
    Some(Taken {
        content: Content::Literal(address),
        emphasis: Emphasis::default(),
        link: Some((LinkKind::Web, address)),
        end: close + 1,
    })
}

/// Parses a bare URL stopping at spaces while returning trailing sentence punctuation and unmatched
/// closing brackets to prose; drawn text matches the exact destination.
fn bare_address<'a>(source: &'a str, index: usize, work: &mut usize) -> Option<Taken<'a>> {
    if *work == 0 {
        return None;
    }
    let rest = &source[index..];
    web_address_body(rest)?;
    // An address begins a word. Anything else with `http` inside it — a
    // longer word, a path, an address already being read — is that thing.
    if source[..index]
        .chars()
        .next_back()
        .is_some_and(|before| before.is_alphanumeric() || "/:._-@~%+&=?#".contains(before))
    {
        return None;
    }
    let end = bare_address_end(rest, work)?;
    // What is left after the sentence takes its punctuation back is the
    // address, and it is that which has to be short enough to retain — a
    // sentence may end in more brackets than a destination is long.
    let mut address = &rest[..end];
    // Counts net excess closing brackets once and spends them while trimming to stay linear,
    // avoiding quadratic rescanning on bracket-heavy messages.
    let (mut parentheses, mut brackets) = address.chars().fold(
        (0isize, 0isize),
        |(parentheses, brackets), character| match character {
            '(' => (parentheses - 1, brackets),
            ')' => (parentheses + 1, brackets),
            '[' => (parentheses, brackets - 1),
            ']' => (parentheses, brackets + 1),
            _ => (parentheses, brackets),
        },
    );
    while let Some(last) = address.chars().next_back() {
        let sentences = match last {
            '.' | ',' | ':' | ';' | '!' | '?' | '"' | '\'' | '*' | '_' | '~' => true,
            ')' => parentheses > 0,
            ']' => brackets > 0,
            _ => false,
        };
        if !sentences {
            break;
        }
        match last {
            ')' => parentheses -= 1,
            ']' => brackets -= 1,
            _ => {}
        }
        address = &address[..address.len() - last.len_utf8()];
    }
    if !matches!(link_kind(address), Some(LinkKind::Web)) {
        return None;
    }
    Some(Taken {
        content: Content::Literal(address),
        emphasis: Emphasis::default(),
        link: Some((LinkKind::Web, address)),
        end: index + address.len(),
    })
}

/// Spend the scan's byte budget before advancing over each address character.
/// One decoded delimiter or rejected character may be inspected past it.
fn bare_address_end(rest: &str, work: &mut usize) -> Option<usize> {
    if *work == 0 {
        return None;
    }
    for (offset, character) in rest.char_indices() {
        #[cfg(test)]
        BARE_ADDRESS_VISITS.with(|visits| visits.set(visits.get() + 1));
        if character.is_whitespace() || character.is_control() || character == '<' {
            return Some(offset);
        }
        let bytes = character.len_utf8();
        if *work < bytes {
            *work = 0;
            return None;
        }
        *work -= bytes;
    }
    Some(rest.len())
}

#[cfg(test)]
std::thread_local! {
    static BARE_ADDRESS_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn take_bare_address_visits() -> usize {
    BARE_ADDRESS_VISITS.with(|visits| visits.replace(0))
}

std::thread_local! {
    /// Whether the layout running on this thread treats its source as outside
    /// text. Only [`outside_text`] sets it.
    static OUTSIDE_TEXT: Cell<bool> = const { Cell::new(false) };
}

fn is_outside_text() -> bool {
    OUTSIDE_TEXT.with(Cell::get)
}

/// Runs `lay_out` in untrusted/quarantined mode: suppresses all links, keeps `mermaid` blocks as
/// code, and renders hidden/control chars as code points so drawn text is exact.
pub fn outside_text<R>(lay_out: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            OUTSIDE_TEXT.with(|flag| flag.set(self.0));
        }
    }
    let _restore = Restore(OUTSIDE_TEXT.with(|flag| flag.replace(true)));
    lay_out()
}

/// Classifies `destination` into disjoint opener schemes (source path without scheme, strict
/// `chat:` identity, wishlist, or web URL); always `None` inside [`outside_text`].
fn link_kind(destination: &str) -> Option<LinkKind> {
    if is_outside_text() {
        return None;
    }
    if destination.len() > MAX_LINK_TARGET_BYTES {
        return None;
    }
    // Before a source position, which a scheme-like word followed by a
    // number could otherwise pass for.
    if wishlist_link_entry(destination).is_some() {
        return Some(LinkKind::Wishlist);
    }
    if is_source_file_line(destination) {
        return Some(LinkKind::Source);
    }
    if chat_link_identity(destination).is_some() {
        return Some(LinkKind::Chat);
    }
    is_web_address(destination).then_some(LinkKind::Web)
}

/// Lexical, allocation-free check for canonical `chat:IDENTITY`; existence is checked lazily on
/// click so old transcripts remain readable after a target chat is deleted.
pub fn chat_link_identity(destination: &str) -> Option<&str> {
    let identity = destination.strip_prefix("chat:")?;
    crate::is_chat_identity(identity).then_some(identity)
}

/// The wishlist entry named by `destination`, while it is the exact word an
/// entry is copied as. Like a chat link, whether the entry still stands is
/// asked only when the reader clicks.
pub fn wishlist_link_entry(destination: &str) -> Option<&str> {
    crate::ids::wishlist_referenced_id(destination)
}

/// Returns whether destination is a valid http/https URL; all other schemes are rejected so
/// transcript text cannot choose a local program to launch on click.
pub fn is_web_address(destination: &str) -> bool {
    let Some(body) = web_address_body(destination) else {
        return false;
    };
    body.chars()
        .next()
        .is_some_and(|start| start.is_alphanumeric() || start == '[')
        && !destination
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
}

fn web_address_body(destination: &str) -> Option<&str> {
    ["https://", "http://"].into_iter().find_map(|scheme| {
        destination
            .as_bytes()
            .get(..scheme.len())
            .is_some_and(|opening| opening.eq_ignore_ascii_case(scheme.as_bytes()))
            .then(|| &destination[scheme.len()..])
    })
}

/// Lexically validates Mutator source links (existence is checked only on click so deleted
/// worktrees stay readable): rejects final components containing `:`, resolves relative paths
/// against the writing chat, and strips `file://` only for absolute `file:///...` paths (never
/// `file://host/...`).
pub fn strip_local_file_scheme(destination: &str) -> Option<&str> {
    let rest = destination
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"))
        .then(|| &destination[7..])?;
    rest.starts_with('/').then_some(rest)
}

/// Parse a GitHub-style `#L<start>` or `#L<start>-L<end>` (or `#L<start>-<end>`)
/// line anchor, returning the 1-based start line.
pub fn parse_github_line_anchor(anchor: &str) -> Option<usize> {
    if let Some((start, end)) = anchor.split_once('-') {
        let start = start.parse::<usize>().ok().filter(|line| *line > 0)?;
        let end = end
            .strip_prefix('L')
            .unwrap_or(end)
            .parse::<usize>()
            .ok()
            .filter(|line| *line >= start)?;
        let _ = end;
        Some(start)
    } else {
        anchor.parse::<usize>().ok().filter(|line| *line > 0)
    }
}

fn is_source_file_line(destination: &str) -> bool {
    if destination.contains(['\0', '\n', '\r']) {
        return false;
    }
    let destination = match strip_local_file_scheme(destination) {
        Some(path) => path,
        None if destination.contains("://") => return false,
        None => destination,
    };
    if let Some((path, line)) = destination.rsplit_once("#L") {
        let path = Path::new(path);
        return !path.as_os_str().is_empty()
            && (path.is_absolute() || stays_below(path))
            && parse_github_line_anchor(line).is_some();
    }
    if !destination.starts_with('/') {
        return is_relative_file(destination);
    }
    match destination.rsplit_once(':') {
        Some((_, line)) => line.parse::<usize>().is_ok_and(|line| line > 0),
        None => true,
    }
}

/// Returns whether relative destination looks like a file path (has a directory or extension so
/// prose like `[above](above)` is excluded), contains no `:` or `#`, and does not climb out of its
/// base.
fn is_relative_file(destination: &str) -> bool {
    let path = Path::new(destination);
    !destination.contains([':', '#'])
        && !destination.ends_with('/')
        && stays_below(path)
        && path
            .components()
            .any(|component| matches!(component, Component::Normal(_)))
        && (destination.contains('/')
            || path
                .extension()
                .is_some_and(|extension| !extension.is_empty()))
}

fn stays_below(path: &Path) -> bool {
    path.is_relative()
        && path
            .components()
            .all(|component| matches!(component, Component::CurDir | Component::Normal(_)))
}

fn run_length(source: &str, index: usize, mark: u8, work: &mut usize) -> Option<usize> {
    // Cap scan at allowance + 1 and charge all scanned bytes so long delimiter runs stay linear.
    let allowance = *work;
    let run = source.as_bytes()[index..]
        .iter()
        .take(allowance.saturating_add(1))
        .take_while(|byte| **byte == mark)
        .count();
    if run > allowance {
        *work = 0;
        return None;
    }
    *work -= run;
    Some(run)
}

/// Finds the closing run of `mark` after `from`, preferring an exact `length` match so the
/// innermost span wins. When `flanked`, requires non-whitespace before the run and, for `_`, a word
/// boundary behind it so mid-sentence underscores do not close spans.
fn find_run(
    source: &str,
    from: usize,
    mark: u8,
    length: usize,
    flanked: bool,
    work: &mut usize,
) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut index = from;
    let mut longer = None;
    let skip_nested = mark != b'`';
    while index < source.len() {
        let byte = bytes[index];
        if skip_nested {
            // An emphasis span must not close on punctuation inside an escape,
            // a code span, or an inline formula (e.g. `*note: $a*b$*` or
            // `_for \(x_{n+1}\)_`).
            if byte == b'\\' {
                if let Some(end) = backslash_math_end(source, index, work) {
                    index = end;
                    continue;
                }
                if let Some(escaped) = escape(source, index) {
                    let step = escaped.end - index;
                    if *work < step {
                        return None;
                    }
                    *work -= step;
                    index = escaped.end;
                    continue;
                }
            } else if byte == b'`' {
                if let Some(opening) = run_length(source, index, b'`', work) {
                    if let Some(close) =
                        find_run(source, index + opening, b'`', opening, true, work)
                    {
                        index = close + opening;
                        continue;
                    }
                }
            } else if byte == b'$' {
                if let Some((_, end)) = dollar_math_bounds(source, index, work) {
                    index = end;
                    continue;
                }
            }
        }
        let step = next_boundary(source, index);
        if byte != mark {
            if *work < step {
                return None;
            }
            *work -= step;
            index += step;
            continue;
        }
        let run = run_length(source, index, mark, work)?;
        let closes = run >= length
            && (!flanked
                || (!source[..index]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace)
                    && (mark != b'_'
                        || !source[index + run..]
                            .chars()
                            .next()
                            .is_some_and(char::is_alphanumeric))));
        if closes {
            if run == length {
                return Some(index);
            }
            longer.get_or_insert(index);
        }
        index += run;
    }
    longer
}

fn find_inline_byte(source: &str, from: usize, needle: u8, work: &mut usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut index = from;
    while index < bytes.len() {
        if *work == 0 {
            return None;
        }
        *work -= 1;
        if bytes[index] == needle {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn find_inline_pattern(
    source: &str,
    from: usize,
    needle: &[u8],
    work: &mut usize,
) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut index = from;
    while index.saturating_add(needle.len()) <= bytes.len() {
        if *work == 0 {
            return None;
        }
        *work -= 1;
        if bytes[index..].starts_with(needle) {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn next_boundary(source: &str, index: usize) -> usize {
    source[index..].chars().next().map_or(1, char::len_utf8)
}

/// Append `piece` to `text` as a span drawn with `emphasis`, joining it to the
/// span before it when they are drawn the same way.
fn push(
    text: &mut String,
    spans: &mut Vec<Span>,
    piece: &str,
    emphasis: Emphasis,
    link: Option<&Link>,
) {
    if piece.is_empty() {
        return;
    }
    let start = text.len();
    text.push_str(piece);
    if let Some(last) = spans.last_mut() {
        if last.emphasis == emphasis && last.link.as_ref() == link && last.range.end == start {
            last.range.end = text.len();
            return;
        }
    }
    spans.push(Span {
        range: start..text.len(),
        emphasis,
        link: link.cloned(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test font metric: 4 columns per character at body size (16.0), scaling linearly; emphasis is
    /// weightless to match the window where one face is emboldened and slanted in place.
    const CHARACTER: f32 = 4.0;
    const BODY: f32 = 16.0;

    fn metrics() -> Metrics<'static> {
        Metrics {
            size: BODY,
            advance: &|_, size| CHARACTER * size / BODY,
            code_advance: &|_, size| CHARACTER * size / BODY,
            line_box: &|size| ((size * 1.375).round() as i32, size.round() as i32),
            fences: FenceStyle::default(),
            captions: Captions::default(),
        }
    }

    fn laid(source: &str, width: i32) -> Vec<Line> {
        layout(source, Room::of(width), &metrics())
    }

    fn drawn(line: &Line) -> Vec<(&str, Emphasis)> {
        line.runs
            .iter()
            .map(|run| (&line.text[run.range.clone()], run.emphasis))
            .collect()
    }

    fn linked(line: &Line) -> Vec<(&str, LinkKind, &str)> {
        line.runs
            .iter()
            .filter_map(|run| {
                let link = run.link.as_ref()?;
                Some((&line.text[run.range.clone()], link.kind, &*link.destination))
            })
            .collect()
    }

    fn bold() -> Emphasis {
        Emphasis {
            bold: true,
            ..Emphasis::default()
        }
    }

    fn italic() -> Emphasis {
        Emphasis {
            italic: true,
            ..Emphasis::default()
        }
    }

    #[test]
    fn the_three_emphasis_spellings_leave_their_punctuation_behind() {
        let lines = laid("a *one* **two** ***three*** b", 4000);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "a one two three b");
        assert_eq!(
            drawn(&lines[0]),
            vec![
                ("a ", Emphasis::default()),
                ("one", italic()),
                (" ", Emphasis::default()),
                ("two", bold()),
                (" ", Emphasis::default()),
                (
                    "three",
                    Emphasis {
                        bold: true,
                        italic: true,
                        ..Emphasis::default()
                    }
                ),
                (" b", Emphasis::default()),
            ]
        );
    }

    #[test]
    fn emphasis_nests_rather_than_stopping_at_the_first_marker_it_meets() {
        let lines = laid("*a **b** c*", 4000);
        assert_eq!(lines[0].text, "a b c");
        assert_eq!(
            drawn(&lines[0]),
            vec![
                ("a ", italic()),
                (
                    "b",
                    Emphasis {
                        bold: true,
                        italic: true,
                        ..Emphasis::default()
                    }
                ),
                (" c", italic()),
            ],
            "the inner span is drawn both ways and the sentence around it stays italic"
        );
        assert_eq!(
            drawn(&laid("**a *b* c**", 4000)[0]),
            vec![
                ("a ", bold()),
                (
                    "b",
                    Emphasis {
                        bold: true,
                        italic: true,
                        ..Emphasis::default()
                    }
                ),
                (" c", bold()),
            ]
        );
    }

    #[test]
    fn a_marker_that_opens_or_closes_nothing_is_the_character_it_looks_like() {
        for source in [
            "2 * 3 * 4",
            "a_b_c",
            "unclosed *emphasis",
            "5 ~ 6",
            "path/to_some_file.rs",
        ] {
            let lines = laid(source, 4000);
            assert_eq!(
                lines[0].text, source,
                "{source:?} says nothing about emphasis"
            );
            assert!(
                lines[0]
                    .runs
                    .iter()
                    .all(|run| run.emphasis == Emphasis::default()),
                "{source:?} is drawn plain"
            );
        }
    }

    #[test]
    fn unmatched_link_openers_have_a_strict_linear_parse_budget() {
        let source = "[".repeat(256 * 1024);
        let limit = source.len() * 2;
        let ((text, spans), work) = inline_with_work_limit(&source, Emphasis::default(), limit);
        assert_eq!(text, source);
        assert_eq!(spans.len(), 1);
        assert!(work <= limit);
    }

    #[test]
    fn ineligible_emphasis_runs_cannot_rescan_every_remaining_suffix() {
        // Every star looks like an opener, but every later star is preceded
        // by whitespace and therefore cannot close it. The parse budget keeps
        // each failed opener from rescanning the whole remaining suffix.
        let source = "*a ".repeat(80 * 1024);
        let limit = source.len() * 3;
        for _ in 0..8 {
            let ((text, _spans), work) =
                inline_with_work_limit(&source, Emphasis::default(), limit);
            assert_eq!(text, source);
            assert!(work <= limit, "one redraw exceeded its work allowance");
        }
    }

    #[test]
    fn one_giant_delimiter_run_is_charged_for_every_byte_it_scans() {
        // Counting a run is work too. Without charging `run_length`, every
        // star retries both the opening suffix and its closing suffix and an
        // otherwise tiny retained message becomes quadratic.
        let source = "*".repeat(256 * 1024);
        let limit = source.len() * 2;
        for _ in 0..8 {
            let ((text, spans), work) = inline_with_work_limit(&source, Emphasis::default(), limit);
            assert_eq!(text, source);
            assert_eq!(spans.len(), 1);
            assert!(work <= limit);
        }
    }

    #[test]
    fn a_code_span_keeps_the_markdown_inside_it() {
        let lines = laid("run `a *b* c` now", 4000);
        assert_eq!(lines[0].text, "run a *b* c now");
        assert_eq!(
            drawn(&lines[0]),
            vec![
                ("run ", Emphasis::default()),
                (
                    "a *b* c",
                    Emphasis {
                        code: true,
                        ..Emphasis::default()
                    }
                ),
                (" now", Emphasis::default()),
            ]
        );
    }

    #[test]
    fn a_span_inside_another_is_drawn_as_both() {
        assert_eq!(
            drawn(&laid(r"**bold `code` and \* too**", 4000)[0]),
            vec![
                ("bold ", bold()),
                (
                    "code",
                    Emphasis {
                        bold: true,
                        code: true,
                        ..Emphasis::default()
                    }
                ),
                (" and * too", bold()),
            ],
            "a code span and an escape inside a bold sentence keep the sentence's weight"
        );
    }

    #[test]
    fn an_escape_spends_itself_on_the_character_it_protects() {
        let lines = laid(r"a \*not emphasis\* b", 4000);
        assert_eq!(lines[0].text, "a *not emphasis* b");
        assert!(lines[0]
            .runs
            .iter()
            .all(|run| run.emphasis == Emphasis::default()));
    }

    #[test]
    fn struck_text_is_struck_and_a_lone_tilde_is_not() {
        assert_eq!(
            drawn(&laid("~~gone~~", 4000)[0]),
            vec![(
                "gone",
                Emphasis {
                    struck: true,
                    ..Emphasis::default()
                }
            )]
        );
    }

    #[test]
    fn a_source_line_stays_one_line_and_a_blank_one_keeps_its_room() {
        let lines = laid("one\n\ntwo", 4000);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            vec!["one", "", "two"],
            "the breaks the writer pressed Enter for are the breaks drawn"
        );
        assert!(lines[1].height > 0, "a blank line still takes its row");
    }

    #[test]
    fn a_local_file_link_draws_its_label_and_keeps_its_destination() {
        let target = "/tmp/work tree/src/main.rs:8520";
        let lines = laid(
            &format!("See [**line 8520**](<{target}>) for the branch."),
            4000,
        );
        assert_eq!(lines[0].text, "See line 8520 for the branch.");
        assert_eq!(
            linked(&lines[0]),
            vec![("line 8520", LinkKind::Source, target)]
        );
        assert!(lines[0]
            .runs
            .iter()
            .filter(|run| run.link.is_some())
            .all(|run| run.emphasis == bold()));
    }

    #[test]
    fn link_destinations_keep_parentheses_and_angle_wrapped_spaces() {
        for (label, target, spelling, kind) in [
            ("x", "https://a.b", "https://a.b \t", LinkKind::Web),
            ("x", "https://a.b", " \thttps://a.b", LinkKind::Web),
            (
                "Rust",
                "https://en.wikipedia.org/wiki/Rust_(programming_language)",
                "https://en.wikipedia.org/wiki/Rust_(programming_language)",
                LinkKind::Web,
            ),
            (
                "nested",
                "https://example.test/a(b(c))",
                "https://example.test/a(b(c))",
                LinkKind::Web,
            ),
            (
                "nested",
                "https://example.test/a(b(c))",
                " https://example.test/a(b(c)) \t",
                LinkKind::Web,
            ),
            (
                "f",
                "/tmp/a (b)/x.rs:4",
                "</tmp/a (b)/x.rs:4>  ",
                LinkKind::Source,
            ),
        ] {
            let lines = laid(&format!("[{label}]({spelling}) after"), 4000);
            assert_eq!(lines[0].text, format!("{label} after"));
            assert_eq!(linked(&lines[0]), vec![(label, kind, target)]);
        }
    }

    #[test]
    fn malformed_link_destinations_keep_the_old_unbalanced_close_and_the_work_bound() {
        let lines = laid("[x](https://example.test/a(b) tail", 4000);
        assert_eq!(lines[0].text, "x tail");
        assert_eq!(
            linked(&lines[0]),
            vec![("x", LinkKind::Web, "https://example.test/a(b")]
        );
        let malformed = "[x](https://example.test/a b)";
        assert!(inline_link(malformed, 0, 0, &mut 100).is_none());
        assert_eq!(laid(malformed, 4000)[0].text, malformed);
        let mut work = 3;
        assert_eq!(inline_destination_end("a(b(c))", 0, &mut work), None);
        assert_eq!(work, 0);
        let mut work = 3;
        assert_eq!(inline_destination_end("a  )", 0, &mut work), None);
        assert_eq!(work, 0);
        let mut work = 4;
        assert_eq!(inline_destination_end("a  )", 0, &mut work), Some(3));
        assert_eq!(work, 0);
        assert_eq!(inline_destination_end("<a(b)", 0, &mut 100), None);
    }

    #[test]
    fn a_chat_link_draws_its_label_and_keeps_its_durable_identity() {
        let identity = "0123456789abcdef0123456789abcdef";
        let target = format!("chat:{identity}");
        let lines = laid(
            &format!("See [the chat that implemented it]({target})."),
            4000,
        );
        assert_eq!(lines[0].text, "See the chat that implemented it.");
        assert_eq!(
            linked(&lines[0]),
            vec![(
                "the chat that implemented it",
                LinkKind::Chat,
                target.as_str()
            )]
        );
        assert_eq!(chat_link_identity(&target), Some(identity));
    }

    #[test]
    fn a_wishlist_reference_links_to_its_entry_and_nothing_else_does() {
        let entry = "0123456789abcdef0123456789abcdef";
        let target = format!("seeddesk-wishlist:{entry}");
        let lines = laid(&format!("Implements [the fixture entry]({target})."), 4000);
        assert_eq!(lines[0].text, "Implements the fixture entry.");
        assert_eq!(
            linked(&lines[0]),
            vec![("the fixture entry", LinkKind::Wishlist, target.as_str())]
        );
        assert_eq!(wishlist_link_entry(&target), Some(entry));
        // A reference made of digits alone is still the entry, never a
        // source position with a line number.
        let digits = format!("seeddesk-wishlist:{}", "1".repeat(32));
        assert_eq!(link_kind(&digits), Some(LinkKind::Wishlist));
        for literal in [
            "seeddesk-wishlist:",
            "seeddesk-wishlist:0123456789abcdef0123456789abcde",
            "seeddesk-wishlist:0123456789ABCDEF0123456789ABCDEF",
            "wishlist:0123456789abcdef0123456789abcdef",
        ] {
            assert_eq!(wishlist_link_entry(literal), None, "{literal:?}");
            assert_ne!(link_kind(literal), Some(LinkKind::Wishlist), "{literal:?}");
        }
    }

    #[test]
    fn only_a_canonical_durable_chat_identity_is_linkable() {
        for target in [
            "chat:",
            "chat:42",
            "chat:0123456789abcdef0123456789abcde",
            "chat:0123456789abcdef0123456789abcdef0",
            "chat:0123456789abcdef0123456789abcdeg",
            "chat:0123456789ABCDEF0123456789ABCDEF",
            "Chat:0123456789abcdef0123456789abcdef",
        ] {
            assert_eq!(
                chat_link_identity(target),
                None,
                "{target:?} is not a durable chat identity"
            );
            let source = format!("[earlier work]({target})");
            let lines = laid(&source, 4000);
            assert_eq!(lines[0].text, source);
            assert!(
                lines[0].runs.iter().all(|run| run.link.is_none()),
                "{target:?} must stay literal rather than become a dead control"
            );
        }
    }

    #[test]
    fn a_file_link_naming_no_line_is_still_the_file_it_names() {
        for target in [
            "/home/seeddesk/projects/SeedDesk/apps/README.md",
            "/tmp/work tree/apps/README.md",
        ] {
            let lines = laid(&format!("See the [app contract](<{target}>)."), 4000);
            assert_eq!(lines[0].text, "See the app contract.");
            assert_eq!(
                linked(&lines[0]),
                vec![("app contract", LinkKind::Source, target)],
                "{target:?} names a whole file, which is a place the reviewer opens"
            );
        }
    }

    #[test]
    fn a_relative_file_link_is_the_file_it_names() {
        let lines = laid(
            "[Full review](audit/DEPENDENCY_REVIEW.md) · \
             [App findings](audit/ASSET_REPOSITORY_REVIEW.md) · \
             [Coverage](<./audit/PACKAGE COVERAGE.md>)",
            4000,
        );
        assert_eq!(lines[0].text, "Full review · App findings · Coverage");
        assert_eq!(
            linked(&lines[0]),
            vec![
                (
                    "Full review",
                    LinkKind::Source,
                    "audit/DEPENDENCY_REVIEW.md"
                ),
                (
                    "App findings",
                    LinkKind::Source,
                    "audit/ASSET_REPOSITORY_REVIEW.md"
                ),
                ("Coverage", LinkKind::Source, "./audit/PACKAGE COVERAGE.md"),
            ]
        );
        let lines = laid("Read [the contract](README.md).", 4000);
        assert_eq!(
            linked(&lines[0]),
            vec![("the contract", LinkKind::Source, "README.md")],
            "a file beside the writer needs no directory when it has an extension"
        );
    }

    #[test]
    fn a_worktree_relative_github_line_link_keeps_its_destination() {
        let target = "AGENTS.md#L1";
        let lines = laid(&format!("Read [AGENTS.md:1]({target})."), 4000);
        assert_eq!(lines[0].text, "Read AGENTS.md:1.");
        assert_eq!(
            linked(&lines[0]),
            vec![("AGENTS.md:1", LinkKind::Source, target)]
        );
    }

    #[test]
    fn a_local_file_link_keeps_its_destination_across_wrapping() {
        let target = "/tmp/source.rs:42";
        let lines = laid(
            &format!("[{0}]({target})", "linked words that wrap"),
            (10.0 * CHARACTER) as i32,
        );
        assert!(lines.len() > 1);
        assert!(lines.iter().flat_map(|line| &line.runs).all(|run| {
            run.link
                .as_ref()
                .map(|link| (link.kind, &*link.destination))
                == Some((LinkKind::Source, target))
        }));
    }

    #[test]
    fn a_web_link_draws_its_label_and_keeps_its_address() {
        let target = "https://www.kernel.org/doc/html/latest/gpu/drm-uapi.html";
        let lines = laid(&format!("See [the DRM *docs*]({target}) first."), 4000);
        assert_eq!(lines[0].text, "See the DRM docs first.");
        assert_eq!(
            linked(&lines[0]),
            vec![
                ("the DRM ", LinkKind::Web, target),
                ("docs", LinkKind::Web, target),
            ],
            "the whole label is one link, however it is emphasized inside"
        );
    }

    #[test]
    fn an_address_written_on_its_own_is_its_own_link() {
        for (source, address) in [
            (
                "Read https://example.com/a_b now.",
                "https://example.com/a_b",
            ),
            ("Read <http://example.com/a> now.", "http://example.com/a"),
            (
                "Read (https://example.com/a(b)c) now.",
                "https://example.com/a(b)c",
            ),
            ("Read HTTPS://Example.COM now.", "HTTPS://Example.COM"),
        ] {
            let lines = laid(source, 4000);
            assert_eq!(
                linked(&lines[0]),
                vec![(address, LinkKind::Web, address)],
                "{source:?} carries exactly the address it shows"
            );
            assert!(
                lines[0].text.contains(address),
                "{source:?} still reads as the address it was written with"
            );
        }
    }

    #[test]
    fn the_punctuation_after_an_address_belongs_to_the_sentence() {
        let lines = laid(
            "See https://example.com/a., and https://example.com/b!",
            4000,
        );
        assert_eq!(
            linked(&lines[0])
                .into_iter()
                .map(|(_, _, destination)| destination)
                .collect::<Vec<_>>(),
            vec!["https://example.com/a", "https://example.com/b"]
        );
        assert_eq!(
            lines[0].text, "See https://example.com/a., and https://example.com/b!",
            "nothing the writer typed is dropped from the line"
        );
    }

    #[test]
    fn a_web_link_keeps_its_address_across_wrapping() {
        let target = "https://example.com/some/rather/long/path";
        let lines = laid(
            &format!("[{0}]({target})", "linked words that wrap"),
            (10.0 * CHARACTER) as i32,
        );
        assert!(lines.len() > 1);
        assert!(lines.iter().flat_map(|line| &line.runs).all(|run| {
            run.link
                .as_ref()
                .map(|link| (link.kind, &*link.destination))
                == Some((LinkKind::Web, target))
        }));
    }

    #[test]
    fn links_nothing_can_open_stay_literal() {
        for source in [
            "![image](/tmp/picture.png:1)",
            "[relative](src/main.rs:3)",
            "[parenthesized prose](above)",
            "[a dotted word](e.g.)",
            "[a directory](audit/)",
            "[a heading of this message](#the-plan)",
            "[a heading of another file](docs/TESTING.md#focused-vm-layers)",
            "[escape](../other/secret.md)",
            "[escape](audit/../../secret.md)",
            "[a line that was mistyped](/tmp/source.rs:eight)",
            "[escape](../other/secret.rs#L3)",
            "[mail](mailto:someone@example.com)",
            "[a remote file address](file://example.com/etc/shadow)",
            "[a relative file address](file://etc/shadow)",
            "[a program of this machine](vscode://install?extension=x)",
            "[no host](https://)",
            "[no host](https:///etc/passwd)",
            "an ordinary <angle> word",
            "the shorthand://example.com scheme",
        ] {
            let lines = laid(source, 4000);
            assert_eq!(lines[0].text, source);
            assert!(
                lines[0].runs.iter().all(|run| run.link.is_none()),
                "{source:?} names nothing this window can open"
            );
        }
    }

    #[test]
    fn repeated_bare_address_candidates_spend_only_the_scan_budget() {
        let source = "(http://a".repeat(6000);
        for budget in [source.len() * INLINE_PARSE_WORK_FACTOR + 64, 31, 0] {
            take_bare_address_visits();
            let ((text, _), used) = inline_with_work_limit(&source, Emphasis::default(), budget);
            let visits = take_bare_address_visits();
            assert_eq!(text, source, "fallback keeps every literal byte");
            assert!(used <= budget);
            assert!(
                visits <= budget + 6000,
                "{visits} visits with {budget} bytes"
            );
            if budget == 0 {
                assert_eq!(visits, 0);
            }
        }
    }

    #[test]
    fn the_bare_address_end_scan_debits_utf8_before_advancing() {
        for (source, budget, expected, remaining) in [
            ("éx", 3, Some(3), 0),
            ("éx", 2, None, 0),
            ("éx", 1, None, 0),
            ("éx", 0, None, 0),
            ("éx\u{2003}ignored", 3, Some(3), 0),
            ("a<ignored", 1, Some(1), 0),
            ("abc", 4, Some(3), 1),
        ] {
            take_bare_address_visits();
            let mut work = budget;
            assert_eq!(
                bare_address_end(source, &mut work),
                expected,
                "{source:?} with {budget}"
            );
            assert_eq!(work, remaining);
            let visits = take_bare_address_visits();
            assert!(visits <= budget + usize::from(budget != 0));
            if budget == 0 {
                assert_eq!(visits, 0);
            }
        }
    }

    #[test]
    fn an_address_inside_a_word_is_that_word() {
        for source in [
            "shttps://example.com",
            "https://example.com/a?to=https://example.com/b",
        ] {
            let lines = laid(source, 4000);
            assert_eq!(lines[0].text, source);
            assert_eq!(
                linked(&lines[0]).len(),
                usize::from(source.starts_with("https://")),
                "{source:?} holds at most the one address it starts with"
            );
        }
    }

    #[test]
    fn a_code_span_is_never_a_link() {
        let lines = laid("run `xdg-open https://example.com` now", 4000);
        assert_eq!(lines[0].text, "run xdg-open https://example.com now");
        assert!(
            lines[0].runs.iter().all(|run| run.link.is_none()),
            "text shown as machine text is not an address the reader can press"
        );
    }

    #[test]
    fn an_empty_message_is_still_one_line_tall() {
        let lines = laid("", 4000);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "");
    }

    #[test]
    fn wrapping_carries_emphasis_across_the_break() {
        let lines = laid("**bold words here**", (12.0 * CHARACTER) as i32);
        assert!(lines.len() > 1, "the span is too wide for one line");
        assert!(
            lines
                .iter()
                .flat_map(|line| line.runs.iter())
                .all(|run| run.emphasis == bold()),
            "every piece of a broken span is still drawn bold"
        );
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.clone())
                .collect::<String>(),
            "bold words here",
            "and no text is lost or repeated at the break"
        );
    }

    fn continued(lines: &[Line]) -> Vec<(&str, bool)> {
        lines
            .iter()
            .map(|line| (line.text.as_str(), line.continuation))
            .collect()
    }

    #[test]
    fn a_wrapped_row_says_which_of_its_lines_continue_it() {
        let lines = laid("one two three four\nfive", (8.0 * CHARACTER) as i32);
        assert_eq!(
            continued(&lines),
            vec![
                ("one two ", false),
                ("three ", true),
                ("four", true),
                ("five", false)
            ],
            "a wrap continues the row and a pressed break starts one"
        );
        assert_eq!(
            lines[..3]
                .iter()
                .map(|line| line.text.as_str())
                .collect::<String>(),
            "one two three four",
            "the continued lines joined with nothing are the row as it was written"
        );
        assert_eq!(
            continued(&laid("abcdefghijkl", (8.0 * CHARACTER) as i32)),
            vec![("abcdefgh", false), ("ijkl", true)]
        );
        assert_eq!(
            continued(&laid("- one two three", (8.0 * CHARACTER) as i32)),
            vec![("\u{2022} one ", false), ("two ", true), ("three", true)]
        );
    }

    #[test]
    fn a_wrapped_code_line_continues_itself_and_a_table_row_never_does() {
        let width = (8.0 * CHARACTER) as i32 + PANEL_PADDING * 2;
        let lines = laid("```\none two three four\nfive\n```", width);
        assert_eq!(
            continued(&lines),
            vec![
                ("one two ", false),
                ("three ", true),
                ("four", true),
                ("five", false)
            ],
            "a code line wrapped to be read is copied whole"
        );
        // A table's rows are read column by column, so a row whose cells
        // wrapped is copied as the lines it is drawn in, one under another.
        let lines = laid(
            "| a | b |\n|---|---|\n| one two three four | x |",
            (14.0 * CHARACTER) as i32,
        );
        assert!(lines.len() > 2, "the long cell is too wide for its column");
        assert!(
            lines.iter().all(|line| !line.continuation),
            "{:?}",
            continued(&lines)
        );
    }

    #[test]
    fn a_literal_projection_continues_a_wrapped_row_too() {
        let lines = layout_literal(
            "one two three four\nfive",
            Room::of((8.0 * CHARACTER) as i32),
            &metrics(),
        );
        assert_eq!(
            continued(&lines),
            vec![
                ("one two ", false),
                ("three ", true),
                ("four", true),
                ("five", false)
            ]
        );
    }

    #[test]
    fn a_heading_is_drawn_larger_and_bold_without_its_hashes() {
        for (source, text) in [
            ("# C#", "C#"),
            ("# F#", "F#"),
            (r"# \#", "#"),
            ("# C# #", "C#"),
            ("## Title ##", "Title"),
            ("# ###", ""),
            ("# Title\t##", "Title"),
        ] {
            assert_eq!(laid(source, 4000)[0].text, text, "{source}");
        }
        let lines = laid("## Title ##\nbody", 4000);
        assert_eq!(lines[0].text, "Title");
        assert_eq!(drawn(&lines[0]), vec![("Title", bold())]);
        assert!(
            lines[0].size > lines[1].size,
            "a heading stands above the body it heads"
        );
        assert!(
            lines[0].height > lines[1].height,
            "and it is given the rows its size needs"
        );
        assert_eq!(
            laid("#hashtag", 4000)[0].text,
            "#hashtag",
            "a hash with no space after it heads nothing"
        );
    }

    #[test]
    fn a_list_item_hangs_its_text_under_itself() {
        let width = (14.0 * CHARACTER) as i32;
        let lines = laid("- one two three four", width);
        assert!(lines.len() > 1, "the item is too long for one line");
        assert!(lines[0].text.starts_with('\u{2022}'));
        assert_eq!(
            lines[0].runs[0].x, 0,
            "the bullet stands at the item's own left"
        );
        assert_eq!(
            lines[0].runs[1].x, lines[1].runs[0].x,
            "the second line hangs under the first word, not under the bullet"
        );
    }

    #[test]
    fn a_nested_item_steps_in_and_a_numbered_one_keeps_its_number() {
        let plain = laid("- top", 4000);
        let nested = laid("  - under", 4000);
        assert_eq!(
            nested[0].runs[0].x - plain[0].runs[0].x,
            INDENT_STEP,
            "two leading spaces are one step of nesting"
        );
        let numbered = laid("3. third", 4000);
        assert_eq!(numbered[0].text, "3. third");
        assert_eq!(numbered[0].runs[0].range, 0..3, "the number is its marker");
    }

    #[test]
    fn a_block_quote_is_stepped_in_drawn_back_and_barred() {
        let lines = laid("> quoted", 4000);
        assert_eq!(lines[0].text, "quoted");
        assert_eq!(lines[0].runs[0].x, INDENT_STEP);
        assert!(lines[0].runs[0].emphasis.quoted);
        assert_eq!(lines[0].decoration, Some(Decoration::Quote));
    }

    #[test]
    fn a_thematic_break_is_a_rule_and_not_a_row_of_dashes() {
        let lines = laid("above\n---\nbelow", 400);
        assert_eq!(lines[1].text, "");
        assert_eq!(lines[1].decoration, Some(Decoration::Break(400)));
    }

    #[test]
    fn a_fenced_block_keeps_its_text_and_stands_on_a_panel() {
        let lines = laid("```rust\nlet x = *y;\n  indented\n```\nafter", 4000);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            vec!["let x = *y;", "  indented", "after"],
            "the fences are spent, the code is not, and its indentation stands"
        );
        assert!(lines[0].runs[0].emphasis.code);
        assert!(matches!(lines[0].decoration, Some(Decoration::Panel(_))));
        assert_eq!(
            lines[0].decoration, lines[1].decoration,
            "the block's lines share one panel width, so it reads as one panel"
        );
        assert_eq!(lines[2].decoration, None, "which ends with the fence");
        assert_eq!(
            lines[2].code, None,
            "and nothing outside it is code to copy"
        );
    }

    #[test]
    fn a_fenced_block_is_measured_in_the_code_face() {
        // Code twice as wide as prose, so the block's measure shows which
        // face it was taken in.
        let metrics = Metrics {
            code_advance: &|_, size| 2.0 * CHARACTER * size / BODY,
            ..metrics()
        };
        let room = (12.0 * CHARACTER) as i32 + PANEL_PADDING * 2;
        let lines = layout(
            "one two three\n```\none two three\n```",
            Room::of(room),
            &metrics,
        );
        let texts: Vec<_> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["one two three", "one ", "two ", "three"],
            "prose fits its measure and code wraps at the wider one"
        );
        assert!(lines[1..].iter().all(Line::is_code_block));
        assert!(!lines[0].is_code_block());
        assert_eq!(
            lines[1].decoration,
            Some(Decoration::Panel(
                (5.0 * 2.0 * CHARACTER) as i32 + PANEL_PADDING * 2
            )),
            "the panel is as wide as the widest code line drawn in the code face"
        );
    }

    #[test]
    fn a_fenced_block_carries_the_source_a_copy_of_it_hands_over() {
        let source = "text\n```rust\nlet x = 1;\n\tdeep\n```\nafter";
        let lines = laid(source, 4000);
        let block = lines[1]
            .code
            .clone()
            .expect("the code line names its block");
        assert_eq!(
            &source[block.clone()],
            "let x = 1;\n\tdeep",
            "the block is copied as it was written, tab and all, without its fences"
        );
        assert_eq!(
            lines[2].code,
            Some(block),
            "both lines of one block name the one source a copy of it hands over"
        );
        assert_eq!(lines[0].code, None, "the paragraph above it is not code");
        assert_eq!(lines[3].code, None, "and neither is the line after it");
    }

    #[test]
    fn a_wrapped_code_line_still_names_the_whole_line_it_was_written_as() {
        let source = "```\none two three four five\n```";
        let lines = laid(source, (8.0 * CHARACTER) as i32);
        assert!(lines.len() > 1, "the code line is too long for one line");
        assert!(
            lines
                .iter()
                .all(|line| line.code.as_ref() == Some(&(4..27))),
            "every wrapped piece names the unwrapped source, which is what a paste needs"
        );
        assert_eq!(&source[4..27], "one two three four five");
    }

    #[test]
    fn two_blocks_of_one_message_are_never_taken_for_one() {
        let source = "```\nfirst\n```\n```\nsecond\n```";
        let lines = laid(source, 4000);
        assert_eq!(lines.len(), 2, "the fences between them are spent");
        assert_ne!(
            lines[0].code, lines[1].code,
            "two blocks that meet still copy one apiece"
        );
        assert_eq!(&source[lines[0].code.clone().expect("first")], "first");
        assert_eq!(&source[lines[1].code.clone().expect("second")], "second");
    }

    #[test]
    fn an_unclosed_fence_ends_with_the_message_rather_than_eating_it() {
        let lines = laid("```\nstill code", 4000);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "still code");
        assert_eq!(
            lines[0].code,
            Some(4..14),
            "a block the message ended is copied down to that end"
        );
    }

    #[test]
    fn an_empty_block_names_an_empty_source_of_its_own() {
        let source = "```\n```\n```\n```";
        let lines = laid(source, 4000);
        assert_eq!(lines.len(), 2, "each empty fence still draws its panel");
        assert!(
            lines
                .iter()
                .all(|line| line.code.as_ref().is_some_and(Range::is_empty)),
            "an empty block copies nothing"
        );
        assert_ne!(
            lines[0].code, lines[1].code,
            "and the two are still two blocks"
        );
    }

    #[test]
    fn a_table_stands_its_cells_in_columns_under_a_ruled_heading() {
        let lines = laid(
            "| Name | Age |\n| --- | ---: |\n| Ann | 3 |\n| Bo | 41 |",
            4000,
        );
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            vec!["Name | Age", "Ann | 3", "Bo | 41"],
            "a copied row keeps the columns the drawn one shows in space"
        );
        assert_eq!(
            lines[0].decoration,
            Some(Decoration::Underline(lines[0].width)),
            "the heading is ruled off from the rows under it"
        );
        assert!(
            lines[0].runs.iter().all(|run| run.emphasis == bold()),
            "and its cells are drawn bold"
        );
        let column_of = |line: &Line, cell: usize| line.runs[cell].x;
        assert_eq!(
            column_of(&lines[1], 0),
            column_of(&lines[2], 0),
            "the first column stands at one place down the whole table"
        );
        assert!(
            column_of(&lines[1], 1) > column_of(&lines[1], 0),
            "and the second stands to its right"
        );
        assert_eq!(
            lines[1].runs[1].x + (metrics().measure("3", BODY).ceil() as i32),
            lines[2].runs[1].x + (metrics().measure("41", BODY).ceil() as i32),
            "a right-aligned column ends its cells on one column"
        );
    }

    #[test]
    fn a_wrapped_table_row_is_one_banded_block_and_its_neighbours_are_not() {
        let lines = laid(
            "| Scope | Work |\n| --- | --- |\n| one | first cell wrapping over lines |\n\
             | two | short |\n| three | third cell wrapping over lines |",
            140,
        );
        let band = Some(Decoration::Band(lines[0].width));
        assert_eq!(
            lines.iter().map(|line| line.decoration).collect::<Vec<_>>(),
            vec![
                Some(Decoration::Underline(lines[0].width)),
                band,
                band,
                None,
                band,
                band,
            ],
            "a row's every line carries its own band, and the row beside it none"
        );
        assert!(
            lines.iter().all(|line| line.width == lines[0].width),
            "so the bands of one row meet across the whole table"
        );
    }

    #[test]
    fn a_table_row_keeps_its_own_space_over_and_under_its_cells() {
        let lines = laid(
            "| Scope | Work |\n| --- | --- |\n| one | first cell wrapping over lines |",
            140,
        );
        let (plain, plain_baseline) = (metrics().line_box)(BODY);
        let row = &lines[1..];
        assert_eq!(row.len(), 2, "the row's deepest cell wrapped to two lines");
        assert_eq!(
            (row[0].height, row[0].baseline),
            (plain + CELL_ROOM, plain_baseline + CELL_ROOM),
            "the space over the row goes above its first line's glyphs"
        );
        assert_eq!(
            (row[1].height, row[1].baseline),
            (plain + CELL_ROOM, plain_baseline),
            "and the space under it below its last line, with nothing added \
             between the two"
        );
    }

    #[test]
    fn a_one_line_table_row_is_given_the_space_over_and_under_it_both() {
        let lines = laid("| a | b |\n|---|---|\n| c | d |", 4000);
        let (plain, plain_baseline) = (metrics().line_box)(BODY);
        assert_eq!(
            (lines[1].height, lines[1].baseline),
            (plain + CELL_ROOM * 2, plain_baseline + CELL_ROOM),
            "a row of one line carries both halves of its own space"
        );
    }

    #[test]
    fn a_short_column_is_not_squeezed_to_pay_for_a_long_one() {
        // Avoids proportional table squeezing breaking short columns like `Repository apps` across
        // three lines just to buy width for a long column that wraps anyway.
        let short = "Repository apps";
        let long = "a considerably longer paragraph of authoritative work";
        let source = format!("| Scope | Work |\n| --- | --- |\n| {short} | {long} |");
        let natural = |text: &str| metrics().measure(text, BODY).ceil() as i32;
        let room = natural(short) + natural(long) / 2 + COLUMN_GAP + CELL_PADDING * 2;
        let lines = laid(&source, room);
        assert_eq!(
            &lines[1].text[lines[1].runs[0].range.clone()],
            short,
            "the short column still holds its whole cell on one line"
        );
        assert!(
            lines.len() > 2,
            "and the long one is the column left to do the wrapping"
        );
        assert!(
            lines.iter().all(|line| line.width <= room),
            "while the table still stands inside the room it was given"
        );
    }

    #[test]
    fn a_table_narrower_than_its_room_is_drawn_at_the_width_it_asks_for() {
        let lines = laid("| a | b |\n|---|---|\n| c | d |", 4000);
        assert_eq!(
            lines[0].width,
            CHARACTER.ceil() as i32 * 2 + COLUMN_GAP + CELL_PADDING * 2,
            "a table that fits is exactly as wide as its cells, gap and edges"
        );
    }

    #[test]
    fn a_tables_cells_stand_clear_of_the_ends_of_their_row() {
        let lines = laid("| a | b |\n|---|---|\n| c | d |", 4000);
        assert_eq!(
            lines[1].runs[0].x, CELL_PADDING,
            "the first cell starts inside the band rather than on its edge"
        );
        assert_eq!(
            lines[1].width - (lines[1].runs[1].x + CHARACTER.ceil() as i32),
            CELL_PADDING,
            "and the last cell ends the same distance inside it"
        );
    }

    #[test]
    fn a_table_without_outer_pipes_or_with_ragged_rows_still_reads() {
        let lines = laid("a | b\n--|--\n1 |\n2 | 3 | 4", 4000);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a | b", "1 | ", "2 | 3 | 4"],
            "a short row leaves its last cell empty and a long one keeps its overflow"
        );
    }

    #[test]
    fn a_row_of_dashes_that_is_not_a_table_rule_is_still_a_break() {
        let lines = laid("| a |\nnot a rule", 4000);
        assert_eq!(lines[0].text, "| a |", "one pipe row alone is no table");
        assert_eq!(lines[1].text, "not a rule");
    }

    #[test]
    fn a_wide_table_is_squeezed_into_the_room_there_is() {
        let width = 300;
        let long = "a fairly long cell of text";
        let lines = laid(
            &format!("| {long} | {long} | {long} |\n|---|---|---|\n| {long} | {long} | {long} |"),
            width,
        );
        assert!(
            lines.iter().all(|line| line.width <= width),
            "no row runs out of the bubble it is drawn in"
        );
        assert!(
            lines.len() > 2,
            "the cells wrap inside their columns instead"
        );
    }

    #[test]
    fn a_column_is_measured_from_the_runs_the_renderer_draws() {
        let lines = laid("**ab** cd", 4000);
        let measure = |text: &str| metrics().measure(text, BODY);
        assert_eq!(lines[0].column_at(0, measure), 0.0);
        assert_eq!(
            lines[0].column_at(2, measure),
            2.0 * CHARACTER,
            "two characters in, the pen has moved two characters"
        );
        assert_eq!(
            lines[0].column_at(lines[0].text.len(), measure),
            5.0 * CHARACTER
        );
    }

    #[test]
    fn a_pointer_between_two_table_columns_takes_the_nearer_cell() {
        let lines = laid("| a | b |\n|---|---|\n| c | d |", 4000);
        let advance = |_: char| CHARACTER;
        let row = &lines[1];
        let (first, second) = (row.runs[0].clone(), row.runs[1].clone());
        let gap_start = first.x as f32 + CHARACTER;
        assert_eq!(
            row.byte_at_column(gap_start + 1.0, advance),
            first.range.end,
            "just past the first cell is the end of the first cell"
        );
        assert_eq!(
            row.byte_at_column(second.x as f32 - 1.0, advance),
            second.range.start,
            "and just before the second is the start of the second"
        );
        assert_eq!(
            row.byte_at_column(-5.0, advance),
            0,
            "a pointer left of the row's first glyph selects its start"
        );
        assert_eq!(
            row.byte_at_column(10_000.0, advance),
            row.text.len(),
            "and one past its end selects its end"
        );
    }

    #[test]
    fn every_line_is_covered_by_its_runs_exactly_once_and_in_order() {
        let lines = laid(
            "# Head\n\n*a* **b** `c` ~~d~~\n- item\n> quote\n\n| x | y |\n|--|--|\n| 1 | 2 |\n```\ncode\n```\n---",
            400,
        );
        for line in &lines {
            let mut previous = 0;
            for run in &line.runs {
                assert!(
                    run.range.start >= previous,
                    "runs are in order and never overlap: {line:?}"
                );
                assert!(line.text.is_char_boundary(run.range.start));
                assert!(line.text.is_char_boundary(run.range.end));
                previous = run.range.end;
            }
            assert!(previous <= line.text.len());
            assert!(line.height > 0 && line.baseline > 0);
        }
    }

    #[test]
    fn one_budget_is_shared_across_multiple_messages() {
        let source = "a modest message";
        let characters = source.chars().count() + 1;
        let work = source.len() * INLINE_PARSE_WORK_FACTOR + characters;
        let output = characters
            * (mem::size_of::<Line>() + mem::size_of::<Run>() + mem::size_of::<Range<usize>>())
            + source.len() * MAX_TABLE_COLUMNS;
        let mut budget = LayoutBudget { work, output };
        assert_eq!(
            layout_bounded(source, Room::of(4000), &metrics(), &mut budget)[0].text,
            source
        );
        assert_eq!(
            layout_bounded("second", Room::of(4000), &metrics(), &mut budget)[0].text,
            Captions::default().loading
        );
    }

    #[test]
    fn newline_floods_and_narrow_widths_fall_back_before_line_allocation() {
        for source in ["\n".repeat(20_000), "x".repeat(20_000)] {
            let mut budget = LayoutBudget {
                work: usize::MAX,
                output: 1024,
            };
            let lines = layout_bounded(&source, Room::of(1), &metrics(), &mut budget);
            assert_eq!(lines.len(), 1);
            assert_eq!(lines[0].text, Captions::default().loading);
        }
    }

    #[test]
    fn a_literal_safety_layout_flows_a_newline_flood_without_omitting_its_words() {
        let source = format!(
            "BEGIN{}END",
            "\n".repeat(MAX_LITERAL_LAYOUT_LINES.saturating_add(20))
        );
        let lines = layout_literal(&source, Room::of(1), &metrics());
        let shown = lines
            .iter()
            .flat_map(|line| line.text.chars())
            .filter(|character| !character.is_whitespace())
            .collect::<String>();
        assert_eq!(shown, "BEGINEND");
        assert!(
            lines.len() < 100,
            "the safety lane must not turn every hostile newline into retained geometry"
        );
        assert!(lines
            .iter()
            .all(|line| line.text != Captions::default().loading));
    }

    #[test]
    fn excessive_table_width_stays_literal_instead_of_expanding_columns() {
        let heading = (0..=MAX_TABLE_COLUMNS)
            .map(|index| format!("c{index}"))
            .collect::<Vec<_>>()
            .join("|");
        let rule = (0..=MAX_TABLE_COLUMNS)
            .map(|_| "---")
            .collect::<Vec<_>>()
            .join("|");
        let lines = laid(&format!("{heading}\n{rule}"), 1);
        assert!(lines
            .iter()
            .all(|line| line.decoration != Some(Decoration::Underline(line.width))));
        assert!(lines.iter().any(|line| line.text.contains('|')));
    }

    #[test]
    fn nested_runs_share_one_capped_link_target_allocation() {
        let lines = laid("[**bold** and *italic*](src/main.rs#L7)", 4000);
        let links = lines[0]
            .runs
            .iter()
            .filter_map(|run| run.link.as_ref())
            .collect::<Vec<_>>();
        assert!(links.len() >= 3);
        assert!(links
            .windows(2)
            .all(|pair| Arc::ptr_eq(&pair[0].destination, &pair[1].destination)));

        for huge in [
            format!("[label]({}#L1)", "x".repeat(MAX_LINK_TARGET_BYTES + 1)),
            format!("https://example.com/{}", "x".repeat(MAX_LINK_TARGET_BYTES)),
        ] {
            assert!(
                laid(&huge, 4000)[0]
                    .runs
                    .iter()
                    .all(|run| run.link.is_none()),
                "a destination too long to retain stays literal markdown"
            );
        }
    }

    #[test]
    fn an_angle_bracket_that_opens_no_address_costs_nothing_to_decide() {
        // Prose is full of `<`. Scanning each one for the `>` that may not be
        // there would spend the budget the rest of the line needs, and the
        // reader would get the punctuation the writer never meant to say.
        let source = format!("{}**bold**", "a < b ".repeat(4 * 1024));
        let ((text, spans), work) = inline_with_work_limit(
            &source,
            Emphasis::default(),
            source.len() * INLINE_PARSE_WORK_FACTOR,
        );
        assert!(text.ends_with("bold"));
        assert!(spans.last().is_some_and(|span| span.emphasis.bold));
        assert!(
            work < 1024,
            "every angle bracket was decided where it stood"
        );
    }

    #[test]
    fn addresses_of_nothing_but_brackets_are_each_trimmed_in_one_pass() {
        // Guards against O(n^2) trailing-bracket trimming on URLs with many unmatched `)`, while
        // preserving balanced inner pairs such as `a(b)`.
        let address = "https://example.com/a(b)";
        let closers = ")".repeat(8 * 1024);
        let source = format!("{address}{closers} ").repeat(32);
        let ((text, spans), _) = inline_with_work_limit(
            &source,
            Emphasis::default(),
            source.len() * INLINE_PARSE_WORK_FACTOR,
        );
        assert_eq!(text, source, "the brackets given back are still drawn");
        assert_eq!(
            spans
                .iter()
                .filter_map(|span| span.link.as_ref())
                .map(|link| &*link.destination)
                .collect::<Vec<_>>(),
            vec![address; 32]
        );
    }

    #[test]
    fn a_run_of_addresses_that_open_nothing_has_a_linear_parse_budget() {
        // Every position looks like the start of an address, and none of them
        // ends one, so a parser that rescanned the suffix from each would be
        // quadratic in exactly the message an agent can legally write.
        let source = "http://".repeat(64 * 1024);
        let limit = source.len() * 2;
        for _ in 0..8 {
            let ((text, _spans), work) =
                inline_with_work_limit(&source, Emphasis::default(), limit);
            assert_eq!(text, source);
            assert!(work <= limit, "one redraw exceeded its work allowance");
        }
    }
    #[test]
    fn mathematics_in_a_sentence_reads_as_the_symbols_it_means() {
        let lines = laid(r"For a visitor \(v\) we have:", 4000);
        assert_eq!(
            lines[0].text, "For a visitor v we have:",
            "the delimiters are gone and the variable is not"
        );
        assert_eq!(
            drawn(&lines[0]),
            vec![
                ("For a visitor ", Emphasis::default()),
                ("v", italic()),
                (" we have:", Emphasis::default()),
            ],
            "and the variable is slanted the way mathematics slants one"
        );
    }

    #[test]
    fn an_undrawable_root_degree_keeps_its_tex_in_the_transcript() {
        for source in [r"\sqrt[q]{x}", r"\sqrt[\alpha]{x}"] {
            assert_eq!(
                laid(&format!(r"\({source}\)"), 4000)[0].text,
                format!("({source})")
            );
            assert_eq!(
                laid(&format!("\\[\n{source}\n\\]"), 4000)
                    .iter()
                    .map(|line| line.text.as_str())
                    .collect::<Vec<_>>(),
                vec!["[", source, "]"]
            );
        }
        assert_eq!(laid(r"\(\sqrt[3]{x}\)", 4000)[0].text, "\u{221b}x");
        assert_eq!(laid(r"\(\sqrt{x}\)", 4000)[0].text, "\u{221a}x");
    }

    #[test]
    fn a_displayed_formula_stands_apart_from_the_prose_around_it() {
        let lines = laid(
            "For a visitor \\(v\\) we have:\n\n\\[\nadmitted(v)=hasTicket(v)\\land\n\\neg\\left(isBanned(v)\\lor isLate(v)\\right)\n\\]",
            4000,
        );
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            vec![
                "For a visitor v we have:",
                "",
                "admitted(v) = hasTicket(v) \u{2227} \u{ac}(isBanned(v) \u{2228} isLate(v))",
            ],
            "the rows the formula was written across are one expression, and the \
             newline between them is the whitespace TeX reads it as"
        );
        assert_eq!(
            lines[2].runs[0].x, MATH_INDENT,
            "and it is stepped in from the sentence that introduced it"
        );
    }

    #[test]
    fn a_dollar_display_is_read_on_rows_of_its_own() {
        let lines = laid("$$\na^2 + b^2 = c^2\n$$", 4000);
        assert_eq!(lines[0].text, "a\u{b2} + b\u{b2} = c\u{b2}");
        assert_eq!(lines.len(), 1, "its delimiters cost no rows of their own");
        assert_eq!(
            laid("$$x=y$$", 4000)[0].text,
            "x = y",
            "and one closing on its own row is the same formula"
        );
        assert_eq!(
            laid(
                "$$ is the shell's own process id\nand $$ is a make escape",
                4000
            )[0]
            .text,
            "$$ is the shell's own process id",
            "a delimiter people type for other reasons opens nothing unless it stands alone"
        );
    }

    #[test]
    fn an_opener_that_closes_nowhere_is_still_the_bracket_it_escapes() {
        assert_eq!(
            laid(r"A lone \[bracket and \(paren.", 4000)[0].text,
            "A lone [bracket and (paren.",
            "only what closes is mathematics; the rest is the escape it also spells"
        );
        assert_eq!(
            laid("\\[\nnever closed\n", 4000)
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            vec!["[", "never closed", ""],
            "and rows an unclosed opener would have swallowed are still prose"
        );
    }

    #[test]
    fn a_formula_keeps_the_sentence_written_after_it() {
        let lines = laid("\\[\nx=y\n\\] and then some words.", 4000);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            vec!["x = y", "and then some words."],
            "a formula must not eat the sentence sharing its closing row"
        );
        assert_eq!(
            lines[1].runs[0].x, 0,
            "which is laid out as the prose it is"
        );
    }

    #[test]
    fn an_explicit_row_break_starts_a_row_and_a_written_one_does_not() {
        let lines = laid("\\[\na=1 \\\\ b=2\n\\]", 4000);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a = 1", "b = 2"]
        );
        assert!(
            lines.iter().all(|line| line.runs[0].x == MATH_INDENT),
            "every row of one formula stands in the same place"
        );
        assert!(
            lines.iter().all(|line| !line.continuation),
            "a row the writer asked for is a break of their own, not a wrap"
        );
    }

    #[test]
    fn a_formula_inside_a_fenced_block_is_the_text_it_was_written_as() {
        let lines = laid("```\n\\(a \\land b\\)\n```", 4000);
        assert_eq!(
            lines[0].text, r"\(a \land b\)",
            "a block is fenced precisely so nothing reads it"
        );
    }

    #[test]
    fn a_formula_carries_the_emphasis_of_the_sentence_around_it() {
        let lines = laid(r"**bold \(x\) here**", 4000);
        assert_eq!(lines[0].text, "bold x here");
        assert!(
            lines[0].runs.iter().all(|run| run.emphasis.bold),
            "the formula is bold with its sentence"
        );
        assert!(
            lines[0]
                .runs
                .iter()
                .any(|run| run.emphasis.italic && &lines[0].text[run.range.clone()] == "x"),
            "and still slants what it names"
        );
    }

    #[test]
    fn mathematics_is_charged_for_the_characters_it_draws_as() {
        let source = r"\(a+b+c+d\)";
        let characters = source.chars().count() + 1;
        let structural = characters
            * (mem::size_of::<Line>() + mem::size_of::<Run>() + mem::size_of::<Range<usize>>());
        let mut plain = LayoutBudget {
            work: usize::MAX,
            output: structural + source.len() * MAX_TABLE_COLUMNS,
        };
        assert_eq!(
            layout_bounded(source, Room::of(4000), &metrics(), &mut plain)[0].text,
            Captions::default().loading,
            "what a message drawing one character per character would need is not enough"
        );
        let mut charged = LayoutBudget {
            work: usize::MAX,
            output: structural * math::EXPANSION + source.len() * MAX_TABLE_COLUMNS,
        };
        assert_eq!(
            layout_bounded(source, Room::of(4000), &metrics(), &mut charged)[0].text,
            "a + b + c + d",
            "and the projection a formula is admitted under is what it draws as"
        );
    }

    #[test]
    fn a_long_answer_is_charged_for_mathematics_only_where_a_formula_can_stand() {
        let filler = "**bold** words in an ordinary row\n".repeat(1_300);
        let characters = |source: &str| source.chars().count() + 1;
        let projected = |source: &str| projected_characters(source, characters(source));

        // Small enough to draw rich, too long to draw rich at the expansion of a formula.
        let source = format!("{filler}reads `$PATH` **twice**");
        let LayoutCost { output, .. } = LayoutBudget::cost(&source);
        let cell = mem::size_of::<Line>() + mem::size_of::<Run>() + mem::size_of::<Range<usize>>();
        assert!(
            output + characters(&source) * cell * (math::EXPANSION - 1)
                > TRANSCRIPT_LAYOUT_OUTPUT_BYTES,
            "the answer is long enough for the charge to decide how it is drawn"
        );
        let lines = layout_bounded(
            &source,
            Room::of(4000),
            &metrics(),
            &mut LayoutBudget::transcript(),
        );
        assert_eq!(lines[0].text, "bold words in an ordinary row");
        assert_eq!(lines.last().unwrap().text, "reads $PATH twice");
        assert_eq!(
            projected(&source),
            characters(&source),
            "one dollar sign closes no formula"
        );

        for row in ["$a+b$", r"so \(a+b\)", r"so \[a+b\]", "so $$a+b$$"] {
            let source = format!("{filler}{row}");
            assert_eq!(
                projected(&source),
                characters(&source) + characters(row) * (math::EXPANSION - 1),
                "{row:?} is charged for its own row"
            );
        }
        for rows in [
            "$$\na+b\n$$",
            "\\[\na+b\n\\]",
            "> > $$\n> > a+b\n> > $$",
            "[\na\\le b\n]",
            "\\begin{align}\na+b\n\\end{align}",
        ] {
            let source = format!("{filler}{rows}");
            assert_eq!(
                projected(&source),
                characters(&source) * math::EXPANSION,
                "{rows:?} is charged for every row it could run over"
            );
        }
        let source = format!("{filler}[\n1\n]");
        assert_eq!(projected(&source), characters(&source));
    }

    #[test]
    fn openers_that_close_nowhere_share_one_lookahead_allowance() {
        let closed = vec!["\\[".to_owned(), "x=y".to_owned(), "\\]".to_owned()];
        let mut allowance: usize = closed.iter().map(String::len).sum();
        assert!(
            display_math(&closed, 0, &mut allowance).is_some(),
            "one message's worth of rows is enough to read the formula in them"
        );
        assert!(
            display_math(&closed, 0, &mut allowance).is_none(),
            "and reading them a second time is refused rather than rescanned"
        );
        let unclosed = vec!["\\[".to_owned(); MAX_MATH_ROWS + 4];
        let mut allowance = usize::MAX;
        assert!(display_math(&unclosed, 0, &mut allowance).is_none());
        assert!(
            usize::MAX - allowance <= 2 * (MAX_MATH_ROWS + 1),
            "an opener reads no further than the rows a formula can be written across"
        );
    }
    #[test]
    fn a_formula_whose_delimiters_were_already_spent_is_still_a_formula() {
        let lines = laid(
            "For a visitor (v) we have:\n\n[\nadmitted(v)=hasTicket(v)\\land\n\\neg\\left(isBanned(v)\\lor isLate(v)\\right)\n]",
            4000,
        );
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            vec![
                "For a visitor (v) we have:",
                "",
                "admitted(v) = hasTicket(v) \u{2227} \u{ac}(isBanned(v) \u{2228} isLate(v))",
            ],
            "a formula that arrives with nothing but its own mathematics left to \
             declare it one is read by that mathematics"
        );
        assert_eq!(lines[2].runs[0].x, MATH_INDENT);
    }

    #[test]
    fn brackets_around_anything_but_mathematics_are_the_brackets_they_are() {
        for source in [
            "[\njust a bracketed note\n]",
            "[\nC:\\Users\\seeddesk and a \\d+ pattern\n]",
            "[\nsee \\ref{elsewhere}\n]",
        ] {
            let lines = laid(source, 4000);
            assert_eq!(
                lines
                    .iter()
                    .map(|line| line.text.as_str())
                    .collect::<Vec<_>>()
                    .first()
                    .copied(),
                Some("["),
                "{source:?} says nothing that makes it mathematics"
            );
        }
    }

    #[test]
    fn a_bracket_alone_cannot_close_the_formula_it_opened() {
        let lines = laid("[\n\\land\n]", 4000);
        assert_eq!(
            lines[0].text, "\u{2227}",
            "the rows between the brackets are the formula"
        );
        assert_eq!(lines.len(), 1);
    }

    #[test]
    fn local_file_scheme_and_github_line_ranges_parse_safely() {
        assert_eq!(
            strip_local_file_scheme("file:///home/u/src/main.rs"),
            Some("/home/u/src/main.rs")
        );
        assert_eq!(strip_local_file_scheme("file://example.com/main.rs"), None);
        assert_eq!(parse_github_line_anchor("12"), Some(12));
        assert_eq!(parse_github_line_anchor("12-L20"), Some(12));
        assert_eq!(parse_github_line_anchor("12-20"), Some(12));
        assert_eq!(parse_github_line_anchor("20-L12"), None);
        assert_eq!(parse_github_line_anchor("0"), None);

        assert!(!is_web_address("file:///etc/shadow"));
        assert_eq!(
            link_kind("file:///tmp/repo/src/main.rs#L10-L20"),
            Some(LinkKind::Source)
        );
        let ok_links = laid(
            "[main.rs](file:///tmp/repo/src/main.rs#L10-L20) and [plain](file:///tmp/repo/README.md)",
            4000,
        );
        let destinations: Vec<_> = ok_links[0]
            .runs
            .iter()
            .filter_map(|run| run.link.as_ref().map(|link| link.destination.as_ref()))
            .collect();
        assert_eq!(
            destinations,
            vec![
                "file:///tmp/repo/src/main.rs#L10-L20",
                "file:///tmp/repo/README.md"
            ]
        );

        let rejected = laid(
            "[remote](file://example.com/a.rs) [backwards](file:///tmp/a.rs#L20-L10)",
            4000,
        );
        assert!(
            rejected[0].runs.iter().all(|run| run.link.is_none()),
            "remote file:// host and descending line ranges must not become clickable links"
        );
    }

    fn outside_link_sources() -> Vec<(String, &'static str)> {
        let chat = "chat:0123456789abcdef0123456789abcdef";
        let wishlist = "seeddesk-wishlist:0123456789abcdef0123456789abcdef";
        vec![
            (
                "[the docs](https://example.test/a?b=c)".to_owned(),
                "https://example.test/a?b=c",
            ),
            (
                "<https://example.test/x>".to_owned(),
                "https://example.test/x",
            ),
            (
                "see https://example.test/y now".to_owned(),
                "https://example.test/y",
            ),
            ("[f](/tmp/a.rs:3)".to_owned(), "/tmp/a.rs:3"),
            (format!("[the chat]({chat})"), chat),
            (format!("[the entry]({wishlist})"), wishlist),
        ]
    }

    #[test]
    fn outside_text_links_nothing_and_shows_every_address_as_written() {
        for (source, address) in outside_link_sources() {
            let lines = outside_text(|| laid(&source, 4000));
            assert!(
                lines
                    .iter()
                    .flat_map(|line| &line.runs)
                    .all(|run| run.link.is_none()),
                "{source}"
            );
            assert!(
                lines.iter().any(|line| line.text.contains(address)),
                "{source} shows {address}"
            );
            assert!(
                laid(&source, 4000)
                    .iter()
                    .flat_map(|line| &line.runs)
                    .any(|run| run.link.is_some()),
                "{source} links outside the mode"
            );
        }
    }

    #[test]
    fn outside_text_keeps_a_mermaid_fence_as_code() {
        let source = "```mermaid\nflowchart TD\n  A --> B\n```";
        assert!(
            laid(source, 4000).iter().any(|line| line.diagram.is_some()),
            "the fence is a diagram outside the mode"
        );
        let lines = outside_text(|| laid(source, 4000));
        assert!(lines.iter().all(|line| line.diagram.is_none()));
        assert!(lines
            .iter()
            .any(|line| line.text.contains("A --> B") && line.is_code_block()));
    }

    #[test]
    fn outside_text_names_hidden_and_control_characters_as_it_draws_them() {
        let source = "a\u{200b}b \u{e0041} \u{202e} \u{1b}[31m\tend";
        let shown = "a\\u{200b}b \\u{e0041} \\u{202e} \\u{1b}[31m    end";
        let rich = outside_text(|| laid(source, 4000));
        assert_eq!(rich[0].text, shown);
        let literal = outside_text(|| layout_literal(source, Room::of(4000), &metrics()));
        assert_eq!(literal[0].text, shown);
        let fenced = outside_text(|| laid(&format!("```\n{source}\n```"), 4000));
        assert!(fenced.iter().any(|line| line.text == shown), "{fenced:?}");
        assert_eq!(
            laid(source, 4000)[0].text,
            "a\u{200b}b \u{e0041} \u{202e} \u{1b}[31m    end"
        );
        let chunks = outside_text(|| fixed_literal_chunks(source, &metrics()));
        assert_eq!(
            chunks[0].text,
            "a\\u{200b}b \\u{e0041} \\u{202e} \\u{1b}[31m end"
        );
    }

    #[test]
    fn outside_text_restores_the_flag_after_a_panic() {
        let unwound = std::panic::catch_unwind(|| outside_text(|| panic!("inside the mode")));
        assert!(unwound.is_err());
        assert!(!is_outside_text());
        assert!(laid("[the docs](https://example.test/a)", 4000)[0]
            .runs
            .iter()
            .any(|run| run.link.is_some()));
    }

    #[test]
    fn naming_hidden_characters_keeps_breaks_and_tabs_and_borrows_clean_text() {
        let clean = "line one\n\tline two";
        assert!(matches!(name_hidden_characters(clean), Cow::Borrowed(text) if text == clean));
        assert_eq!(
            name_hidden_characters("x\u{e0041}\n\ty\u{200d}\r"),
            "x\\u{e0041}\n\ty\\u{200d}\\u{d}"
        );
    }

    #[test]
    fn single_dollar_inline_math_renders_euler_formulas_and_keeps_code_spans() {
        let source = "- Alle trigonometrischen und hyperbolischen Funktionen per Euler umschreiben:\n\
                      \x20\x20- $\\sin(u) = \\frac{e^{iu} - e^{-iu}}{2i}$, $\\cos(u) = \\frac{e^{iu} + e^{-iu}}{2}$, $\\tan(u) = -i\\frac{e^{iu}-e^{-iu}}{e^{iu}+e^{-iu}}$, analog $\\sinh, \\cosh, \\tanh$ (und in `DEG` einfach mit Faktor $\\pi/180$).\n\
                      - Exponentensummen aufspalten: $e^{i(x + \\pi/2)} = e^{ix} \\cdot e^{i\\pi/2} = i \\cdot e^{ix}$ (mit exakter Reduktion rationaler Vielfacher von $i\\pi$ bzw. Einheitswurzeln).";
        let lines = laid(source, 4000);
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[1].text,
            "\u{2022} sin(u) = (e\u{2071}\u{1d58}-e\u{207b}\u{2071}\u{1d58})/(2i), \
             cos(u) = (e\u{2071}\u{1d58}+e\u{207b}\u{2071}\u{1d58})/2, \
             tan(u) = -i(e\u{2071}\u{1d58}-e\u{207b}\u{2071}\u{1d58})/(e\u{2071}\u{1d58}+e\u{207b}\u{2071}\u{1d58}), \
             analog sinh, cosh, tanh (und in DEG einfach mit Faktor \u{3c0}/180)."
        );
        assert!(lines[1]
            .runs
            .iter()
            .any(|run| run.emphasis.code && &lines[1].text[run.range.clone()] == "DEG"));
        assert_eq!(
            lines[2].text,
            "\u{2022} Exponentensummen aufspalten: e^(i(x+\u{3c0}/2)) = e\u{2071}\u{02e3} \u{22c5} e^(i\u{3c0}/2) = i \u{22c5} e\u{2071}\u{02e3} \
             (mit exakter Reduktion rationaler Vielfacher von i\u{3c0} bzw. Einheitswurzeln)."
        );
    }

    #[test]
    fn dollar_flanking_keeps_currency_shell_variables_and_regexes_literal() {
        for literal in [
            "costs $5 and $10",
            "From $5-$10 or ($5) to ($10)",
            "$HOME/$PATH and ($HOME)/($PATH)",
            "echo $a $b",
            "echo $HOME matches foo$",
            "Outer$Inner$Leaf",
            "^foo$ and ^bar$",
            "$$ is the shell's PID and $$ is a make escape",
        ] {
            let lines = laid(literal, 4000);
            assert_eq!(
                lines[0].text, literal,
                "{literal:?} must not be misread as mathematics"
            );
            assert!(lines[0]
                .runs
                .iter()
                .all(|run| run.emphasis == Emphasis::default()));
        }
        assert_eq!(
            laid("Price is $5 and $10, and $x^2$.", 4000)[0].text,
            "Price is $5 and $10, and x\u{b2}."
        );
        assert_eq!(
            laid("Replace $HOME with `$HOME`", 4000)[0].text,
            "Replace $HOME with $HOME"
        );
        assert_eq!(
            laid(r"Costs \$5 and \$10", 4000)[0].text,
            "Costs $5 and $10"
        );
        assert_eq!(laid(r"$\text{costs \$5}$", 4000)[0].text, "costs $5");
        let makefile = "In a Makefile, $$(CC) expands\nand $$(LD) expands.";
        let lines = laid(makefile, 4000);
        assert_eq!(
            lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            vec!["In a Makefile, $$(CC) expands", "and $$(LD) expands."]
        );
        assert_eq!(
            laid(r"$\sqrt[q]{x}$", 4000)[0].text,
            r"$\sqrt[q]{x}$",
            "a refused single-dollar formula stays verbatim instead of losing TeX punctuation"
        );
    }

    #[test]
    fn inline_double_dollar_multiline_dollar_quoted_and_top_level_environments_render() {
        assert_eq!(
            laid("- $$a^2 + b^2 = c^2$$", 4000)[0].text,
            "\u{2022} a\u{b2} + b\u{b2} = c\u{b2}"
        );
        let two_inline = laid("$$x=1$$ und $$y=2$$", 4000);
        assert_eq!(two_inline.len(), 1);
        assert_eq!(two_inline[0].text, "x = 1 und y = 2");

        let multiline = laid(
            "$$\\begin{aligned}\na &= b \\\\\nc &= d\n\\end{aligned}$$",
            4000,
        );
        assert_eq!(
            multiline
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a  = b", "c  = d"]
        );
        assert!(multiline.iter().all(|l| l.runs[0].x == MATH_INDENT));

        let top_level = laid("\\begin{align}\na &= b \\\\\nc &= d\n\\end{align}", 4000);
        assert_eq!(
            top_level
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a  = b", "c  = d"]
        );
        assert!(top_level.iter().all(|l| l.runs[0].x == MATH_INDENT));

        let quoted = laid("> \\[\na^2 + b^2 = c^2\n> \\]", 4000);
        assert_eq!(quoted.len(), 3, "unquoted middle line does not join quote");
        let quoted_ok = laid("> \\[\n> a^2 + b^2 = c^2\n> \\]", 4000);
        assert_eq!(quoted_ok.len(), 1);
        assert_eq!(quoted_ok[0].text, "a\u{b2} + b\u{b2} = c\u{b2}");
        assert_eq!(quoted_ok[0].decoration, Some(Decoration::Quote));
        assert!(quoted_ok[0].runs.iter().all(|run| run.emphasis.quoted));
        assert_eq!(quoted_ok[0].runs[0].x, INDENT_STEP + MATH_INDENT);

        let punctuated = laid("\\[\nx = y\n\\].", 4000);
        assert_eq!(punctuated.len(), 1);
        assert_eq!(punctuated[0].text, "x = y.");
    }

    #[test]
    fn emphasis_and_tables_preserve_inline_math_and_code() {
        let lines = laid("*Hinweis: $a*b$*", 4000);
        assert_eq!(lines[0].text, "Hinweis: a * b");
        assert!(lines[0].runs.iter().all(|run| run.emphasis.italic));

        let lines = laid(r"_Für \(x_{n+1}\) gilt_", 4000);
        assert_eq!(lines[0].text, "Für x\u{2099}\u{208a}\u{2081} gilt");
        assert!(lines[0].runs.iter().all(|run| run.emphasis.italic));

        let lines = laid("*see `a*b` here*", 4000);
        assert_eq!(lines[0].text, "see a*b here");
        assert!(lines[0].runs.iter().all(|run| run.emphasis.italic));
        assert!(lines[0]
            .runs
            .iter()
            .any(|run| run.emphasis.code && &lines[0].text[run.range.clone()] == "a*b"));

        let lines = laid(r"*a \* b*", 4000);
        assert_eq!(lines[0].text, "a * b");
        assert!(lines[0].runs.iter().all(|run| run.emphasis.italic));

        let table = laid(
            "| Formel | Bedeutung |\n|---|---|\n| $|x|$ | Betrag |\n| \\(|y|\\) | Wert |\n| `a | b` | Pipe |\n| $5 | $10 |",
            4000,
        );
        assert_eq!(
            table.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            vec![
                "Formel | Bedeutung",
                "|x| | Betrag",
                "|y| | Wert",
                "a | b | Pipe",
                "$5 | $10",
            ]
        );
    }

    #[test]
    fn dollar_inline_math_charges_layout_budget_and_stays_linear() {
        let source = "$a+b+c+d$";
        let characters = source.chars().count() + 1;
        let structural = characters
            * (mem::size_of::<Line>() + mem::size_of::<Run>() + mem::size_of::<Range<usize>>());
        let mut plain = LayoutBudget {
            work: usize::MAX,
            output: structural + source.len() * MAX_TABLE_COLUMNS,
        };
        assert_eq!(
            layout_bounded(source, Room::of(4000), &metrics(), &mut plain)[0].text,
            Captions::default().loading
        );
        let mut charged = LayoutBudget {
            work: usize::MAX,
            output: structural * math::EXPANSION + source.len() * MAX_TABLE_COLUMNS,
        };
        assert_eq!(
            layout_bounded(source, Room::of(4000), &metrics(), &mut charged)[0].text,
            "a + b + c + d"
        );

        for hostile in ["$a ".repeat(80 * 1024), "$".repeat(256 * 1024)] {
            let limit = hostile.len() * 3;
            let ((text, _spans), work) =
                inline_with_work_limit(&hostile, Emphasis::default(), limit);
            assert_eq!(text, hostile);
            assert!(work <= limit);
        }
    }

    /// How a conversation stands its blocks: a bar 24 rows tall with a
    /// control 40 columns wide, and its label at half the body size.
    fn barred(source: &str, width: i32) -> Vec<Line> {
        let metrics = Metrics {
            fences: FenceStyle {
                bar: 24,
                control: 40,
                label_size: BODY / 2.0,
                label_inset: 4,
            },
            ..metrics()
        };
        layout(source, Room::of(width), &metrics)
    }

    #[test]
    fn a_fence_keeps_the_language_it_names() {
        for (info, language) in [
            ("rust", Some("rust")),
            (" Python ", Some("Python")),
            ("rust,ignore", Some("rust")),
            ("ts title=\"a b\"", Some("ts")),
            ("{.sh}", Some("sh")),
            ("c++", Some("c++")),
            ("", None),
            ("   ", None),
        ] {
            let lines = laid(&format!("```{info}\ncode\n```"), 4000);
            let fence = &lines[0].fence.as_ref().expect("a fenced line").fence;
            assert_eq!(fence.language.as_deref(), language, "{info:?}");
        }
        let long = laid(&format!("```{}\ncode\n```", "é".repeat(500)), 4000);
        let language = long[0].fence.as_ref().unwrap().fence.language.clone();
        assert_eq!(
            language.unwrap().chars().count(),
            MAX_FENCE_LANGUAGE_CHARACTERS
        );
        assert_eq!(laid("prose", 4000)[0].fence, None);
    }

    #[test]
    fn a_bar_stands_in_rows_of_its_own_and_adds_no_line_to_copy() {
        let source = "```rust\na\nb\n```\n```\n```";
        let (plain, lines) = (laid(source, 4000), barred(source, 4000));
        assert_eq!(
            lines.iter().map(|line| &line.text).collect::<Vec<_>>(),
            plain.iter().map(|line| &line.text).collect::<Vec<_>>(),
            "the bar is no line a selection could take"
        );
        assert_eq!(
            lines.iter().map(Line::head).collect::<Vec<_>>(),
            [24, 0, 24],
            "only a block's first line keeps the bar's rows, an empty block's too"
        );
        for (with, without) in lines.iter().zip(&plain) {
            assert_eq!(with.height, without.height + with.head());
            assert_eq!(with.baseline, without.baseline + with.head());
            assert_eq!(without.head(), 0);
        }
        // "rust" is four characters of two columns, with its insets.
        assert_eq!(lines[0].width, 4 * 2 + 4 + 4 * 2 + 40);
        assert_eq!(lines[0].width, lines[1].width);
        assert!(
            barred(source, 30).iter().all(|line| line.width <= 30),
            "a bar never widens a block past its room"
        );

        let chart = "```mermaid\nflowchart TD\n  A --> B\n```";
        let (plain, lines) = (laid(chart, 4000), barred(chart, 4000));
        let diagram = lines[0].diagram.as_ref().expect("a drawn chart");
        assert_eq!(lines[0].height, diagram.height + 24);
        assert_eq!(plain[0].height, diagram.height);
    }

    #[test]
    fn only_a_diff_tells_its_lines_apart() {
        let body = "--- a/one\n+++ b/one\n@@ -1,2 +1,2 @@\n kept\n-old\n+new\n-\n+";
        let tones = |info: &str, width: i32| {
            laid(&format!("```{info}\n{body}\n```"), width)
                .iter()
                .map(|line| line.fence.as_ref().unwrap().tone)
                .collect::<Vec<_>>()
        };
        use DiffTone::{Added, Hunk, Plain, Removed};
        let wanted = [Plain, Plain, Hunk, Plain, Removed, Added, Removed, Added];
        for info in ["diff", "patch", "DIFF"] {
            assert_eq!(tones(info, 4000), wanted, "{info}");
        }
        assert_eq!(tones("rust", 4000), [Plain; 8]);
        assert_eq!(tones("", 4000), [Plain; 8]);

        let wrapped = laid(
            "```diff\n+one two three four\n```",
            (9.0 * CHARACTER) as i32 + PANEL_PADDING * 2,
        );
        assert!(wrapped.len() > 1 && wrapped[1].continuation);
        assert!(
            wrapped
                .iter()
                .all(|line| line.fence.as_ref().unwrap().tone == Added),
            "a wrapped line is added to its end"
        );
    }
}

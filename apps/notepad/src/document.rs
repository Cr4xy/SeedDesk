//! Text is a single String indexed by byte offsets so edits and inverses are simple splices, while
//! a line-range index is maintained around each splice for window rendering and click routing.

#[path = "text_journal.rs"]
mod text_journal;

#[path = "line_edits.rs"]
mod line_edits;
pub use line_edits::Occurrence;

use std::borrow::Cow;
use std::cell::Cell;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DOCUMENT: AtomicU64 = AtomicU64::new(1);

/// Identity of one admitted text snapshot, independent of another buffer's local revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Version {
    pub document: u64,
    pub revision: u64,
}

use seeddesk_app_widgets::undo::{Applied, Direction, History};
use seeddesk_ui::text_history::{EditKind, EditRun};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyRefusal {
    Stale,
    InvalidPlan,
}

pub const TAB_WIDTH: usize = 4;

/// How many steps Undo goes back. Each keeps only the text it replaced and inserted, never the
/// whole document; [`UNDO_BYTES`] bounds what large steps hold together.
const UNDO_DEPTH: usize = 512;

/// What the steps Undo can take back weigh together, as [`change_bytes`] measures them.
const UNDO_BYTES: usize = 32 * 1024 * 1024;

/// Normalize incoming edits before their byte lengths become caret/history
/// offsets. A lone carriage return remains document content.
fn insertion_text(text: &str) -> Cow<'_, str> {
    if text.contains("\r\n") {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

/// How a file ends its lines. Notepad works in `\n` internally and writes back
/// whatever the file it read used, so opening and saving a file that came from
/// somewhere else does not rewrite every line of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineEnding {
    #[default]
    Lf,
    CrLf,
}

impl LineEnding {
    pub fn detect(text: &str) -> Self {
        let carriage_returns = text.matches("\r\n").count();
        let lines = text.matches('\n').count();
        if carriage_returns > 0 && carriage_returns * 2 >= lines {
            Self::CrLf
        } else {
            Self::Lf
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    pub line: usize,
    /// Byte offset inside that line.
    pub byte: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    Up(usize),
    Down(usize),
    LineStart,
    LineEnd,
    DocumentStart,
    DocumentEnd,
}

#[derive(Clone, Debug)]
struct Splice {
    at: usize,
    removed: String,
    inserted: String,
}

/// One undo step holds all multi-caret splices in execution order plus before/after carets; undo
/// and redo replay the same splices in opposite directions unchanged.
#[derive(Clone, Debug)]
struct Change {
    splices: Vec<Splice>,
    /// Independent edits in original coordinates, composed in one pass.
    batched: bool,
    before: Vec<Cursor>,
    after: Vec<Cursor>,
    /// How the file was written before and after, when a reload changed it.
    form: Option<(Form, Form)>,
}

/// What a step weighs against [`UNDO_BYTES`]. One step counts for at most half of that, so an
/// edit or reload larger than the whole budget can still be undone after typing goes on.
fn change_bytes(change: &Change) -> usize {
    change
        .splices
        .iter()
        .map(|splice| size_of::<Splice>() + splice.removed.len() + splice.inserted.len())
        .sum::<usize>()
        .min(UNDO_BYTES / 2)
}

/// How a file writes its text: its line endings and its encoding.
type Form = (LineEnding, crate::representation::Encoding);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub caret: usize,
    pub anchor: usize,
    /// The display column a run of **Up** or **Down** keeps, so passing a
    /// short line does not drag the caret left for good.
    goal: Option<usize>,
}

impl Cursor {
    pub const fn at(offset: usize) -> Self {
        Self {
            caret: offset,
            anchor: offset,
            goal: None,
        }
    }

    #[cfg(test)]
    pub const fn selecting(anchor: usize, caret: usize) -> Self {
        Self {
            caret,
            anchor,
            goal: None,
        }
    }

    pub fn range(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        (self.caret != self.anchor).then(|| self.range())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Word,
    Symbol,
}

fn class_of(character: char) -> Class {
    if character.is_whitespace() {
        Class::Space
    } else if character.is_alphanumeric() || character == '_' {
        Class::Word
    } else {
        Class::Symbol
    }
}

pub fn display_column(line: &str, byte: usize) -> usize {
    display_column_from(line, byte, 0)
}

/// Count a fragment from its original tab-stop column.
pub fn display_column_from(line: &str, byte: usize, mut column: usize) -> usize {
    if line.is_ascii() && !line.as_bytes().contains(&b'\t') {
        return column.saturating_add(byte.min(line.len()));
    }
    for (offset, character) in line.char_indices() {
        if offset >= byte {
            break;
        }
        column = advance_column(column, character);
    }
    column
}

pub fn display_width(line: &str) -> usize {
    display_column(line, line.len())
}

pub fn byte_at_display_column(line: &str, column: usize) -> usize {
    byte_at_column_from(line, column, 0)
}

/// Locate a column within a fragment with an absolute origin.
pub fn byte_at_column_from(line: &str, column: usize, mut current: usize) -> usize {
    if line.is_ascii() && !line.as_bytes().contains(&b'\t') {
        return column.saturating_sub(current).min(line.len());
    }
    for (offset, character) in line.char_indices() {
        if current >= column {
            return offset;
        }
        let next = advance_column(current, character);
        // A click inside a tab's own run of columns belongs to whichever of
        // its two ends is nearer, so a caret never lands in the middle of one.
        if next > column {
            return if column - current >= next - column {
                offset + character.len_utf8()
            } else {
                offset
            };
        }
        current = next;
    }
    line.len()
}

/// FNV-1a over some bytes. This answers one question — did the content
/// change — for which a short, fast, non-cryptographic digest is exactly the
/// right tool.
pub fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub const fn advance_column(column: usize, character: char) -> usize {
    if matches!(character, '\t') {
        column + TAB_WIDTH - column % TAB_WIDTH
    } else {
        column + 1
    }
}

/// The part of a text that Replace keeps to, which moves along with every change to the text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum KeptRange {
    #[default]
    Whole,
    At(Range<usize>),
    /// The part was replaced together with text around it, so nothing of it can be told any more.
    Lost,
}

impl KeptRange {
    /// `edited` became `inserted` bytes. Text put right at either end belongs to the part, so that
    /// taking a replacement there back gives the part back whole.
    fn follow(&mut self, edited: &Range<usize>, inserted: usize) {
        let Self::At(part) = self else {
            return;
        };
        let moved = |offset: usize| offset - edited.len() + inserted;
        *self = if edited.end < part.start {
            Self::At(moved(part.start)..moved(part.end))
        } else if edited.start > part.end {
            return;
        } else if edited.start >= part.start && edited.end <= part.end {
            Self::At(part.start..moved(part.end))
        } else if edited.start <= part.start && edited.end >= part.end {
            Self::Lost
        } else if edited.start > part.start {
            Self::At(part.start..edited.start)
        } else {
            Self::At(edited.start + inserted..moved(part.end))
        };
    }

    fn lose(&mut self) {
        if matches!(self, Self::At(_)) {
            *self = Self::Lost;
        }
    }
}

pub struct Document {
    identity: u64,
    kept: KeptRange,
    text_access: text_journal::Journal,
    text: String,
    caret: usize,
    anchor: usize,
    /// Extra carets beyond the primary one, kept sorted in text order (empty when only one caret is
    /// active).
    extra: Vec<Cursor>,
    lines: Vec<Range<usize>>,
    ending: LineEnding,
    encoding: crate::representation::Encoding,
    history: History<Change>,
    typing: EditRun,
    revision: u64,
    selection_revision: u64,
    /// A digest of the text, which is what says whether the buffer still
    /// holds what was last stored. A counter cannot: undoing back to the
    /// stored text leaves the buffer exactly as it was saved.
    digest: Cell<Option<u64>>,
    saved_digest: Option<(usize, u64)>,
    /// How what was last stored is written, which undoing a reload can differ
    /// from while the text is the same.
    saved_form: Form,
    longest: usize,
    longest_line: usize,
    #[cfg(test)]
    hashed_bytes: Cell<usize>,
    #[cfg(test)]
    rebuilt_lines: usize,
    preferred_column: Option<usize>,
}

/// `text` with every CRLF made a lone line feed, in a string reserved once
/// for the text's length. It never grows, so it holds no more than the text
/// does: [`document_bytes`] counts it so.
fn normalized(text: &str) -> String {
    if !text.contains("\r\n") {
        return text.to_owned();
    }
    let mut normalized = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("\r\n") {
        normalized.push_str(&rest[..at]);
        normalized.push('\n');
        rest = &rest[at + 2..];
    }
    normalized.push_str(rest);
    normalized
}

/// What a document of a text `text_len` bytes long with `line_breaks` line
/// feeds keeps: its own copy of the text and its line index, both built at
/// their exact size ([`normalized`], `Document::refresh`).
pub fn document_bytes(text_len: u64, line_breaks: u64) -> u64 {
    let range = std::mem::size_of::<Range<usize>>() as u64;
    text_len.saturating_add(range.saturating_mul(line_breaks.saturating_add(1)))
}

impl Document {
    pub fn new(text: &str, ending: LineEnding) -> Self {
        let text = normalized(text);
        let text_access = text_journal::Journal::new(&text);
        let mut document = Self {
            text_access,
            kept: KeptRange::Whole,
            identity: NEXT_DOCUMENT.fetch_add(1, Ordering::Relaxed),
            text,
            caret: 0,
            anchor: 0,
            extra: Vec::new(),
            lines: Vec::new(),
            ending,
            encoding: Default::default(),
            history: History::new(UNDO_DEPTH).with_bytes(UNDO_BYTES, change_bytes),
            typing: EditRun::default(),
            revision: 0,
            selection_revision: 0,
            digest: Cell::new(None),
            saved_digest: None,
            saved_form: (ending, Default::default()),
            longest: 0,
            longest_line: 0,
            #[cfg(test)]
            hashed_bytes: Cell::new(0),
            #[cfg(test)]
            rebuilt_lines: 0,
            preferred_column: None,
        };
        document.refresh();
        document.mark_saved();
        document
    }

    #[cfg(test)]
    pub fn kept_bytes(&self) -> u64 {
        (self.text.capacity() + self.lines.capacity() * std::mem::size_of::<Range<usize>>()) as u64
    }

    pub fn from_file_text(text: &str) -> Self {
        Self::new(text, LineEnding::detect(text))
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub const fn kept_range(&self) -> &KeptRange {
        &self.kept
    }

    /// Keep Replace to `part`, or to nothing less than the whole text.
    pub fn keep_range(&mut self, part: Option<Range<usize>>) {
        self.kept = part.map_or(KeptRange::Whole, KeptRange::At);
    }

    pub fn text_control_id(&self) -> String {
        format!("notepad-document-{}", self.identity)
    }
    pub fn enable_text_access(&mut self, enabled: bool) {
        self.text_access.enable(enabled);
    }
    pub fn text_state(
        &self,
        editable: bool,
    ) -> Option<seeddesk_app_window::accessibility::TextState> {
        self.text_access
            .state(&self.text, self.caret, self.anchor, editable)
    }
    pub fn text_revision(&self) -> u64 {
        self.text_access.revision()
    }
    pub fn take_text_update(&mut self) -> Option<seeddesk_app_window::accessibility::TextUpdate> {
        let id = self.text_control_id();
        self.text_access.take(id)
    }

    pub const fn encoding(&self) -> crate::representation::Encoding {
        self.encoding
    }
    /// Say how the file this text came from is encoded.
    pub fn set_encoding(&mut self, encoding: crate::representation::Encoding) {
        self.encoding = encoding;
        self.saved_form.1 = encoding;
    }

    const fn form(&self) -> Form {
        (self.ending, self.encoding)
    }

    pub const fn line_ending(&self) -> LineEnding {
        self.ending
    }

    pub fn file_text(&self) -> String {
        match self.ending {
            LineEnding::Lf => self.text.clone(),
            LineEnding::CrLf => self.text.replace('\n', "\r\n"),
        }
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn line(&self, index: usize) -> &str {
        self.lines
            .get(index)
            .map_or("", |range| &self.text[range.clone()])
    }

    pub fn line_start(&self, index: usize) -> usize {
        self.lines
            .get(index)
            .map_or(self.text.len(), |range| range.start)
    }

    pub fn line_end(&self, index: usize) -> usize {
        self.lines
            .get(index)
            .map_or(self.text.len(), |range| range.end)
    }

    pub const fn caret(&self) -> usize {
        self.caret
    }

    pub const fn selection_anchor(&self) -> usize {
        self.anchor
    }

    pub const fn version(&self) -> Version {
        Version {
            document: self.identity,
            revision: self.revision,
        }
    }

    pub const fn revision(&self) -> u64 {
        self.revision
    }

    pub const fn selection_revision(&self) -> u64 {
        self.selection_revision
    }

    pub fn is_modified(&self) -> bool {
        self.saved_form != self.form()
            || self
                .saved_digest
                .is_none_or(|(length, digest)| length != self.text.len() || digest != self.digest())
    }

    pub fn mark_saved(&mut self) {
        self.saved_digest = Some((self.text.len(), self.digest()));
        self.saved_form = self.form();
    }

    /// Record that what is stored no longer matches, without touching the
    /// text — used when a save failed after the buffer was already written.
    pub fn mark_unsaved(&mut self) {
        self.saved_digest = None;
    }

    pub fn position_of(&self, offset: usize) -> Position {
        let offset = offset.min(self.text.len());
        let line = match self.lines.binary_search_by(|range| {
            match (range.start > offset, range.end < offset) {
                (true, _) => std::cmp::Ordering::Greater,
                (_, true) => std::cmp::Ordering::Less,
                _ => std::cmp::Ordering::Equal,
            }
        }) {
            Ok(line) => line,
            Err(line) => line.min(self.lines.len().saturating_sub(1)),
        };
        Position {
            line,
            byte: offset - self.line_start(line),
        }
    }

    pub fn offset_at_column(&self, line: usize, column: usize) -> usize {
        let line = line.min(self.lines.len().saturating_sub(1));
        self.line_start(line) + byte_at_display_column(self.line(line), column)
    }

    pub fn caret_column(&self) -> usize {
        let position = self.position_of(self.caret);
        display_column(self.line(position.line), position.byte)
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        (self.caret != self.anchor)
            .then(|| self.caret.min(self.anchor)..self.caret.max(self.anchor))
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|range| &self.text[range])
    }

    /// Every caret, the primary one first and the rest in text order.
    pub fn cursors(&self) -> Vec<Cursor> {
        let mut all = Vec::with_capacity(1 + self.extra.len());
        all.push(self.primary());
        all.extend_from_slice(&self.extra);
        all
    }

    pub fn cursor_count(&self) -> usize {
        1 + self.extra.len()
    }

    pub fn has_extra_carets(&self) -> bool {
        !self.extra.is_empty()
    }

    /// Every selection that holds something, in text order.
    pub fn selections(&self) -> Vec<Range<usize>> {
        let mut all: Vec<Range<usize>> = self
            .cursors()
            .iter()
            .filter_map(Cursor::selection)
            .collect();
        all.sort_by_key(|range| range.start);
        all
    }

    pub fn selected_texts(&self) -> Vec<&str> {
        self.selections()
            .into_iter()
            .map(|range| &self.text[range])
            .collect()
    }

    /// Replace every caret at once. The first is the primary one; carets that
    /// land on each other or whose selections overlap become one.
    pub fn set_cursors(&mut self, cursors: Vec<Cursor>) {
        self.store_cursors(cursors);
        self.end_typing();
    }

    /// Put one more caret at `offset`, or take away the one already standing
    /// there when there are others left. The new caret becomes the primary
    /// one, because it is where the reader is looking.
    pub fn toggle_caret(&mut self, offset: usize) {
        let offset = self.floor_boundary(offset.min(self.text.len()));
        let mut all = self.cursors();
        if all.len() > 1 {
            if let Some(index) = all
                .iter()
                .position(|cursor| cursor.caret == offset && cursor.anchor == offset)
            {
                all.remove(index);
                self.set_cursors(all);
                return;
            }
        }
        all.insert(0, Cursor::at(offset));
        self.set_cursors(all);
    }

    pub fn collapse_to_primary(&mut self) {
        self.selection_revision = self.selection_revision.wrapping_add(1);
        self.extra.clear();
    }

    fn primary(&self) -> Cursor {
        Cursor {
            caret: self.caret,
            anchor: self.anchor,
            goal: self.preferred_column,
        }
    }

    fn store_cursors(&mut self, cursors: Vec<Cursor>) {
        self.selection_revision = self.selection_revision.wrapping_add(1);
        let mut marked: Vec<(Cursor, bool)> = cursors
            .into_iter()
            .enumerate()
            .map(|(index, cursor)| {
                let caret = self.floor_boundary(cursor.caret.min(self.text.len()));
                let anchor = self.floor_boundary(cursor.anchor.min(self.text.len()));
                (
                    Cursor {
                        caret,
                        anchor,
                        goal: cursor.goal,
                    },
                    index == 0,
                )
            })
            .collect();
        if marked.is_empty() {
            marked.push((Cursor::at(self.caret.min(self.text.len())), true));
        }
        marked.sort_by_key(|(cursor, _)| (cursor.range().start, cursor.range().end));
        let mut merged: Vec<(Cursor, bool)> = Vec::with_capacity(marked.len());
        for (cursor, primary) in marked {
            if let Some((last, last_primary)) = merged.last_mut() {
                let (a, b) = (last.range(), cursor.range());
                if b.start < a.end || a == b {
                    let union = a.start.min(b.start)..a.end.max(b.end);
                    let forwards = last.caret >= last.anchor;
                    *last = if forwards {
                        Cursor {
                            caret: union.end,
                            anchor: union.start,
                            goal: None,
                        }
                    } else {
                        Cursor {
                            caret: union.start,
                            anchor: union.end,
                            goal: None,
                        }
                    };
                    *last_primary |= primary;
                    continue;
                }
            }
            merged.push((cursor, primary));
        }
        let primary_index = merged.iter().position(|(_, primary)| *primary).unwrap_or(0);
        let (primary, _) = merged.remove(primary_index);
        self.caret = primary.caret;
        self.anchor = primary.anchor;
        self.preferred_column = primary.goal;
        self.extra = merged.into_iter().map(|(cursor, _)| cursor).collect();
    }

    pub fn select_all(&mut self) {
        self.selection_revision = self.selection_revision.wrapping_add(1);
        self.extra.clear();
        self.anchor = 0;
        self.caret = self.text.len();
        self.end_typing();
    }

    pub fn place_caret(&mut self, offset: usize, extend: bool) {
        self.selection_revision = self.selection_revision.wrapping_add(1);
        let offset = self.floor_boundary(offset.min(self.text.len()));
        self.extra.clear();
        self.caret = offset;
        if !extend {
            self.anchor = offset;
        }
        self.preferred_column = None;
        self.end_typing();
    }

    pub fn word_at(&self, offset: usize) -> Range<usize> {
        let offset = self.floor_boundary(offset.min(self.text.len()));
        let position = self.position_of(offset);
        let line_start = self.line_start(position.line);
        let line = self.line(position.line);
        let inside = offset - line_start;
        let class = line[inside..]
            .chars()
            .next()
            .or_else(|| line[..inside].chars().next_back())
            .map_or(Class::Space, class_of);
        let mut start = inside;
        for (index, character) in line[..inside].char_indices().rev() {
            if class_of(character) == class {
                start = index;
            } else {
                break;
            }
        }
        let mut end = inside;
        for (index, character) in line[inside..].char_indices() {
            if class_of(character) == class {
                end = inside + index + character.len_utf8();
            } else {
                break;
            }
        }
        (line_start + start)..(line_start + end)
    }

    pub fn selected_word(&self) -> Option<&str> {
        let range = self.selection()?;
        let word = &self.text[range.clone()];
        if !word
            .chars()
            .all(|character| class_of(character) == Class::Word)
        {
            return None;
        }
        let before = self.text[..range.start].chars().next_back();
        let after = self.text[range.end..].chars().next();
        let bounded = |neighbour: Option<char>| {
            neighbour.is_none_or(|character| class_of(character) != Class::Word)
        };
        (bounded(before) && bounded(after)).then_some(word)
    }

    pub fn select_range(&mut self, range: Range<usize>) {
        self.selection_revision = self.selection_revision.wrapping_add(1);
        self.extra.clear();
        self.anchor = self.floor_boundary(range.start.min(self.text.len()));
        self.caret = self.floor_boundary(range.end.min(self.text.len()));
        self.preferred_column = None;
        self.end_typing();
    }

    pub fn move_caret(&mut self, motion: Motion, extend: bool) {
        let moved = self
            .cursors()
            .into_iter()
            .map(|cursor| self.moved(cursor, motion, extend))
            .collect();
        self.store_cursors(moved);
        self.end_typing();
    }

    fn moved(&self, cursor: Cursor, motion: Motion, extend: bool) -> Cursor {
        let target = match motion {
            Motion::Left => {
                if let (false, Some(selection)) = (extend, cursor.selection()) {
                    selection.start
                } else {
                    self.previous_boundary(cursor.caret)
                }
            }
            Motion::Right => {
                if let (false, Some(selection)) = (extend, cursor.selection()) {
                    selection.end
                } else {
                    self.next_boundary(cursor.caret)
                }
            }
            Motion::WordLeft => self.word_boundary_before(cursor.caret),
            Motion::WordRight => self.word_boundary_after(cursor.caret),
            Motion::Up(rows) => return self.moved_vertically(cursor, -(rows as isize), extend),
            Motion::Down(rows) => return self.moved_vertically(cursor, rows as isize, extend),
            Motion::LineStart => {
                let position = self.position_of(cursor.caret);
                let line = self.line(position.line);
                let indent = line.len() - line.trim_start().len();
                // Home goes to the first real character, and to the very start
                // when the caret is already there.
                if position.byte == indent {
                    self.line_start(position.line)
                } else {
                    self.line_start(position.line) + indent
                }
            }
            Motion::LineEnd => self.line_end(self.position_of(cursor.caret).line),
            Motion::DocumentStart => 0,
            Motion::DocumentEnd => self.text.len(),
        };
        let caret = self.floor_boundary(target);
        Cursor {
            caret,
            anchor: if extend { cursor.anchor } else { caret },
            goal: None,
        }
    }

    fn moved_vertically(&self, cursor: Cursor, rows: isize, extend: bool) -> Cursor {
        let position = self.position_of(cursor.caret);
        let column = cursor
            .goal
            .unwrap_or_else(|| display_column(self.line(position.line), position.byte));
        let target = position
            .line
            .saturating_add_signed(rows)
            .min(self.line_count().saturating_sub(1));
        let caret = self.offset_at_column(target, column);
        Cursor {
            caret,
            anchor: if extend { cursor.anchor } else { caret },
            goal: Some(column),
        }
    }

    pub fn insert(&mut self, text: &str) {
        let text = insertion_text(text);
        self.insert_normalized(&text);
    }

    fn insert_normalized(&mut self, text: &str) {
        let single = text.chars().count() == 1 && !text.contains('\n');
        let edits = self
            .cursors()
            .iter()
            .map(|cursor| (cursor.range(), text.to_owned()))
            .collect();
        self.apply(edits, single.then_some(EditKind::Typing));
    }

    /// Insert a deliberate external edit as its own Undo entry, independent
    /// of typing immediately before and after even for one character.
    pub fn insert_grouped(&mut self, text: &str) {
        let text = insertion_text(text);
        self.end_typing();
        let edits = self
            .cursors()
            .iter()
            .map(|cursor| (cursor.range(), text.as_ref().to_owned()))
            .collect();
        self.apply(edits, None);
        self.end_typing();
    }

    /// Validate the entire IME batch before changing source or history. A
    /// committed string is inserted at every caret as one isolated undo step.
    /// The transient preedit belongs to the window, never to this document.
    pub fn apply_composition(
        &mut self,
        context: &seeddesk_ui::composition::Context,
        transaction: &seeddesk_ui::composition::Transaction,
    ) -> Result<seeddesk_ui::composition::EditPlan, seeddesk_ui::composition::Invalid> {
        use seeddesk_ui::composition;
        let plan = composition::apply(&self.text, self.caret, self.anchor, context, transaction)?;
        if !plan.committed {
            return Ok(plan);
        }
        self.end_typing();
        if let Some(commit) = &transaction.update.commit {
            let mut edits = Vec::new();
            for (index, cursor) in self.cursors().into_iter().enumerate() {
                // Only primary caret's surrounding text is exposed to IME; extra carets insert
                // without delete_before/after.
                let range = if index == 0 {
                    cursor.range().start - transaction.update.delete_before as usize
                        ..cursor.range().end + transaction.update.delete_after as usize
                } else {
                    cursor.range()
                };
                edits.push((range, insertion_text(commit).into_owned()));
            }
            self.apply_ranges(edits, None, false);
        } else if !plan.replacements.is_empty() {
            let before = self.cursors();
            let mut after = before.clone();
            let mut splices = Vec::new();
            for replacement in &plan.replacements {
                let removed = self.text[replacement.range.clone()].to_owned();
                self.splice(replacement.range.clone(), &replacement.text);
                shift_cursors(&mut after, &replacement.range, replacement.text.len());
                splices.push(Splice {
                    at: replacement.range.start,
                    removed,
                    inserted: replacement.text.clone(),
                });
            }
            after[0].caret = plan.cursor;
            after[0].anchor = plan.anchor;
            self.record(splices, before, after, None, false);
        }
        self.end_typing();
        Ok(plan)
    }

    /// Insert one piece of text at each caret: the first piece at the caret
    /// that stands first in the text, and so on down. This is how a pasted
    /// list of lines is shared out, one line to each caret.
    pub fn insert_each(&mut self, pieces: &[String]) {
        let cursors = self.cursors();
        if pieces.len() != cursors.len() {
            // Normalize each piece before joining so a trailing CR cannot merge with the inserted
            // '\n' into CRLF.
            let pieces: Vec<_> = pieces.iter().map(|piece| insertion_text(piece)).collect();
            let joined = pieces.join("\n");
            self.insert_normalized(&joined);
            return;
        }
        let mut order: Vec<usize> = (0..cursors.len()).collect();
        order.sort_by_key(|index| cursors[*index].range().start);
        let mut edits = vec![(0..0, String::new()); cursors.len()];
        for (rank, index) in order.into_iter().enumerate() {
            edits[index] = (
                cursors[index].range(),
                insertion_text(&pieces[rank]).into_owned(),
            );
        }
        self.apply(edits, None);
    }

    /// Breaks the line and copies the leading indentation remaining above the break, recorded as a
    /// single undo step.
    pub fn insert_new_line(&mut self) {
        let edits = self
            .cursors()
            .iter()
            .map(|cursor| {
                let range = cursor.range();
                let mut text = String::from("\n");
                text.push_str(self.indentation_before(range.start));
                (range, text)
            })
            .collect();
        self.apply(edits, None);
    }

    /// Returns leading spaces/tabs before offset (empty if breaking at line start so existing
    /// indent moves down whole).
    /// Only spaces and tabs count, matching column arithmetic; stray CR or NBSP are content and
    /// must not repeat.
    fn indentation_before(&self, offset: usize) -> &str {
        let position = self.position_of(offset);
        let line = self.line(position.line);
        let above = &line[..position.byte.min(line.len())];
        let end = above
            .find(|character: char| !matches!(character, ' ' | '\t'))
            .unwrap_or(above.len());
        &above[..end]
    }

    pub fn delete_backward(&mut self, word: bool) {
        self.delete_direction(false, word);
    }

    pub fn delete_forward(&mut self, word: bool) {
        self.delete_direction(true, word);
    }

    fn delete_direction(&mut self, forward: bool, word: bool) {
        let cursors = self.cursors();
        let kind = match cursors.as_slice() {
            [cursor] if !word && cursor.selection().is_none() => Some(if forward {
                EditKind::Delete
            } else {
                EditKind::Backspace
            }),
            _ => None,
        };
        let edits = cursors
            .iter()
            .map(|cursor| {
                if let Some(selection) = cursor.selection() {
                    return (selection, String::new());
                }
                let range = if forward {
                    let end = if word {
                        self.word_boundary_after(cursor.caret)
                    } else {
                        self.next_boundary(cursor.caret)
                    };
                    cursor.caret..end
                } else {
                    let start = if word {
                        self.word_boundary_before(cursor.caret)
                    } else {
                        self.previous_boundary(cursor.caret)
                    };
                    start..cursor.caret
                };
                (range, String::new())
            })
            .collect();
        self.apply(edits, kind);
    }

    pub fn delete_selections(&mut self) {
        let edits = self
            .cursors()
            .iter()
            .map(|cursor| (cursor.range(), String::new()))
            .collect();
        self.apply(edits, None);
    }

    fn reset_after_replace(&mut self) {
        self.kept.lose();
        self.extra.clear();
        self.caret = self.floor_boundary(self.caret.min(self.text.len()));
        self.anchor = self.caret;
        self.history.forget();
        self.typing.end();
        self.revision = self.revision.wrapping_add(1);
        self.preferred_column = None;
    }

    /// Replace the whole text, keeping no way back to what it held. This is
    /// how a file reloaded from disk arrives; the history would describe a
    /// document that no longer exists.
    pub fn replace_all(&mut self, text: &str, ending: LineEnding) {
        let replacement = normalized(text);
        self.text_access
            .splice(&self.text, 0..self.text.len(), &replacement);
        self.text = replacement;
        self.ending = ending;
        self.reset_after_replace();
        self.refresh();
        self.mark_saved();
    }

    /// Adopts a worker-built Document (moving its text, line index, and cached digest without
    /// re-normalizing, copying, or measuring) while resetting carets/history like replace_all.
    /// Preserves this buffer's identity and accessibility text_access receipt chain (journal still
    /// records old/new scalar splice and retains bounded receipts).
    pub fn replace_prepared(&mut self, prepared: Self) {
        debug_assert!(prepared.digest.get().is_some());
        debug_assert_eq!(
            prepared.saved_digest,
            prepared
                .digest
                .get()
                .map(|digest| (prepared.text.len(), digest))
        );
        self.text_access
            .splice(&self.text, 0..self.text.len(), &prepared.text);
        self.text = prepared.text;
        self.lines = prepared.lines;
        self.ending = prepared.ending;
        self.encoding = prepared.encoding;
        self.longest = prepared.longest;
        self.longest_line = prepared.longest_line;
        self.digest = prepared.digest;
        self.saved_digest = prepared.saved_digest;
        self.saved_form = prepared.saved_form;
        self.reset_after_replace();
    }

    /// Whether this document would be written to a file as `other` would.
    pub fn same_file(&self, other: &Self) -> bool {
        self.form() == other.form() && self.text == other.text
    }

    /// Adopts a worker-built Document as [`Document::replace_prepared`] does, but as one undo step
    /// that brings back the text, carets, line endings and encoding it replaced. Answers whether
    /// there was anything to replace; the same content only takes over what counts as saved.
    pub fn reload_prepared(&mut self, prepared: Self) -> bool {
        self.end_typing();
        let form = (self.form(), prepared.form());
        let same_text = self.text == prepared.text;
        self.saved_digest = prepared.saved_digest;
        self.saved_form = prepared.saved_form;
        if same_text && form.0 == form.1 {
            return false;
        }
        let before = self.cursors();
        let mut splices = Vec::new();
        if !same_text {
            self.text_access
                .splice(&self.text, 0..self.text.len(), &prepared.text);
            self.kept.lose();
            let inserted = prepared.text.clone();
            let mut removed = std::mem::replace(&mut self.text, prepared.text);
            removed.shrink_to_fit();
            splices.push(Splice {
                at: 0,
                removed,
                inserted,
            });
            self.lines = prepared.lines;
            self.longest = prepared.longest;
            self.longest_line = prepared.longest_line;
            self.digest = prepared.digest;
        }
        (self.ending, self.encoding) = form.1;
        let after = vec![Cursor::at(self.floor_boundary(self.caret))];
        self.history.record(Change {
            splices,
            batched: false,
            before,
            after: after.clone(),
            form: Some(form),
        });
        self.revision = self.revision.wrapping_add(1);
        self.store_cursors(after);
        true
    }

    /// The most memory [`Document::reload_prepared`] keeps for Undo and then needs to take it
    /// back: both texts, and one of them built again with its line index while its storage grows.
    /// The replaced text is already held, so counting it again is the margin left free.
    pub fn reload_bytes(&self, prepared: &Self) -> u64 {
        let built = |document: &Self| {
            document_bytes(document.text.len() as u64, document.lines.len() as u64)
        };
        (self.text.len() as u64)
            .saturating_add(prepared.text.len() as u64)
            .saturating_add(built(self).max(built(prepared)).saturating_mul(2))
    }

    /// Moves every touched line (including the caret's line when a selection ends at column 0) up
    /// or down one line as one undo step.
    /// No-ops completely if any touched line is already at the document edge.
    pub fn move_lines(&mut self, down: bool) -> bool {
        let before = self.cursors();
        let mut blocks: Vec<(usize, usize)> = before
            .iter()
            .map(|cursor| {
                let range = cursor.range();
                let first = self.position_of(range.start).line;
                let last = self.position_of(range.end).line;
                (first, last)
            })
            .collect();
        blocks.sort_unstable();
        // Blocks that touch move as one, or the line between them would be
        // asked to swap with both.
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(blocks.len());
        for (first, last) in blocks {
            match merged.last_mut() {
                Some(previous) if first <= previous.1 + 1 => previous.1 = previous.1.max(last),
                _ => merged.push((first, last)),
            }
        }
        let at_edge = merged.iter().any(|&(first, last)| {
            if down {
                last + 1 >= self.line_count()
            } else {
                first == 0
            }
        });
        if merged.is_empty() || at_edge {
            return false;
        }
        // Each block swaps with the adjacent line in one splice; carets shift by that line's byte
        // length plus its line break.
        let moves: Vec<(Range<usize>, String, isize)> = merged
            .iter()
            .map(|&(first, last)| {
                let lines = (first..=last)
                    .map(|index| self.line(index))
                    .collect::<Vec<_>>()
                    .join("\n");
                if down {
                    let passed = self.line(last + 1);
                    (
                        self.line_start(first)..self.line_end(last + 1),
                        format!("{passed}\n{lines}"),
                        passed.len() as isize + 1,
                    )
                } else {
                    let passed = self.line(first - 1);
                    (
                        self.line_start(first - 1)..self.line_end(last),
                        format!("{lines}\n{passed}"),
                        -(passed.len() as isize + 1),
                    )
                }
            })
            .collect();
        let shift_of = |offset: usize| {
            moves
                .iter()
                .zip(&merged)
                .find(|(_, &(first, last))| (first..=last).contains(&self.position_of(offset).line))
                .map_or(0, |((_, _, shift), _)| *shift)
        };
        let after: Vec<Cursor> = before
            .iter()
            .map(|cursor| {
                let shift = shift_of(cursor.range().start);
                Cursor {
                    caret: cursor.caret.saturating_add_signed(shift),
                    anchor: cursor.anchor.saturating_add_signed(shift),
                    goal: None,
                }
            })
            .collect();
        let mut splices = Vec::with_capacity(moves.len());
        for (range, text, _) in moves.into_iter().rev() {
            let removed = self.text[range.clone()].to_owned();
            self.splice(range.clone(), &text);
            splices.push(Splice {
                at: range.start,
                removed,
                inserted: text,
            });
        }
        self.record(splices, before, after, None, false);
        true
    }

    pub fn undo(&mut self) -> bool {
        self.end_typing();
        let Some((change, turn)) = self.history.take(Direction::Undo) else {
            return false;
        };
        if change.batched {
            let mut delta = 0_isize;
            let edits = change
                .splices
                .iter()
                .rev()
                .map(|splice| {
                    let at = splice.at.saturating_add_signed(delta);
                    delta += splice.inserted.len() as isize - splice.removed.len() as isize;
                    (at..at + splice.inserted.len(), splice.removed.as_str())
                })
                .collect::<Vec<_>>();
            self.splice_batch(&edits);
        } else {
            for splice in change.splices.iter().rev() {
                let end = splice.at + splice.inserted.len();
                self.splice(splice.at..end, &splice.removed);
            }
        }
        if let Some((before, _)) = change.form {
            (self.ending, self.encoding) = before;
        }
        self.revision = self.revision.wrapping_add(1);
        let before: Vec<Cursor> = change
            .before
            .iter()
            .map(|cursor| Cursor {
                goal: None,
                ..*cursor
            })
            .collect();
        self.store_cursors(before);
        self.history.applied(turn, Applied::Done(change));
        true
    }

    pub fn redo(&mut self) -> bool {
        self.end_typing();
        let Some((change, turn)) = self.history.take(Direction::Redo) else {
            return false;
        };
        if change.batched {
            let edits = change
                .splices
                .iter()
                .rev()
                .map(|splice| {
                    (
                        splice.at..splice.at + splice.removed.len(),
                        splice.inserted.as_str(),
                    )
                })
                .collect::<Vec<_>>();
            self.splice_batch(&edits);
        } else {
            for splice in &change.splices {
                let end = splice.at + splice.removed.len();
                self.splice(splice.at..end, &splice.inserted);
            }
        }
        if let Some((_, after)) = change.form {
            (self.ending, self.encoding) = after;
        }
        self.revision = self.revision.wrapping_add(1);
        self.store_cursors(change.after.clone());
        self.history.applied(turn, Applied::Done(change));
        true
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// Apply a checked plan to exactly its original document snapshot, retaining
    /// all original selections and one grouped Undo entry. Build the changed
    /// span once, rather than moving every later byte and line for each edit.
    pub fn apply_authoring(
        &mut self,
        expected: Version,
        plan: crate::authoring::EditPlan,
    ) -> Result<usize, ApplyRefusal> {
        if self.version() != expected {
            return Err(ApplyRefusal::Stale);
        }
        let mut previous: Option<Range<usize>> = None;
        for edit in &plan.edits {
            if edit.range.start > edit.range.end
                || edit.range.end > self.text.len()
                || !self.text.is_char_boundary(edit.range.start)
                || !self.text.is_char_boundary(edit.range.end)
                || previous
                    .as_ref()
                    .is_some_and(|range| range.end > edit.range.start || range == &edit.range)
            {
                return Err(ApplyRefusal::InvalidPlan);
            }
            previous = Some(edit.range.clone());
        }
        if plan.edits.is_empty() {
            return Ok(0);
        }
        self.end_typing();
        let before = self.cursors();
        let mut after = before.clone();
        let start = plan.edits.first().unwrap().range.start;
        let end = plan.edits.last().unwrap().range.end;
        let mut at = start;
        let mut replacement = String::new();
        // Assembles one span from immutable-snapshot gaps and normalized edits in source order so
        // text and line metadata rebuild only once.
        for edit in &plan.edits {
            replacement.push_str(&self.text[at..edit.range.start]);
            if edit.replacement.contains("\r\n") {
                replacement.push_str(&edit.replacement.replace("\r\n", "\n"));
            } else {
                replacement.push_str(&edit.replacement);
            }
            at = edit.range.end;
        }
        replacement.push_str(&self.text[at..end]);
        let mut splices = Vec::with_capacity(plan.edits.len());
        for edit in plan.edits.into_iter().rev() {
            let inserted = if edit.replacement.contains("\r\n") {
                edit.replacement.replace("\r\n", "\n")
            } else {
                edit.replacement
            };
            shift_cursors(&mut after, &edit.range, inserted.len());
            splices.push(Splice {
                at: edit.range.start,
                removed: self.text[edit.range].to_owned(),
                inserted,
            });
        }
        self.splice(start..end, &replacement);
        // Keep only changed bytes in history, even for sparse replacements.
        self.record(splices, before, after, None, true);
        Ok(plan.affected)
    }

    /// Applies one (range, text) edit per caret (primary first) as one undo step, leaving each
    /// caret just past its inserted text.
    /// A `run` lets the step join the keystrokes of the same kind just before it.
    fn apply(&mut self, edits: Vec<(Range<usize>, String)>, run: Option<EditKind>) {
        self.apply_ranges(edits, run, true);
    }

    fn apply_ranges(
        &mut self,
        edits: Vec<(Range<usize>, String)>,
        run: Option<EditKind>,
        graphemes: bool,
    ) {
        let before = self.cursors();
        let mut marked: Vec<(Range<usize>, String, bool)> = edits
            .into_iter()
            .enumerate()
            .map(|(index, (range, text))| {
                let boundary = |byte| {
                    if graphemes {
                        self.floor_boundary(byte)
                    } else {
                        byte
                    }
                };
                let start = boundary(range.start.min(self.text.len()));
                let end = boundary(range.end.min(self.text.len())).max(start);
                (start..end, text, index == 0)
            })
            .collect();
        marked.sort_by_key(|(range, _, _)| (range.start, range.end));
        // Two carets whose edits overlap make one edit, which is what keeps
        // Backspace at two neighbouring carets from deleting a character twice.
        let mut merged: Vec<(Range<usize>, String, bool)> = Vec::with_capacity(marked.len());
        for (range, text, primary) in marked {
            if let Some(last) = merged.last_mut() {
                if range.start < last.0.end || range == last.0 {
                    last.0.end = last.0.end.max(range.end);
                    last.2 |= primary;
                    continue;
                }
            }
            merged.push((range, text, primary));
        }
        if merged
            .iter()
            .all(|(range, text, _)| range.is_empty() && text.is_empty())
        {
            return;
        }

        let mut after: Vec<(Cursor, bool)> = Vec::with_capacity(merged.len());
        let mut delta: isize = 0;
        for (range, text, primary) in &merged {
            let start = range.start.saturating_add_signed(delta);
            let caret = start + text.len();
            after.push((Cursor::at(caret), *primary));
            delta += text.len() as isize - range.len() as isize;
        }
        let primary_index = after.iter().position(|(_, primary)| *primary).unwrap_or(0);
        let mut after_cursors: Vec<Cursor> = Vec::with_capacity(after.len());
        after_cursors.push(after[primary_index].0);
        after_cursors.extend(
            after
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != primary_index)
                .map(|(_, (cursor, _))| *cursor),
        );

        // Splices are made from the end of the text backwards, so every
        // offset still names the place it was measured at.
        let mut splices = Vec::with_capacity(merged.len());
        for (range, text, _) in merged.into_iter().rev() {
            if range.is_empty() && text.is_empty() {
                continue;
            }
            let removed = self.text[range.clone()].to_owned();
            self.splice(range.clone(), &text);
            splices.push(Splice {
                at: range.start,
                removed,
                inserted: text,
            });
        }

        self.record(splices, before, after_cursors, run, false);
    }

    fn record(
        &mut self,
        splices: Vec<Splice>,
        before: Vec<Cursor>,
        after_cursors: Vec<Cursor>,
        run: Option<EditKind>,
        batched: bool,
    ) {
        let change = Change {
            splices,
            batched,
            before,
            after: after_cursors.clone(),
            form: None,
        };
        let keystroke = run.and_then(|kind| {
            let splice = change.splices.first()?;
            let text = match kind {
                EditKind::Typing => &splice.inserted,
                EditKind::Backspace | EditKind::Delete => &splice.removed,
            };
            Some((kind, text.chars().next()?))
        });
        if let Some((kind, character)) = keystroke {
            let replaces = kind == EditKind::Typing
                && change
                    .splices
                    .iter()
                    .any(|splice| !splice.removed.is_empty());
            let starts = self
                .typing
                .starts_step(kind, change.before[0].caret, replaces, character);
            if starts {
                self.history.end_typing();
            }
            self.typing
                .record(kind, change.after[0].caret, character, starts);
            self.history
                .record_typing(change, |last, next| join_keystroke(kind, last, next));
        } else {
            self.typing.end();
            self.history.record(change);
        }
        self.revision = self.revision.wrapping_add(1);
        self.store_cursors(after_cursors);
    }

    fn end_typing(&mut self) {
        self.typing.end();
        self.history.end_typing();
    }

    fn refresh(&mut self) {
        self.digest.set(None);
        self.digest();
        self.lines.clear();
        // Reserved exactly, so the index holds no spare room for a large
        // text: one range per line break and one for the last line.
        let breaks = self.text.bytes().filter(|byte| *byte == b'\n').count();
        self.lines.shrink_to(breaks + 1);
        self.lines.reserve_exact(breaks + 1);
        let mut start = 0;
        for (offset, byte) in self.text.bytes().enumerate() {
            if byte == b'\n' {
                self.lines.push(start..offset);
                start = offset + 1;
            }
        }
        self.lines.push(start..self.text.len());
        self.recount_width();
    }

    fn digest(&self) -> u64 {
        if let Some(digest) = self.digest.get() {
            return digest;
        }
        #[cfg(test)]
        self.hashed_bytes
            .set(self.hashed_bytes.get() + self.text.len());
        let digest = hash_bytes(self.text.as_bytes());
        self.digest.set(Some(digest));
        digest
    }

    pub const fn longest_width(&self) -> usize {
        self.longest
    }

    fn recount_width(&mut self) {
        let (line, width) = self
            .lines
            .iter()
            .enumerate()
            .map(|(line, range)| (line, display_width(&self.text[range.clone()])))
            .max_by_key(|(_, width)| *width)
            .unwrap_or((0, 0));
        self.longest = width;
        self.longest_line = line;
    }

    fn splice_batch(&mut self, edits: &[(Range<usize>, &str)]) {
        let Some((first, _)) = edits.first() else {
            return;
        };
        let start = first.start;
        let end = edits.last().unwrap().0.end;
        let mut from = start;
        let mut replacement = String::new();
        for (range, text) in edits {
            replacement.push_str(&self.text[from..range.start]);
            replacement.push_str(text);
            from = range.end;
        }
        replacement.push_str(&self.text[from..end]);
        self.splice(start..end, &replacement);
    }

    fn splice(&mut self, range: Range<usize>, inserted: &str) {
        let first = self.position_of(range.start).line;
        let last = self.position_of(range.end).line;
        let start = self.lines[first].start;
        let delta = inserted.len() as isize - range.len() as isize;
        let end = self.lines[last].end.saturating_add_signed(delta);
        let longest_touched = (first..=last).contains(&self.longest_line);
        self.text_access.splice(&self.text, range.clone(), inserted);
        self.kept.follow(&range, inserted.len());
        self.text.replace_range(range, inserted);
        self.digest.set(None);
        let mut changed = Vec::new();
        let mut line_start = start;
        for (offset, byte) in self.text[start..end].bytes().enumerate() {
            if byte == b'\n' {
                changed.push(line_start..start + offset);
                line_start = start + offset + 1;
            }
        }
        changed.push(line_start..end);
        #[cfg(test)]
        {
            self.rebuilt_lines += changed.len();
        }
        let count = changed.len();
        let line_delta = count as isize - (last - first + 1) as isize;
        for line in &mut self.lines[last + 1..] {
            line.start = line.start.saturating_add_signed(delta);
            line.end = line.end.saturating_add_signed(delta);
        }
        if self.longest_line > last {
            self.longest_line = self.longest_line.saturating_add_signed(line_delta);
        }
        self.lines.splice(first..=last, changed);
        let (widest_line, widest) = (first..first + count)
            .map(|line| (line, display_width(self.line(line))))
            .max_by_key(|(_, width)| *width)
            .unwrap();
        if widest >= self.longest {
            self.longest = widest;
            self.longest_line = widest_line;
        } else if longest_touched {
            self.recount_width();
        }
    }

    fn floor_boundary(&self, offset: usize) -> usize {
        seeddesk_ui::text_layout::floor_grapheme_boundary(&self.text, offset.min(self.text.len()))
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        seeddesk_ui::text_layout::previous_grapheme_boundary(&self.text, offset)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        seeddesk_ui::text_layout::next_grapheme_boundary(&self.text, offset)
    }

    /// The character class of one grapheme cluster, or nothing for a line break.
    fn cluster_class(&self, cluster: Range<usize>) -> Option<Class> {
        let cluster = &self.text[cluster];
        (!cluster.ends_with('\n')).then(|| cluster.chars().next().map_or(Class::Space, class_of))
    }

    /// Where a word motion to the left stops: past the blanks before the caret and the one run of
    /// word characters or of symbols before those, but never past a line break unless the caret
    /// stands right behind it.
    fn word_boundary_before(&self, offset: usize) -> usize {
        let start = self.floor_boundary(offset);
        let mut offset = start;
        let mut run = None;
        while offset > 0 {
            let previous = self.previous_boundary(offset);
            let Some(class) = self.cluster_class(previous..offset) else {
                return if offset == start { previous } else { offset };
            };
            if run.is_some_and(|run| run != class) {
                break;
            }
            if class != Class::Space {
                run = Some(class);
            }
            offset = previous;
        }
        offset
    }

    /// [`Document::word_boundary_before`] to the right.
    fn word_boundary_after(&self, offset: usize) -> usize {
        let start = self.floor_boundary(offset);
        let mut offset = start;
        let mut run = None;
        while offset < self.text.len() {
            let next = self.next_boundary(offset);
            let Some(class) = self.cluster_class(offset..next) else {
                return if offset == start { next } else { offset };
            };
            if run.is_some_and(|run| run != class) {
                break;
            }
            if class != Class::Space {
                run = Some(class);
            }
            offset = next;
        }
        offset
    }
}

/// Fold one keystroke into the step its run already has, or hand it back to be a step of its own.
fn join_keystroke(kind: EditKind, last: &mut Change, next: Change) -> Result<(), Change> {
    if last.after != next.before {
        return Err(next);
    }
    if kind == EditKind::Typing {
        let inserts = |change: &Change| {
            change
                .splices
                .iter()
                .all(|splice| splice.removed.is_empty())
        };
        if !inserts(last) || !inserts(&next) {
            return Err(next);
        }
        let contiguous = last.splices.len() == 1
            && next.splices.len() == 1
            && last.splices[0].at + last.splices[0].inserted.len() == next.splices[0].at;
        if contiguous {
            last.splices[0].inserted.push_str(&next.splices[0].inserted);
        } else {
            last.splices.extend(next.splices);
        }
    } else {
        let ([run], [key]) = (last.splices.as_mut_slice(), next.splices.as_slice()) else {
            return Err(next);
        };
        if !run.inserted.is_empty() || !key.inserted.is_empty() {
            return Err(next);
        }
        if kind == EditKind::Delete && key.at == run.at {
            run.removed.push_str(&key.removed);
        } else if kind == EditKind::Backspace && key.at + key.removed.len() == run.at {
            run.removed.insert_str(0, &key.removed);
            run.at = key.at;
        } else {
            return Err(next);
        }
    }
    last.after = next.after;
    Ok(())
}

fn shift_cursors(cursors: &mut [Cursor], range: &Range<usize>, inserted_len: usize) {
    let shift = |offset: usize| {
        if offset >= range.end {
            offset - range.len() + inserted_len
        } else if offset > range.start {
            range.start + inserted_len
        } else {
            offset
        }
    };
    for cursor in cursors {
        cursor.caret = shift(cursor.caret);
        cursor.anchor = shift(cursor.anchor);
        cursor.goal = None;
    }
}

pub fn whole_word_matches(line: &str, word: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    if word.is_empty() {
        return found;
    }
    let mut from = 0;
    while let Some(index) = line[from..].find(word) {
        let start = from + index;
        let end = start + word.len();
        let before = line[..start].chars().next_back();
        let after = line[end..].chars().next();
        let bounded = |neighbour: Option<char>| {
            neighbour.is_none_or(|character| class_of(character) != Class::Word)
        };
        if bounded(before) && bounded(after) {
            found.push(start..end);
        }
        from = start + line[start..].chars().next().map_or(1, char::len_utf8);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::{
        byte_at_display_column, display_column, display_width, Cursor, Document, LineEnding, Motion,
    };

    fn document(text: &str) -> Document {
        Document::new(text, LineEnding::Lf)
    }

    fn assert_metadata(document: &Document, saved: Option<&str>) {
        let rebuilt = Document::new(document.text(), LineEnding::Lf);
        assert_eq!(document.lines, rebuilt.lines);
        assert_eq!(document.longest_width(), rebuilt.longest_width());
        for (offset, _) in document
            .text()
            .char_indices()
            .chain(std::iter::once((document.text().len(), ' ')))
        {
            assert_eq!(document.position_of(offset), rebuilt.position_of(offset));
        }
        assert_eq!(document.is_modified(), saved != Some(document.text()));
    }

    #[test]
    fn splice_metadata_matches_a_full_rebuild_across_edit_and_history_operations() {
        let saved = "é\twide\nshort\n";
        let mut document = Document::new(saved, LineEnding::Lf);
        assert_metadata(&document, Some(saved));
        for (range, inserted) in [
            (0..0, "界\n"),
            (3..5, "\t"),
            (0..4, ""),
            (1..1, "\nlongest line\n"),
        ] {
            let from = document.floor_boundary(range.start);
            let to = document.floor_boundary(range.end);
            document.select_range(from..to);
            document.insert(inserted);
            assert_metadata(&document, Some(saved));
        }
        document.set_cursors(vec![Cursor::at(0), Cursor::at(document.text().len())]);
        document.insert("x");
        assert_metadata(&document, Some(saved));
        document.move_lines(true);
        assert_metadata(&document, Some(saved));
        while document.undo() {
            assert_metadata(&document, Some(saved));
        }
        assert_eq!(document.text(), saved);
        while document.redo() {
            assert_metadata(&document, Some(saved));
        }
        let current = document.text().to_owned();
        document.mark_saved();
        assert_metadata(&document, Some(&current));
        document.mark_unsaved();
        assert_metadata(&document, None);
        document.replace_all("replacement\n", LineEnding::Lf);
        assert_metadata(&document, Some("replacement\n"));
    }

    #[test]
    fn a_kept_part_moves_with_the_text_and_is_lost_only_with_it() {
        use super::KeptRange::{At, Lost, Whole};
        let text = "one two three";
        for (select, insert, kept) in [
            (0..0, "x", At(5..8)),
            (9..13, "", At(4..7)),
            (5..6, "ww", At(4..8)),
            (4..7, "", At(4..4)),
            (4..4, "x", At(4..8)),
            (7..7, "x", At(4..8)),
            (2..5, "", At(2..4)),
            (6..9, "xy", At(4..6)),
            (0..13, "x", Lost),
        ] {
            let mut document = document(text);
            assert_eq!(document.kept_range(), &Whole);
            document.keep_range(Some(4..7));
            document.select_range(select.clone());
            if insert.is_empty() {
                document.delete_selections();
            } else {
                document.insert(insert);
            }
            assert_eq!(document.kept_range(), &kept, "{select:?}");
        }

        let mut document = document(text);
        document.keep_range(Some(4..13));
        let edits = [(4..7, "2"), (8..13, "3")].map(|(range, text)| crate::authoring::Edit {
            range,
            replacement: text.into(),
        });
        let plan = crate::authoring::EditPlan {
            affected: 2,
            edits: edits.into(),
            scope: 4..13,
        };
        document.apply_authoring(document.version(), plan).unwrap();
        assert_eq!(document.kept_range(), &At(4..7));
        document.undo();
        assert_eq!(document.kept_range(), &At(4..13), "Undo gives it back");
        document.redo();
        assert_eq!(document.kept_range(), &At(4..7));
        document.reload_prepared(Document::new("new", LineEnding::Lf));
        assert_eq!(document.kept_range(), &Lost);
        document.keep_range(None);
        assert_eq!(document.kept_range(), &Whole);
    }

    #[test]
    fn an_eof_edit_hashes_nothing_and_rebuilds_only_its_line() {
        let mut document = Document::new(&"line\n".repeat(50_000), LineEnding::Lf);
        document.hashed_bytes.set(0);
        document.rebuilt_lines = 0;
        document.place_caret(document.text().len(), false);
        document.insert("tail");
        assert!(document.is_modified());
        assert_eq!(document.hashed_bytes.get(), 0);
        assert_eq!(document.rebuilt_lines, 1);
        assert_eq!(document.longest_width(), 4);
    }

    #[test]
    fn a_new_document_is_one_empty_line_that_nothing_has_changed() {
        let document = document("");
        assert_eq!(document.line_count(), 1);
        assert_eq!(document.line(0), "");
        assert!(!document.is_modified());
        assert!(!document.can_undo());
    }

    #[test]
    fn lines_are_the_text_between_its_newlines() {
        let document = document("one\ntwo\n\nfour");
        assert_eq!(document.line_count(), 4);
        assert_eq!(document.line(0), "one");
        assert_eq!(document.line(2), "");
        assert_eq!(document.line(3), "four");
        assert_eq!(document.position_of(5).line, 1);
        assert_eq!(document.position_of(5).byte, 1);
        assert_eq!(document.position_of(4).line, 1);
        assert_eq!(
            document.position_of(3).line,
            0,
            "a line ends before its \\n"
        );
        let end = document.text().len();
        assert_eq!(document.position_of(end).line, 3);

        let trailing = document.line_count();
        assert_eq!(trailing, 4);
        assert_eq!(
            super::Document::new("a\n", LineEnding::Lf).line_count(),
            2,
            "a file ending in a newline has an empty last line"
        );
    }

    #[test]
    fn typing_inserts_at_the_caret_and_moves_it_along() {
        let mut document = document("");
        document.insert("H");
        document.insert("i");
        assert_eq!(document.text(), "Hi");
        assert_eq!(document.caret(), 2);
        assert!(document.is_modified());
    }

    #[test]
    fn a_new_line_starts_with_the_indentation_of_the_one_above_it() {
        let mut document = document("    alpha");
        document.place_caret(document.text().len(), false);
        document.insert_new_line();
        assert_eq!(document.text(), "    alpha\n    ");
        assert_eq!(
            document.caret(),
            document.text().len(),
            "the caret waits past the indentation, where the typing goes"
        );
        document.insert("beta");
        assert_eq!(document.text(), "    alpha\n    beta");
    }

    #[test]
    fn the_indentation_is_copied_character_for_character() {
        let mut document = document("\t \tmixed tabs and spaces");
        document.place_caret(document.text().len(), false);
        document.insert_new_line();
        assert_eq!(document.text(), "\t \tmixed tabs and spaces\n\t \t");
    }

    #[test]
    fn a_line_with_nothing_in_front_of_its_text_copies_nothing() {
        let mut document = document("alpha");
        document.place_caret(document.text().len(), false);
        document.insert_new_line();
        assert_eq!(document.text(), "alpha\n");
    }

    #[test]
    fn whitespace_that_does_not_indent_is_not_copied() {
        // A no-break space is content that happens to be blank, and a line
        // starting with one would otherwise hand a copy to every line after.
        let mut document = document("\u{a0}alpha");
        document.place_caret(document.text().len(), false);
        document.insert_new_line();
        assert_eq!(document.text(), "\u{a0}alpha\n");
    }

    #[test]
    fn only_the_line_the_break_is_on_says_what_the_indentation_is() {
        let mut document = document("    alpha\nbeta");
        document.place_caret(document.text().len(), false);
        document.insert_new_line();
        assert_eq!(
            document.text(),
            "    alpha\nbeta\n",
            "the unindented line the break is on decides, not the one before"
        );
    }

    #[test]
    fn a_break_copies_only_the_indentation_it_leaves_above_itself() {
        let mut document = document("\t\tdeep");
        document.place_caret(0, false);
        document.insert_new_line();
        assert_eq!(
            document.text(),
            "\n\t\tdeep",
            "breaking at the margin moves the indented text down whole"
        );
        assert_eq!(document.caret(), 1);

        let mut inside = super::Document::new("\t\tdeep", LineEnding::Lf);
        inside.place_caret(1, false);
        inside.insert_new_line();
        assert_eq!(
            inside.text(),
            "\t\n\t\tdeep",
            "and breaking inside it copies only the part that stayed above"
        );
        assert_eq!(
            inside.caret(),
            3,
            "the caret waits past the copy, in front of the rest of the indentation"
        );
    }

    #[test]
    fn a_break_that_replaces_a_selection_indents_from_where_it_starts() {
        let mut document = document("    alpha beta\n\tgamma");
        // From in front of "beta" to in front of "gamma", so the break takes
        // the indentation of the line it starts on and not of the one it ends
        // on.
        document.select_range(10..16);
        document.insert_new_line();
        assert_eq!(document.text(), "    alpha \n    gamma");
    }

    #[test]
    fn one_undo_takes_back_a_break_and_its_indentation_together() {
        let mut document = document("    alpha");
        document.place_caret(document.text().len(), false);
        document.insert_new_line();
        assert!(document.undo());
        assert_eq!(document.text(), "    alpha");
        assert_eq!(document.caret(), "    alpha".len());
    }

    #[test]
    fn a_run_of_typing_is_taken_back_in_one_step() {
        let mut document = document("");
        for character in "hello".chars() {
            document.insert(&character.to_string());
        }
        assert!(document.undo());
        assert_eq!(document.text(), "", "the whole run went back at once");
        assert!(document.redo());
        assert_eq!(document.text(), "hello");
        assert!(!document.redo());
    }

    #[test]
    fn word_checkpoints_and_paste_use_the_shared_text_editing_policy() {
        let mut document = document("");
        for character in "hello world ".chars() {
            document.insert(&character.to_string());
        }
        document.insert_grouped("pasted é\ntext");
        assert!(document.undo());
        assert_eq!(document.text(), "hello world ");
        assert!(document.redo());
        assert_eq!(document.text(), "hello world pasted é\ntext");
        assert!(document.undo());
        assert!(document.undo());
        assert_eq!(document.text(), "hello ");
        assert!(document.undo());
        assert_eq!(document.text(), "");
    }

    #[test]
    fn a_run_of_backspaces_is_undone_a_word_at_a_time() {
        let text = "one tw\u{f6}e\u{301}";
        let mut document = document(text);
        document.place_caret(text.len(), false);
        for _ in 0..6 {
            document.delete_backward(false);
        }
        assert_eq!(document.text(), "on");
        assert!(document.undo());
        assert_eq!(document.text(), "one ", "the blank starts the second step");
        assert_eq!(document.cursors(), vec![Cursor::at(4)]);
        assert!(document.undo());
        assert_eq!(document.text(), text);
        assert_eq!(document.cursors(), vec![Cursor::at(text.len())]);
        assert!(!document.undo());
        assert!(document.redo());
        assert!(document.redo());
        assert_eq!(document.text(), "on");
        assert_eq!(document.cursors(), vec![Cursor::at(2)]);
        assert_metadata(&document, Some(text));
    }

    #[test]
    fn a_run_of_deletes_is_undone_a_word_at_a_time() {
        let mut document = document("ab cd\nef");
        document.place_caret(0, false);
        for _ in 0..7 {
            document.delete_forward(false);
        }
        assert_eq!(document.text(), "f");
        for text in ["ef", "\nef", " cd\nef", "ab cd\nef"] {
            assert!(document.undo());
            assert_eq!(document.text(), text);
            assert_eq!(document.cursors(), vec![Cursor::at(0)]);
        }
        assert!(!document.undo());
        while document.redo() {}
        assert_eq!(document.text(), "f");
    }

    #[test]
    fn deletions_of_another_kind_or_place_are_steps_of_their_own() {
        let steps = |document: &Document| document.history.undo_steps();
        let mut document = document("abcdefgh");
        document.place_caret(4, false);
        document.insert("x");
        document.delete_backward(false);
        assert_eq!(steps(&document), 2, "typing, then Backspace");
        document.delete_backward(false);
        assert_eq!(steps(&document), 2);
        document.delete_forward(false);
        assert_eq!(steps(&document), 3, "then Delete");
        document.insert("y");
        assert_eq!(steps(&document), 4, "then typing again");
        document.place_caret(2, false);
        document.delete_backward(false);
        document.place_caret(1, false);
        document.delete_backward(false);
        assert_eq!(steps(&document), 6, "the caret moved between them");
        document.delete_backward(false);
        assert_eq!(steps(&document), 6, "nothing stands before the caret");

        document.select_range(0..1);
        document.delete_backward(false);
        document.delete_forward(false);
        assert_eq!(steps(&document), 8, "a selection is deleted on its own");
        document.set_cursors(vec![Cursor::at(1), Cursor::at(2)]);
        document.delete_backward(false);
        document.undo();
        assert_eq!(document.cursor_count(), 2);
        while document.undo() {}
        assert_eq!(document.text(), "abcdefgh");

        document.set_cursors(vec![Cursor::at(4), Cursor::at(8)]);
        document.delete_backward(false);
        document.delete_backward(false);
        assert_eq!(document.text(), "abef");
        assert_eq!(steps(&document), 2, "several carets delete step by step");
    }

    #[test]
    fn large_steps_push_old_ones_out_but_the_newest_stays() {
        let limited = |text: &str, bytes: usize| {
            let mut document = document(text);
            document.history =
                super::History::new(super::UNDO_DEPTH).with_bytes(bytes, super::change_bytes);
            document
        };
        let step = size_of::<super::Splice>() + 100;
        let paste = "x".repeat(100);
        let mut document = limited("", 2 * step);
        for _ in 0..3 {
            document.insert_grouped(&paste);
        }
        assert_eq!(document.history.undo_steps(), 2);
        assert_eq!(document.history.bytes(), 2 * step);
        while document.undo() {}
        assert_eq!(document.text(), paste, "the oldest step was dropped");
        while document.redo() {}
        assert_eq!(document.text().len(), 300);

        let mut document = limited("", 10);
        document.insert_grouped(&paste);
        assert!(
            document.undo(),
            "the newest step is kept whatever it weighs"
        );
        assert_eq!(document.text(), "");

        let mut document = limited("mine", 10);
        assert!(document.reload_prepared(Document::from_file_text(&paste)));
        assert!(document.undo());
        assert_eq!(document.text(), "mine");
        assert!(document.redo());
        assert_eq!(document.text(), paste);
    }

    #[test]
    fn every_document_bounds_its_history_and_a_huge_reload_outlives_later_typing() {
        let mut live = document("mine");
        live.insert_grouped("!");
        assert_eq!(
            live.history.bytes(),
            size_of::<super::Splice>() + 1,
            "a new document weighs its steps"
        );
        let loaded = "x".repeat(super::UNDO_BYTES + 1);
        assert!(live.reload_prepared(Document::from_file_text(&loaded)));
        assert_eq!(
            live.history.bytes(),
            super::UNDO_BYTES / 2 + size_of::<super::Splice>() + 1
        );
        live.insert("a");
        live.insert_grouped("b");
        for _ in 0..3 {
            assert!(live.undo());
        }
        assert_eq!(live.text(), "!mine");
        assert!(live.undo());
        assert_eq!(live.text(), "mine");
    }

    #[test]
    fn moving_the_caret_ends_a_run_of_typing() {
        let mut document = document("");
        document.insert("ab");
        document.move_caret(Motion::Left, false);
        document.insert("c");
        assert_eq!(document.text(), "acb");
        assert!(document.undo());
        assert_eq!(document.text(), "ab", "only the letter after the move");
    }

    #[test]
    fn undo_restores_the_selection_an_edit_replaced() {
        let mut document = document("hello world");
        document.select_range(0..5);
        document.insert("goodbye");
        assert_eq!(document.text(), "goodbye world");
        assert!(document.undo());
        assert_eq!(document.text(), "hello world");
        assert_eq!(
            document.selection(),
            Some(0..5),
            "and the selection came back"
        );
    }

    #[test]
    fn deleting_takes_the_selection_first_then_characters_then_words() {
        let mut document = document("alpha beta");
        document.select_range(0..5);
        document.delete_backward(false);
        assert_eq!(document.text(), " beta");

        document.place_caret(document.text().len(), false);
        document.delete_backward(false);
        assert_eq!(document.text(), " bet");
        document.delete_backward(true);
        assert_eq!(document.text(), " ");

        document.place_caret(0, false);
        document.delete_forward(false);
        assert_eq!(document.text(), "");
        document.delete_forward(false);
        assert_eq!(document.text(), "", "and the end of the text is not a hole");
    }

    #[test]
    fn word_motion_stops_between_words_and_at_line_ends() {
        let mut document = document("alpha beta\ngamma");
        document.place_caret(0, false);
        document.move_caret(Motion::WordRight, false);
        assert_eq!(document.caret(), 5);
        document.move_caret(Motion::WordRight, false);
        assert_eq!(document.caret(), 10);
        document.move_caret(Motion::WordLeft, false);
        assert_eq!(document.caret(), 6);
    }

    /// Every place a word motion stops at on its way through the whole text.
    fn word_stops(text: &str, motion: Motion) -> Vec<usize> {
        let mut document = document(text);
        let mut at = if motion == Motion::WordLeft {
            text.len()
        } else {
            0
        };
        document.place_caret(at, false);
        let mut stops = Vec::new();
        loop {
            document.move_caret(motion, false);
            if document.caret() == at {
                return stops;
            }
            at = document.caret();
            stops.push(at);
        }
    }

    #[test]
    fn word_motion_stops_between_names_and_punctuation() {
        let text = "foo.bar(baz_qux, 1)";
        assert_eq!(
            word_stops(text, Motion::WordRight),
            [3, 4, 7, 8, 15, 16, 18, 19]
        );
        assert_eq!(
            word_stops(text, Motion::WordLeft),
            [18, 17, 15, 8, 7, 4, 3, 0]
        );
        assert_eq!(word_stops("a  =>  b", Motion::WordRight), [1, 5, 8]);
        assert_eq!(word_stops("a  =>  b", Motion::WordLeft), [7, 3, 0]);
    }

    #[test]
    fn word_motion_steps_over_one_line_break_at_a_time() {
        let text = "one  \n\n  two\n";
        assert_eq!(word_stops(text, Motion::WordRight), [3, 5, 6, 7, 12, 13]);
        assert_eq!(word_stops(text, Motion::WordLeft), [12, 9, 7, 6, 5, 0]);
    }

    #[test]
    fn word_motion_keeps_clusters_whole() {
        let text = "e\u{301}te\u{301}.👩‍💻👍🏽 x";
        let word = "e\u{301}te\u{301}".len();
        let symbols = text.find(' ').unwrap();
        assert_eq!(
            word_stops(text, Motion::WordRight),
            [word, symbols, text.len()]
        );
        assert_eq!(word_stops(text, Motion::WordLeft), [symbols + 1, word, 0]);
        // A carriage return before a line break is one cluster with it.
        let mut joined = document("a\r");
        joined.place_caret(2, false);
        joined.insert("\n");
        joined.insert("b");
        joined.place_caret(0, false);
        for stop in [1, 3, 4] {
            joined.move_caret(Motion::WordRight, false);
            assert_eq!(joined.caret(), stop);
        }
        for stop in [3, 1, 0] {
            joined.move_caret(Motion::WordLeft, false);
            assert_eq!(joined.caret(), stop);
        }
    }

    #[test]
    fn word_deletion_takes_one_run_and_never_the_line_above() {
        let mut document = document("foo.bar(\n\n  next");
        document.place_caret(8, false);
        for left in ["foo.bar", "foo.", "foo", ""] {
            document.delete_backward(true);
            assert_eq!(document.text(), format!("{left}\n\n  next"));
        }
        for left in ["\n  next", "  next", "", ""] {
            document.delete_forward(true);
            assert_eq!(document.text(), left);
        }
        for text in ["  next", "\n  next", "\n\n  next", "foo\n\n  next"] {
            assert!(document.undo(), "each word is a step of its own");
            assert_eq!(document.text(), text);
        }

        document.set_cursors(vec![Cursor::at(3), Cursor::at(5)]);
        document.delete_backward(true);
        assert_eq!(
            document.text(),
            "\n  next",
            "a word at one caret, the line break at the other"
        );
        assert!(document.undo());
        assert_eq!(document.cursors(), vec![Cursor::at(3), Cursor::at(5)]);
    }

    #[test]
    fn home_goes_to_the_first_real_character_and_then_to_the_margin() {
        let mut document = document("    indented");
        document.place_caret(document.text().len(), false);
        document.move_caret(Motion::LineStart, false);
        assert_eq!(document.caret(), 4);
        document.move_caret(Motion::LineStart, false);
        assert_eq!(document.caret(), 0);
    }

    #[test]
    fn vertical_motion_keeps_the_column_it_started_in() {
        let mut document = document("aaaaaaaa\nbb\ncccccccc");
        document.place_caret(6, false);
        document.move_caret(Motion::Down(1), false);
        assert_eq!(document.caret_column(), 2, "the short line has no column 6");
        document.move_caret(Motion::Down(1), false);
        assert_eq!(
            document.caret_column(),
            6,
            "and the next long one gets it back"
        );
    }

    #[test]
    fn selection_extends_with_the_caret_and_reports_its_text() {
        let mut document = document("hello");
        document.place_caret(0, false);
        document.move_caret(Motion::Right, true);
        document.move_caret(Motion::Right, true);
        assert_eq!(document.selected_text(), Some("he"));
        document.move_caret(Motion::Left, false);
        assert_eq!(document.selection(), None, "and collapses to one end");
        assert_eq!(document.caret(), 0);
    }

    #[test]
    fn a_double_click_selects_the_word_under_it() {
        let document = document("alpha beta-gamma");
        assert_eq!(document.word_at(2), 0..5);
        assert_eq!(document.word_at(5), 5..6, "the space between them");
        assert_eq!(document.word_at(8), 6..10);
        assert_eq!(document.word_at(10), 10..11, "the hyphen alone");
    }

    #[test]
    fn tabs_advance_to_the_next_stop_in_both_directions() {
        assert_eq!(display_column("\tx", 1), 4);
        assert_eq!(display_column("ab\tx", 3), 4);
        assert_eq!(display_width("abcd\te"), 9);
        assert_eq!(byte_at_display_column("\tx", 0), 0);
        assert_eq!(byte_at_display_column("\tx", 1), 0, "nearer the left edge");
        assert_eq!(byte_at_display_column("\tx", 3), 1, "nearer the right one");
        assert_eq!(byte_at_display_column("abc", 99), 3);
    }

    #[test]
    fn multi_byte_characters_are_never_split() {
        let mut document = document("äöü");
        document.place_caret(1, false);
        assert_eq!(document.caret(), 0, "the caret fell back to the boundary");
        document.move_caret(Motion::Right, false);
        assert_eq!(document.caret(), 2);
        document.delete_forward(false);
        assert_eq!(document.text(), "äü");
        assert_eq!(document.offset_at_column(0, 1), 2);
    }

    #[test]
    fn saving_and_editing_decide_whether_the_buffer_is_modified() {
        let mut document = document("text");
        assert!(!document.is_modified());
        document.insert("!");
        assert!(document.is_modified());
        document.mark_saved();
        assert!(!document.is_modified());
        document.undo();
        assert!(document.is_modified(), "undoing past the save is a change");
        document.redo();
        assert!(!document.is_modified(), "and redoing back to it is not");
    }

    #[test]
    fn a_file_keeps_the_line_endings_it_arrived_with() {
        let document = Document::from_file_text("one\r\ntwo\r\n");
        assert_eq!(document.line_ending(), LineEnding::CrLf);
        assert_eq!(document.text(), "one\ntwo\n", "and works in \\n inside");
        assert_eq!(document.file_text(), "one\r\ntwo\r\n");
        assert_eq!(
            Document::from_file_text("one\ntwo").line_ending(),
            LineEnding::Lf
        );
    }

    #[test]
    fn inserted_crlf_is_normalized_before_carets_and_undo_are_recorded() {
        for ending in [LineEnding::Lf, LineEnding::CrLf] {
            for grouped in [false, true] {
                let mut document = Document::new("a\nb", ending);
                let cursors = vec![Cursor::at(1), Cursor::at(3)];
                document.set_cursors(cursors.clone());
                if grouped {
                    document.insert_grouped("é\r\nz\rt");
                } else {
                    document.insert("é\r\nz\rt");
                }
                assert_eq!(document.text(), "aé\nz\rt\nbé\nz\rt");
                assert_eq!(document.cursors(), vec![Cursor::at(7), Cursor::at(15)]);
                let output = match ending {
                    LineEnding::Lf => "aé\nz\rt\nbé\nz\rt",
                    LineEnding::CrLf => "aé\r\nz\rt\r\nbé\r\nz\rt",
                };
                assert_eq!(document.file_text(), output);
                assert_metadata(&document, Some("a\nb"));
                assert!(document.undo());
                assert_eq!(document.text(), "a\nb");
                assert_eq!(document.cursors(), cursors);
                assert!(!document.is_modified());
                assert!(document.redo());
                assert_eq!(document.file_text(), output);
                assert_eq!(document.cursors(), vec![Cursor::at(7), Cursor::at(15)]);
            }
        }
    }

    #[test]
    fn per_caret_crlf_pieces_follow_source_order_and_keep_lone_carriage_returns() {
        let mut document = Document::new("a\nb", LineEnding::CrLf);
        let cursors = vec![Cursor::at(3), Cursor::at(1)];
        document.set_cursors(cursors.clone());
        document.insert_each(&["é\r\nx".into(), "y\rz\r\n".into()]);
        assert_eq!(document.text(), "aé\nx\nby\rz\n");
        assert_eq!(document.cursors(), vec![Cursor::at(11), Cursor::at(5)]);
        assert_eq!(document.file_text(), "aé\r\nx\r\nby\rz\r\n");
        assert!(document.undo());
        assert_eq!(document.text(), "a\nb");
        assert_eq!(document.cursors(), cursors);
        document.insert_each(&["q\r\nr".into()]);
        assert_eq!(document.text(), "aq\nr\nbq\nr");
        assert_eq!(document.cursors(), vec![Cursor::at(9), Cursor::at(4)]);
        assert!(document.undo());
        assert_eq!(document.text(), "a\nb");
        assert_eq!(document.cursors(), cursors);

        let mut document = Document::new("", LineEnding::CrLf);
        document.insert_each(&["left\r".into(), "right\r\nend".into()]);
        assert_eq!(document.text(), "left\r\nright\nend");
        assert_eq!(document.file_text(), "left\r\r\nright\r\nend");
        assert!(document.undo());
        assert_eq!(document.text(), "");
    }

    #[test]
    fn native_compose_crlf_reaches_key_routing_and_saves_without_extra_carriage_returns() {
        use seeddesk_app_documents::document::save_order;
        use seeddesk_app_widgets::keys::test::xkb;
        use seeddesk_app_window::shell::Keysym;
        use seeddesk_ui::TextFieldModifiers;
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let table = xkb::compose::Table::new_from_buffer(
            &context,
            b"<Multi_key> <x> : \"e\\015\\012z\\015t\" e\n",
            "C",
            xkb::compose::FORMAT_TEXT_V1,
            xkb::compose::COMPILE_NO_FLAGS,
        )
        .expect("the fixed Compose table needs no host locale files");
        let mut compose = xkb::compose::State::new(&table, xkb::compose::STATE_NO_FLAGS);
        compose.feed(Keysym::Multi_key);
        compose.feed(Keysym::x);
        assert_eq!(compose.status(), xkb::compose::Status::Composed);
        let composed = compose.utf8().unwrap();
        assert_eq!(composed, "e\r\nz\rt");

        let (mut app, scratch) = crate::app::App::scratch("compose-crlf-insertion");
        app.tabs[0].document = Document::new("a\nb", LineEnding::CrLf);
        let cursors = vec![Cursor::at(1), Cursor::at(3)];
        app.tabs[0].document.set_cursors(cursors.clone());
        app.key_event(
            compose.keysym().unwrap().raw(),
            Some(&composed),
            TextFieldModifiers::default(),
        );
        let document = &app.tabs[0].document;
        assert_eq!(document.text(), "ae\nz\rt\nbe\nz\rt");
        assert_eq!(document.cursors(), vec![Cursor::at(6), Cursor::at(13)]);

        // Drive the real save snapshot/executor synchronously, independent of
        // session startup and worker scheduling.
        let store = crate::store::Store::open(scratch.path("save-store")).unwrap();
        let path = scratch.path("composed.txt");
        let mut writes = crate::saves::Writes::default();
        writes.manual = true;
        writes.submit(crate::saves::Job {
            path: path.clone(),
            id: app.tabs[0].record.id.clone(),
            revision: document.version(),
            ticket: 1,
            intent: save_order::Intent::capture(),
            owner: Some(save_order::Owner::open(&scratch.path("save-order")).unwrap()),
            closing: false,
            text: std::sync::Arc::from(document.text()),
            ending: document.line_ending(),
            encoding: document.encoding(),
            _claim: store.save_claim(),
            in_place: false,
            publication: save_order::Publication::Replace,
            expected: crate::saves::Expected::Any,
            access_consent: None,
        });
        assert!(matches!(
            writes.complete(&path),
            Some(crate::remote::Answer::Write { result: Ok(_), .. })
        ));
        assert_eq!(std::fs::read(&path).unwrap(), b"ae\r\nz\rt\r\nbe\r\nz\rt");
        app.key_event(
            Keysym::z.raw(),
            Some("z"),
            TextFieldModifiers {
                control: true,
                ..TextFieldModifiers::default()
            },
        );
        assert_eq!(app.tabs[0].document.text(), "a\nb");
        assert_eq!(app.tabs[0].document.cursors(), cursors);
        assert!(!app.tabs[0].document.can_undo());
    }

    #[test]
    fn reloading_replaces_everything_and_forgets_the_history() {
        let mut document = document("old");
        document.insert("!");
        document.replace_all("new text", LineEnding::Lf);
        assert_eq!(document.text(), "new text");
        assert!(!document.can_undo(), "the old history describes nothing");
        assert!(!document.is_modified());
        assert!(document.caret() <= document.text().len());
    }

    #[test]
    fn prepared_reload_moves_indices_and_preserves_live_identity_and_reload_semantics() {
        for caret in [0, 2, 5, 14] {
            let mut live = Document::new("old text\nlonger", LineEnding::Lf);
            live.insert("!");
            live.undo();
            live.set_encoding(crate::representation::Encoding::Utf16Be);
            live.set_cursors(vec![Cursor::at(caret), Cursor::at(1)]);
            let version = live.version();
            let selection_revision = live.selection_revision();
            let control = live.text_control_id();

            let mut prepared = Document::from_file_text("é\r\n界e\u{301}\r\n");
            prepared.set_encoding(crate::representation::Encoding::Utf8Bom);
            let text_allocation = prepared.text.as_ptr();
            let line_allocation = prepared.lines.as_ptr();
            let prepared_lines = prepared.lines.clone();
            let widths = (prepared.longest, prepared.longest_line);
            let mut expected = Document::new("old text\nlonger", LineEnding::Lf);
            expected.set_cursors(vec![Cursor::at(caret), Cursor::at(1)]);
            expected.replace_all(prepared.text(), prepared.line_ending());
            live.hashed_bytes.set(0);

            live.replace_prepared(prepared);
            assert_eq!(live.text.as_ptr(), text_allocation);
            assert_eq!(live.lines.as_ptr(), line_allocation);
            assert_eq!(live.lines, prepared_lines);
            assert_eq!((live.longest, live.longest_line), widths);
            assert_eq!(live.hashed_bytes.get(), 0, "reuse the worker's digest");
            assert_eq!(live.version().document, version.document);
            assert_eq!(live.revision(), version.revision.wrapping_add(1));
            assert_eq!(live.selection_revision(), selection_revision);
            assert_eq!(live.text_control_id(), control);
            assert_eq!(live.cursors(), expected.cursors());
            assert_eq!(live.text(), expected.text());
            assert_eq!(live.file_text(), expected.file_text());
            assert_eq!(live.encoding(), crate::representation::Encoding::Utf8Bom);
            assert!(!live.can_undo());
            assert!(!live.can_redo());
            assert!(!live.is_modified());
        }
    }

    #[test]
    fn a_reload_is_one_undo_step_with_its_carets_line_endings_and_encoding() {
        use crate::representation::Encoding;
        use seeddesk_app_window::accessibility::TextChange;
        let mut live = Document::new("old text\nlonger", LineEnding::Lf);
        live.insert_grouped("mine ");
        live.set_cursors(vec![Cursor::at(14), Cursor::selecting(2, 9)]);
        live.enable_text_access(true);
        let (cursors, version) = (live.cursors(), live.version());
        let mut prepared = Document::from_file_text("e\u{301}界\r\nx\r\n");
        prepared.set_encoding(Encoding::Utf16Le);
        let (text, lines) = (prepared.text.as_ptr(), prepared.lines.as_ptr());
        live.hashed_bytes.set(0);

        assert!(live.reload_prepared(prepared));
        assert_eq!(
            (live.text.as_ptr(), live.lines.as_ptr()),
            (text, lines),
            "what the worker built is adopted, not built again"
        );
        let reloaded = |live: &Document| {
            assert_metadata(live, Some("e\u{301}界\nx\n"));
            assert_eq!(live.text(), "e\u{301}界\nx\n");
            assert_eq!(live.line_ending(), LineEnding::CrLf);
            assert_eq!(live.encoding(), Encoding::Utf16Le);
            assert!(!live.is_modified());
        };
        assert!(!live.is_modified());
        assert_eq!(live.hashed_bytes.get(), 0, "reuse the worker's digest");
        reloaded(&live);
        let after = live.cursors();
        assert_eq!(after, vec![Cursor::at(9)], "kept inside the shorter text");
        assert_eq!(live.version().document, version.document);
        assert_ne!(live.version(), version);
        let update = live.take_text_update().unwrap();
        assert_eq!(
            update.changes,
            vec![
                TextChange::Delete {
                    offset: 0,
                    text: "mine old text\nlonger".into()
                },
                TextChange::Insert {
                    offset: 0,
                    text: "e\u{301}界\nx\n".into()
                },
            ]
        );

        for _ in 0..2 {
            assert!(live.undo());
            assert_eq!(live.text(), "mine old text\nlonger");
            assert_metadata(&live, None);
            assert_eq!(live.cursors(), cursors);
            assert_eq!(live.line_ending(), LineEnding::Lf);
            assert_eq!(live.encoding(), Encoding::Utf8);
            assert!(live.is_modified(), "the file on disk says something else");
            assert!(live.redo());
            reloaded(&live);
            assert_eq!(live.cursors(), after);
        }
        live.insert("a");
        assert!(live.undo());
        reloaded(&live);
        assert!(live.undo());
        assert!(live.undo(), "what was typed before the reload is there too");
        assert_eq!(live.text(), "old text\nlonger");
        assert!(!live.can_undo());
    }

    #[test]
    fn a_reload_moves_the_caret_off_the_middle_of_a_character() {
        let mut live = document("abcdef");
        live.place_caret(1, false);
        assert!(live.reload_prepared(Document::from_file_text("e\u{301}x")));
        assert_eq!(live.cursors(), vec![Cursor::at(0)]);
    }

    #[test]
    fn reloading_the_same_content_takes_no_undo_step() {
        let mut live = document("same");
        live.insert("!");
        live.undo();
        live.mark_unsaved();
        live.place_caret(3, false);
        let version = live.version();
        assert!(live.is_modified());
        assert!(!live.reload_prepared(Document::from_file_text("same")));
        assert!(!live.is_modified());
        assert_eq!(live.version(), version);
        assert_eq!(live.caret(), 3);
        assert!(!live.can_undo());
        assert!(live.can_redo(), "what was undone can still be done again");
    }

    #[test]
    fn a_reload_changing_only_how_the_file_is_written_is_undone_too() {
        use crate::representation::Encoding;
        let mut live = document("a\nb");
        let mut prepared = Document::from_file_text("a\r\nb");
        prepared.set_encoding(Encoding::Utf8Bom);
        assert!(live.reload_prepared(prepared));
        assert!(!live.is_modified());
        assert_eq!(live.file_text(), "a\r\nb");
        assert!(live.undo());
        assert_eq!(live.file_text(), "a\nb");
        assert_eq!(live.encoding(), Encoding::Utf8);
        assert!(live.is_modified(), "saving would rewrite the file");
        assert!(live.redo());
        assert_eq!(live.file_text(), "a\r\nb");
        assert_eq!(live.encoding(), Encoding::Utf8Bom);
        assert!(!live.is_modified());
    }

    #[test]
    fn prepared_reload_starts_a_fresh_typing_checkpoint() {
        let mut live = Document::new("", LineEnding::Lf);
        for _ in 0..119 {
            live.insert("a");
        }
        let loaded = "z".repeat(119);
        live.replace_prepared(Document::from_file_text(&loaded));
        live.insert("x");
        live.insert("y");
        assert!(live.undo());
        assert_eq!(live.text(), loaded, "new typing is one fresh undo step");
        assert!(!live.undo(), "reload retired the old document's history");
    }

    #[test]
    fn prepared_reload_keeps_pending_accessibility_receipts_in_the_live_chain() {
        use seeddesk_app_window::accessibility::TextChange;
        let mut live = Document::new("old", LineEnding::Lf);
        live.enable_text_access(true);
        let before = live.text_revision();
        let control = live.text_control_id();
        live.insert_grouped("!");
        live.replace_prepared(Document::from_file_text("日\r\n本"));
        let state = live.text_state(true).unwrap();
        assert_eq!(state.characters, 3);
        let update = live.take_text_update().unwrap();
        assert_eq!(update.control_id, control);
        assert_eq!(update.before_revision, before);
        assert_eq!(update.revision, state.revision);
        assert_eq!(
            update.changes,
            vec![
                TextChange::Insert {
                    offset: 0,
                    text: "!".into()
                },
                TextChange::Delete {
                    offset: 0,
                    text: "!old".into()
                },
                TextChange::Insert {
                    offset: 0,
                    text: "日\n本".into()
                },
            ]
        );
        assert!(live.take_text_update().is_none());
    }

    #[test]
    fn the_undo_history_stays_bounded() {
        let mut document = document("");
        for index in 0..(super::UNDO_DEPTH + 50) {
            document.insert(&format!("line {index}\n"));
        }
        assert!(document.history.undo_steps() <= super::UNDO_DEPTH);
        while document.undo() {}
        assert!(!document.text().is_empty(), "the oldest edits are kept");
    }

    #[test]
    fn every_caret_types_the_same_text_and_one_undo_takes_all_of_it_back() {
        let mut document = document("alpha\nbeta\ngamma");
        document.place_caret(0, false);
        document.toggle_caret(6);
        document.toggle_caret(11);
        assert_eq!(document.cursor_count(), 3);
        for character in "> ".chars() {
            document.insert(&character.to_string());
        }
        assert_eq!(document.text(), "> alpha\n> beta\n> gamma");
        assert_eq!(document.cursor_count(), 3, "every caret moved along");
        assert!(document.undo());
        assert_eq!(
            document.text(),
            "alpha\nbeta\ngamma",
            "the typing at every caret was one step"
        );
        assert_eq!(document.cursor_count(), 3, "and the carets came back");
        assert!(document.redo());
        assert_eq!(document.text(), "> alpha\n> beta\n> gamma");
    }

    #[test]
    fn a_line_moves_past_its_neighbour_and_takes_the_caret_along() {
        let mut document = document("one\ntwo\nthree");
        document.place_caret(5, false);
        assert!(document.move_lines(true));
        assert_eq!(document.text(), "one\nthree\ntwo");
        assert_eq!(document.caret(), 11, "the caret stays inside its line");
        assert!(!document.move_lines(true), "the last line goes no further");
        assert_eq!(document.text(), "one\nthree\ntwo");
        assert!(document.move_lines(false));
        assert!(document.move_lines(false));
        assert_eq!(document.text(), "two\none\nthree");
        assert_eq!(document.caret(), 1);
        assert!(!document.move_lines(false), "the first line goes no higher");

        assert!(document.undo());
        assert_eq!(document.text(), "one\ntwo\nthree", "each move is one step");
        assert_eq!(document.caret(), 5);
    }

    #[test]
    fn a_selection_moves_every_line_it_touches_and_stays_selected() {
        let mut document = document("a\nb\nc\nd");
        // From inside "a" to the very start of "c": the caret stands on "c",
        // so it goes along with the two lines above it.
        document.place_caret(1, false);
        document.place_caret(4, true);
        assert!(document.move_lines(true));
        assert_eq!(document.text(), "d\na\nb\nc");
        assert_eq!(document.selection(), Some(3..6));
        assert_eq!(document.selected_text(), Some("\nb\n"));

        // A whole line selected from its start leaves the caret at the start
        // of the next, and both of them move.
        let mut whole = super::Document::new("a\nb\nc\nd", LineEnding::Lf);
        whole.place_caret(2, false);
        whole.move_caret(Motion::Down(1), true);
        assert_eq!(whole.selection(), Some(2..4));
        assert!(whole.move_lines(true));
        assert_eq!(whole.text(), "a\nd\nb\nc");
        assert_eq!(whole.selected_text(), Some("b\n"));
    }

    #[test]
    fn every_caret_moves_its_own_line_and_neighbouring_ones_move_together() {
        let mut document = document("a\nb\nc\nd\ne");
        document.place_caret(0, false);
        document.toggle_caret(2);
        document.toggle_caret(6);
        assert!(document.move_lines(true));
        assert_eq!(document.text(), "c\na\nb\ne\nd");
        assert_eq!(document.cursor_count(), 3);
        assert!(document.undo());
        assert_eq!(
            document.text(),
            "a\nb\nc\nd\ne",
            "one undo takes all of it back"
        );
        assert_eq!(document.cursor_count(), 3);

        // A block at the edge holds every other one still.
        document.place_caret(0, false);
        document.toggle_caret(6);
        assert!(!document.move_lines(false));
        assert_eq!(document.text(), "a\nb\nc\nd\ne");
    }

    #[test]
    fn deleting_at_several_carets_deletes_at_each_of_them() {
        let mut document = document("ab\ncd\nef");
        document.place_caret(2, false);
        document.toggle_caret(5);
        document.toggle_caret(8);
        document.delete_backward(false);
        assert_eq!(document.text(), "a\nc\ne");
        document.move_caret(Motion::LineStart, false);
        document.delete_forward(false);
        assert_eq!(document.text(), "\n\n");
    }

    #[test]
    fn carets_that_meet_become_one() {
        let mut document = document("abc");
        document.place_caret(1, false);
        document.toggle_caret(2);
        assert_eq!(document.cursor_count(), 2);
        document.move_caret(Motion::DocumentEnd, false);
        assert_eq!(document.cursor_count(), 1, "both went to the same place");
        document.toggle_caret(0);
        document.delete_backward(false);
        assert_eq!(
            document.text(),
            "ab",
            "a caret with nothing before it deletes nothing"
        );
    }

    #[test]
    fn alt_clicking_a_caret_again_takes_it_away() {
        let mut document = document("abcdef");
        document.place_caret(1, false);
        document.toggle_caret(4);
        assert_eq!(document.cursor_count(), 2);
        assert_eq!(document.caret(), 4, "the newest caret is the primary one");
        document.toggle_caret(4);
        assert_eq!(document.cursor_count(), 1);
        assert_eq!(document.caret(), 1);
        document.toggle_caret(1);
        assert_eq!(
            document.cursor_count(),
            1,
            "the last caret cannot be taken away"
        );
        document.toggle_caret(3);
        document.place_caret(5, false);
        assert_eq!(
            document.cursor_count(),
            1,
            "a plain click goes back to one caret"
        );
    }

    #[test]
    fn a_new_line_at_each_caret_keeps_each_lines_own_indentation() {
        let mut document = document("  a\n\tb");
        document.place_caret(3, false);
        document.toggle_caret(document.text().len());
        document.insert_new_line();
        assert_eq!(document.text(), "  a\n  \n\tb\n\t");
    }

    #[test]
    fn a_pasted_line_list_is_shared_out_one_line_to_each_caret() {
        let mut document = document("x\ny\nz");
        document.place_caret(5, false);
        document.toggle_caret(1);
        document.toggle_caret(3);
        document.insert_each(&["1".to_owned(), "2".to_owned(), "3".to_owned()]);
        assert_eq!(
            document.text(),
            "x1\ny2\nz3",
            "in text order, not in the order the carets were placed"
        );
    }

    #[test]
    fn every_caret_moves_and_keeps_its_own_column() {
        let mut document = document("aaaa\nbb\naaaa\nbb\naaaa");
        document.place_caret(3, false);
        document.toggle_caret(11);
        document.move_caret(Motion::Down(1), false);
        document.move_caret(Motion::Down(1), false);
        let mut carets: Vec<usize> = document
            .cursors()
            .iter()
            .map(|cursor| cursor.caret)
            .collect();
        carets.sort_unstable();
        assert_eq!(
            carets,
            vec![11, 19],
            "each passed a short line and came back to column 3"
        );
    }

    #[test]
    fn cutting_takes_only_what_is_selected() {
        let mut document = document("one two three");
        document.select_range(0..3);
        let mut cursors = document.cursors();
        cursors.push(super::Cursor::at(8));
        document.set_cursors(cursors);
        assert_eq!(document.selected_texts(), vec!["one"]);
        document.delete_selections();
        assert_eq!(
            document.text(),
            " two three",
            "the bare caret deleted nothing"
        );
    }

    #[test]
    fn a_selected_word_is_one_only_when_it_is_whole() {
        let mut document = document("foo foobar foo_x foo");
        document.select_range(0..3);
        assert_eq!(document.selected_word(), Some("foo"));
        document.select_range(4..7);
        assert_eq!(document.selected_word(), None, "part of foobar");
        document.select_range(3..7);
        assert_eq!(document.selected_word(), None, "a space is not a word");
        assert_eq!(
            super::whole_word_matches("foo foobar foo_x foo", "foo"),
            vec![0..3, 17..20]
        );
        assert_eq!(super::whole_word_matches("äfoo foo", "foo"), vec![6..9]);
    }
    #[test]
    fn a_bulk_plan_rebuilds_the_changed_lines_once_and_undoes_as_one_edit() {
        let original = "ordinary log record\n".repeat(2048);
        let mut document = Document::new(&original, LineEnding::Lf);
        document.set_cursors(vec![Cursor::at(0), Cursor::at(original.len())]);
        let cursors = document.cursors();
        let plan = crate::authoring::EditPlan {
            edits: original
                .match_indices("ordinary")
                .map(|(at, text)| crate::authoring::Edit {
                    range: at..at + text.len(),
                    replacement: "normal".into(),
                })
                .collect(),
            affected: 2048,
            scope: 0..original.len(),
        };
        let before = document.rebuilt_lines;
        assert_eq!(document.apply_authoring(document.version(), plan), Ok(2048));
        assert_eq!(document.text(), original.replace("ordinary", "normal"));
        assert!(document.rebuilt_lines - before <= document.line_count());
        assert!(document.undo());
        assert_eq!(document.text(), original);
        assert_eq!(document.cursors(), cursors);
        assert!(document.redo());
        assert_eq!(document.text(), original.replace("ordinary", "normal"));
    }

    #[test]
    fn sparse_bulk_history_keeps_only_the_changed_bytes() {
        use super::Direction;
        let mut document =
            Document::new(&format!("a{}z", "unchanged ".repeat(10000)), LineEnding::Lf);
        let end = document.text().len();
        let plan = crate::authoring::EditPlan {
            scope: 0..end,
            affected: 2,
            edits: vec![
                crate::authoring::Edit {
                    range: 0..1,
                    replacement: "longer".into(),
                },
                crate::authoring::Edit {
                    range: end - 1..end,
                    replacement: String::new(),
                },
            ],
        };
        document.apply_authoring(document.version(), plan).unwrap();
        let (change, _) = document.history.take(Direction::Undo).unwrap();
        assert!(change.batched);
        assert_eq!(
            change
                .splices
                .iter()
                .map(|s| s.removed.len() + s.inserted.len())
                .sum::<usize>(),
            8
        );
    }
    #[test]
    fn a_documents_text_and_line_index_stay_within_their_estimate() {
        let text = "a line of text\r\n".repeat((1 << 20) / 16);
        let breaks = text.bytes().filter(|byte| *byte == b'\n').count() as u64;
        let document = Document::new(&text, LineEnding::CrLf);
        assert!(
            document.kept_bytes() <= super::document_bytes(text.len() as u64, breaks),
            "{} kept",
            document.kept_bytes()
        );
        let mut replaced = Document::new("", LineEnding::Lf);
        replaced.replace_all(&text, LineEnding::CrLf);
        assert!(replaced.kept_bytes() <= super::document_bytes(text.len() as u64, breaks));
    }
}

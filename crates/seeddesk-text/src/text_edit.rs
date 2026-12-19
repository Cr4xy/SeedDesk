//! Selection-aware text models (`Editor` for editable fields, `LineSelection` for read-only
//! laid-out lines) decoupled from fonts and pixel geometry.
//! Every published byte offset is snapped to a valid character boundary, even when a caller hands
//! back a stale offset.

use std::{
    collections::TryReserveError,
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_CONTENT_KEY: AtomicU64 = AtomicU64::new(1);

fn next_content_key() -> u64 {
    NEXT_CONTENT_KEY
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |key| {
            key.checked_add(1)
        })
        .expect("editor content identity exhausted")
}

use crate::{
    composition::EditPlan,
    text_layout::{
        ceil_grapheme_boundary, floor_grapheme_boundary, next_grapheme_boundary,
        previous_grapheme_boundary, Affinity, Caret,
    },
};

pub use crate::{
    text_field_command, TextDirection, TextFieldCommand, TextFieldEdit, TextFieldKey,
    TextFieldModifiers,
};

/// Editable text state where `caret` and `anchor` are UTF-8 byte offsets in `0..=text.len()` on
/// character boundaries (`anchor == caret` when unselected).
/// All mutations and movements go through these methods so `text`, `caret`, and `anchor` never
/// drift apart.
#[derive(Clone, Debug, Default)]
pub struct Editor {
    text: String,
    caret: usize,
    anchor: usize,
    affinity: Affinity,
    content_key: u64,
}

// Cache identity is ephemeral metadata, not part of the editor's value.
impl PartialEq for Editor {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
            && self.caret == other.caret
            && self.anchor == other.anchor
            && self.affinity == other.affinity
    }
}
impl Eq for Editor {}

/// Failure to apply a composition plan without changing the editor.
#[derive(Debug)]
pub enum CompositionEditError {
    Invalid,
    Allocation(TryReserveError),
}

impl std::fmt::Display for CompositionEditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid composition edit plan"),
            Self::Allocation(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for CompositionEditError {}

impl Editor {
    pub fn with_text(text: String) -> Self {
        let caret = text.len();
        Self {
            text,
            caret,
            anchor: caret,
            affinity: Affinity::Leading,
            content_key: next_content_key(),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Constant-time cache identity for retained geometry; clones share it until an edit diverges,
    /// while caret, selection, affinity, and allocation changes preserve it.
    /// Distinct keys may hold equal bytes; this process-local metadata is neither a persistent ID
    /// nor a field-lifetime token.
    pub fn content_key(&self) -> u64 {
        self.content_key
    }

    fn source_changed(&mut self) {
        self.content_key = next_content_key();
    }

    /// Bytes retained by the text buffer including spare capacity after deletions, used by
    /// frontends with many inactive editors to enforce aggregate memory budgets.
    pub fn retained_text_bytes(&self) -> usize {
        self.text.capacity()
    }

    /// Return unused text capacity to the allocator without altering text, caret, or selection;
    /// allocation failure leaves the editor untouched rather than aborting.
    pub fn try_compact(&mut self) -> Result<(), TryReserveError> {
        if self.text.capacity() == self.text.len() {
            return Ok(());
        }
        *self = self.try_clone()?;
        Ok(())
    }

    /// Fallibly clone the editor without triggering infallible allocator growth, allowing UI
    /// rollback snapshots to refuse edits under memory pressure instead of aborting.
    pub fn try_clone(&self) -> Result<Self, TryReserveError> {
        let mut text = String::new();
        text.try_reserve_exact(self.text.len())?;
        text.push_str(&self.text);
        Ok(Self {
            text,
            caret: self.caret,
            anchor: self.anchor,
            affinity: self.affinity,
            content_key: self.content_key,
        })
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn anchor(&self) -> usize {
        self.anchor
    }

    pub fn caret_position(&self) -> Caret {
        Caret {
            byte: self.caret,
            affinity: self.affinity,
        }
    }

    /// Place a shaped caret, retaining its side at a bidirectional boundary.
    pub fn place_caret_position(&mut self, position: Caret, extend: bool) {
        self.place_caret(position.byte, extend);
        self.affinity = position.affinity;
    }

    /// Set both selection endpoints, snapping stale offsets to UTF-8 boundaries.
    pub fn set_selection(&mut self, cursor: usize, anchor: usize) {
        self.caret = floor_char_boundary(&self.text, cursor);
        self.anchor = floor_char_boundary(&self.text, anchor);
        self.affinity = Affinity::Leading;
    }

    /// Apply a validated composition plan in place; all ranges, endpoints, and peak capacity are
    /// checked/reserved before mutating so invalid plans or OOM leave the editor untouched.
    /// Preedit-only plans neither copy nor reserve text.
    pub fn try_apply_composition(&mut self, plan: &EditPlan) -> Result<(), CompositionEditError> {
        let mut previous_start = self.text.len();
        let mut len = self.text.len();
        let mut peak = len;
        for edit in &plan.replacements {
            if edit.range.start > edit.range.end
                || edit.range.end > previous_start
                || !self.text.is_char_boundary(edit.range.start)
                || !self.text.is_char_boundary(edit.range.end)
            {
                return Err(CompositionEditError::Invalid);
            }
            len = len
                .checked_sub(edit.range.len())
                .and_then(|n| n.checked_add(edit.text.len()))
                .ok_or(CompositionEditError::Invalid)?;
            peak = peak.max(len);
            previous_start = edit.range.start;
        }
        // Walk only unchanged/replacement segments; no resulting-string clone.
        let boundary = |offset: usize| {
            let mut source_start = 0;
            let mut result_start = 0;
            for edit in plan.replacements.iter().rev() {
                let unchanged = &self.text[source_start..edit.range.start];
                if offset <= result_start + unchanged.len() {
                    return offset >= result_start
                        && unchanged.is_char_boundary(offset - result_start);
                }
                result_start += unchanged.len();
                if offset <= result_start + edit.text.len() {
                    return edit.text.is_char_boundary(offset - result_start);
                }
                result_start += edit.text.len();
                source_start = edit.range.end;
            }
            offset >= result_start
                && self.text[source_start..].is_char_boundary(offset - result_start)
        };
        if !boundary(plan.cursor) || !boundary(plan.anchor) {
            return Err(CompositionEditError::Invalid);
        }
        if peak > self.text.len() {
            self.text
                .try_reserve(peak - self.text.len())
                .map_err(CompositionEditError::Allocation)?;
        }
        for edit in &plan.replacements {
            self.text.replace_range(edit.range.clone(), &edit.text);
        }
        if plan
            .replacements
            .iter()
            .any(|edit| !edit.range.is_empty() || !edit.text.is_empty())
        {
            self.source_changed();
        }
        let moved = self.caret != plan.cursor || self.anchor != plan.anchor;
        self.caret = plan.cursor;
        self.anchor = plan.anchor;
        if moved || !plan.replacements.is_empty() {
            self.affinity = Affinity::Leading;
        }
        Ok(())
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        let start = self.caret.min(self.anchor);
        let end = self.caret.max(self.anchor);
        (start != end).then_some(start..end)
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|range| &self.text[range])
    }

    pub fn insert(&mut self, character: char) {
        let mut encoded = [0u8; 4];
        self.insert_str(character.encode_utf8(&mut encoded));
    }

    pub fn insert_str(&mut self, text: &str) {
        self.affinity = Affinity::Leading;
        self.remove_selection();
        self.caret = floor_grapheme_boundary(&self.text, self.caret);
        self.text.insert_str(self.caret, text);
        if !text.is_empty() {
            self.source_changed();
        }
        self.caret += text.len();
        self.anchor = self.caret;
    }

    pub fn try_insert(&mut self, character: char) -> Result<(), TryReserveError> {
        let mut encoded = [0u8; 4];
        self.try_insert_str(character.encode_utf8(&mut encoded))
    }

    pub fn try_insert_str(&mut self, text: &str) -> Result<(), TryReserveError> {
        self.try_reserve_replacement(text.len())?;
        self.insert_str(text);
        Ok(())
    }

    fn try_reserve_replacement(&mut self, inserted: usize) -> Result<(), TryReserveError> {
        let selected = self.selection().map_or(0, |range| {
            ceil_grapheme_boundary(&self.text, range.end)
                - floor_grapheme_boundary(&self.text, range.start)
        });
        let final_len = self
            .text
            .len()
            .saturating_sub(selected)
            .saturating_add(inserted);
        if final_len > self.text.capacity() {
            self.text.try_reserve(final_len - self.text.len())?;
        }
        Ok(())
    }

    pub fn backspace(&mut self) {
        self.delete_grapheme(|text, caret| {
            (
                previous_grapheme_boundary(text, caret),
                ceil_grapheme_boundary(text, caret),
            )
        });
    }

    pub fn delete(&mut self) {
        self.delete_grapheme(|text, caret| {
            (
                floor_grapheme_boundary(text, caret),
                next_grapheme_boundary(text, caret),
            )
        });
    }

    fn delete_grapheme(&mut self, bounds: impl FnOnce(&str, usize) -> (usize, usize)) {
        self.affinity = Affinity::Leading;
        if self.remove_selection() {
            return;
        }
        let (start, end) = bounds(&self.text, self.caret);
        self.text.replace_range(start..end, "");
        if start != end {
            self.source_changed();
        }
        self.caret = start;
        self.anchor = start;
    }

    /// Remove and return the selected text (Cut); returns `None` when nothing is selected so an
    /// empty cut does not clear what a copy would have preserved.
    pub fn take_selection(&mut self) -> Option<String> {
        let range = self.selection()?;
        let range = floor_grapheme_boundary(&self.text, range.start)
            ..ceil_grapheme_boundary(&self.text, range.end);
        let taken = self.text[range.clone()].to_owned();
        self.affinity = Affinity::Leading;
        self.caret = range.start;
        self.anchor = range.start;
        self.text.replace_range(range, "");
        self.source_changed();
        Some(taken)
    }

    /// Delete a selection without copying it first. This is the operation a
    /// caller that already placed the selected text on the clipboard needs;
    /// unlike [`Self::take_selection`], it cannot allocate.
    pub fn delete_selection(&mut self) -> bool {
        self.remove_selection()
    }

    pub fn clear(&mut self) {
        self.affinity = Affinity::Leading;
        if !self.text.is_empty() {
            self.source_changed();
        }
        self.text.clear();
        self.caret = 0;
        self.anchor = 0;
    }

    pub fn select_all(&mut self) {
        self.affinity = Affinity::Leading;
        self.anchor = 0;
        self.caret = self.text.len();
    }

    pub fn collapse_selection(&mut self) {
        self.anchor = self.caret;
    }

    pub fn apply(&mut self, edit: TextFieldEdit) {
        use TextDirection::{Backward, Forward};
        use TextFieldEdit::{Clear, Delete, End, Move, SelectAll, Start};

        match edit {
            Delete {
                direction: Backward,
                word: false,
            } => self.backspace(),
            Delete {
                direction: Forward,
                word: false,
            } => self.delete(),
            Delete {
                direction,
                word: true,
            } => {
                if !self.delete_selection() {
                    match direction {
                        Backward => self.move_word_left(true),
                        Forward => self.move_word_right(true),
                    }
                    self.delete_selection();
                }
            }
            Move {
                direction: Backward,
                word: false,
                extend,
            } => self.move_left(extend),
            Move {
                direction: Forward,
                word: false,
                extend,
            } => self.move_right(extend),
            Move {
                direction: Backward,
                word: true,
                extend,
            } => self.move_word_left(extend),
            Move {
                direction: Forward,
                word: true,
                extend,
            } => self.move_word_right(extend),
            Start { extend } => self.move_to_start(extend),
            End { extend } => self.move_to_end(extend),
            SelectAll => self.select_all(),
            Clear => self.clear(),
        }
    }

    /// Move the caret one extended grapheme left, extending the selection when
    /// `extend`. Without `extend`, a selection collapses onto its own start
    /// instead of the caret moving.
    pub fn move_left(&mut self, extend: bool) {
        self.affinity = Affinity::Leading;
        if !extend {
            if let Some(range) = self.selection() {
                self.caret = floor_grapheme_boundary(&self.text, range.start);
                self.anchor = self.caret;
                return;
            }
        }
        self.caret = previous_grapheme_boundary(&self.text, self.caret);
        if !extend {
            self.anchor = self.caret;
        }
    }

    /// Move the caret one extended grapheme right, extending the selection when
    /// `extend`. Without `extend`, a selection collapses onto its own end
    /// instead of the caret moving.
    pub fn move_right(&mut self, extend: bool) {
        self.affinity = Affinity::Leading;
        if !extend {
            if let Some(range) = self.selection() {
                self.caret = ceil_grapheme_boundary(&self.text, range.end);
                self.anchor = self.caret;
                return;
            }
        }
        self.caret = next_grapheme_boundary(&self.text, self.caret);
        if !extend {
            self.anchor = self.caret;
        }
    }

    /// Move the caret to the start of the word before it: left over any
    /// whitespace first, then left over the word itself. A word is a run of
    /// non-whitespace, which is what Ctrl+Left jumps in a shell.
    pub fn move_word_left(&mut self, extend: bool) {
        self.affinity = Affinity::Leading;
        let word_end = self.text[..self.caret].trim_end();
        self.caret = word_end
            .char_indices()
            .rev()
            .find(|(_, character)| character.is_whitespace())
            .map(|(index, character)| index + character.len_utf8())
            .unwrap_or(0);
        self.caret = floor_grapheme_boundary(&self.text, self.caret);
        if !extend {
            self.anchor = self.caret;
        }
    }

    /// Move the caret past the end of the word after it: right over any
    /// whitespace first, then right over the word itself.
    pub fn move_word_right(&mut self, extend: bool) {
        self.affinity = Affinity::Leading;
        let after = &self.text[self.caret..];
        let whitespace = after.len() - after.trim_start().len();
        let word = after[whitespace..]
            .find(char::is_whitespace)
            .unwrap_or(after.len() - whitespace);
        self.caret = ceil_grapheme_boundary(&self.text, self.caret + whitespace + word);
        if !extend {
            self.anchor = self.caret;
        }
    }

    pub fn move_to_start(&mut self, extend: bool) {
        self.affinity = Affinity::Leading;
        self.caret = 0;
        if !extend {
            self.anchor = self.caret;
        }
    }

    pub fn move_to_end(&mut self, extend: bool) {
        self.affinity = Affinity::Leading;
        self.caret = self.text.len();
        if !extend {
            self.anchor = self.caret;
        }
    }

    /// Put the caret where a click landed, keeping the anchor only for a
    /// Shift-click. The offset is snapped onto an extended grapheme boundary so a
    /// caller may hand in a position measured against stale text.
    pub fn place_caret(&mut self, offset: usize, extend: bool) {
        self.affinity = Affinity::Leading;
        self.caret = floor_grapheme_boundary(&self.text, offset);
        if !extend {
            self.anchor = self.caret;
        }
    }

    /// Sweep the caret to where a drag has reached, leaving the anchor on the
    /// press that started it. Answers whether anything moved, which is when a
    /// redraw is owed.
    pub fn drag_caret(&mut self, offset: usize) -> bool {
        let caret = floor_grapheme_boundary(&self.text, offset);
        let moved = caret != self.caret || self.affinity != Affinity::Leading;
        self.caret = caret;
        self.affinity = Affinity::Leading;
        moved
    }

    /// Select the word at `offset`, as the second press of a double click
    /// does, and leave the caret at its end. Answers the range it selected,
    /// which a drag out of that press sweeps by whole words.
    pub fn select_word_at(&mut self, offset: usize) -> Range<usize> {
        self.affinity = Affinity::Leading;
        let word = word_at(&self.text, offset);
        self.anchor = word.start;
        self.caret = word.end;
        word
    }

    /// Sweep a double-click word selection to `offset` by whole words, keeping the initial `word`
    /// selected in either drag direction and returning whether a redraw is owed.
    /// Stale `word` bounds are snapped to character boundaries so dragging across concurrent text
    /// changes stays valid.
    pub fn drag_word(&mut self, word: Range<usize>, offset: usize) -> bool {
        self.affinity = Affinity::Leading;
        let start = floor_grapheme_boundary(&self.text, word.start);
        let end = ceil_grapheme_boundary(&self.text, word.end).max(start);
        let reached = word_at(&self.text, offset);
        // Reaching before the selected word turns the selection around: the
        // caret takes the far side and the anchor keeps the word's other end.
        let (anchor, caret) = if reached.start < start {
            (end, reached.start)
        } else {
            (start, reached.end)
        };
        let moved = (self.anchor, self.caret) != (anchor, caret);
        self.anchor = anchor;
        self.caret = caret;
        moved
    }

    fn remove_selection(&mut self) -> bool {
        let Some(range) = self.selection() else {
            return false;
        };
        let range = floor_grapheme_boundary(&self.text, range.start)
            ..ceil_grapheme_boundary(&self.text, range.end);
        self.affinity = Affinity::Leading;
        self.caret = range.start;
        self.anchor = range.start;
        self.text.replace_range(range, "");
        self.source_changed();
        true
    }
}

/// A position in laid-out text: `byte` within line number `line` of the lines
/// the application rendered. Ordering is reading order — first by line, then
/// by byte within it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextPosition {
    pub line: usize,
    pub byte: usize,
}

/// Selection across app-owned read-only text lines (`anchor` to `focus` in either order), extracted
/// via `line_range` and `selected_text`.
/// Positions clamp against the currently presented lines so selections survive relayout without
/// addressing past line ends or splitting characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineSelection {
    anchor: TextPosition,
    focus: TextPosition,
}

impl LineSelection {
    pub fn begin(position: TextPosition) -> Self {
        Self {
            anchor: position,
            focus: position,
        }
    }

    /// Select the whole word containing `position` on `line`, matching `Editor::select_word_at` so
    /// double-click behaves identically in read-only and editable text.
    pub fn word(position: TextPosition, line: &str) -> Self {
        let word = word_at(line, position.byte);
        Self {
            anchor: TextPosition {
                line: position.line,
                byte: word.start,
            },
            focus: TextPosition {
                line: position.line,
                byte: word.end,
            },
        }
    }

    /// Sweep a double-click word selection from `word` to `reached` by whole words (matching
    /// `Editor::drag_word`), returning whether a redraw is owed.
    pub fn drag_word(&mut self, word: Self, reached: Self) -> bool {
        let (start, end) = word.bounds();
        let (reached_start, reached_end) = reached.bounds();
        // Reaching before the selected word turns the selection around: the
        // focus takes the far side and the anchor keeps the word's other end.
        let (anchor, focus) = if reached_start < start {
            (end, reached_start)
        } else {
            (start, reached_end)
        };
        let moved = (self.anchor, self.focus) != (anchor, focus);
        self.anchor = anchor;
        self.focus = focus;
        moved
    }

    /// Sweep the focus to where a drag has reached. Answers whether it moved,
    /// which is when a redraw is owed.
    pub fn drag_to(&mut self, position: TextPosition) -> bool {
        let moved = position != self.focus;
        self.focus = position;
        moved
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.focus
    }

    /// Selected byte range of `line` at `index`, or `None` if unreached; an interior empty
    /// `Some(range)` still marks that line's trailing newline as selected.
    pub fn line_range(&self, index: usize, line: &str) -> Option<Range<usize>> {
        if self.is_empty() {
            return None;
        }
        let (start, end) = self.bounds();
        if index < start.line || index > end.line {
            return None;
        }
        let from = if index == start.line {
            floor_char_boundary(line, start.byte)
        } else {
            0
        };
        let to = if index == end.line {
            floor_char_boundary(line, end.byte)
        } else {
            line.len()
        };
        if index == start.line && index == end.line && from == to {
            return None;
        }
        Some(from..to)
    }

    /// The selected text out of `lines`, the very lines the selection was
    /// made against, in layout order. Lines joined by the selection are
    /// joined with `\n`, which is the boundary the reader saw between them.
    pub fn selected_text<'a>(&self, lines: impl IntoIterator<Item = &'a str>) -> String {
        let mut parts = Vec::new();
        for (index, line) in lines.into_iter().enumerate() {
            if let Some(range) = self.line_range(index, line) {
                parts.push(&line[range]);
            }
        }
        parts.join("\n")
    }

    fn bounds(&self) -> (TextPosition, TextPosition) {
        (self.anchor.min(self.focus), self.anchor.max(self.focus))
    }
}

/// The byte offset within `line` for a horizontal position `x` pixels into
/// the drawn text: each character claims the columns up to its midpoint, so
/// the offset lands on the boundary nearest the position.
pub fn byte_offset_at_x(line: &str, x: f32, advance: impl Fn(char) -> f32) -> usize {
    let mut pen = 0.0_f32;
    for (index, character) in line.char_indices() {
        let width = advance(character);
        if x < pen + width / 2.0 {
            return index;
        }
        pen += width;
    }
    line.len()
}

/// Byte range of `text` shown in a `maximum_width`-pixel single-line field: the whole text if it
/// fits, otherwise as much before `caret` as fits plus remaining space after it so `caret` stays
/// visible.
pub fn visible_window(
    text: &str,
    caret: usize,
    maximum_width: f32,
    advance: impl Fn(char) -> f32,
) -> Range<usize> {
    let mut width = 0.0;
    let mut start = caret;
    for (index, character) in text[..caret].char_indices().rev() {
        let widened = width + advance(character);
        if widened > maximum_width {
            break;
        }
        width = widened;
        start = index;
    }
    let mut end = caret;
    for (index, character) in text[caret..].char_indices() {
        let widened = width + advance(character);
        if widened > maximum_width {
            break;
        }
        width = widened;
        end = caret + index + character.len_utf8();
    }
    start..end
}

/// Visual line byte ranges covering `text` for `maximum_width` pixels: breaks between words (or
/// mid-word if wider than a line) and at `\n`, with consecutive ranges meeting except across `\n`.
/// Every offset lies on some line, and even empty text yields at least one line.
pub fn wrap_offsets(
    text: &str,
    maximum_width: f32,
    advance: impl Fn(char) -> f32,
) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut width = 0.0_f32;
    // Where the line would break to keep a word whole: just past the last
    // space that still fit on it, while one has been passed since the break
    // before it.
    let mut after_space = None;
    for (index, character) in text.char_indices() {
        if character == '\n' {
            lines.push(start..index);
            start = index + character.len_utf8();
            width = 0.0;
            after_space = None;
            continue;
        }
        // Wrap overflowing non-whitespace (falling back mid-word via `index > start` so narrow
        // widths never loop on empty lines); trailing spaces hang past the line end so the next
        // line starts on the word.
        if !character.is_whitespace() && width + advance(character) > maximum_width && index > start
        {
            let split = after_space.filter(|&split| split > start).unwrap_or(index);
            lines.push(start..split);
            start = split;
            width = text[split..index].chars().map(&advance).sum();
            after_space = None;
        }
        width += advance(character);
        if character.is_whitespace() {
            after_space = Some(index + character.len_utf8());
        }
    }
    lines.push(start..text.len());
    lines
}

/// Which of `lines` the caret at byte offset `caret` stands on: the first line
/// it can be placed on, so a caret before a `\n` stays at the end of the line
/// that `\n` closes instead of jumping to the start of the next one.
pub fn caret_line(lines: &[Range<usize>], caret: usize) -> usize {
    lines
        .iter()
        .position(|line| caret <= line.end)
        .unwrap_or_else(|| lines.len().saturating_sub(1))
}

/// Word range (run of non-whitespace, matching `move_word_left`/`move_word_right`) at `offset`,
/// preferring an adjacent word on its edge, else surrounding whitespace, never crossing line
/// breaks.
/// Snaps stale `offset` to a grapheme boundary first.
fn word_at(text: &str, offset: usize) -> Range<usize> {
    let offset = floor_grapheme_boundary(text, offset);
    let before = text[..offset].chars().next_back();
    let after = text[offset..].chars().next();
    let whitespace =
        before.is_none_or(char::is_whitespace) && after.is_none_or(char::is_whitespace);
    let inside = |character: char| {
        !matches!(character, '\n' | '\r') && character.is_whitespace() == whitespace
    };
    let start = text[..offset]
        .char_indices()
        .rev()
        .find(|&(_, character)| !inside(character))
        .map_or(0, |(index, character)| index + character.len_utf8());
    let end = text[offset..]
        .char_indices()
        .find(|&(_, character)| !inside(character))
        .map_or(text.len(), |(index, _)| offset + index);
    floor_grapheme_boundary(text, start)..ceil_grapheme_boundary(text, end)
}

/// The nearest character boundary of `text` at or before `byte`, so an offset
/// measured against an older layout still addresses whole characters.
fn floor_char_boundary(text: &str, byte: usize) -> usize {
    if byte >= text.len() {
        return text.len();
    }
    (0..=byte)
        .rev()
        .find(|&index| text.is_char_boundary(index))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(text: &str) -> Editor {
        let mut editor = Editor::default();
        for character in text.chars() {
            editor.insert(character);
        }
        editor
    }

    fn position(line: usize, byte: usize) -> TextPosition {
        TextPosition { line, byte }
    }

    fn selection(anchor: TextPosition, focus: TextPosition) -> LineSelection {
        let mut selection = LineSelection::begin(anchor);
        selection.drag_to(focus);
        selection
    }

    #[test]
    fn editor_content_keys_survive_navigation_and_separate_mutated_clones() {
        let mut source = Editor::with_text("aéz".into());
        let key = source.content_key();
        source.select_all();
        source.collapse_selection();
        source.move_to_start(false);
        source.move_right(true);
        source.move_word_right(true);
        source.move_word_left(false);
        source.place_caret_position(
            Caret {
                byte: 1,
                affinity: Affinity::Trailing,
            },
            false,
        );
        source.drag_caret(3);
        let word = source.select_word_at(1);
        source.drag_word(word, 0);
        source.set_selection(0, 0);
        source.backspace();
        source.move_to_end(false);
        source.delete();
        source.insert_str("");
        source.try_insert_str("").unwrap();
        source.try_compact().unwrap();
        assert_eq!(source.content_key(), key);
        assert_eq!(source.text(), "aéz");

        let mut a = source.clone();
        let mut b = source.try_clone().unwrap();
        assert_eq!(a.content_key(), key);
        assert_eq!(b.content_key(), key);
        a.insert('x');
        b.try_insert('y').unwrap();
        assert_ne!(a.content_key(), b.content_key());
        assert_ne!(a.content_key(), key);
        assert_ne!(b.content_key(), key);
        assert_eq!(source.content_key(), key);
        // Cache identity does not change existing semantic equality.
        assert_eq!(source, Editor::with_text("aéz".into()));

        let mut empty = Editor::default();
        let key = empty.content_key();
        empty.clear();
        empty.backspace();
        empty.delete();
        empty.try_insert_str("").unwrap();
        assert_eq!(empty.content_key(), key);
    }

    #[test]
    fn editor_content_keys_change_for_each_text_mutation_path() {
        let mutations: [fn(&mut Editor); 9] = [
            |e| e.insert('x'),
            |e| e.insert_str("x"),
            |e| e.try_insert('x').unwrap(),
            |e| e.try_insert_str("x").unwrap(),
            Editor::backspace,
            Editor::delete,
            |e| {
                let _ = e.take_selection();
            },
            |e| {
                e.delete_selection();
            },
            Editor::clear,
        ];
        for mutate in mutations {
            let mut source = Editor::with_text("aéz".into());
            source.set_selection(1, 3);
            let key = source.content_key();
            mutate(&mut source);
            assert_ne!(source.text(), "aéz");
            assert_ne!(source.content_key(), key);
        }
    }

    #[test]
    fn composition_plans_apply_atomically_and_preserve_preedit_storage() {
        use crate::composition::{EditPlan, Replacement};
        let mut editor = editor("aé中z");
        editor.set_selection(3, 6);
        editor.place_caret_position(
            Caret {
                byte: 3,
                affinity: Affinity::Trailing,
            },
            true,
        );
        let original = editor.clone();
        let pointer = editor.text().as_ptr();
        let capacity = editor.retained_text_bytes();
        let mut plan = EditPlan {
            replacements: vec![],
            cursor: 3,
            anchor: 6,
            preedit: None,
            committed: false,
        };
        editor.try_apply_composition(&plan).unwrap();
        assert_eq!(editor, original);
        assert_eq!(editor.content_key(), original.content_key());
        assert_eq!(editor.text().as_ptr(), pointer);
        assert_eq!(editor.retained_text_bytes(), capacity);
        plan.replacements = vec![
            Replacement {
                range: 3..6,
                text: "x".into(),
            },
            Replacement {
                range: 0..1,
                text: "e\u{301}".into(),
            },
        ];
        plan.cursor = 6;
        plan.anchor = 3;
        plan.committed = true;
        editor.try_apply_composition(&plan).unwrap();
        assert_ne!(editor.content_key(), original.content_key());
        assert_eq!(editor.text(), "e\u{301}éxz");
        assert_eq!((editor.caret(), editor.anchor()), (6, 3));
        let valid = editor.clone();
        // A valid first replacement must remain unapplied if a later range or
        // resulting caret splits a scalar.
        plan.replacements = vec![
            Replacement {
                range: 5..6,
                text: "ok".into(),
            },
            Replacement {
                range: 1..2,
                text: "bad".into(),
            },
        ];
        assert!(matches!(
            editor.try_apply_composition(&plan),
            Err(CompositionEditError::Invalid)
        ));
        assert_eq!(editor, valid);
        assert_eq!(editor.content_key(), valid.content_key());
        plan.replacements = vec![Replacement {
            range: 5..6,
            text: "中".into(),
        }];
        plan.cursor = 6;
        assert!(matches!(
            editor.try_apply_composition(&plan),
            Err(CompositionEditError::Invalid)
        ));
        assert_eq!(editor, valid);
        assert_eq!(editor.content_key(), valid.content_key());
    }

    #[test]
    fn ordinary_edits_keep_combining_and_emoji_graphemes_whole() {
        for cluster in ["e\u{301}", "👩🏽\u{200d}💻", "🇩🇪", "क्\u{200d}ष"] {
            let source = format!("a{cluster}z");
            let end = 1 + cluster.len();
            let mut edited = Editor::with_text(source.clone());
            edited.place_caret(end, false);
            edited.move_left(false);
            assert_eq!(edited.caret(), 1, "{cluster}");
            edited.move_right(true);
            assert_eq!(edited.selection(), Some(1..end));
            edited.collapse_selection();
            edited.backspace();
            assert_eq!(edited.text(), "az");
            edited = Editor::with_text(source.clone());
            edited.place_caret(1, false);
            edited.delete();
            assert_eq!(edited.text(), "az");
            edited = Editor::with_text(source);
            edited.place_caret(2, false);
            assert_eq!(edited.caret(), 1);
            edited.drag_caret(end - 1);
            assert_eq!(edited.caret(), 1);
            // Protocol selection endpoints retain UTF-8 semantics, while the
            // next ordinary delete removes the entire intersected grapheme.
            edited.set_selection(2, 2);
            edited.delete();
            assert_eq!(edited.text(), "az");
        }
    }

    #[test]
    fn shaped_caret_affinity_survives_cloning_and_plain_moves_choose_leading() {
        let mut editor = editor("aאב");
        editor.place_caret_position(
            Caret {
                byte: 1,
                affinity: Affinity::Trailing,
            },
            false,
        );
        assert_eq!(
            editor.try_clone().unwrap().caret_position().affinity,
            Affinity::Trailing
        );
        editor.move_right(true);
        assert_eq!(editor.anchor(), 1);
        assert_eq!(
            editor.caret_position(),
            Caret {
                byte: 3,
                affinity: Affinity::Leading
            }
        );
    }

    #[test]
    fn the_editor_is_edited_at_the_caret() {
        let mut editor = editor("héllo");
        assert_eq!(editor.caret(), "héllo".len());
        editor.move_left(false);
        editor.move_left(false);
        editor.insert('x');
        assert_eq!(editor.text(), "hélxlo");
        assert_eq!(editor.caret(), "hélx".len());
        editor.backspace();
        assert_eq!(editor.text(), "héllo");
        editor.delete();
        assert_eq!(editor.text(), "hélo");
        editor.move_to_start(false);
        editor.backspace();
        assert_eq!((editor.text(), editor.caret()), ("hélo", 0));
        editor.delete();
        assert_eq!(editor.text(), "élo");
        editor.move_right(false);
        assert_eq!(editor.caret(), "é".len());
        editor.move_to_end(false);
        editor.delete();
        editor.move_right(false);
        assert_eq!((editor.text(), editor.caret()), ("élo", "élo".len()));
        editor.clear();
        assert_eq!((editor.text(), editor.caret()), ("", 0));
    }

    #[test]
    fn word_jumps_cross_one_word_and_its_whitespace_at_a_time() {
        let mut editor = editor("grüne  --würfel");
        editor.move_word_left(false);
        assert_eq!(editor.caret(), "grüne  ".len());
        editor.move_word_left(false);
        assert_eq!(editor.caret(), 0);
        editor.move_word_left(false);
        assert_eq!(editor.caret(), 0);
        editor.move_word_right(false);
        assert_eq!(editor.caret(), "grüne".len());
        editor.move_word_right(false);
        assert_eq!(editor.caret(), "grüne  --würfel".len());
        editor.move_word_right(false);
        assert_eq!(editor.caret(), "grüne  --würfel".len());
        // From the middle of a word, the jump lands on that word's own edge.
        editor.place_caret("grüne  --wü".len(), false);
        editor.move_word_left(false);
        assert_eq!(editor.caret(), "grüne  ".len());
    }

    #[test]
    fn extending_movement_grows_a_selection_and_plain_movement_collapses_it() {
        let mut editor = editor("one two");
        editor.move_left(true);
        editor.move_left(true);
        assert_eq!(editor.selected_text(), Some("wo"));
        // Collapsing lands on the selection's own edge, not one past it.
        editor.move_left(false);
        assert_eq!(editor.selection(), None);
        assert_eq!(editor.caret(), "one t".len());
        editor.move_word_left(true);
        assert_eq!(editor.selected_text(), Some("t"));
        editor.move_to_start(true);
        assert_eq!(editor.selected_text(), Some("one t"));
        editor.move_right(false);
        assert_eq!(editor.selection(), None);
        assert_eq!(editor.caret(), "one t".len());
        editor.move_word_right(true);
        assert_eq!(editor.selected_text(), Some("wo"));
        editor.move_to_end(true);
        assert_eq!(editor.selected_text(), Some("wo"));
        editor.select_all();
        assert_eq!(editor.selected_text(), Some("one two"));
        editor.collapse_selection();
        assert_eq!(editor.selection(), None);
    }

    #[test]
    fn edits_replace_the_selection() {
        let mut editor = editor("one two");
        editor.move_word_left(true);
        editor.insert('!');
        assert_eq!((editor.text(), editor.caret()), ("one !", "one !".len()));
        editor.move_word_left(true);
        editor.insert_str("here");
        assert_eq!(editor.text(), "one here");
        editor.move_left(true);
        editor.move_left(true);
        editor.backspace();
        assert_eq!(editor.text(), "one he");
        editor.move_word_left(true);
        editor.delete();
        assert_eq!((editor.text(), editor.caret()), ("one ", "one ".len()));
    }

    #[test]
    fn normalized_edits_apply_to_the_editor_model() {
        let mut editor = editor("one two");
        editor.apply(TextFieldEdit::Delete {
            direction: TextDirection::Backward,
            word: true,
        });
        assert_eq!(editor.text(), "one ");
        editor.apply(TextFieldEdit::SelectAll);
        assert_eq!(editor.selected_text(), Some("one "));
        editor.apply(TextFieldEdit::Clear);
        assert_eq!(
            (editor.text(), editor.caret(), editor.selection()),
            ("", 0, None)
        );
    }

    #[test]
    fn failed_replacement_reservation_preserves_text_caret_and_selection_exactly() {
        let mut editor = editor("keep ä selection");
        editor.move_word_left(true);
        let before = editor.clone();
        assert!(editor.try_reserve_replacement(usize::MAX).is_err());
        assert_eq!(editor, before);
    }

    #[test]
    fn selection_deletion_is_allocation_free_and_keeps_utf8_boundaries() {
        let mut editor = editor("left grüner right");
        editor.move_word_left(true);
        let retained = editor.retained_text_bytes();
        assert_eq!(editor.selected_text(), Some("right"));
        assert!(editor.delete_selection());
        assert_eq!(editor.text(), "left grüner ");
        assert_eq!(editor.caret(), editor.text().len());
        assert_eq!(editor.selection(), None);
        assert_eq!(editor.retained_text_bytes(), retained);
        assert!(!editor.delete_selection());
    }

    #[test]
    fn cut_takes_exactly_the_selection_and_nothing_without_one() {
        let mut editor = editor("cut this");
        assert_eq!(editor.take_selection(), None);
        assert_eq!(editor.text(), "cut this");
        editor.move_word_left(true);
        assert_eq!(editor.take_selection(), Some("this".to_owned()));
        assert_eq!((editor.text(), editor.caret()), ("cut ", "cut ".len()));
        assert_eq!(editor.selection(), None);
    }

    #[test]
    fn clicks_place_the_caret_and_shift_clicks_extend_to_it() {
        let mut editor = editor("select me");
        editor.place_caret(2, false);
        assert_eq!((editor.caret(), editor.selection()), (2, None));
        editor.place_caret(8, true);
        assert_eq!(editor.selected_text(), Some("lect m"));
        assert!(editor.drag_caret(4));
        assert!(!editor.drag_caret(4));
        assert_eq!(editor.selected_text(), Some("le"));
        let mut multibyte = Editor::with_text("äb".to_owned());
        multibyte.place_caret(1, false);
        assert_eq!(multibyte.caret(), 0);
        multibyte.drag_caret(99);
        assert_eq!(multibyte.caret(), "äb".len());
    }

    #[test]
    fn a_double_click_selects_the_word_it_landed_on() {
        let mut editor = editor("die grünen würfel");
        for offset in ["die ".len(), "die grü".len(), "die grünen".len()] {
            editor.select_word_at(offset);
            assert_eq!(editor.selected_text(), Some("grünen"), "{offset}");
            assert_eq!(editor.caret(), "die grünen".len());
        }
        editor.select_word_at(0);
        assert_eq!(editor.selected_text(), Some("die"));
        editor.select_word_at("die grünen würfel".len());
        assert_eq!(editor.selected_text(), Some("würfel"));
        // A word is a run of non-whitespace, exactly as the word jumps have
        // it, so what a double click takes is what Ctrl+Shift+Left would.
        let mut punctuated = Editor::with_text("cd --deep/path here".to_owned());
        punctuated.select_word_at("cd --de".len());
        assert_eq!(punctuated.selected_text(), Some("--deep/path"));
        let mut gap = Editor::with_text("a  b".to_owned());
        gap.select_word_at(2);
        assert_eq!(gap.selected_text(), Some("  "));
        // Neither a word nor a gap leaves its line, so an empty line, with
        // no character of its own, gives a double click nothing to take.
        for (text, offset, taken) in [
            ("one\n\n\ntwo", "one\n".len(), None),
            ("one\n\n\ntwo", "one\n\n".len(), None),
            ("\n\n", 0, None),
            ("one\r\n\r\ntwo", "one\r\n".len(), None),
            ("one\n  \ntwo", "one\n ".len(), Some("  ")),
            ("one \ntwo", "one ".len(), Some(" ")),
            ("one\ntwo", "one".len(), Some("one")),
            ("one\ntwo", "one\n".len(), Some("two")),
        ] {
            let mut lined = Editor::with_text(text.to_owned());
            lined.select_word_at(offset);
            assert_eq!(lined.selected_text(), taken, "{text:?} at {offset}");
        }
        let mut blank = Editor::with_text(" ".to_owned());
        blank.select_word_at(1);
        assert_eq!(blank.selected_text(), Some(" "));
        let mut empty = Editor::default();
        empty.select_word_at(7);
        assert_eq!((empty.caret(), empty.selection()), (0, None));
        let mut stale = Editor::with_text("äb cd".to_owned());
        stale.select_word_at(1);
        assert_eq!(stale.selected_text(), Some("äb"));
        stale.select_word_at(99);
        assert_eq!(stale.selected_text(), Some("cd"));
    }

    #[test]
    fn a_drag_out_of_a_double_click_keeps_taking_whole_words() {
        let mut editor = editor("one two three four");
        let word = editor.select_word_at("one t".len());
        assert_eq!(editor.selected_text(), Some("two"));
        assert!(!editor.drag_word(word.clone(), "one tw".len()));
        assert_eq!(editor.selected_text(), Some("two"));
        assert!(editor.drag_word(word.clone(), "one two thr".len()));
        assert_eq!(editor.selected_text(), Some("two three"));
        assert_eq!(editor.caret(), "one two three".len());
        assert!(editor.drag_word(word.clone(), 1));
        assert_eq!(editor.selected_text(), Some("one two"));
        assert_eq!(editor.caret(), 0);
        editor.drag_word(word.clone(), "one two three four".len());
        assert_eq!(editor.selected_text(), Some("two three four"));
        editor.drag_word(word.clone(), "one t".len());
        assert_eq!(editor.selected_text(), Some("two"));
        let mut shrunk = Editor::with_text("äb".to_owned());
        assert!(shrunk.drag_word(1..99, 0));
        assert_eq!(shrunk.selected_text(), Some("äb"));
        assert_eq!(shrunk.caret(), "äb".len());
    }

    #[test]
    fn the_visible_window_always_holds_the_caret() {
        let ten = |_: char| 10.0;
        let text = "0123456789";
        assert_eq!(visible_window(text, 10, 100.0, ten), 0..10);
        assert_eq!(visible_window(text, 10, 50.0, ten), 5..10);
        assert_eq!(visible_window(text, 3, 50.0, ten), 0..5);
        assert_eq!(visible_window(text, 0, 50.0, ten), 0..5);
        assert_eq!(visible_window(text, 8, 50.0, ten), 3..8);
        assert_eq!(visible_window("", 0, 50.0, ten), 0..0);
        // No room still pins the window to the caret instead of overflowing.
        assert_eq!(visible_window(text, 8, 5.0, ten), 8..8);
    }

    #[test]
    fn wrapped_lines_cover_the_whole_text_and_break_between_words() {
        let ten = |_: char| 10.0;
        assert_eq!(wrap_offsets("ab cd ef", 40.0, ten), vec![0..3, 3..6, 6..8]);
        assert_eq!(wrap_offsets("abcdefghi", 40.0, ten), vec![0..4, 4..8, 8..9]);
        // No room at all still places one character per line rather than
        // looping on lines that hold nothing.
        assert_eq!(wrap_offsets("abc", 0.0, ten), vec![0..1, 1..2, 2..3]);
        assert_eq!(wrap_offsets("a\nbc\n", 100.0, ten), vec![0..1, 2..4, 5..5]);
        assert_eq!(wrap_offsets("", 100.0, ten), vec![0..0]);
        assert_eq!(wrap_offsets("\n\n", 100.0, ten), vec![0..0, 1..1, 2..2]);
        let text = "die grünen würfel rollen";
        let wrapped = wrap_offsets(text, 60.0, ten);
        assert_eq!(
            wrapped
                .iter()
                .map(|line| &text[line.clone()])
                .collect::<Vec<_>>(),
            vec!["die ", "grünen ", "würfel ", "rollen"]
        );
        for line in &wrapped {
            assert!(
                text[line.clone()].trim_end().chars().count() <= 6,
                "{line:?}"
            );
        }
    }

    #[test]
    fn the_caret_stands_on_the_first_line_that_can_hold_it() {
        let ten = |_: char| 10.0;
        let hard = wrap_offsets("ab\ncd", 100.0, ten);
        assert_eq!(hard, vec![0..2, 3..5]);
        // Before the break the caret belongs to the line the break closes,
        // and the offset just past it to the line that follows.
        assert_eq!(caret_line(&hard, 0), 0);
        assert_eq!(caret_line(&hard, 2), 0);
        assert_eq!(caret_line(&hard, 3), 1);
        assert_eq!(caret_line(&hard, 5), 1);
        assert_eq!(caret_line(&hard, 99), 1);
        assert_eq!(caret_line(&[], 0), 0);
    }

    #[test]
    fn a_click_lands_on_the_nearest_character_boundary() {
        let ten = |_: char| 10.0;
        assert_eq!(byte_offset_at_x("abc", -5.0, ten), 0);
        assert_eq!(byte_offset_at_x("abc", 4.9, ten), 0);
        assert_eq!(byte_offset_at_x("abc", 5.0, ten), 1);
        assert_eq!(byte_offset_at_x("abc", 14.9, ten), 1);
        assert_eq!(byte_offset_at_x("abc", 15.0, ten), 2);
        assert_eq!(byte_offset_at_x("abc", 99.0, ten), 3);
        assert_eq!(byte_offset_at_x("äb", 7.0, ten), "ä".len());
    }

    #[test]
    fn a_line_selection_reports_each_line_it_touches_in_either_drag_direction() {
        let forward = selection(position(0, 2), position(2, 3));
        assert_eq!(forward.line_range(0, "first"), Some(2..5));
        assert_eq!(forward.line_range(1, "second"), Some(0..6));
        assert_eq!(forward.line_range(2, "third"), Some(0..3));
        assert_eq!(forward.line_range(3, "fourth"), None);
        let backward = selection(position(2, 3), position(0, 2));
        assert_eq!(backward.line_range(0, "first"), Some(2..5));
        assert_eq!(backward.line_range(2, "third"), Some(0..3));
        assert_eq!(
            LineSelection::begin(position(0, 2)).line_range(0, "first"),
            None
        );
        assert!(LineSelection::begin(position(0, 2)).is_empty());
        // An empty interior line is still a selected line.
        let spanning = selection(position(0, 0), position(2, 0));
        assert_eq!(spanning.line_range(1, ""), Some(0..0));
    }

    #[test]
    fn a_double_click_in_read_only_text_selects_the_word_it_landed_on() {
        let lines = ["zero", "die grünen würfel", "cd --deep/path here"];
        let word =
            |line: usize, byte: usize| LineSelection::word(position(line, byte), lines[line]);
        for byte in ["die ".len(), "die grü".len(), "die grünen".len()] {
            assert_eq!(word(1, byte).selected_text(lines), "grünen", "{byte}");
        }
        assert_eq!(word(1, 0).selected_text(lines), "die");
        // A word is a run of non-whitespace, just as it is in a field.
        assert_eq!(word(2, "cd --de".len()).selected_text(lines), "--deep/path");
        assert_eq!(word(1, "die gr".len() + 1).selected_text(lines), "grünen");
        assert_eq!(word(1, 99).selected_text(lines), "würfel");
        assert!(LineSelection::word(position(0, 0), "").is_empty());
    }

    #[test]
    fn a_drag_out_of_a_read_only_double_click_keeps_taking_whole_words() {
        let lines = ["one two", "three four"];
        let word =
            |line: usize, byte: usize| LineSelection::word(position(line, byte), lines[line]);
        let pressed = word(0, "one t".len());
        let mut selection = pressed;
        assert!(!selection.drag_word(pressed, word(0, "one tw".len())));
        assert_eq!(selection.selected_text(lines), "two");
        assert!(selection.drag_word(pressed, word(1, "thr".len())));
        assert_eq!(selection.selected_text(lines), "two\nthree");
        assert!(selection.drag_word(pressed, word(0, 1)));
        assert_eq!(selection.selected_text(lines), "one two");
        selection.drag_word(pressed, word(1, "three fo".len()));
        assert_eq!(selection.selected_text(lines), "two\nthree four");
        selection.drag_word(pressed, word(0, "one t".len()));
        assert_eq!(selection, pressed);
    }

    #[test]
    fn stale_positions_snap_onto_the_lines_presented_now() {
        let stale = selection(position(0, 40), position(3, 40));
        assert_eq!(stale.line_range(1, "short"), Some(0..5));
        assert_eq!(stale.line_range(0, "äb"), Some("äb".len().."äb".len()));
        let inside = selection(position(0, 1), position(0, 3));
        assert_eq!(inside.line_range(0, "äbc"), Some(0..3));
        assert_eq!(inside.selected_text(["äbc"]), "äb");
    }

    #[test]
    fn selected_lines_join_with_the_newlines_the_reader_saw() {
        let lines = ["first", "second", "", "fourth"];
        let all = selection(position(0, 0), position(3, 6));
        assert_eq!(all.selected_text(lines), "first\nsecond\n\nfourth");
        let middle = selection(position(0, 3), position(1, 3));
        assert_eq!(middle.selected_text(lines), "st\nsec");
        let newline = selection(position(0, 0), position(1, 0));
        assert_eq!(newline.selected_text(lines), "first\n");
        let empty = LineSelection::begin(position(1, 2));
        assert_eq!(empty.selected_text(lines), "");
    }
}

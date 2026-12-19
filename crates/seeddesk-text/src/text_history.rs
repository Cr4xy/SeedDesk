//! Checkpoints shared by text editors, independent of how they store undo steps.

/// A change of editing direction starts a fresh checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    Typing,
    Backspace,
    Delete,
}

/// The longest typing or deletion run, measured in UTF-8 bytes.
const RUN_BYTES: usize = 120;

/// Consecutive edits at one caret form a word-sized undo step. Paste, cut,
/// composition, movement, undo and redo end the run explicitly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EditRun {
    last: Option<(EditKind, usize)>,
    bytes: usize,
    whitespace: bool,
}

impl EditRun {
    /// Decide before editing, so a failed allocation need not change the run.
    pub fn starts_step(
        &self,
        kind: EditKind,
        caret: usize,
        selected: bool,
        character: char,
    ) -> bool {
        selected
            || self.last != Some((kind, caret))
            || self.bytes.saturating_add(character.len_utf8()) > RUN_BYTES
            || match kind {
                EditKind::Typing => {
                    character == '\n' || (self.whitespace && !character.is_whitespace())
                }
                EditKind::Backspace | EditKind::Delete => character.is_whitespace(),
            }
    }

    pub fn record(&mut self, kind: EditKind, caret: usize, character: char, starts_step: bool) {
        self.bytes = if starts_step { 0 } else { self.bytes } + character.len_utf8();
        self.whitespace = character.is_whitespace();
        self.last = Some((kind, caret));
        if character == '\n' {
            self.end();
        }
    }

    pub fn end(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
#[path = "text_history_tests.rs"]
mod tests;

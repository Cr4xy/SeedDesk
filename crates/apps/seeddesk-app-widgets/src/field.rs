//! Single-line or wrapped text field; key meanings must come from `seeddesk_ui::text_field_command`
//! so navigation and word deletion stay uniform across SeedDesk, including masked passphrase
//! fields.

use std::{
    cell::{Cell, RefCell},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, Weak,
    },
    time::{Duration, Instant},
};

use seeddesk_private_text::wipe_text;
use seeddesk_ui::{
    text_field_command, TextDirection, TextFieldCommand, TextFieldEdit, TextFieldKey,
    TextFieldModifiers,
};

use crate::undo::History;

thread_local! {
    /// How often this thread's seat has lost its mouse. A field gesture
    /// remembers the count it began under and lasts only while it holds.
    static MOUSE_LOSSES: Cell<u64> = const { Cell::new(0) };
}

/// End active field drag gestures on seat mouse loss; ordinary pointer leave must not call this.
pub fn mouse_lost() {
    MOUSE_LOSSES.with(|losses| losses.set(losses.get().wrapping_add(1)));
}

pub(crate) fn mouse_losses() -> u64 {
    MOUSE_LOSSES.with(Cell::get)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ignored,
    Edited,
    /// The key means something the window has to do, because the clipboard
    /// belongs to the window and not to the field.
    Command(TextFieldCommand),
}

#[derive(Clone, Debug)]
pub(crate) struct CompositionCancellation(Arc<AtomicBool>);
impl CompositionCancellation {
    pub(crate) fn cancel(&self) {
        self.0.store(false, Ordering::Relaxed);
    }
    fn active(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}
#[derive(Debug)]
struct Composition {
    preedit: seeddesk_ui::composition::Preedit,
    /// One transient display view, discarded on cancellation and never cloned
    /// into field history, recovery or a saved model.
    shown: String,
    live: CompositionCancellation,
}
impl Composition {
    fn wipe(&mut self) {
        wipe_text(&mut self.preedit.text);
        wipe_text(&mut self.shown);
    }
}

pub struct Field {
    text: String,
    composition: Option<Composition>,
    display_revision: u64,
    #[cfg(test)]
    display_source_copies: u64,
    #[cfg(test)]
    snapshot_copies: Cell<u64>,
    #[cfg(test)]
    normalization_fills: Cell<u64>,
    #[cfg(test)]
    normalization_growths: Cell<u64>,
    purpose: seeddesk_ui::composition::Purpose,
    /// Where the caret is, as a byte index on a character boundary.
    caret: usize,
    affinity: seeddesk_ui::text_layout::Affinity,
    /// The other end of the selection, equal to the caret when there is none.
    anchor: usize,
    secret: bool,
    sensitive: bool,
    line_breaks: bool,
    window_focused: bool,
    max_characters: Option<usize>,
    /// Boxed, because a field stands inside many windows' own states and
    /// dialogs, and its history is the largest part of it while being the
    /// part least often used.
    history: Box<History<Snapshot>>,
    identity: u64,
    revision: u64,
    content_revision: u64,
    accessibility: RefCell<Option<Arc<Mutex<FieldJournal>>>>,
    caret_reset: Option<Instant>,
    gesture: Option<Gesture>,
    gesture_losses: u64,
    last_click: Option<(Instant, usize, u8)>,
    pub(crate) horizontal_scroll: Cell<i32>,
    pub(crate) inline: RefCell<Option<Box<crate::field_input::LineState>>>,
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) inline_display_builds: Cell<u64>,
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) inline_shapes: Cell<u64>,
    pub(crate) text_box: Option<Box<crate::text_box::State>>,
}

impl Field {
    /// Layouts performed inline, observed by a test of the native input fence.
    #[cfg(any(test, feature = "test-support"))]
    pub fn inline_shapes_for_test(&self) -> u64 {
        self.inline_shapes.get()
    }
}

impl std::fmt::Debug for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Sensitivity survives revealing a password. Omit the entire editing
        // state, including history and cached layout, rather than only text.
        if self.sensitive {
            return f.write_str("Field { contents: [withheld] }");
        }
        f.debug_struct("Field")
            .field("text", &self.text)
            .field("caret", &self.caret)
            .field("anchor", &self.anchor)
            .field("max_characters", &self.max_characters)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

const HISTORY_BYTES: usize = 256 * 1024;
const HISTORY_STEPS: usize = 128;
pub const BLINK_INTERVAL: Duration = Duration::from_millis(500);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    text: String,
    affinity: seeddesk_ui::text_layout::Affinity,
    caret: usize,
    anchor: usize,
}

#[derive(Clone, Copy, Debug)]
enum Gesture {
    Characters,
    Word { start: usize, end: usize },
    All,
}

/// One session activation, shared by the fields actually observed in it.
/// Disabling promptly releases pending public text and all cached counts.
#[derive(Default)]
pub struct FieldActivation {
    active: Arc<AtomicBool>,
    journals: Mutex<Vec<Weak<Mutex<FieldJournal>>>>,
}
impl FieldActivation {
    pub fn set(&self, on: bool) {
        self.active.store(on, Ordering::Release);
        self.journals.lock().unwrap().retain(|weak| {
            let Some(journal) = weak.upgrade() else {
                return false;
            };
            if !on {
                let mut journal = journal.lock().unwrap();
                journal.pending.clear();
                journal.characters = None;
                journal.overflow = false;
            }
            true
        });
    }
}
impl Drop for FieldActivation {
    fn drop(&mut self) {
        self.set(false);
    }
}
#[derive(Debug)]
struct FieldJournal {
    active: Weak<AtomicBool>,
    characters: Option<usize>,
    pending: Vec<seeddesk_ui::accessibility::TextUpdate>,
    overflow: bool,
}

impl Default for Field {
    fn default() -> Self {
        Self {
            text: String::new(),
            composition: None,
            display_revision: 0,
            #[cfg(test)]
            display_source_copies: 0,
            #[cfg(test)]
            snapshot_copies: Cell::new(0),
            #[cfg(test)]
            normalization_fills: Cell::new(0),
            #[cfg(test)]
            normalization_growths: Cell::new(0),
            purpose: seeddesk_ui::composition::Purpose::Normal,
            caret: 0,
            affinity: seeddesk_ui::text_layout::Affinity::Leading,
            anchor: 0,
            secret: false,
            sensitive: false,
            line_breaks: false,
            window_focused: true,
            max_characters: None,
            history: Box::new(
                History::new(HISTORY_STEPS).with_bytes(HISTORY_BYTES, |s| s.text.len()),
            ),
            identity: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            revision: 0,
            content_revision: 0,
            accessibility: RefCell::new(None),
            caret_reset: None,
            gesture: None,
            gesture_losses: 0,
            last_click: None,
            horizontal_scroll: Cell::new(0),
            inline: RefCell::new(None),
            #[cfg(any(test, feature = "test-support"))]
            inline_display_builds: Cell::new(0),
            #[cfg(any(test, feature = "test-support"))]
            inline_shapes: Cell::new(0),
            text_box: None,
        }
    }
}

impl Clone for Field {
    fn clone(&self) -> Self {
        let mut field = Self::default();
        field.text = self.text.clone();
        field.caret = self.caret;
        field.affinity = self.affinity;
        field.anchor = self.anchor;
        field.secret = self.secret;
        field.sensitive = self.sensitive;
        field.purpose = self.purpose;
        field.line_breaks = self.line_breaks;
        field.max_characters = self.max_characters;
        field.history = self.history.clone();
        field.text_box = self.text_box.clone();
        field
    }
}

impl Drop for Field {
    fn drop(&mut self) {
        if self.sensitive {
            self.retire_sensitive_copies();
            wipe_text(&mut self.text);
        }
    }
}

impl PartialEq for Field {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
            && self.caret == other.caret
            && self.anchor == other.anchor
            && self.line_breaks == other.line_breaks
            && self.secret == other.secret
            && self.sensitive == other.sensitive
            && self.max_characters == other.max_characters
            && self.is_multiline() == other.is_multiline()
    }
}
impl Eq for Field {}

impl Field {
    pub fn new(text: impl Into<String>) -> Self {
        let mut field = Self::default();
        field.set(text);
        field
    }

    pub fn secret() -> Self {
        let mut field = Self::default();
        field.set_secret(true);
        field
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub const fn is_secret(&self) -> bool {
        self.secret
    }

    /// Exact plain-text observation; secret content is never published.
    pub fn inventory_value(&self) -> Option<crate::widget::WidgetValue> {
        if self.sensitive {
            return None;
        }
        Some(crate::widget::WidgetValue::text(
            &self.text,
            Some(crate::widget::WidgetTextSelection {
                anchor: self.anchor,
                cursor: self.caret,
            }),
        ))
    }

    /// Toggles masked bullet display while preserving caret and selection so revealing mid-edit
    /// does not jump; `sensitive` remains latched.
    pub fn set_secret(&mut self, secret: bool) {
        self.sensitive |= secret;
        self.cancel_composition();
        self.secret = secret;
        *self.inline.get_mut() = None;
        if secret {
            self.text_box = None;
        }
        if self.sensitive {
            self.retire_sensitive_copies();
        }
    }

    fn forget_history(&mut self) {
        if self.sensitive {
            self.history.forget_with(|state| wipe_text(&mut state.text));
        } else {
            self.history.forget();
        }
    }

    /// Wipes current owned copies on becoming sensitive; does not reach prior allocations, spare
    /// capacity, caller copies, or shared layouts.
    fn retire_sensitive_copies(&mut self) {
        self.forget_history();
        if let Some(journal) = self.accessibility.get_mut().take() {
            let mut journal = journal.lock().unwrap();
            for update in &mut journal.pending {
                for change in &mut update.changes {
                    use seeddesk_ui::accessibility::TextChange;
                    let (TextChange::Insert { text, .. } | TextChange::Delete { text, .. }) =
                        change;
                    wipe_text(text);
                }
            }
            journal.pending.clear();
            journal.characters = None;
        }
        if let Some(mut composition) = self.composition.take() {
            composition.live.cancel();
            composition.wipe();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Replace everything, putting the caret at the end.
    pub fn set(&mut self, text: impl Into<String>) {
        self.horizontal_scroll.set(0);
        *self.inline.get_mut() = None;
        if let Some(state) = &self.text_box {
            state.reset();
        }
        let mut source = text.into();
        let text = self.normalized_text(&source, self.max_characters.unwrap_or(usize::MAX));
        self.accessibility_diff(&text);
        if self.sensitive {
            wipe_text(&mut source);
            wipe_text(&mut self.text);
        }
        self.text = text;
        self.content_changed();
        self.caret = self.text.len();
        self.anchor = self.caret;
        self.forget_history();
        self.touch();
    }

    fn normalized_text(&self, source: &str, available: usize) -> String {
        let characters = source
            .chars()
            .filter(|c| !c.is_control() || (self.line_breaks && *c == '\n'))
            .take(available);
        if !self.sensitive {
            return characters.collect();
        }
        // Pre-allocate exact UTF-8 length so normalizing sensitive text retires no prefix heap
        // allocation.
        let bytes = characters.clone().map(char::len_utf8).sum();
        let mut normalized = String::with_capacity(bytes);
        #[cfg(test)]
        self.normalization_fills
            .set(self.normalization_fills.get() + 1);
        for character in characters {
            #[cfg(test)]
            let capacity = normalized.capacity();
            normalized.push(character);
            #[cfg(test)]
            if normalized.capacity() != capacity {
                self.normalization_growths
                    .set(self.normalization_growths.get() + 1);
            }
        }
        normalized
    }

    /// Move everything typed out of the field and leave it empty, without
    /// copying it: a password box hands its words straight to whatever wipes
    /// them, so no second copy is left behind in this field.
    pub fn take_text(&mut self) -> String {
        self.cancel_composition();
        self.accessibility_diff("");
        self.horizontal_scroll.set(0);
        *self.inline.get_mut() = None;
        if let Some(state) = &self.text_box {
            state.reset();
        }
        let taken = std::mem::take(&mut self.text);
        self.content_changed();
        self.caret = 0;
        self.anchor = 0;
        self.forget_history();
        self.touch();
        taken
    }

    /// Synchronize external text without disturbing an unchanged editor's
    /// caret, history, scrolling or derived multiline layout. The comparison
    /// uses the same control-character and character-limit rules as `set`.
    pub fn set_if_changed(&mut self, text: &str) -> bool {
        if text
            .chars()
            .filter(|c| !c.is_control() || (self.line_breaks && *c == '\n'))
            .take(self.max_characters.unwrap_or(usize::MAX))
            .eq(self.text.chars())
        {
            return false;
        }
        self.set(text);
        true
    }

    pub const fn caret(&self) -> usize {
        self.caret
    }

    pub const fn selection(&self) -> (usize, usize) {
        if self.caret <= self.anchor {
            (self.caret, self.anchor)
        } else {
            (self.anchor, self.caret)
        }
    }

    pub const fn has_selection(&self) -> bool {
        self.caret != self.anchor
    }

    /// Bumps `content_revision` and cancels active pointer gestures and click runs so stale byte
    /// offsets from prior text cannot be used while a button remains held.
    fn content_changed(&mut self) {
        self.content_revision = self.content_revision.wrapping_add(1);
        self.gesture = None;
        self.last_click = None;
    }

    pub fn selected(&self) -> &str {
        let (start, end) = self.selection();
        &self.text[start..end]
    }

    pub fn select_all(&mut self) {
        self.touch();
        self.anchor = 0;
        self.caret = self.text.len();
    }

    pub fn place_caret(&mut self, index: usize, extend: bool) {
        self.touch();
        let index = self.boundary(index);
        self.caret = index;
        if !extend {
            self.anchor = index;
        }
    }

    fn boundary(&self, index: usize) -> usize {
        seeddesk_ui::text_layout::floor_grapheme_boundary(&self.text, index)
    }
    pub(crate) fn affinity(&self) -> seeddesk_ui::text_layout::Affinity {
        self.affinity
    }
    pub(crate) fn set_affinity(&mut self, affinity: seeddesk_ui::text_layout::Affinity) {
        self.affinity = affinity;
    }
    pub(crate) fn place_visual_caret(
        &mut self,
        caret: seeddesk_ui::text_layout::Caret,
        extend: bool,
    ) {
        self.place_caret(caret.byte, extend);
        self.affinity = caret.affinity;
    }

    /// Inserts text replacing any selection; drops control characters (except `\n` when
    /// `line_breaks` is enabled) so pasted newlines or escapes cannot hide in a filename or
    /// passphrase.
    pub fn insert(&mut self, text: &str) -> bool {
        self.cancel_composition();
        let (start, end) = self.selection();
        let available = self.max_characters.map_or(usize::MAX, |limit| {
            limit.saturating_sub(self.text.chars().count() - self.text[start..end].chars().count())
        });
        let mut cleaned = self.normalized_text(text, available);
        if cleaned.is_empty() {
            return false;
        }
        let (start, end) = self.selection();
        self.remember();
        self.touch();
        self.replace_text_range(start, end, &cleaned);
        self.content_changed();
        self.caret = start + cleaned.len();
        self.anchor = self.caret;
        if self.sensitive {
            wipe_text(&mut cleaned);
        }
        true
    }

    pub fn edit(&mut self, edit: TextFieldEdit) -> bool {
        self.touch();
        let before = (!self.sensitive).then(|| self.snapshot());
        let edits_text = edit.changes_text();
        let changed = self.apply_edit(edit);
        if before
            .as_ref()
            .map_or(changed && edits_text, |state| state.text != self.text)
        {
            self.content_changed();
            if let Some(before) = before {
                self.remember_snapshot(before);
            }
        }
        changed
    }

    fn apply_edit(&mut self, edit: TextFieldEdit) -> bool {
        match edit {
            TextFieldEdit::Delete { direction, word } => self.delete(direction, word),
            TextFieldEdit::Move {
                direction,
                word,
                extend,
            } => {
                let target = if self.has_selection() && !extend {
                    let (start, end) = self.selection();
                    match direction {
                        TextDirection::Backward => start,
                        TextDirection::Forward => end,
                    }
                } else {
                    self.step(direction, word)
                };
                let moved = self.caret != target || (self.has_selection() && !extend);
                self.caret = target;
                if !extend {
                    self.anchor = target;
                }
                moved
            }
            TextFieldEdit::Start { extend } => {
                let moved = self.caret != 0 || (self.has_selection() && !extend);
                self.caret = 0;
                if !extend {
                    self.anchor = 0;
                }
                moved
            }
            TextFieldEdit::End { extend } => {
                let end = self.text.len();
                let moved = self.caret != end || (self.has_selection() && !extend);
                self.caret = end;
                if !extend {
                    self.anchor = end;
                }
                moved
            }
            TextFieldEdit::SelectAll => {
                let changed = self.anchor != 0 || self.caret != self.text.len();
                self.select_all();
                changed
            }
            TextFieldEdit::Clear => {
                let changed = !self.text.is_empty();
                if changed {
                    self.replace_text_range(0, self.text.len(), "");
                }
                self.caret = 0;
                self.anchor = 0;
                changed
            }
        }
    }

    fn delete(&mut self, direction: TextDirection, word: bool) -> bool {
        if self.has_selection() {
            let (start, end) = self.selection();
            self.replace_text_range(start, end, "");
            self.caret = start;
            self.anchor = start;
            return true;
        }
        let target = self.step(direction, word);
        if target == self.caret {
            return false;
        }
        let (start, end) = if target < self.caret {
            (target, self.caret)
        } else {
            (self.caret, target)
        };
        self.replace_text_range(start, end, "");
        self.caret = start;
        self.anchor = start;
        true
    }

    /// Record the exact edit before changing the old bytes. A sensitive edit
    /// builds its result first, then wipes the old contents before releasing
    /// or reusing their buffer, including bytes a deletion would truncate.
    fn replace_text_range(&mut self, start: usize, end: usize, inserted: &str) {
        self.accessibility_replace(start, end, inserted);
        if !self.sensitive
            || (start == end && inserted.len() <= self.text.capacity() - self.text.len())
        {
            // Inserting into existing capacity retires no bytes or allocation.
            self.text.replace_range(start..end, inserted);
        } else if start == 0 && end == self.text.len() {
            wipe_text(&mut self.text);
            self.text.push_str(inserted);
        } else {
            let length = self.text.len() - (end - start) + inserted.len();
            let mut next = String::with_capacity(length.saturating_add(64));
            next.push_str(&self.text[..start]);
            next.push_str(inserted);
            next.push_str(&self.text[end..]);
            wipe_text(&mut self.text);
            self.text = next;
        }
    }

    fn step(&self, direction: TextDirection, word: bool) -> usize {
        match (direction, word) {
            (TextDirection::Backward, false) => {
                seeddesk_ui::text_layout::previous_grapheme_boundary(&self.text, self.caret)
            }
            (TextDirection::Forward, false) => {
                seeddesk_ui::text_layout::next_grapheme_boundary(&self.text, self.caret)
            }
            (TextDirection::Backward, true) => {
                let before = &self.text[..self.caret];
                let trimmed = before.trim_end_matches(is_separator);
                let start = trimmed.trim_end_matches(|c: char| !is_separator(c));
                start.len()
            }
            (TextDirection::Forward, true) => {
                let after = &self.text[self.caret..];
                let skipped = after.trim_start_matches(is_separator);
                let rest = skipped.trim_start_matches(|c: char| !is_separator(c));
                self.text.len() - rest.len()
            }
        }
    }

    /// Handles one key via `seeddesk_ui::text_field_command`, returning `Outcome::Ignored` for
    /// unbound keys so the host window can handle them.
    pub fn key(&mut self, key: TextFieldKey, modifiers: TextFieldModifiers) -> Outcome {
        let Some(command) = text_field_command(key, modifiers) else {
            return Outcome::Ignored;
        };
        match command {
            TextFieldCommand::Edit(edit) => {
                self.edit(edit);
                Outcome::Edited
            }
            // Returns `Outcome::Ignored` when field undo/redo history is empty so the host window's
            // own undo/redo handles the key.
            TextFieldCommand::Undo if self.undo() => Outcome::Edited,
            TextFieldCommand::Redo if self.redo() => Outcome::Edited,
            TextFieldCommand::Undo | TextFieldCommand::Redo => Outcome::Ignored,
            TextFieldCommand::Copy | TextFieldCommand::Cut if self.sensitive => Outcome::Edited,
            other => Outcome::Command(other),
        }
    }

    pub fn take_selection(&mut self) -> String {
        if self.sensitive {
            return String::new();
        }
        let taken = self.selected().to_owned();
        if !taken.is_empty() {
            self.edit(TextFieldEdit::Delete {
                direction: TextDirection::Backward,
                word: false,
            });
        }
        taken
    }

    /// Password policy survives revealing the characters.
    pub const fn is_sensitive(&self) -> bool {
        self.sensitive
    }

    pub fn copy_selection(&self) -> Option<String> {
        (!self.sensitive && self.has_selection()).then(|| self.selected().to_owned())
    }

    pub fn with_limit(mut self, limit: usize) -> Self {
        self.max_characters = Some(limit);
        let text = self.text.clone();
        self.set(text);
        self
    }

    pub fn accessibility_secret(&self) -> bool {
        self.sensitive || self.purpose == seeddesk_ui::composition::Purpose::Password
    }

    pub fn accessibility_id(&self) -> String {
        format!("seeddesk-field-{}", self.identity)
    }

    pub fn accessibility_state(
        &self,
        activation: Option<&FieldActivation>,
    ) -> Option<seeddesk_ui::accessibility::TextState> {
        use seeddesk_ui::accessibility::{CharacterSelection, TextState};
        if self.accessibility_secret() {
            *self.accessibility.borrow_mut() = None;
            return None;
        }
        let mut slot = self.accessibility.borrow_mut();
        if let Some(activation) = activation.filter(|a| a.active.load(Ordering::Acquire)) {
            let needs = slot.as_ref().is_none_or(|journal| {
                let journal = journal.lock().unwrap();
                journal.characters.is_none()
                    || !journal.active.ptr_eq(&Arc::downgrade(&activation.active))
            });
            if needs {
                let journal = Arc::new(Mutex::new(FieldJournal {
                    active: Arc::downgrade(&activation.active),
                    characters: Some(self.text.chars().count()),
                    pending: Vec::new(),
                    overflow: false,
                }));
                activation
                    .journals
                    .lock()
                    .unwrap()
                    .retain(|weak| weak.strong_count() > 0);
                activation
                    .journals
                    .lock()
                    .unwrap()
                    .push(Arc::downgrade(&journal));
                *slot = Some(journal);
            }
        }
        let journal = slot.as_ref()?.lock().unwrap();
        if !journal
            .active
            .upgrade()
            .is_some_and(|active| active.load(Ordering::Acquire))
        {
            return None;
        }
        let anchor = i32::try_from(self.text[..self.anchor].chars().count()).ok()?;
        let cursor = i32::try_from(self.text[..self.caret].chars().count()).ok()?;
        Some(TextState {
            revision: self.content_revision,
            characters: i32::try_from(journal.characters?).ok()?,
            caret: Some(cursor),
            selection: Some(CharacterSelection { anchor, cursor }),
            editable: true,
        })
    }

    pub fn accessibility_updates(&self) -> Vec<seeddesk_ui::accessibility::TextUpdate> {
        let slot = self.accessibility.borrow();
        let Some(journal) = slot.as_ref() else {
            return Vec::new();
        };
        let mut journal = journal.lock().unwrap();
        journal.overflow = false;
        std::mem::take(&mut journal.pending)
    }

    fn accessibility_diff(&self, next: &str) {
        {
            let slot = self.accessibility.borrow();
            let Some(journal) = slot.as_ref() else { return };
            let mut journal = journal.lock().unwrap();
            if !journal
                .active
                .upgrade()
                .is_some_and(|a| a.load(Ordering::Acquire))
            {
                journal.pending.clear();
                journal.characters = None;
                return;
            }
        }
        let prefix = self
            .text
            .chars()
            .zip(next.chars())
            .take_while(|(a, b)| a == b)
            .map(|(c, _)| c.len_utf8())
            .sum::<usize>();
        let suffix = self.text[prefix..]
            .chars()
            .rev()
            .zip(next[prefix..].chars().rev())
            .take_while(|(a, b)| a == b)
            .map(|(c, _)| c.len_utf8())
            .sum::<usize>();
        self.accessibility_replace(
            prefix,
            self.text.len() - suffix,
            &next[prefix..next.len() - suffix],
        );
    }

    fn accessibility_replace(&self, start: usize, end: usize, inserted: &str) {
        use seeddesk_ui::accessibility::{TextChange, TextUpdate};
        let slot = self.accessibility.borrow();
        let Some(journal) = slot.as_ref() else { return };
        let mut journal = journal.lock().unwrap();
        if self.accessibility_secret()
            || !journal
                .active
                .upgrade()
                .is_some_and(|a| a.load(Ordering::Acquire))
        {
            journal.pending.clear();
            journal.characters = None;
            return;
        }
        let deleted = self.text[start..end].chars().count();
        let added = inserted.chars().count();
        journal.characters = journal
            .characters
            .and_then(|count| count.checked_sub(deleted)?.checked_add(added));
        let Ok(offset) = i32::try_from(self.text[..start].chars().count()) else {
            journal.pending.clear();
            journal.overflow = true;
            return;
        };
        if journal.overflow {
            return;
        }
        if journal.pending.len() >= 32 {
            journal.pending.clear();
            journal.overflow = true;
            return;
        }
        let revision = self.content_revision.wrapping_add(1);
        if journal
            .pending
            .last()
            .is_none_or(|update| update.revision != revision)
        {
            journal.pending.push(TextUpdate {
                control_id: self.accessibility_id(),
                before_revision: self.content_revision,
                revision,
                changes: Vec::new(),
            });
        }
        let changes = &mut journal.pending.last_mut().unwrap().changes;
        if start != end {
            changes.push(TextChange::Delete {
                offset,
                text: self.text[start..end].to_owned(),
            });
        }
        if !inserted.is_empty() {
            changes.push(TextChange::Insert {
                offset,
                text: inserted.to_owned(),
            });
        }
    }

    /// Identifies the exact field state a pending paste was requested for.
    pub const fn token(&self) -> (u64, u64) {
        (self.identity, self.revision)
    }

    /// Identifies text for derived layouts, independently of caret movement.
    pub const fn content_token(&self) -> (u64, u64) {
        (self.identity, self.content_revision)
    }

    /// Bumps only on committed text edits (never caret/selection movement, focus, blinking,
    /// scrolling, or uncommitted preedit); callers compare for equality only to detect edits.
    pub const fn content_revision(&self) -> u64 {
        self.content_revision
    }

    pub fn touch(&mut self) {
        self.cancel_composition();
        self.affinity = seeddesk_ui::text_layout::Affinity::Leading;
        self.revision = self.revision.wrapping_add(1);
        // The caret blinks from now on the toolkit's clock, which an app
        // the footage recorder started reads from the recorder.
        self.caret_reset = Some(seeddesk_ui::clock::behaviour());
    }

    /// Timestamp when the caret blink cycle last restarted (`caret_visible` is true here); `None`
    /// before the first edit or caret placement, when the caret stays steadily visible.
    pub const fn caret_shown_at(&self) -> Option<Instant> {
        self.caret_reset
    }

    pub fn caret_visible(&self, now: Instant) -> bool {
        self.window_focused
            && (self.dragging()
                || self.caret_reset.is_none_or(|at| {
                    (now.saturating_duration_since(at).as_millis() / BLINK_INTERVAL.as_millis())
                        .is_multiple_of(2)
                }))
    }

    pub fn set_window_focused(&mut self, focused: bool) {
        if !focused {
            self.cancel_composition();
        }
        self.window_focused = focused;
    }

    pub fn next_blink(&self, now: Instant) -> Duration {
        let elapsed = self
            .caret_reset
            .map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        BLINK_INTERVAL
            - Duration::from_millis((elapsed.as_millis() % BLINK_INTERVAL.as_millis()) as u64)
    }

    pub fn pointer_press(&mut self, index: usize, extend: bool, now: Instant) {
        let index = self.boundary(index);
        let count = self
            .last_click
            .filter(|(at, previous, _)| {
                now.saturating_duration_since(*at) <= Duration::from_millis(400)
                    && *previous == index
            })
            .map_or(1, |(_, _, count)| count % 3 + 1);
        self.last_click = Some((now, index, count));
        self.gesture_losses = mouse_losses();
        self.place_caret(index, extend);
        self.gesture = Some(if extend || count == 1 {
            Gesture::Characters
        } else if count == 2 {
            let (start, end) = self.word_at(index);
            self.anchor = start;
            self.caret = end;
            Gesture::Word { start, end }
        } else {
            self.select_all();
            Gesture::All
        });
    }

    pub fn pointer_drag(&mut self, index: usize) -> bool {
        if !self.dragging() {
            // A gesture the lost mouse ended leaves its selection as it was.
            self.gesture = None;
            return false;
        }
        let Some(gesture) = self.gesture else {
            return false;
        };
        let before = (self.caret, self.anchor);
        match gesture {
            Gesture::Characters => self.place_caret(index, true),
            Gesture::Word { start, end } => {
                // Every text change ends the gesture; still never trust a
                // saved offset beyond the text it is about to select.
                let (start, end) = (self.boundary(start), self.boundary(end));
                let (left, right) = self.word_at(self.boundary(index));
                if index < start {
                    self.anchor = end;
                    self.caret = left;
                } else {
                    self.anchor = start;
                    self.caret = right;
                }
                self.touch();
            }
            Gesture::All => {}
        }
        before != (self.caret, self.anchor)
    }

    pub fn pointer_release(&mut self) {
        self.gesture = None;
        if let Some(state) = &self.text_box {
            state.release();
        }
    }
    pub fn dragging(&self) -> bool {
        self.gesture.is_some() && self.gesture_losses == mouse_losses()
    }

    fn word_at(&self, index: usize) -> (usize, usize) {
        let index = if index == self.text.len() {
            self.text[..index]
                .char_indices()
                .next_back()
                .map_or(0, |(i, _)| i)
        } else {
            index
        };
        let separator = self.text[index..].chars().next().is_none_or(is_separator);
        let left = self.text[..index]
            .trim_end_matches(|c| is_separator(c) == separator)
            .len();
        let rest = self.text[index..].trim_start_matches(|c| is_separator(c) == separator);
        (left, self.text.len() - rest.len())
    }

    fn snapshot(&self) -> Snapshot {
        debug_assert!(!self.sensitive);
        #[cfg(test)]
        self.snapshot_copies.set(self.snapshot_copies.get() + 1);
        Snapshot {
            text: self.text.clone(),
            affinity: self.affinity,
            caret: self.caret,
            anchor: self.anchor,
        }
    }
    fn remember(&mut self) {
        if !self.sensitive {
            self.remember_snapshot(self.snapshot());
        }
    }
    fn remember_snapshot(&mut self, snapshot: Snapshot) {
        if !self.sensitive {
            self.history.record(snapshot);
        }
    }
    fn restore(&mut self, state: Snapshot) {
        self.accessibility_diff(&state.text);
        self.text = state.text;
        self.content_changed();
        self.caret = state.caret;
        self.anchor = state.anchor;
        self.touch();
        self.affinity = state.affinity;
    }
    pub fn undo(&mut self) -> bool {
        self.cancel_composition();
        if !self.history.can_undo() {
            return false;
        }
        let now = self.snapshot();
        self.history
            .undo_to(now)
            .map(|state| self.restore(state))
            .is_some()
    }
    pub fn redo(&mut self) -> bool {
        self.cancel_composition();
        if !self.history.can_redo() {
            return false;
        }
        let now = self.snapshot();
        self.history
            .redo_to(now)
            .map(|state| self.restore(state))
            .is_some()
    }

    /// Password purpose permanently enables sensitive mode, even if characters are visible or
    /// purpose changes.
    pub fn with_purpose(mut self, purpose: seeddesk_ui::composition::Purpose) -> Self {
        self.purpose = purpose;
        if purpose == seeddesk_ui::composition::Purpose::Password {
            self.sensitive = true;
            self.cancel_composition();
            self.retire_sensitive_copies();
            *self.inline.get_mut() = None;
            self.text_box = None;
        }
        self
    }

    /// Opaque identity of this field lifetime for current-owner observation.
    #[must_use]
    pub const fn focus_identity(&self) -> u64 {
        self.identity
    }

    pub fn composition_context(
        &self,
        rectangle: seeddesk_ui::composition::CursorRectangle,
    ) -> Option<seeddesk_ui::composition::Context> {
        if self.sensitive || self.purpose == seeddesk_ui::composition::Purpose::Password {
            return None;
        }
        use seeddesk_ui::composition::{Context, Target, Window};
        Some(Context {
            target: Target {
                identity: self.identity,
                revision: self.revision,
            },
            purpose: self.purpose,
            sensitive: false,
            cursor_rectangle: rectangle,
            surrounding: Window::new(&self.text, self.caret, self.anchor)
                .ok()
                .map(|w| w.surrounding),
        })
    }

    /// Preedit never changes committed bytes, the selection, history or copies.
    pub fn preedit(&self) -> Option<&seeddesk_ui::composition::Preedit> {
        self.composition
            .as_ref()
            .filter(|c| c.live.active())
            .map(|c| &c.preedit)
    }
    pub fn cancel_composition(&mut self) -> bool {
        let from = self.display_token();
        let Some(mut composition) = self.composition.take() else {
            return false;
        };
        let visible = composition.live.active();
        composition.live.cancel();
        self.display_revision = self.display_revision.wrapping_add(1);
        if visible {
            if let Some(state) = &self.text_box {
                let (start, end) = self.selection();
                state.display_changed(
                    from,
                    self.display_token(),
                    start..start + composition.preedit.text.len(),
                    end - start,
                );
            }
        }
        if self.sensitive {
            composition.wipe();
        }
        visible
    }
    pub(crate) fn composition_cancellation(&self) -> Option<CompositionCancellation> {
        self.composition.as_ref().map(|c| c.live.clone())
    }
    /// Validate everything before recording one undo snapshot or changing text.
    pub fn apply_composition(
        &mut self,
        context: &seeddesk_ui::composition::Context,
        transaction: &seeddesk_ui::composition::Transaction,
    ) -> Result<bool, seeddesk_ui::composition::Invalid> {
        use seeddesk_ui::composition::{self, Invalid, Target};
        if context.target
            != (Target {
                identity: self.identity,
                revision: self.revision,
            })
            || self.sensitive
        {
            return Err(Invalid::Stale);
        }
        let applied =
            composition::apply(&self.text, self.caret, self.anchor, context, transaction)?;
        if applied.replacements.iter().any(|edit| {
            edit.text
                .chars()
                .any(|c| c.is_control() && !(self.line_breaks && c == '\n'))
        }) {
            return Err(Invalid::Text);
        }
        if let Some(limit) = self.max_characters {
            let count =
                applied
                    .replacements
                    .iter()
                    .fold(self.text.chars().count(), |count, edit| {
                        count - self.text[edit.range.clone()].chars().count()
                            + edit.text.chars().count()
                    });
            if count > limit {
                return Err(Invalid::Text);
            }
        }
        let changed = !applied.replacements.is_empty();
        let moved = (self.caret, self.anchor) != (applied.cursor, applied.anchor);
        let old_preedit = self.preedit().cloned();
        let from = self.display_token();
        let (start, end) = self.selection();
        let old_range = start..old_preedit.as_ref().map_or(end, |p| start + p.text.len());
        if !changed && !moved && old_preedit == applied.preedit {
            if old_preedit.is_none() {
                self.cancel_composition();
            }
            return Ok(false);
        }
        let mut previous = self.composition.take();
        if changed || moved {
            if let Some(previous) = previous.take() {
                previous.live.cancel();
            }
        }
        if changed {
            self.remember();
        }
        if changed || moved {
            for edit in &applied.replacements {
                self.accessibility_replace(edit.range.start, edit.range.end, &edit.text);
                self.text.replace_range(edit.range.clone(), &edit.text);
            }
            self.caret = applied.cursor;
            self.anchor = applied.anchor;
            if changed {
                self.content_changed();
            }
            self.touch();
        }
        if let Some(preedit) = applied.preedit {
            let (start, end) = self.selection();
            self.composition = Some(
                if let Some(mut previous) = previous.filter(|c| c.live.active()) {
                    let replaced = start..start + previous.preedit.text.len();
                    let final_len = previous.shown.len() - replaced.len() + preedit.text.len();
                    if final_len > previous.shown.capacity() {
                        previous
                            .shown
                            .reserve_exact(final_len - previous.shown.len());
                    }
                    previous.shown.replace_range(replaced, &preedit.text);
                    previous.preedit = preedit;
                    previous
                } else {
                    let capacity = self.text.len() - (end - start) + preedit.text.len();
                    // Reuse this transient allocation as the candidate changes.
                    // A little slack avoids reallocating on each short IME key.
                    let mut shown = String::with_capacity(capacity.saturating_add(64));
                    shown.push_str(&self.text[..start]);
                    shown.push_str(&preedit.text);
                    shown.push_str(&self.text[end..]);
                    #[cfg(test)]
                    {
                        self.display_source_copies += 1;
                    }
                    Composition {
                        preedit,
                        shown,
                        live: CompositionCancellation(Arc::new(AtomicBool::new(true))),
                    }
                },
            );
        } else if let Some(previous) = previous {
            previous.live.cancel();
        }
        self.display_revision = self.display_revision.wrapping_add(1);
        if !changed && !moved {
            if old_preedit.as_ref().map(|p| p.text.as_str())
                == self.preedit().map(|p| p.text.as_str())
            {
                if let Some(state) = self.inline.borrow_mut().as_mut() {
                    state.selection_changed(from, self.display_token());
                }
            }
            if let Some(state) = &self.text_box {
                let new_len = self.preedit().map_or(end - start, |p| p.text.len());
                if old_preedit.as_ref().map(|p| p.text.as_str())
                    == self.preedit().map(|p| p.text.as_str())
                {
                    state.display_selection_changed(from, self.display_token());
                } else {
                    state.display_changed(from, self.display_token(), old_range, new_len);
                }
            }
        }
        Ok(changed || moved || old_preedit.as_ref() != self.preedit())
    }

    pub(crate) fn layout_text(&self) -> std::borrow::Cow<'_, str> {
        let shown = self
            .composition
            .as_ref()
            .filter(|c| c.live.active())
            .map_or(self.text.as_str(), |c| c.shown.as_str());
        std::borrow::Cow::Borrowed(shown)
    }
    pub(crate) fn layout_caret(&self) -> usize {
        self.preedit().map_or(self.caret, |p| {
            self.selection().0 + p.cursor_begin.max(0) as usize
        })
    }
    pub(crate) fn layout_selection(&self) -> (usize, usize) {
        self.preedit().map_or_else(
            || self.selection(),
            |p| {
                let start = self.selection().0;
                let a = start + p.cursor_begin.max(0) as usize;
                let b = start + p.cursor_end.max(0) as usize;
                (a.min(b), a.max(b))
            },
        )
    }
    pub(crate) fn layout_source_offset(&self, at: usize) -> usize {
        if let Some(preedit) = self.preedit() {
            let (start, end) = self.selection();
            if at <= start {
                at
            } else if at < start + preedit.text.len() {
                start
            } else {
                at - preedit.text.len() + (end - start)
            }
        } else {
            at
        }
    }
    pub(crate) fn source_layout_offset(&self, at: usize) -> usize {
        if let Some(preedit) = self.preedit() {
            let (start, end) = self.selection();
            if at <= start {
                at
            } else if at < end {
                start
            } else {
                at - (end - start) + preedit.text.len()
            }
        } else {
            at
        }
    }
    pub(crate) fn display_token(&self) -> (u64, u64) {
        (
            self.identity,
            self.content_revision
                .wrapping_add(self.display_revision)
                .wrapping_mul(2)
                .wrapping_add(u64::from(self.preedit().is_some())),
        )
    }
    pub(crate) fn preedit_range(&self) -> Option<std::ops::Range<usize>> {
        let start = self.selection().0;
        self.preedit().map(|p| start..start + p.text.len())
    }
    /// Convert a byte offset in the painted bullets back to the secret text.
    pub fn source_offset(&self, display_offset: usize) -> usize {
        if self.secret {
            return seeddesk_ui::text_layout::grapheme_boundaries(&self.text)
                .get(display_offset / crate::text::BULLET.len_utf8())
                .copied()
                .unwrap_or(self.text.len());
        }
        let mut shown = 0;
        for (at, c) in self.layout_text().char_indices() {
            if display_offset < shown + self.display_character(c).len_utf8() {
                return self.layout_source_offset(at);
            }
            shown += self.display_character(c).len_utf8();
        }
        self.text.len()
    }
    /// Convert a byte offset in the text to the painted bullets or markers:
    /// the inverse of [`Field::source_offset`]. An offset inside a character
    /// counts that whole character.
    pub fn display_offset(&self, source_offset: usize) -> usize {
        if self.secret {
            return seeddesk_ui::text_layout::grapheme_boundaries(&self.text)
                .into_iter()
                .take_while(|at| *at < source_offset.min(self.text.len()))
                .count()
                * crate::text::BULLET.len_utf8();
        }
        self.layout_text()
            .char_indices()
            .take_while(|(at, _)| *at < self.source_layout_offset(source_offset))
            .map(|(_, c)| self.display_character(c).len_utf8())
            .sum()
    }
    fn display_character(&self, c: char) -> char {
        if self.secret {
            crate::text::BULLET
        } else if c == '\n' {
            '↵'
        } else {
            c
        }
    }
    pub fn display(&self) -> String {
        if self.secret {
            return crate::text::masked(&self.text);
        }
        self.layout_text()
            .chars()
            .map(|c| self.display_character(c))
            .collect()
    }
    pub fn display_selection(&self) -> (usize, usize, usize) {
        if let Some(preedit) = self.preedit() {
            let start = self.selection().0;
            let offset = |byte: i32| -> usize {
                let text = self.layout_text();
                text[..start + byte.max(0) as usize]
                    .chars()
                    .map(|c| self.display_character(c).len_utf8())
                    .sum()
            };
            let a = offset(preedit.cursor_begin);
            let b = offset(preedit.cursor_end);
            return (a.min(b), a.max(b), a);
        }
        let offset = |at| self.display_offset(at);
        let (start, end) = self.selection();
        (offset(start), offset(end), offset(self.caret))
    }
    /// Keep line breaks in an inline title field, painting them as visible ↵
    /// characters. Copy and paste retain the original line breaks.
    pub fn with_line_breaks(mut self) -> Self {
        self.line_breaks = true;
        self
    }
    pub const fn accepts_line_breaks(&self) -> bool {
        self.line_breaks
    }

    /// Enable multiline wrapping; call before setting initial text so existing line breaks are not
    /// stripped.
    pub fn with_multiline(mut self) -> Self {
        if self.is_sensitive() {
            return self;
        }
        self.line_breaks = true;
        self.with_wrapping()
    }

    /// Wrap and scroll long text while retaining this field's line-break
    /// policy. A task name can occupy several visual lines and still leave
    /// Enter to its host's existing commit action.
    pub fn with_wrapping(mut self) -> Self {
        if !self.is_sensitive() {
            self.text_box = Some(Box::default());
        }
        self
    }

    pub const fn is_multiline(&self) -> bool {
        self.text_box.is_some()
    }
}

/// What separates one word from the next. A path is edited in this field, so
/// a slash is a boundary as much as a space is: control-backspace in a path
/// should take one directory off, not the whole line.
fn is_separator(character: char) -> bool {
    character.is_whitespace() || matches!(character, '/' | '.' | '-' | '_' | ',')
}

/// The most an ordinary search field holds. Long past anything a person
/// narrows a list with, and a stop for a key that repeats into a window nobody
/// is looking at.
pub const SEARCH_LIMIT: usize = 96;

/// Single-line search field wrapping `Field` with focus tracking, `SEARCH_LIMIT` cap, and `bool`
/// dirty-state returns so callers know when to redraw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchField {
    field: Field,
    focused: bool,
}

impl Default for SearchField {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchField {
    pub fn new() -> Self {
        Self {
            field: Field::default().with_limit(SEARCH_LIMIT),
            focused: false,
        }
    }

    pub const fn field(&self) -> &Field {
        &self.field
    }

    pub fn field_mut(&mut self) -> &mut Field {
        &mut self.field
    }

    pub fn text(&self) -> &str {
        self.field.text()
    }

    pub const fn caret(&self) -> usize {
        self.field.caret()
    }

    pub fn is_empty(&self) -> bool {
        self.field.is_empty()
    }

    pub const fn focused(&self) -> bool {
        self.focused
    }

    pub fn set_focused(&mut self, focused: bool) -> bool {
        let changed = self.focused != focused;
        self.focused = focused;
        changed
    }

    pub fn insert(&mut self, typed: &str) -> bool {
        self.field.insert(typed)
    }

    pub fn key(&mut self, key: TextFieldKey, modifiers: TextFieldModifiers) -> bool {
        let before = self.field.clone();
        matches!(self.field.key(key, modifiers), Outcome::Edited) && before != self.field
    }

    pub fn clear(&mut self) -> bool {
        self.field.edit(TextFieldEdit::Clear)
    }

    pub fn place_caret(&mut self, index: usize) -> bool {
        let before = self.field.caret();
        self.field.place_caret(index, false);
        before != self.field.caret()
    }
}

#[cfg(test)]
#[path = "field_take_text_tests.rs"]
mod take_text_tests;

#[cfg(test)]
mod tests {
    use super::{Field, Outcome, SearchField, SEARCH_LIMIT};
    use crate::test_harness::{
        MOD_ALT as ALT, MOD_CTRL as CTRL, MOD_PLAIN as PLAIN, MOD_SHIFT as SHIFT,
    };
    use seeddesk_ui::composition::{CursorRectangle, Transaction, Update};
    use seeddesk_ui::{TextDirection, TextFieldCommand, TextFieldEdit as E, TextFieldKey as K};
    use std::time::{Duration, Instant};

    fn hold_clicks(f: &mut Field, idx: usize, clicks: u32, now: Instant) {
        for c in 0..clicks {
            if c > 0 {
                f.pointer_release();
            }
            f.pointer_press(idx, false, now + Duration::from_millis(100 * u64::from(c)));
        }
        assert!(f.dragging());
    }
    fn assert_sel_ok(f: &Field, case: &str) {
        let (s, e) = f.selection();
        assert!(
            e <= f.text().len() && f.text().is_char_boundary(s) && f.text().is_char_boundary(e),
            "{case}"
        );
        assert_eq!(
            (f.selected(), f.copy_selection().is_some()),
            (&f.text()[s..e], f.has_selection()),
            "{case}"
        );
    }
    fn commit(f: &mut Field, text: &str) {
        let ctx = f.composition_context(CursorRectangle::default()).unwrap();
        let tx = Transaction {
            target: ctx.target,
            serial: 1,
            update: Update {
                commit: Some(text.into()),
                ..Update::default()
            },
        };
        assert_eq!(f.apply_composition(&ctx, &tx), Ok(true));
    }

    #[test]
    fn field_editing_navigation_selection_clipboard_and_undo() {
        let f = Field::new("/home/seeddesk");
        assert_eq!((f.text(), f.selection()), ("/home/seeddesk", (14, 14)));
        assert!(!f.has_selection() && !f.is_secret() && Field::default().is_empty());

        let mut f = Field::new("something");
        assert!(f.edit(E::Clear) && (f.text(), f.caret()) == ("", 0) && !f.edit(E::Clear));

        let mut f = Field::new("bilder");
        f.place_caret(0, false);
        assert!(f.insert("Meine ") && (f.text(), f.selection()) == ("Meine bilder", (6, 6)));
        assert!(f.insert("ü") && f.text() == "Meine übilder");

        let mut f = Field::new("old name");
        f.select_all();
        assert_eq!(f.selected(), "old name");
        f.insert("new");
        assert!(f.text() == "new" && !f.has_selection());

        let mut f = Field::new("");
        assert!(!f.insert("\n") && !f.insert("\u{1b}") && f.insert("a\nb") && f.text() == "ab");

        let mut f = Field::new("abc");
        f.key(K::Backspace, PLAIN);
        assert_eq!(f.text(), "ab");
        f.place_caret(0, false);
        f.key(K::Delete, PLAIN);
        assert_eq!(f.text(), "b");
        assert!(!f.edit(E::Delete {
            direction: TextDirection::Backward,
            word: false
        }));

        let mut f = Field::new("Müll");
        f.place_caret(3, false);
        f.key(K::Backspace, PLAIN);
        assert_eq!(f.text(), "Mll");

        let mut f = Field::new("/home/seeddesk/Bilder");
        for exp in ["/home/seeddesk/", "/home/", "/"] {
            f.key(K::Backspace, CTRL);
            assert_eq!(f.text(), exp);
        }

        let mut f = Field::new("keep this away");
        f.place_caret(4, false);
        f.place_caret(9, true);
        assert_eq!(f.selected(), " this");
        f.key(K::Delete, PLAIN);
        assert_eq!((f.text(), f.selection()), ("keep away", (4, 4)));

        let mut f = Field::new("äöü");
        f.place_caret(3, false);
        assert_eq!(f.selection(), (2, 2));
        f.place_caret(99, false);
        assert_eq!(f.selection(), (6, 6));

        let mut f = Field::new("one two three");
        f.place_caret(0, false);
        for (key, pos) in [(K::Right, 3), (K::Right, 7), (K::Left, 4)] {
            f.key(key, CTRL);
            assert_eq!(f.selection().0, pos);
        }

        let mut f = Field::new("passphrase");
        f.place_caret(0, false);
        f.key(K::Right, SHIFT);
        f.key(K::Right, SHIFT);
        assert_eq!((f.selection(), f.selected()), ((0, 2), "pa"));
        f.key(K::Right, PLAIN);
        assert!(!f.has_selection() && f.selection().0 == 2);

        let mut f = Field::new("a path");
        f.key(K::Home, PLAIN);
        assert_eq!(f.selection(), (0, 0));
        f.key(K::End, SHIFT);
        assert_eq!(f.selection(), (0, 6));

        let mut f = Field::new("some text");
        f.select_all();
        assert_eq!(
            f.key(K::Copy, CTRL),
            Outcome::Command(TextFieldCommand::Copy)
        );
        assert_eq!(f.text(), "some text");
        assert_eq!(
            f.key(K::Paste, CTRL),
            Outcome::Command(TextFieldCommand::Paste)
        );
        assert_eq!(f.key(K::SelectAll, CTRL), Outcome::Edited);
        assert_eq!(f.take_selection(), "some text");
        assert!(f.is_empty());

        let mut f = Field::new("text");
        assert_eq!(
            (f.key(K::SelectAll, PLAIN), f.key(K::Left, ALT)),
            (Outcome::Ignored, Outcome::Ignored)
        );
        assert_eq!(f.text(), "text");

        let mut f = Field::new("");
        assert_eq!(
            (f.key(K::Undo, CTRL), f.key(K::Redo, CTRL)),
            (Outcome::Ignored, Outcome::Ignored)
        );
        f.insert("a");
        assert!(f.key(K::Undo, CTRL) == Outcome::Edited && f.text().is_empty());
        assert!(f.key(K::Redo, CTRL) == Outcome::Edited && f.text() == "a");
        f.set("b");
        assert!(f.key(K::Undo, CTRL) == Outcome::Ignored && f.text() == "b");

        let mut f = Field::default().with_line_breaks();
        f.insert("é\n界");
        assert_eq!((f.display().as_ref(), f.source_offset(5)), ("é↵界", 3));
        f.select_all();
        assert_eq!(f.copy_selection().as_deref(), Some("é\n界"));
        assert!(f.undo() && f.text().is_empty() && f.redo() && f.text() == "é\n界");
    }

    #[test]
    fn secret_bullets_mapping_debug_and_inventory() {
        let mut f = Field::new("ordinary text");
        assert!(format!("{f:?}").contains("ordinary text"));
        f.set_secret(true);
        f.set("credential-before-edit");
        f.select_all();
        f.insert("credential-after-edit");
        for revealed in [false, true] {
            f.set_secret(!revealed);
            for copy in [&f, &f.clone()] {
                let d = format!("{copy:#?}");
                assert!(
                    !d.contains("credential")
                        && !d.contains("ordinary text")
                        && d.contains("withheld")
                );
            }
        }

        let mut f = Field::new("é文");
        f.place_caret(2, true);
        let v = serde_json::to_value(f.inventory_value().unwrap()).unwrap();
        assert_eq!(
            (
                &v["text"],
                &v["selection"]["anchor"],
                &v["selection"]["cursor"]
            ),
            (
                &serde_json::json!("é文"),
                &serde_json::json!(5),
                &serde_json::json!(2)
            )
        );
        f.set_secret(true);
        assert!(f.inventory_value().is_none());
        f.set_secret(false);
        assert!(f.inventory_value().is_none());
        let long =
            serde_json::to_value(Field::new("x".repeat(4097)).inventory_value().unwrap()).unwrap();
        assert!(long["complete"] == false && long["text"] == "" && long["selection"].is_null());

        let mut f = Field::secret();
        f.insert("gehe1m");
        assert_eq!(
            (f.text(), f.display().as_ref(), f.is_secret()),
            ("gehe1m", "••••••", true)
        );
        f.place_caret(2, false);
        assert_eq!(f.display_selection(), (6, 6, 6));
        assert!(f.display().is_char_boundary(6));

        let mut f = Field::secret();
        f.insert("mäßig");
        let shown = f.display();
        assert_eq!(shown.chars().count(), 5);
        for (at, _) in f.text().char_indices().chain([(f.text().len(), ' ')]) {
            let p = f.display_offset(at);
            assert!(
                shown.is_char_boundary(p) && f.source_offset(p) == at,
                "{at}"
            );
        }
        assert_eq!(
            (f.display_offset(2), f.display_offset(usize::MAX)),
            (6, shown.len())
        );
        f.select_all();
        let (s, e, _) = f.display_selection();
        assert_eq!((s, e), (0, shown.len()));
        f.set_secret(false);
        assert_eq!(f.display_offset(3), 3);

        let mut f = Field::secret();
        f.insert("hunter2");
        f.place_caret(3, false);
        assert_eq!(f.display(), "\u{2022}".repeat(7));
        let hidden = f.display_selection();
        f.set_secret(false);
        assert!(
            !f.is_secret()
                && f.display() == "hunter2"
                && f.display_selection() == (3, 3, 3)
                && f.display_selection() != hidden
        );
        f.set_secret(true);
        assert!(f.is_secret() && f.display_selection() == hidden && f.text() == "hunter2");
    }

    #[test]
    fn large_content_multiclick_blink_and_gesture_invalidation() {
        let value = "é".repeat(70_000);
        for multiline in [false, true] {
            let mut f = if multiline {
                Field::default().with_multiline()
            } else {
                Field::default()
            };
            f.set(&value);
            assert_eq!(f.text(), value);
            f.select_all();
            let rep = if multiline {
                format!("{value}\n界")
            } else {
                format!("{value}界")
            };
            assert!(f.insert(&rep) && (f.text(), f.caret()) == (rep.as_str(), rep.len()));
            assert!(f.undo() && f.text() == value);
            f.set("");
            assert!(f.insert(&value) && f.text() == value);
        }
        let mut lim = Field::new(&value).with_limit(3);
        assert!(lim.text() == "ééé" && !lim.insert("界"));
        lim.select_all();
        lim.insert("界界界界");
        assert_eq!(lim.text(), "界界界");

        let mut f = Field::new("one é界 three");
        let now = Instant::now();
        f.caret_reset = Some(now);
        assert!(
            f.caret_visible(now)
                && !f.caret_visible(now + super::BLINK_INTERVAL)
                && f.caret_visible(now + super::BLINK_INTERVAL * 2)
        );
        f.set_window_focused(false);
        assert!(!f.caret_visible(now));
        f.set_window_focused(true);
        f.pointer_press(4, false, now);
        f.pointer_release();
        f.pointer_press(4, false, now + Duration::from_millis(100));
        assert_eq!(f.selected(), "é界");
        f.pointer_drag(f.text().len());
        assert_eq!(f.selected(), "é界 three");
        f.pointer_release();
        f.pointer_press(4, false, now + Duration::from_millis(200));
        assert_eq!(f.selected(), f.text());

        let mut f = Field::new("one two");
        hold_clicks(&mut f, 5, 2, now);
        assert_eq!(f.selected(), "two");
        assert_eq!(f.key(K::Backspace, PLAIN), Outcome::Edited);
        assert!(
            f.text() == "one "
                && !f.dragging()
                && !f.pointer_drag(1)
                && !f.pointer_drag(f.text().len())
        );
        assert_eq!((f.selection(), f.copy_selection()), ((4, 4), None));
        assert_sel_ok(&f, "after drag");
        assert!(f.insert("2") && f.text() == "one 2");
        f.pointer_release();
        hold_clicks(&mut f, 1, 2, now + Duration::from_secs(1));
        assert!(f.selected() == "one" && f.pointer_drag(f.text().len()) && f.selected() == "one 2");

        let mut stale = Field::new("one ");
        stale.gesture = Some(super::Gesture::Word { start: 4, end: 7 });
        stale.gesture_losses = super::mouse_losses();
        assert!(stale.pointer_drag(1) && stale.selection() == (0, 4));
        assert_sel_ok(&stale, "stale word");

        struct MutCase(&'static str, fn(&mut Field), fn(&mut Field));
        const CASES: &[MutCase] = &[
            MutCase("set", |_| {}, |f| f.set("other words")),
            MutCase(
                "take_text",
                |_| {},
                |f| {
                    f.take_text();
                },
            ),
            MutCase("insert", |_| {}, |f| assert!(f.insert("x"))),
            MutCase("edit", |_| {}, |f| assert!(f.edit(E::Clear))),
            MutCase(
                "undo",
                |f| assert!(f.insert(" three")),
                |f| assert!(f.undo()),
            ),
            MutCase(
                "redo",
                |f| {
                    assert!(f.insert(" three") && f.undo());
                },
                |f| assert!(f.redo()),
            ),
            MutCase("composition", |_| {}, |f| commit(f, "x")),
        ];
        for &MutCase(name, prepare, change) in CASES {
            for clicks in [2, 3] {
                let case = format!("{name}/{clicks}");
                let mut f = Field::new("one two");
                prepare(&mut f);
                hold_clicks(&mut f, 1, clicks, now);
                let rev = f.content_revision();
                change(&mut f);
                assert_ne!(f.content_revision(), rev, "{case}");
                assert!(
                    !f.dragging() && !f.pointer_drag(0) && !f.pointer_drag(usize::MAX),
                    "{case}"
                );
                assert_sel_ok(&f, &case);
                f.pointer_release();
                f.pointer_press(
                    1,
                    false,
                    now + Duration::from_millis(100 * u64::from(clicks)),
                );
                assert!(!f.has_selection(), "{case}");
                assert_sel_ok(&f, &case);
            }
        }
    }

    #[test]
    fn search_field_wrapper_focus_limit_and_editing() {
        let mut f = SearchField::new();
        assert_eq!(
            (f.text(), f.caret(), f.is_empty(), f.focused()),
            ("", 0, true, false)
        );
        assert!(!f.insert("\u{3}") && !f.insert("") && f.insert("ö"));
        assert_eq!((f.text(), f.caret()), ("ö", 2));
        f.place_caret(0);
        assert!(f.insert("x") && (f.text(), f.caret()) == ("xö", 1));

        let mut capped = SearchField::new();
        for _ in 0..SEARCH_LIMIT {
            assert!(capped.insert("a"));
        }
        assert!(!capped.insert("a") && capped.text().chars().count() == SEARCH_LIMIT);

        let mut f = SearchField::new();
        assert!(f.insert("kworker/0:1"));
        for (mods, exp) in [(PLAIN, "kworker/0:"), (CTRL, "kworker/"), (CTRL, "")] {
            assert!(f.key(K::Backspace, mods) && f.text() == exp);
        }
        assert!(!f.key(K::Backspace, PLAIN));

        assert!(f.insert("one two"));
        f.place_caret(0);
        for (mods, exp) in [(PLAIN, "ne two"), (CTRL, " two"), (CTRL, "")] {
            assert!(f.key(K::Delete, mods) && f.text() == exp);
        }
        assert!(!f.key(K::Delete, PLAIN));

        assert!(f.insert("ab cd"));
        for (key, mods, ok, pos) in [
            (K::Left, PLAIN, true, 4),
            (K::Home, PLAIN, true, 0),
            (K::Left, PLAIN, false, 0),
            (K::Right, CTRL, true, 2),
            (K::End, PLAIN, true, 5),
            (K::Right, PLAIN, false, 5),
        ] {
            assert_eq!((f.key(key, mods), f.caret()), (ok, pos), "{key:?}");
        }

        let mut u = SearchField::new();
        assert!(u.insert("äöü"));
        for (req, exp) in [(1, 0), (5, 4), (999, 6)] {
            u.place_caret(req);
            assert_eq!(u.caret(), exp);
        }
        assert!(u.key(K::Left, PLAIN) && u.caret() == 4);

        let mut f = SearchField::new();
        assert!(
            f.insert("firefox")
                && f.key(K::Clear, CTRL)
                && (f.text(), f.caret()) == ("", 0)
                && !f.clear()
        );
        assert!(f.set_focused(true) && f.focused() && !f.set_focused(true) && f.set_focused(false));
        assert!(f.insert("abc") && f.key(K::SelectAll, CTRL) && f.insert("x") && f.text() == "x");
        assert!(f.key(K::Undo, CTRL) && f.text() == "abc");
    }
}

#[cfg(test)]
mod synchronization_tests {
    use super::{Field, FieldActivation};
    use seeddesk_ui::accessibility::TextChange;
    use seeddesk_ui::composition::{CursorRectangle, Transaction, Update};
    use seeddesk_ui::{TextDirection, TextFieldEdit as E};

    #[test]
    fn synchronization_revision_and_accessibility_journal_replay() {
        let mut f = Field::default().with_multiline().with_limit(5);
        f.set("ab\nc");
        f.place_caret(1, false);
        let (tok, sel) = (f.token(), f.selection());
        assert!(!f.set_if_changed("a\0b\nc") && (f.token(), f.selection()) == (tok, sel));
        assert!(f.set_if_changed("xy\nz") && f.text() == "xy\nz");
        f.set("abcde");
        let tok = f.token();
        assert!(!f.set_if_changed("abcdefghi") && f.token() == tok);

        let mut r = Field::new("abc");
        let s0 = r.content_revision();
        r.place_caret(1, false);
        r.place_caret(3, true);
        r.select_all();
        r.set_window_focused(false);
        r.set_window_focused(true);
        r.touch();
        assert!(!r.set_if_changed("abc") && r.content_revision() == s0);
        assert!(r.insert("x"));
        let s1 = r.content_revision();
        assert!(s1 != s0 && r.undo());
        let s2 = r.content_revision();
        assert_ne!(s2, s1);
        r.set("other");
        let s3 = r.content_revision();
        assert_ne!(s3, s2);
        r.take_text();
        assert_ne!(r.content_revision(), s3);

        fn replay(f: &Field, mirror: &mut String) {
            for u in f.accessibility_updates() {
                for ch in u.changes {
                    let (off, text, ins) = match ch {
                        TextChange::Insert { offset, text } => (offset, text, true),
                        TextChange::Delete { offset, text } => (offset, text, false),
                    };
                    let byte = mirror
                        .char_indices()
                        .map(|(at, _)| at)
                        .chain([mirror.len()])
                        .nth(off as usize)
                        .unwrap();
                    if ins {
                        mirror.insert_str(byte, &text);
                    } else {
                        assert_eq!(&mirror[byte..byte + text.len()], text);
                        mirror.replace_range(byte..byte + text.len(), "");
                    }
                }
            }
            assert_eq!(mirror.as_str(), f.text());
            assert_eq!(
                f.accessibility_state(None).unwrap().characters as usize,
                mirror.chars().count()
            );
        }
        let act = FieldActivation::default();
        act.set(true);
        let mut f = Field::new("é文");
        let mut mirror = f.text().to_owned();
        f.accessibility_state(Some(&act)).unwrap();
        let steps: [fn(&mut Field); 8] = [
            |f| {
                f.insert("🙂");
            },
            |f| assert!(f.undo()),
            |f| assert!(f.redo()),
            |f| {
                f.edit(E::Delete {
                    direction: TextDirection::Backward,
                    word: false,
                });
            },
            |f| f.set("z界"),
            |f| {
                f.edit(E::Clear);
            },
            |f| assert!(f.undo()),
            |f| {
                let ctx = f.composition_context(CursorRectangle::default()).unwrap();
                let tx = Transaction {
                    target: ctx.target,
                    serial: 1,
                    update: Update {
                        commit: Some("é🙂".into()),
                        ..Update::default()
                    },
                };
                f.apply_composition(&ctx, &tx).unwrap();
            },
        ];
        for step in steps {
            step(&mut f);
            replay(&f, &mut mirror);
        }
        f.insert("pending");
        drop(act);
        assert!(f.accessibility_updates().is_empty() && f.accessibility_state(None).is_none());

        let act = FieldActivation::default();
        act.set(true);
        let mut f = Field::new("aé界z");
        let before = f.accessibility_state(Some(&act)).unwrap().revision;
        f.place_caret(1, false);
        f.place_caret(6, true);
        assert!(f.insert("🙂") && f.text() == "a🙂z");
        let updates = f.accessibility_updates();
        assert_eq!(updates.len(), 1);
        assert_eq!(
            (
                updates[0].before_revision,
                updates[0].revision,
                updates[0].changes.len()
            ),
            (before, before + 1, 2)
        );
        let TextChange::Delete { offset, text } = &updates[0].changes[0] else {
            panic!("delete")
        };
        assert_eq!((*offset, text.as_str()), (1, "é界"));
        let TextChange::Insert { offset, text } = &updates[0].changes[1] else {
            panic!("insert")
        };
        assert_eq!((*offset, text.as_str()), (1, "🙂"));
        assert_eq!(f.accessibility_state(None).unwrap().characters, 3);
        assert!(f.undo() && f.text() == "aé界z" && f.selection() == (1, 6));
        assert!(f.redo() && f.text() == "a🙂z");
    }
}

#[cfg(test)]
mod composition_tests;

#[cfg(test)]
mod sensitive_lifecycle_tests {
    use super::*;
    use seeddesk_ui::composition::{CursorRectangle, Preedit, Purpose, Transaction, Update};

    fn show_preedit(f: &mut Field) -> CompositionCancellation {
        let ctx = f.composition_context(CursorRectangle::default()).unwrap();
        let pre = Preedit {
            text: "候補".into(),
            cursor_begin: 0,
            cursor_end: 6,
        };
        let tx = Transaction {
            target: ctx.target,
            serial: 1,
            update: Update {
                preedit: Some(pre),
                ..Update::default()
            },
        };
        f.apply_composition(&ctx, &tx).unwrap();
        f.composition_cancellation().unwrap()
    }

    #[test]
    fn sensitive_edits_normalization_transition_wipe_and_drop() {
        let mut revealed = Field::secret();
        revealed.set_secret(false);
        for mut f in [
            Field::secret(),
            Field::default().with_purpose(Purpose::Password),
            revealed,
        ] {
            f.set("aé\0界");
            assert_eq!(f.text(), "aé界");
            let mut rev = f.content_token().1;
            f.place_caret(1, false);
            f.place_caret(3, true);
            assert!(f.insert("e\u{301}\n"));
            rev += 1;
            assert_eq!(
                (f.text(), f.caret(), f.content_token().1),
                ("ae\u{301}界", 4, rev)
            );
            assert!(f.edit(TextFieldEdit::Delete {
                direction: TextDirection::Backward,
                word: false
            }));
            rev += 1;
            assert_eq!(
                (f.text(), f.selection(), f.content_token().1),
                ("a界", (1, 1), rev)
            );
            assert!(f.edit(TextFieldEdit::End { extend: false }));
            assert!(!f.edit(TextFieldEdit::Delete {
                direction: TextDirection::Forward,
                word: false
            }));
            assert_eq!(f.content_token().1, rev);
            f.select_all();
            assert!(f.insert("a界"));
            rev += 1;
            assert_eq!(f.content_token().1, rev);
            assert!(f.edit(TextFieldEdit::Clear));
            rev += 1;
            assert_eq!((f.selection(), f.content_token().1), ((0, 0), rev));
            assert!(!f.edit(TextFieldEdit::Clear) && f.content_token().1 == rev);

            f = f.with_limit(3);
            f.set("é\0文🙂四");
            assert_eq!(f.text(), "é文🙂");
            let tok = f.content_token();
            assert!(!f.set_if_changed("é\0文🙂discarded") && f.content_token() == tok);
            f.select_all();
            assert!(
                f.copy_selection().is_none()
                    && f.take_selection().is_empty()
                    && !f.undo()
                    && !f.redo()
            );
            assert_eq!(
                (f.history.retained().count(), f.snapshot_copies.get()),
                (0, 0)
            );
            assert!(
                f.inventory_value().is_none()
                    && f.composition_context(CursorRectangle::default()).is_none()
            );
            let cloned = f.clone();
            assert!(
                cloned.text() == f.text()
                    && cloned.is_sensitive()
                    && cloned.history.retained().count() == 0
            );
        }

        let source = "aé🙂\0界\n".repeat(257);
        for line_breaks in [false, true] {
            for limit in [0, 3, 1024, usize::MAX] {
                let (mut ord, mut sens) = (Field::default(), Field::secret());
                if line_breaks {
                    (ord, sens) = (ord.with_line_breaks(), sens.with_line_breaks());
                }
                (ord, sens) = (ord.with_limit(limit), sens.with_limit(limit));
                let fills = sens.normalization_fills.get();
                ord.set(&source);
                sens.set(&source);
                assert_eq!(
                    (sens.text(), sens.selection()),
                    (ord.text(), ord.selection())
                );
                assert_eq!(sens.normalization_fills.get(), fills + 1);
                ord.select_all();
                sens.select_all();
                assert_eq!(sens.insert("é\0🙂"), ord.insert("é\0🙂"));
                ord.place_caret(0, false);
                sens.place_caret(0, false);
                assert_eq!(sens.insert(&source), ord.insert(&source));
                assert_eq!(
                    (sens.text(), sens.selection()),
                    (ord.text(), ord.selection())
                );
                assert_eq!(sens.normalization_fills.get(), fills + 3);
                assert_eq!(
                    (
                        sens.normalization_growths.get(),
                        ord.normalization_fills.get(),
                        sens.snapshot_copies.get(),
                        sens.history.retained().count()
                    ),
                    (0, 0, 0, 0),
                );
            }
        }

        for password_purpose in [false, true] {
            let act = FieldActivation::default();
            act.set(true);
            let mut f = Field::new("alpha").with_multiline();
            f.accessibility_state(Some(&act)).unwrap();
            f.insert("é");
            f.insert("界");
            assert!(f.undo() && f.history.can_undo() && f.history.can_redo());
            let live = show_preedit(&mut f);
            let journal = f.accessibility.borrow().as_ref().unwrap().clone();
            assert!(!journal.lock().unwrap().pending.is_empty());
            let (sel, content, copies) =
                (f.selection(), f.content_token(), f.snapshot_copies.get());
            f = if password_purpose {
                f.with_purpose(Purpose::Password)
            } else {
                f.set_secret(true);
                f
            };
            assert!(
                f.is_sensitive()
                    && f.text() == "alphaé"
                    && (f.selection(), f.content_token()) == (sel, content)
            );
            assert!(
                !live.active()
                    && f.composition.is_none()
                    && (f.history.retained().count(), f.history.bytes()) == (0, 0)
            );
            assert!(
                journal.lock().unwrap().pending.is_empty()
                    && journal.lock().unwrap().characters.is_none()
            );
            assert!(
                f.accessibility_state(Some(&act)).is_none()
                    && f.accessibility_updates().is_empty()
                    && !f.undo()
                    && !f.redo()
            );

            f.set_secret(false);
            f = f.with_purpose(Purpose::Normal);
            assert!(f.is_sensitive() && !f.is_secret() && f.display() == "alphaé");
            f.insert("新");
            f.set("replacement");
            assert_eq!(
                (f.snapshot_copies.get(), f.history.retained().count()),
                (copies, 0)
            );
        }

        let mut f = Field::new("owned-é");
        show_preedit(&mut f);
        let mut comp = f.composition.take().unwrap();
        let caps = (comp.shown.capacity(), comp.preedit.text.capacity());
        assert!(!comp.shown.is_empty() && !comp.preedit.text.is_empty());
        comp.wipe();
        assert!(
            comp.shown.is_empty()
                && comp.preedit.text.is_empty()
                && (comp.shown.capacity(), comp.preedit.text.capacity()) == caps
        );

        let act = FieldActivation::default();
        act.set(true);
        let mut f = Field::new("owned");
        f.accessibility_state(Some(&act)).unwrap();
        f.insert("é");
        let live = show_preedit(&mut f);
        let journal = f.accessibility.borrow().as_ref().unwrap().clone();
        f.sensitive = true;
        drop(f);
        assert!(
            !live.active()
                && journal.lock().unwrap().pending.is_empty()
                && journal.lock().unwrap().characters.is_none()
        );
    }
}

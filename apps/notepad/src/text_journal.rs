//! Bounded owner edit receipts. Overflow requests a fresh bridge baseline.
use seeddesk_app_window::accessibility::{CharacterSelection, TextChange, TextState, TextUpdate};
use std::cell::Cell;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
static NEXT_TEXT: AtomicU64 = AtomicU64::new(1);
const RECORDS: usize = 256;
const BYTES: usize = 64 * 1024;

#[derive(Clone, Copy)]
struct Position {
    byte: usize,
    scalar: usize,
}
impl Position {
    const START: Self = Self { byte: 0, scalar: 0 };
}

/// Four checkpoints, regardless of document size: start, end and two recent
/// positions. Caret refreshes reuse them; navigation scans only the nearest span.
#[derive(Clone, Copy)]
struct ScalarOffsets {
    end: Position,
    recent: [Option<Position>; 2],
}
impl ScalarOffsets {
    fn remember(&mut self, position: Position) {
        if position.byte == 0
            || position.byte == self.end.byte
            || self.recent[0].is_some_and(|recent| recent.byte == position.byte)
        {
            return;
        }
        self.recent = [Some(position), self.recent[0]];
    }

    fn splice(&mut self, range: &Range<usize>, inserted: Position, removed: usize) {
        self.end.byte = self.end.byte - range.len() + inserted.byte;
        self.end.scalar = self.end.scalar - removed + inserted.scalar;
        for recent in &mut self.recent {
            let Some(position) = recent else { continue };
            if position.byte <= range.start {
                continue;
            }
            if position.byte >= range.end {
                position.byte = position.byte - range.len() + inserted.byte;
                position.scalar = position.scalar - removed + inserted.scalar;
            } else {
                // The replaced text no longer supplies this checkpoint.
                *recent = None;
            }
        }
    }
}

pub(super) struct Journal {
    revision: u64,
    characters: usize,
    enabled: bool,
    before: u64,
    changes: Vec<TextChange>,
    bytes: usize,
    overflow: bool,
    offsets: Cell<ScalarOffsets>,
    #[cfg(test)]
    scanned_scalars: Cell<usize>,
}
impl Journal {
    pub(super) fn new(text: &str) -> Self {
        let revision = NEXT_TEXT.fetch_add(1, Ordering::Relaxed);
        let characters = text.chars().count();
        Self {
            revision,
            characters,
            enabled: false,
            before: revision,
            changes: Vec::new(),
            bytes: 0,
            overflow: false,
            offsets: Cell::new(ScalarOffsets {
                end: Position {
                    byte: text.len(),
                    scalar: characters,
                },
                recent: [None; 2],
            }),
            #[cfg(test)]
            scanned_scalars: Cell::new(characters),
        }
    }
    fn count_scalars(&self, text: &str) -> usize {
        let count = text.chars().count();
        #[cfg(test)]
        self.scanned_scalars.set(self.scanned_scalars.get() + count);
        count
    }
    fn scalar_offset(&self, text: &str, byte: usize) -> usize {
        let mut offsets = self.offsets.get();
        let mut nearest = Position::START;
        for position in [Some(offsets.end), offsets.recent[0], offsets.recent[1]]
            .into_iter()
            .flatten()
        {
            if position.byte.abs_diff(byte) < nearest.byte.abs_diff(byte) {
                nearest = position;
            }
        }
        let scalar = if nearest.byte <= byte {
            nearest.scalar + self.count_scalars(&text[nearest.byte..byte])
        } else {
            nearest.scalar - self.count_scalars(&text[byte..nearest.byte])
        };
        offsets.remember(Position { byte, scalar });
        self.offsets.set(offsets);
        scalar
    }
    fn clear(&mut self) {
        self.before = self.revision;
        self.changes.clear();
        self.bytes = 0;
        self.overflow = false;
    }
    pub(super) fn enable(&mut self, enabled: bool) {
        if self.enabled != enabled {
            self.enabled = enabled;
            self.clear();
        }
    }
    pub(super) fn splice(&mut self, text: &str, range: Range<usize>, inserted: &str) {
        let removed = &text[range.clone()];
        let removed_scalars = self.count_scalars(removed);
        let inserted_scalars = self.count_scalars(inserted);
        let records = usize::from(!removed.is_empty()) + usize::from(!inserted.is_empty());
        let bytes = removed.len().saturating_add(inserted.len());
        let retain = self.enabled
            && !self.overflow
            && self.changes.len().saturating_add(records) <= RECORDS
            && self.bytes.saturating_add(bytes) <= BYTES;
        // Resolve against the old text and checkpoints before shifting them.
        let offset = retain.then(|| self.scalar_offset(text, range.start));
        self.characters = self.characters - removed_scalars + inserted_scalars;
        let mut offsets = self.offsets.get();
        offsets.splice(
            &range,
            Position {
                byte: inserted.len(),
                scalar: inserted_scalars,
            },
            removed_scalars,
        );
        self.offsets.set(offsets);
        self.revision = NEXT_TEXT.fetch_add(1, Ordering::Relaxed);
        if !self.enabled || self.overflow {
            return;
        }
        let Some(offset) = offset.and_then(|offset| i32::try_from(offset).ok()) else {
            self.changes.clear();
            self.bytes = 0;
            self.overflow = true;
            return;
        };
        if !removed.is_empty() {
            self.changes.push(TextChange::Delete {
                offset,
                text: removed.to_owned(),
            });
        }
        if !inserted.is_empty() {
            self.changes.push(TextChange::Insert {
                offset,
                text: inserted.to_owned(),
            });
        }
        self.bytes += bytes;
    }
    pub(super) fn state(
        &self,
        text: &str,
        caret: usize,
        anchor: usize,
        editable: bool,
    ) -> Option<TextState> {
        let characters = i32::try_from(self.characters).ok()?;
        let cursor = i32::try_from(self.scalar_offset(text, caret)).ok()?;
        Some(TextState {
            revision: self.revision,
            characters,
            caret: Some(cursor),
            selection: (caret != anchor)
                .then(|| {
                    Some(CharacterSelection {
                        anchor: i32::try_from(self.scalar_offset(text, anchor)).ok()?,
                        cursor,
                    })
                })
                .flatten(),
            editable,
        })
    }
    pub(super) fn take(&mut self, id: String) -> Option<TextUpdate> {
        let result = (self.enabled
            && !self.overflow
            && self.before != self.revision
            && !self.changes.is_empty())
        .then(|| TextUpdate {
            control_id: id,
            before_revision: self.before,
            revision: self.revision,
            changes: std::mem::take(&mut self.changes),
        });
        self.clear();
        result
    }
    pub(super) fn revision(&self) -> u64 {
        self.revision
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Document, LineEnding};
    use super::*;

    #[test]
    fn end_typing_counts_only_changed_scalars_and_metadata_refresh_scans_nothing() {
        for enabled in [false, true] {
            let mut text = "a日🙂e\u{301}".repeat(4096);
            let mut journal = Journal::new(&text);
            journal.enable(enabled);
            let initial = journal.characters;
            assert_eq!(journal.scanned_scalars.replace(0), initial);
            for appended in 0..64 {
                let end = text.len();
                journal.splice(&text, end..end, "🦀");
                text.push('🦀');
                let state = journal.state(&text, text.len(), 0, true).unwrap();
                assert_eq!(state.characters as usize, initial + appended + 1);
                assert_eq!(state.caret, Some(state.characters));
                let selection = state.selection.unwrap();
                assert_eq!(selection.anchor, 0);
                assert_eq!(selection.cursor, state.characters);
                let update = journal.take("document".into());
                if enabled {
                    assert_eq!(
                        update.unwrap().changes,
                        vec![TextChange::Insert {
                            offset: (initial + appended) as i32,
                            text: "🦀".into(),
                        }]
                    );
                } else {
                    assert!(update.is_none());
                    assert!(journal.changes.is_empty());
                    assert_eq!(journal.bytes, 0);
                }
            }
            assert_eq!(journal.scanned_scalars.replace(0), 64);
            for _ in 0..64 {
                assert!(journal.state(&text, text.len(), 0, false).is_some());
            }
            assert_eq!(journal.scanned_scalars.get(), 0);
        }
    }

    #[test]
    fn unicode_navigation_scans_the_nearest_span_in_both_directions() {
        let text = "a日本e\u{301}🙂z".repeat(16);
        let journal = Journal::new(&text);
        let boundaries: Vec<_> = text
            .char_indices()
            .map(|(byte, _)| byte)
            .chain(std::iter::once(text.len()))
            .collect();
        let end = boundaries.len() - 1;
        journal.scanned_scalars.set(0);
        assert_eq!(journal.scalar_offset(&text, boundaries[end - 2]), end - 2);
        assert_eq!(journal.scanned_scalars.replace(0), 2);
        assert_eq!(journal.scalar_offset(&text, boundaries[end - 3]), end - 3);
        assert_eq!(journal.scanned_scalars.replace(0), 1);
        for _ in 0..64 {
            let state = journal
                .state(&text, boundaries[end - 3], boundaries[end - 2], true)
                .unwrap();
            assert_eq!(state.caret, Some((end - 3) as i32));
            let selection = state.selection.unwrap();
            assert_eq!(selection.anchor, (end - 2) as i32);
            assert_eq!(selection.cursor, (end - 3) as i32);
        }
        assert_eq!(journal.scanned_scalars.replace(0), 0);
        // A first distant jump may scan, then its neighbours reuse that work.
        assert_eq!(journal.scalar_offset(&text, boundaries[3]), 3);
        assert_eq!(journal.scanned_scalars.replace(0), 3);
        assert_eq!(journal.scalar_offset(&text, boundaries[4]), 4);
        assert_eq!(journal.scanned_scalars.get(), 1);
    }

    fn assert_exact_offsets(journal: &Journal, text: &str) {
        for position in journal.offsets.get().recent.into_iter().flatten() {
            assert!(text.is_char_boundary(position.byte));
            assert_eq!(position.scalar, text[..position.byte].chars().count());
        }
        assert_eq!(journal.offsets.get().end.byte, text.len());
        assert_eq!(journal.offsets.get().end.scalar, text.chars().count());
        let boundaries: Vec<_> = text
            .char_indices()
            .map(|(byte, _)| byte)
            .chain(std::iter::once(text.len()))
            .collect();
        for (caret_scalar, &caret) in boundaries.iter().enumerate() {
            for (anchor_scalar, &anchor) in boundaries.iter().enumerate() {
                let state = journal.state(text, caret, anchor, true).unwrap();
                assert_eq!(state.characters as usize, boundaries.len() - 1);
                assert_eq!(state.caret, Some(caret_scalar as i32));
                if caret == anchor {
                    assert!(state.selection.is_none());
                } else {
                    let selection = state.selection.unwrap();
                    assert_eq!(selection.anchor, anchor_scalar as i32);
                    assert_eq!(selection.cursor, caret_scalar as i32);
                }
            }
        }
    }

    #[test]
    fn splices_shift_surviving_checkpoints_and_invalidate_removed_unicode() {
        let mut text = String::from("a日本e\u{301}🙂z");
        let mut journal = Journal::new(&text);
        journal.enable(true);
        assert!(journal
            .state(&text, "a日".len(), "a日本e".len(), true)
            .is_some());
        journal.scanned_scalars.set(0);
        let range = 1.."a日本e".len();
        journal.splice(&text, range.clone(), "é🙂");
        text.replace_range(range, "é🙂");
        // Three removed, two inserted and one scalar to locate the edit start.
        assert_eq!(journal.scanned_scalars.replace(0), 6);
        let state = journal.state(&text, "aé🙂".len(), 0, true).unwrap();
        assert_eq!(state.caret, Some(3));
        assert_eq!(journal.scanned_scalars.replace(0), 0);
        assert_eq!(
            journal.take("document".into()).unwrap().changes,
            vec![
                TextChange::Delete {
                    offset: 1,
                    text: "日本e".into(),
                },
                TextChange::Insert {
                    offset: 1,
                    text: "é🙂".into(),
                },
            ]
        );
        assert_exact_offsets(&journal, &text);

        // Cover insertion before a cached position, deletion across it, and a
        // whole-buffer replacement, including while no delta copies are kept.
        for (range, inserted, enabled) in [
            (0..0, "日本", false),
            ("日本a".len().."日本aé🙂".len(), "", true),
        ] {
            journal.enable(enabled);
            journal.splice(&text, range.clone(), inserted);
            text.replace_range(range, inserted);
            assert_exact_offsets(&journal, &text);
        }
        let end = text.len();
        journal.splice(&text, 0..end, "");
        text.clear();
        assert_exact_offsets(&journal, &text);
        journal.splice(&text, 0..0, "🙂e\u{301}");
        text.push_str("🙂e\u{301}");
        assert_exact_offsets(&journal, &text);

        for enabled in [false, true] {
            let mut text = String::from("a日本🙂z");
            let mut journal = Journal::new(&text);
            journal.enable(enabled);
            assert!(journal
                .state(&text, "a日".len(), "a日本".len(), true)
                .is_some());
            journal.scanned_scalars.set(0);
            let range = 1.."a日本🙂".len();
            journal.splice(&text, range.clone(), "");
            text.replace_range(range, "");
            assert_eq!(journal.scanned_scalars.get(), 3 + usize::from(enabled));
            assert!(journal
                .offsets
                .get()
                .recent
                .into_iter()
                .flatten()
                .all(|position| position.byte == 1));
            assert_exact_offsets(&journal, &text);
        }
    }

    #[test]
    fn record_overflow_keeps_end_offsets_current_for_the_next_baseline() {
        let mut text = String::from("日本");
        let mut journal = Journal::new(&text);
        journal.enable(true);
        let before = journal.revision();
        journal.scanned_scalars.set(0);
        for _ in 0..RECORDS + 2 {
            let end = text.len();
            journal.splice(&text, end..end, "é");
            text.push('é');
            let state = journal.state(&text, text.len(), text.len(), true).unwrap();
            assert_eq!(state.caret, Some(state.characters));
        }
        assert_eq!(journal.scanned_scalars.get(), RECORDS + 2);
        assert_ne!(journal.revision(), before);
        assert!(journal.overflow);
        assert!(journal.changes.is_empty());
        assert!(journal.take("document".into()).is_none());
        let baseline = journal.revision();
        let end = text.len();
        journal.splice(&text, end..end, "🦀");
        text.push('🦀');
        let update = journal.take("document".into()).unwrap();
        assert_eq!(update.before_revision, baseline);
        assert_eq!(
            update.changes,
            vec![TextChange::Insert {
                offset: (RECORDS + 4) as i32,
                text: "🦀".into(),
            }]
        );
        let state = journal.state(&text, text.len(), 0, true).unwrap();
        assert_eq!(state.characters as usize, RECORDS + 5);
        assert_eq!(state.caret, Some(state.characters));
    }

    #[test]
    fn unicode_splices_undo_redo_and_reload_keep_exact_scalar_receipts() {
        let mut doc = Document::new("a日本e\u{301}", LineEnding::Lf);
        assert_eq!(doc.text_state(true).unwrap().characters, 5);
        doc.enable_text_access(true);
        let before = doc.text_revision();
        doc.select_range(1.."a日本".len());
        doc.insert_grouped("é");
        let update = doc.take_text_update().unwrap();
        assert_eq!(update.before_revision, before);
        assert_eq!(
            update.changes,
            vec![
                TextChange::Delete {
                    offset: 1,
                    text: "日本".into()
                },
                TextChange::Insert {
                    offset: 1,
                    text: "é".into()
                }
            ]
        );
        assert_eq!(doc.text_state(true).unwrap().characters, 4);
        assert!(doc.undo());
        assert_eq!(doc.text_state(true).unwrap().characters, 5);
        assert!(doc.take_text_update().is_some());
        assert!(doc.redo());
        assert_eq!(doc.text_state(true).unwrap().characters, 4);
        assert!(doc.take_text_update().is_some());
        doc.replace_all("x\r\ny", LineEnding::CrLf);
        assert_eq!(doc.text_state(true).unwrap().characters, 3);
        assert!(doc.take_text_update().is_some());
    }
    #[test]
    fn overflow_omits_deltas_once_and_disable_retains_no_text() {
        let mut doc = Document::new("kept", LineEnding::Lf);
        doc.enable_text_access(true);
        let before = doc.text_revision();
        doc.insert_grouped(&"x".repeat(BYTES + 1));
        assert_ne!(before, doc.text_revision());
        assert!(doc.take_text_update().is_none());
        let baseline = doc.text_revision();
        doc.insert_grouped("z");
        assert_eq!(doc.take_text_update().unwrap().before_revision, baseline);
        doc.enable_text_access(false);
        doc.insert_grouped("private");
        assert!(doc.take_text_update().is_none());
        assert!(doc.text_access.changes.is_empty());
        doc.enable_text_access(true);
        assert!(doc.take_text_update().is_none());
        assert_eq!(
            doc.text_state(true).unwrap().characters,
            doc.text().chars().count() as i32
        );
    }
}

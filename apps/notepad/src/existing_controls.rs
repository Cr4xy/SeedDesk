//! Adapters for existing Notepad controls; storage work stays in its workers.
use super::*;

impl App {
    /// Show only the prepared, exact note. Other panels keep their own input.
    pub(super) fn present_local_note_deletion_confirmation(&mut self) {
        if self.modal.is_some()
            || self.spelling_panel_open()
            || self.choosing()
            || self.print.active()
        {
            return;
        }
        let Some(record) = self.local_note_deletion_confirmation() else {
            return;
        };
        let Some(ticket) = self.local_note_deletion_confirmation_ticket() else {
            return;
        };
        let title = record.title();
        let question = Question::new(
            crate::messages::format("Delete “{name}”?", &[("name", &title)]),
            crate::messages::text("This permanently deletes this saved Notepad file and its retained draft. Other notes and recent-file suggestions stay."),
            vec![
                question::Choice::new(Unsaved::Cancel, crate::messages::text("Cancel"), seeddesk_app_widgets::controls::Look::Plain),
                question::Choice::new(Unsaved::Discard, crate::messages::text("Delete"), seeddesk_app_widgets::controls::Look::Danger),
            ],
            0,
        ).initially_focused(0);
        let target = record.id.clone();
        self.open_confirm_modal(target, question, Some(ticket), true);
    }

    /// An old panel never answers (or cancels) a newer prepared deletion.
    pub(super) fn answer_confirmation(
        &mut self,
        answer: Unsaved,
        target: &str,
        deleting_local_note: Option<u64>,
    ) {
        let Some(ticket) = deleting_local_note else {
            self.answer(answer, target);
            return;
        };
        if self.local_note_deletion_confirmation_ticket() != Some(ticket)
            || !self
                .local_note_deletion_confirmation()
                .is_some_and(|record| record.id == target)
        {
            return;
        }
        match answer {
            Unsaved::Discard => {
                self.confirm_local_note_deletion();
            }
            Unsaved::Cancel | Unsaved::Save => {
                self.cancel_local_note_deletion();
            }
        }
        self.redraw = true;
    }

    pub fn local_note_deletion_words(&self) -> Option<String> {
        if self.local_note_deletion_is_deleting() {
            Some(crate::messages::text("Deleting the saved Notepad file…").into())
        } else if self.local_note_deletion_pending() {
            Some(
                crate::messages::text(
                    "Preparing note deletion… Cancel note deletion stops this inspection.",
                )
                .into(),
            )
        } else {
            None
        }
    }

    pub(super) fn press_reference(
        &mut self,
        layout: &Layout,
        x: f64,
        y: f64,
        time: u32,
        extend: bool,
    ) {
        self.drag = None;
        let Some(offset) = view::reference_offset_at(self, layout, x, y) else {
            return;
        };
        let repeats = self.record_editor_click(time, offset, extend);
        let Some(reference) = self
            .active_tab()
            .and_then(|tab| tab.comparison.as_ref())
            .map(|view| &view.left)
        else {
            return;
        };
        let anchor = if extend {
            reference.selection_anchor()
        } else {
            offset
        };
        match repeats {
            1 => {
                self.select_reference_to(anchor, offset);
                self.drag = Some(Drag::ReferenceSelect {
                    anchor,
                    whole_words: false,
                });
            }
            2 => {
                let word = reference.word_at(offset);
                self.select_reference(word);
                self.drag = Some(Drag::ReferenceSelect {
                    anchor: offset,
                    whole_words: true,
                });
            }
            _ => {
                let line = reference.position_of(offset).line;
                let range = reference.line_start(line)
                    ..(reference.line_end(line) + 1).min(reference.text().len());
                self.select_reference(range);
            }
        }
    }

    /// Keep the original anchor when dragging or Shift-clicking backwards.
    fn select_reference_to(&mut self, anchor: usize, offset: usize) {
        if self.select_reference(anchor.min(offset)..anchor.max(offset)) && offset < anchor {
            if let Some(reference) = self
                .active_tab_mut()
                .and_then(|tab| tab.comparison.as_mut())
            {
                reference.left.select_range(anchor..offset);
            }
        }
    }

    pub(super) fn drag_reference_to(&mut self, anchor: usize, offset: usize, whole_words: bool) {
        if whole_words {
            let Some(reference) = self
                .active_tab()
                .and_then(|tab| tab.comparison.as_ref())
                .map(|view| &view.left)
            else {
                return;
            };
            let (start, end) = word_span_endpoints(
                reference.word_at(offset),
                reference.word_at(anchor),
                offset < anchor,
            );
            self.select_reference_to(start, end);
        } else {
            self.select_reference_to(anchor, offset);
        }
    }

    pub(super) fn reference_caret_row(&self) -> Option<(usize, &Comparison)> {
        let reference = self.active_tab()?.comparison.as_ref()?;
        let line = reference.left.position_of(reference.left.caret()).line;
        let row = reference
            .rows()
            .iter()
            .position(|row| row.left == Some(line))?;
        Some((row, reference))
    }

    pub fn ensure_reference_visible(&mut self) {
        let Some((row, reference)) = self.reference_caret_row() else {
            return;
        };
        let column = reference.left.caret_column();
        let rows = self.rows_extent();
        let columns = self.caret_columns();
        self.scroll_row.reveal(row, 1, rows);
        self.scroll_column.reveal(column, 1, columns);
    }

    pub fn reveal_reference_shaped(&mut self, layout: &Layout) {
        let Some(panes) = layout.comparison else {
            return;
        };
        let Some((index, reference)) = self.reference_caret_row() else {
            return;
        };
        let caret = reference.left.caret();
        let Some(row) = view::reference_row(self, layout, index) else {
            return;
        };
        let affinity = crate::editor::editor_affinity(self, caret);
        let across = row.caret_x(caret, affinity) - row.x;
        let cell = layout.advance.max(1);
        let column = across.max(0) as usize / cell as usize;
        let extent = Extent::new(
            self.columns_extent().content,
            (panes.left_text.width / cell).max(1) as usize,
        );
        let rows = self.rows_extent();
        self.scroll_row.reveal(index, 1, rows);
        self.scroll_column.reveal(column, 1, extent);
    }
}

#[cfg(test)]
#[path = "existing_controls_tests.rs"]
mod tests;

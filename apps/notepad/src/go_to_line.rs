//! **Go to line**: the small panel that asks for a line, or a line and a column, and takes the
//! caret there. Lines and columns are counted as the caret readout counts them.

use super::{App, ScrollView};
use crate::dialog::{Ask, Modal, NamePrompt};

impl App {
    pub(super) fn go_to_line_panel(&mut self) {
        let Some(target) = self.active_tab().map(|tab| tab.record.id.clone()) else {
            return;
        };
        let (title, detail) = self.go_to_line_words(&target);
        self.name_opening = self.name_opening.wrapping_add(1);
        self.modal = Some(Modal::Name(Box::new(NamePrompt {
            title,
            detail,
            complaint: None,
            complaint_notice: None,
            field: crate::field::TextField::new(String::new()),
            target,
            close_after: false,
            ask: Ask::Line,
        })));
        self.drag = None;
        self.redraw = true;
    }

    pub(super) fn go_to_line_words(&self, target: &str) -> (String, String) {
        let lines = self
            .tabs
            .iter()
            .find(|tab| tab.record.id == target)
            .map_or(1, |tab| tab.searched().line_count());
        (
            crate::messages::text("Go to line").to_owned(),
            crate::messages::format(
                "Type a line from 1 to {count}, or a line and a column such as 12:5.",
                &[("count", &lines.to_string())],
            ),
        )
    }

    /// Go where the panel says, or keep it open saying what it cannot read.
    pub(super) fn accept_line(&mut self) {
        let Some(Modal::Name(prompt)) = &mut self.modal else {
            return;
        };
        self.redraw = true;
        let Some((line, column)) = line_and_column(prompt.field.text()) else {
            let notice = crate::messages::notice(
                "Type a line number of 1 or more, or a line and a column such as 12:5.",
                &[],
            );
            prompt.complaint = Some(notice.render());
            prompt.complaint_notice = Some(notice);
            return;
        };
        let target = prompt.target.clone();
        self.modal = None;
        let Some(index) = self.tab_index(&target) else {
            self.report_trouble(crate::messages::notice("This tab has closed.", &[]));
            return;
        };
        if index != self.active {
            self.select_tab(index);
        }
        self.go_to(line, column);
    }

    /// Put the caret of the side that has the keyboard on a line and a column, both counted from
    /// one, or on the nearest place there is, and bring it into view with lines around it.
    fn go_to(&mut self, line: usize, column: usize) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let document = tab.searched();
        let line = line.min(document.line_count()) - 1;
        let offset = document.offset_at_column(line, column - 1);
        if tab.rendering() {
            // The page is scrolled to the line the next time it is measured, and the caret
            // stands there once the characters are shown again.
            tab.document.place_caret(offset, false);
            tab.page_line = Some(line);
            return;
        }
        if tab.reference_focus() {
            self.select_reference(offset..offset);
        } else {
            tab.document.place_caret(offset, false);
            self.cancel_composition();
            self.find.give_keys(false);
            self.forget_caret_geometry();
        }
        self.fit_rows(self.viewport_columns);
        let row = if self.reference_has_focus() {
            self.reference_caret_row().map_or(0, |(row, _)| row)
        } else {
            self.active_tab().map_or(0, |tab| tab.row_of(offset))
        };
        self.show_row_below_top(row, 3);
        self.ensure_caret_visible();
    }

    /// Scroll to a row that is out of sight, leaving one `share`th of the window above it.
    pub(super) fn show_row_below_top(&mut self, row: usize, share: usize) {
        let (top, rows) = (self.scroll_row.offset(), self.viewport_rows);
        if !(top..top + rows).contains(&row) {
            self.scroll_row = ScrollView::at(row.saturating_sub(rows / share));
            self.clamp_scroll();
        }
    }
}

/// `LINE` or `LINE:COLUMN`, each a whole number from one. A number too long to count is as far as
/// there is.
fn line_and_column(text: &str) -> Option<(usize, usize)> {
    let number = |text: &str| {
        let text = text.trim();
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        Some(text.parse().unwrap_or(usize::MAX)).filter(|number| *number > 0)
    };
    match text.split_once(':') {
        Some((line, column)) => Some((number(line)?, number(column)?)),
        None => Some((number(text)?, 1)),
    }
}

#[cfg(test)]
mod tests {
    use super::line_and_column;

    #[test]
    fn a_place_is_a_line_or_a_line_and_a_column_from_one() {
        for (text, place) in [
            ("12", Some((12, 1))),
            (" 12 : 5 ", Some((12, 5))),
            ("007", Some((7, 1))),
            ("99999999999999999999999", Some((usize::MAX, 1))),
            ("0", None),
            ("3:0", None),
            ("", None),
            ("12:", None),
            (":5", None),
            ("-1", None),
            ("+1", None),
            ("1:2:3", None),
            ("two", None),
        ] {
            assert_eq!(line_and_column(text), place, "{text:?}");
        }
    }
}

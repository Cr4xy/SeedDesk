//! The editor's line and several-caret commands, where the window may edit.

use super::{App, Command, ContentState, Instant, Tab};
use crate::document::Occurrence;

impl App {
    /// Whether the tab in front shows text these commands can work on.
    pub(super) fn caret_command_enabled(&self) -> bool {
        self.active_tab().is_some_and(|tab| {
            tab.snapshot.is_none()
                && tab.content_state == ContentState::Ready
                && !tab.rendering()
                && !self.reference_has_focus()
                && !self.local_note_deletion_blocks(&tab.record.id)
                && !self
                    .authoring
                    .pending_edits(&tab.record.id, tab.authoring_request)
        })
    }

    pub(super) fn run_caret_command(&mut self, command: Command) {
        if self.authoring_refused() {
            return;
        }
        self.cancel_composition();
        self.forget_caret_geometry();
        let Some(Tab { document, .. }) = self.tabs.get_mut(self.active) else {
            return;
        };
        let mut notice = None;
        let edited = match command {
            Command::DuplicateLines => {
                document.duplicate_lines();
                true
            }
            Command::DeleteLines => document.delete_lines(),
            Command::MoveLinesUp => document.move_lines(false),
            Command::MoveLinesDown => document.move_lines(true),
            Command::AddCaretAbove | Command::AddCaretBelow => {
                document.add_caret_vertically(command == Command::AddCaretBelow);
                false
            }
            Command::SelectNextOccurrence => {
                notice = match document.select_next_occurrence() {
                    Occurrence::Word | Occurrence::Added => None,
                    Occurrence::NoMore => Some("Every occurrence is selected already."),
                    Occurrence::Nothing => Some("There is no word at the caret to select."),
                };
                false
            }
            _ => return,
        };
        if edited {
            self.tabs[self.active].touched(Instant::now());
        }
        if let Some(notice) = notice {
            self.report(crate::messages::notice(notice, &[]));
        }
        self.after_edit();
    }

    /// Say why a line command that has a key cannot run here.
    pub(super) fn explain_line_command(&mut self, command: Command) {
        if !self.authoring_refused()
            && command == Command::ToggleLineComment
            && self
                .active_tab()
                .is_some_and(|tab| tab.syntax().line_comment().is_none())
        {
            self.report(crate::messages::notice(
                "Notepad knows no line comments for this kind of file.",
                &[],
            ));
        }
    }
}

//! Window-side text commands run via `crate::tools` and report to the status line.
//! Because Find selects its match, Replace only scopes to the selection for explicit **Replace in
//! selection…**, and selection edits never reach past it.

use super::search::Act;
use super::{App, Command, ContentState};
use crate::document::KeptRange;
use crate::tools::Action;

/// What Indent puts before a line: what the Tab key types.
const INDENT: &str = "\t";
/// How many spaces Unindent takes away as one level, where a line starts
/// with spaces rather than a tab.
const TAB_WIDTH: usize = 4;
/// How much text Indent, Unindent and Toggle line comment change at once, in bytes of the lines they touch. Anything
/// larger is worked out on the worker, so that a keystroke never holds up drawing.
const INDENT_NOW_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Replace,
    Indent,
    Unindent,
    Comment,
    Sort,
    CountFile,
    CountSelection,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub id: String,
    pub tool: Tool,
    pub selection: bool,
}

impl App {
    pub(super) fn chosen_text(&self) -> Option<std::ops::Range<usize>> {
        self.active_tab()?
            .document
            .selection()
            .filter(|selection| !selection.is_empty())
    }

    pub(super) fn text_tool_enabled(&self, command: Command) -> bool {
        let pending = self.authoring_pending();
        if command == Command::CancelTextOperation {
            return pending;
        }
        let Some(tab) = self.active_tab() else {
            return false;
        };
        if pending
            || tab.content_state != ContentState::Ready
            || tab.rendering()
            || self.reference_has_focus()
        {
            return false;
        }
        if self.local_note_deletion_blocks(&tab.record.id) {
            return false;
        }
        match command {
            Command::ReplaceInSelection | Command::SortLines | Command::CountWordsInSelection => {
                self.chosen_text().is_some()
            }
            Command::ToggleLineComment => tab.syntax().line_comment().is_some(),
            _ => true,
        }
    }

    /// A selection Replace could keep to: one the person made, rather than the match Find shows.
    fn replace_candidate(&self) -> Option<std::ops::Range<usize>> {
        self.chosen_text()
            .filter(|chosen| self.find.current().as_ref() != Some(chosen))
    }

    /// Tell the search bar what its Replace row can do with the text in front.
    pub fn settle_replace(&mut self) {
        if !self.find.replace_is_open() {
            return;
        }
        let ready = self.command_enabled(Command::ReplaceInFile);
        let limited = self
            .active_tab()
            .is_some_and(|tab| *tab.document.kept_range() != KeptRange::Whole);
        let available = self.replace_candidate().is_some();
        self.find.set_replace_ready(ready);
        self.find.set_replace_scope(available, limited);
    }

    /// Keep Replace to what is selected, or let it have the whole file again.
    pub(super) fn toggle_replace_scope(&mut self) {
        let candidate = self.replace_candidate();
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if *tab.document.kept_range() != KeptRange::Whole {
            tab.document.keep_range(None);
        } else if candidate.is_some() {
            tab.document.keep_range(candidate);
        } else {
            return;
        }
        self.refresh_find();
        self.settle_replace();
    }

    pub(super) fn replace_one(&mut self) {
        if !self.command_enabled(Command::ReplaceInFile) {
            return;
        }
        self.relook();
        self.ask_find(Act::Replace);
    }

    /// Replace the match that is selected and go on to the next one. A match the person has moved
    /// away from is shown again first, so nothing is replaced unseen.
    pub(super) fn replace_shown_match(&mut self) {
        if !self.command_enabled(Command::ReplaceInFile) || self.authoring_refused() {
            return;
        }
        let Some(current) = self.find.current() else {
            return;
        };
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.document.has_extra_carets() || tab.document.selection().as_ref() != Some(&current) {
            self.find.settle_from(self.find_origin());
            self.show_current_match();
            return;
        }
        let after = current.start + self.find.replacement().len();
        let asked = Asked {
            id: tab.record.id.clone(),
            tool: Tool::Replace,
            selection: *tab.document.kept_range() != KeptRange::Whole,
        };
        let action = Action::ReplaceCurrent {
            scope: 0..tab.document.text().len(),
            current,
            query: self.find.query().to_owned(),
            replacement: self.find.replacement().to_owned(),
            options: self.find.options(),
        };
        self.text_tool_asked = Some(asked);
        self.author_now(&action);
        // On from behind what was put there, which may itself hold what is looked for.
        if let Some(tab) = self.active_tab_mut() {
            tab.document.place_caret(after, false);
        }
        if self.search.waiting() {
            self.ask_find(Act::Reveal);
        } else {
            self.find.settle_from(after);
            self.show_current_match();
        }
        self.ensure_caret_visible();
        self.redraw = true;
    }

    /// Replace everything Find looks for, in the whole file or in the part Replace is kept to.
    pub(super) fn replace_every_match(&mut self) {
        let query = self.find.query().to_owned();
        if query.is_empty() || !self.command_enabled(Command::ReplaceInFile) {
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        let (scope, selection) = match tab.document.kept_range() {
            KeptRange::Whole => (0..tab.document.text().len(), false),
            KeptRange::At(part) => (part.clone(), true),
            KeptRange::Lost => return,
        };
        self.text_tool_asked = Some(Asked {
            id: tab.record.id.clone(),
            tool: Tool::Replace,
            selection,
        });
        let action = Action::ReplaceAll {
            scope,
            query,
            replacement: self.find.replacement().to_owned(),
            options: self.find.options(),
        };
        // A match shown meanwhile would move the selection this works from.
        self.search.forget_acts();
        self.request_authoring(action);
    }

    /// Whether a selection reaches over a line break, which makes **Tab** indent its lines instead
    /// of replacing them.
    pub(super) fn selection_spans_lines(&self) -> bool {
        self.active_tab().is_some_and(|tab| {
            tab.document.selections().into_iter().any(|range| {
                tab.document.position_of(range.start).line
                    != tab.document.position_of(range.end).line
            })
        })
    }

    pub(super) fn run_text_tool(&mut self, tool: Tool) {
        if self.authoring_refused() {
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        let id = tab.record.id.clone();
        // A bare caret stands for the line it is on.
        let selections: Vec<_> = tab
            .document
            .cursors()
            .iter()
            .map(crate::document::Cursor::range)
            .collect();
        let now = matches!(tool, Tool::Indent | Tool::Unindent | Tool::Comment)
            && touched_bytes(&tab.document, &selections) <= INDENT_NOW_BYTES;
        let length = tab.document.text().len();
        let chosen = self.chosen_text();
        let (action, selection) = match tool {
            Tool::Indent => (
                Action::IndentSelections {
                    selections,
                    prefix: INDENT.to_owned(),
                },
                true,
            ),
            Tool::Unindent => (
                Action::UnindentSelections {
                    selections,
                    tab_width: TAB_WIDTH,
                },
                true,
            ),
            Tool::Comment => {
                let Some(token) = tab.syntax().line_comment() else {
                    return;
                };
                (Action::ToggleLineComment { selections, token }, true)
            }
            Tool::Sort => {
                let Some(selection) = chosen else {
                    return;
                };
                (Action::SortUnique { selection }, true)
            }
            Tool::CountSelection => {
                let Some(scope) = chosen else {
                    return;
                };
                (Action::WordCount { scope }, true)
            }
            Tool::CountFile => (Action::WordCount { scope: 0..length }, false),
            Tool::Replace => return,
        };
        self.text_tool_asked = Some(Asked {
            id,
            tool,
            selection,
        });
        if now {
            self.author_now(&action);
        } else {
            self.request_authoring(action);
        }
    }

    pub(super) fn cancel_text_command(&mut self) {
        if self.authoring_pending() {
            self.cancel_authoring();
            self.report(crate::messages::notice("Cancelled the text command", &[]));
        }
    }

    /// Status-line text for the active tab's text command; suppresses results from other tabs or
    /// older document versions.
    pub fn text_tool_words(&self) -> Option<String> {
        let tab = self.active_tab()?;
        if self.authoring_pending() {
            return Some(crate::messages::text("Working on the text…").to_owned());
        }
        let report = self.authoring_report.as_ref().filter(|report| {
            report.id == tab.record.id && report.after == tab.document.version()
        })?;
        let asked = self
            .text_tool_asked
            .as_ref()
            .filter(|asked| asked.id == report.id)?;
        let count = report.words.unwrap_or(report.affected);
        let figure = seeddesk_app_services::regional::integer(count);
        let key = match (asked.tool, asked.selection) {
            (Tool::Replace, true) => "tools.replaced.selection",
            (Tool::Replace, false) => "tools.replaced.file",
            (Tool::Indent, _) => "tools.indented",
            (Tool::Unindent, _) => "tools.unindented",
            // The marks themselves say what happened.
            (Tool::Comment, _) => return None,
            (Tool::Sort, _) => "tools.sorted",
            (Tool::CountSelection, _) => "tools.words.selection",
            (Tool::CountFile, _) => "tools.words.file",
        };
        Some(crate::messages::plural(
            key,
            count as u64,
            &[("count", &figure)],
        ))
    }
}

/// How long the lines the ranges touch are together, each with its line break.
fn touched_bytes(document: &crate::document::Document, ranges: &[std::ops::Range<usize>]) -> usize {
    ranges
        .iter()
        .map(|range| {
            let first = document.position_of(range.start).line;
            let last = document.position_of(range.end).line;
            document.line_end(last) + 1 - document.line_start(first)
        })
        .sum()
}

//! Window-side text commands run via `crate::tools` and report to the status line.
//! Because Find selects its match, Replace only scopes to the selection for explicit **Replace in
//! selection…**, and selection edits never reach past it.

use super::{App, Command, ContentState};
use crate::dialog::{Modal, NamePrompt, ReplaceAsk};
use crate::tools::Action;

/// What Indent puts before a line: what the Tab key types.
const INDENT: &str = "\t";
/// How many spaces Unindent takes away as one level, where a line starts
/// with spaces rather than a tab.
const TAB_WIDTH: usize = 4;
/// How much of what Find looks for the Replace panel's title repeats.
const QUERY_SHOWN: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Replace,
    Indent,
    Unindent,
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
    fn chosen_text(&self) -> Option<std::ops::Range<usize>> {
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
            _ => true,
        }
    }

    pub(super) fn replace_panel(&mut self, in_selection: bool) {
        let query = self.find.query().to_owned();
        if query.is_empty() {
            self.open_find();
            self.report(crate::messages::notice(
                "Type what to replace into Find, then choose Replace again.",
                &[],
            ));
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        let scope = if in_selection {
            let Some(selection) = self.chosen_text() else {
                return;
            };
            selection
        } else {
            0..tab.document.text().len()
        };
        let options = self.find.options();
        let current = self
            .find
            .current()
            .filter(|current| scope.start <= current.start && current.end <= scope.end);
        let target = tab.record.id.clone();
        let version = tab.document.version();
        let shown: String = if query.chars().count() > QUERY_SHOWN {
            query.chars().take(QUERY_SHOWN).chain(['…']).collect()
        } else {
            query.clone()
        };
        let (title, detail) = if in_selection {
            (
                crate::messages::format(
                    "Replace “{query}” in the selection",
                    &[("query", &shown)],
                ),
                crate::messages::text("Every match inside the selection, found as Find finds it, becomes what you type here, exactly as typed. Nothing outside the selection changes. One Undo takes it all back."),
            )
        } else {
            (
                crate::messages::format("Replace “{query}” in this file", &[("query", &shown)]),
                crate::messages::text("Every match in the whole file, found as Find finds it, becomes what you type here, exactly as typed. One Undo takes it all back."),
            )
        };
        self.name_opening = self.name_opening.wrapping_add(1);
        self.modal = Some(Modal::Name(Box::new(NamePrompt {
            title,
            detail: detail.to_owned(),
            complaint: None,
            complaint_notice: None,
            field: crate::field::TextField::new(String::new()),
            target,
            close_after: false,
            replace: Some(ReplaceAsk {
                query,
                options,
                scope,
                selection: in_selection,
                current,
                version,
            }),
        })));
        self.redraw = true;
    }

    pub(super) fn accept_replace(&mut self, one: bool) {
        let Some(Modal::Name(prompt)) = self.modal.take() else {
            return;
        };
        let Some(ask) = prompt.replace.clone() else {
            self.modal = Some(Modal::Name(prompt));
            return;
        };
        if one && ask.current.is_none() {
            self.modal = Some(Modal::Name(prompt));
            return;
        }
        // The panel stands over the window, but a file can still be reloaded
        // under it: then the place it named is not the place it would change.
        if !self.active_tab().is_some_and(|tab| {
            tab.record.id == prompt.target && tab.document.version() == ask.version
        }) {
            self.report_trouble(crate::messages::notice(
                "The text changed while Replace was open, so nothing was replaced. Choose Replace again.",
                &[],
            ));
            self.redraw = true;
            return;
        }
        let replacement = prompt.field.text().to_owned();
        let action = match ask.current {
            Some(current) if one => Action::ReplaceCurrent {
                scope: ask.scope,
                current,
                query: ask.query,
                replacement,
                options: ask.options,
            },
            _ => Action::ReplaceAll {
                scope: ask.scope,
                query: ask.query,
                replacement,
                options: ask.options,
            },
        };
        self.text_tool_asked = Some(Asked {
            id: prompt.target.clone(),
            tool: Tool::Replace,
            selection: ask.selection,
        });
        self.request_authoring(action);
        self.redraw = true;
    }

    pub(super) fn run_text_tool(&mut self, tool: Tool) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let id = tab.record.id.clone();
        let selections = tab.document.selections();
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
        self.request_authoring(action);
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

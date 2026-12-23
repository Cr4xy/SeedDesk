//! What can be done with one tab of the strip, named by its record and never by its place: the
//! tab's own menu and the commands for the tab in front both come here.

use std::collections::VecDeque;

use super::{App, Backing, Command, Effect};

/// Tabs being closed one after another, each with its own question where it needs one.
#[derive(Default)]
pub(super) struct Closing {
    waiting: VecDeque<String>,
    /// The tab whose question stands over the window.
    asked: Option<String>,
}

impl App {
    /// The tabs of the strip that would close for `command` on the tab `id`.
    fn tabs_closed_by(&self, command: Command, id: &str) -> Vec<String> {
        let Some(at) = self.shown_tabs.iter().position(|tab| tab.id == id) else {
            return Vec::new();
        };
        self.shown_tabs
            .iter()
            .enumerate()
            .filter(|(index, tab)| {
                tab.available
                    && match command {
                        Command::CloseTabsToRight => *index > at,
                        _ => *index != at,
                    }
            })
            .map(|(_, tab)| tab.id.clone())
            .collect()
    }

    pub(super) fn tab_command_enabled(&self, command: Command, id: &str) -> bool {
        let Some(tab) = self.tab_index(id).map(|index| &self.tabs[index]) else {
            return false;
        };
        match command {
            Command::CloseTab => true,
            Command::CloseOtherTabs | Command::CloseTabsToRight => {
                !self.tabs_closed_by(command, id).is_empty()
            }
            Command::CopyPath => matches!(tab.record.backing, Backing::File { .. }),
            Command::Rename | Command::SaveAs => {
                !self.viewer()
                    && tab.snapshot.is_none()
                    && tab.content_state == super::ContentState::Ready
                    && !self.local_note_deletion_blocks(id)
                    && (command == Command::SaveAs || tab.record.backing.is_local())
            }
            _ => false,
        }
    }

    pub(super) fn run_tab_command(&mut self, command: Command, id: &str) {
        if !self.tab_command_enabled(command, id) {
            return;
        }
        let Some(index) = self.tab_index(id) else {
            return;
        };
        match command {
            Command::CloseTab => self.close_tab(index),
            Command::CloseOtherTabs | Command::CloseTabsToRight => {
                self.closing.waiting = self.tabs_closed_by(command, id).into();
                self.closing.asked = None;
                self.close_waiting_tabs();
            }
            Command::CopyPath => {
                if let Some(path) = self.tab_path(index) {
                    self.effects.push(Effect::OfferClipboard(path));
                }
            }
            Command::Rename | Command::SaveAs => {
                if index != self.active {
                    self.select_tab(index);
                }
                self.run_command(command);
            }
            _ => {}
        }
        self.redraw = true;
    }

    /// The whole path of a tab's file.
    pub(super) fn tab_path(&self, index: usize) -> Option<String> {
        match &self.tabs.get(index)?.record.backing {
            Backing::File { path } => Some(
                std::path::absolute(path)
                    .unwrap_or_else(|_| path.clone())
                    .display()
                    .to_string(),
            ),
            Backing::Local { .. } => None,
        }
    }

    /// Leave the rest of the tabs open: the person cancelled the question about one of them.
    pub(super) fn keep_waiting_tabs(&mut self) {
        self.closing = Closing::default();
    }

    /// Close the waiting tabs up to the first that asks something, and go on once it is answered.
    pub(super) fn close_waiting_tabs(&mut self) {
        while !self.closing.waiting.is_empty() || self.closing.asked.is_some() {
            if self.panel_open() {
                return;
            }
            if let Some(asked) = self.closing.asked.take() {
                // Still there and not on its way to being saved: it is to stay, and so are the
                // ones after it.
                if self.tab_index(&asked).is_some_and(|index| {
                    let tab = &self.tabs[index];
                    !self.closing_tabs.contains(&asked)
                        && !self.saves.has_tab(&asked)
                        && tab.transition.is_none()
                        && tab.protecting.is_none()
                        && tab.protect_next.is_none()
                }) {
                    self.keep_waiting_tabs();
                    return;
                }
            }
            let Some(id) = self.closing.waiting.pop_front() else {
                return;
            };
            if let Some(index) = self.tab_index(&id) {
                self.close_tab(index);
                if self.modal.is_some() {
                    self.closing.asked = Some(id);
                }
            }
        }
    }
}

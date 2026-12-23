//! The tabs this window closed last, so that **Reopen closed tab** can bring them back: files on
//! disk and saved Notepad files, with where their caret and their view stood. Kept in memory
//! only, and only by ordinary windows.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use super::{App, Backing, ContentState, LoadPurpose, ScrollView, StoreWait, Tab};

/// How many closed tabs a window remembers.
const REMEMBERED: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
enum What {
    File(PathBuf),
    /// A saved Notepad file, by its record.
    Note(String),
}

impl What {
    fn is_of(&self, tab: &Tab) -> bool {
        match (self, &tab.record.backing) {
            (Self::File(path), Backing::File { path: open }) => path == open,
            (Self::Note(id), _) => *id == tab.record.id,
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
struct Closed {
    what: What,
    caret: usize,
    /// The row and the column at the window's top left corner.
    scroll: (usize, usize),
}

#[derive(Default)]
pub(super) struct ClosedTabs {
    /// The tab closed last is at the back.
    closed: VecDeque<Closed>,
    /// Tabs on their way back, each until its text is there to take its place.
    returning: Vec<Closed>,
}

impl ClosedTabs {
    fn forget(&mut self, what: &What) {
        self.closed.retain(|closed| closed.what != *what);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.closed.is_empty()
    }

    pub(super) fn forget_note(&mut self, id: &str) {
        self.forget(&What::Note(id.to_owned()));
    }

    pub(super) fn forget_file(&mut self, path: &Path) {
        self.forget(&What::File(path.to_owned()));
    }
}

impl App {
    /// Remember a tab that is closing, unless nothing of it is left to open again.
    pub(super) fn remember_closed(&mut self, tab: &Tab, discarded: bool) {
        if self.viewer() || tab.snapshot.is_some() || tab.pictures.is_some() {
            return;
        }
        let what = match &tab.record.backing {
            Backing::File { path } => What::File(path.clone()),
            // Discarding a recovered copy takes it out of the store.
            Backing::Local { saved: true, .. } if !(discarded && tab.record.recovered) => {
                What::Note(tab.record.id.clone())
            }
            Backing::Local { .. } => return,
        };
        self.closed_tabs.forget(&what);
        let (comparing, document) = tab.draft();
        self.closed_tabs.closed.push_back(Closed {
            what,
            caret: document.caret(),
            // A comparison's rows are not the rows the file is opened with.
            scroll: if comparing {
                (0, 0)
            } else {
                (tab.scroll_row, tab.scroll_column)
            },
        });
        if self.closed_tabs.closed.len() > REMEMBERED {
            self.closed_tabs.closed.pop_front();
        }
    }

    /// Open the tab closed last again, passing over those open here already.
    pub(super) fn reopen_closed_tab(&mut self) {
        while let Some(closed) = self.closed_tabs.closed.pop_back() {
            if self.tabs.iter().any(|tab| closed.what.is_of(tab)) {
                continue;
            }
            let what = closed.what.clone();
            self.closed_tabs.returning.push(closed);
            match what {
                What::File(path) => self.open_path(&path),
                What::Note(id) => self.open_library(&id),
            }
            return;
        }
        self.report(crate::messages::notice(
            "Every tab closed here is open again.",
            &[],
        ));
    }

    fn notes_returning(&self) -> bool {
        self.store_waits
            .values()
            .any(|wait| matches!(wait, StoreWait::Reopen))
            || self
                .tab_loads
                .iter()
                .any(|load| matches!(load.purpose, LoadPurpose::Library))
    }

    /// Put the caret and the view of every reopened tab whose text has come back where they
    /// stood, unless the person has moved the caret since. Answers whether the tab in front was
    /// one of them, so that the window is measured again.
    pub(crate) fn place_reopened(&mut self) -> bool {
        if self.closed_tabs.returning.is_empty() {
            return false;
        }
        let pending = self.opening() || self.notes_returning();
        let mut front = false;
        let mut returning = std::mem::take(&mut self.closed_tabs.returning);
        returning.retain(|closed| {
            let Some(index) = self.tabs.iter().position(|tab| closed.what.is_of(tab)) else {
                return pending;
            };
            let tab = &mut self.tabs[index];
            match tab.content_state {
                ContentState::Loading => return true,
                ContentState::Ready | ContentState::Damaged => {}
                ContentState::Unreadable(_) => return false,
            }
            let document = &mut tab.document;
            if document.caret() != 0
                || document.selection().is_some()
                || document.cursor_count() > 1
            {
                return false;
            }
            document.place_caret(closed.caret, false);
            (tab.scroll_row, tab.scroll_column) = closed.scroll;
            if index == self.active {
                self.scroll_row = ScrollView::at(closed.scroll.0);
                self.scroll_column = ScrollView::at(closed.scroll.1);
                self.fit_rows(self.viewport_columns);
                self.clamp_scroll();
                front = true;
            }
            self.redraw = true;
            false
        });
        self.closed_tabs.returning = returning;
        front
    }
}

//! How File Explorer shows files, kept from one window to the next: the view, the order, hidden
//! files, and whether directories come first. File Explorer's own windows and the windows that
//! answer another program's file question share one document.
//!
//! A window reads it once as it opens and writes only what the person changes, one choice at a
//! time over what the file says then, so windows open together do not undo each other's choices.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use seeddesk_app_storage::homes::Home;
use serde::{Deserialize, Serialize};

use crate::files::{Column, Sort};
use crate::saved::{Document, Format, ReadTask, Saved, Unreadable, Unwritable};
use crate::views::View;

const FILE: &str = "preferences.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    view: String,
    sort_column: String,
    sort_descending: bool,
    pub show_hidden: bool,
    pub directories_first: bool,
    /// The widths the person gave the list's columns, by the column's
    /// written name. A column that is not here is as wide as its words need.
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    column_widths: serde_json::Map<String, serde_json::Value>,
    /// What a newer File Explorer keeps here, written back as it was read.
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

impl Default for Preferences {
    fn default() -> Self {
        let mut preferences = Self {
            view: String::new(),
            sort_column: String::new(),
            sort_descending: false,
            show_hidden: false,
            directories_first: true,
            column_widths: serde_json::Map::new(),
            other: serde_json::Map::new(),
        };
        preferences.set_view(View::default());
        preferences.set_sort(Sort::default());
        preferences
    }
}

impl Saved for Preferences {
    const FORMAT: Format = Format::versioned("schema", 1, 64 * 1024);
}

/// The columns a folder can be ordered by, as they are written down. The
/// folder column belongs to a search and is never kept.
const COLUMNS: [(Column, &str); 3] = [
    (Column::Name, "name"),
    (Column::Size, "size"),
    (Column::Modified, "modified"),
];

impl Preferences {
    /// The kept view, or the ordinary one for a name this build does not know.
    #[must_use]
    pub fn view(&self) -> View {
        View::named(&self.view).unwrap_or_default()
    }

    pub fn set_view(&mut self, view: View) {
        view.name().clone_into(&mut self.view);
    }

    #[must_use]
    pub fn sort(&self) -> Sort {
        COLUMNS
            .iter()
            .find(|(_, name)| *name == self.sort_column)
            .map_or_else(Sort::default, |(column, _)| {
                Sort::new(*column, !self.sort_descending)
            })
    }

    pub fn set_sort(&mut self, sort: Sort) {
        if let Some((_, name)) = COLUMNS.iter().find(|(column, _)| *column == sort.column) {
            (*name).clone_into(&mut self.sort_column);
            self.sort_descending = !sort.ascending;
        }
    }
}

/// The columns whose width a person can choose, as they are written down. The
/// name takes whatever the others leave.
const RESIZED: [(Column, &str); 5] = [
    (Column::Location, "location"),
    (Column::Size, "size"),
    (Column::Modified, "modified"),
    (Column::Original, "original"),
    (Column::Deleted, "deleted"),
];

/// A width past any screen says the file was not written by hand or by us to
/// mean one.
const WIDEST_COLUMN: i64 = 16_384;

impl Preferences {
    /// The width kept for a column, or nothing where none, or none that could
    /// be one, is.
    #[must_use]
    pub fn column_width(&self, column: Column) -> Option<i32> {
        let (_, name) = RESIZED.iter().find(|(each, _)| *each == column)?;
        let width = self.column_widths.get(*name)?.as_i64()?;
        (1..=WIDEST_COLUMN)
            .contains(&width)
            .then(|| i32::try_from(width).ok())
            .flatten()
    }

    /// Keep a column's width, or with nothing let it go back to its own.
    pub fn set_column_width(&mut self, column: Column, width: Option<i32>) {
        let Some((_, name)) = RESIZED.iter().find(|(each, _)| *each == column) else {
            return;
        };
        match width {
            Some(width) => {
                self.column_widths
                    .insert((*name).to_owned(), i64::from(width).into());
            }
            None => {
                self.column_widths.remove(*name);
            }
        }
    }
}

type Change = Box<dyn FnOnce(&mut Preferences) + Send>;

#[derive(Default)]
struct Waiting {
    changes: Vec<Change>,
    /// Whether a worker is writing; it takes what arrives meanwhile.
    writing: bool,
}

struct Shared {
    document: Document<Preferences>,
    waiting: Mutex<Waiting>,
    idle: Condvar,
}

/// Why a change left the file as it was.
enum Kept {
    Already,
    Failed(String),
}

impl From<Unreadable> for Kept {
    fn from(error: Unreadable) -> Self {
        Self::Failed(error.into())
    }
}

impl From<Unwritable> for Kept {
    fn from(error: Unwritable) -> Self {
        Self::Failed(error.into())
    }
}

impl Shared {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write_waiting(&self) {
        loop {
            let changes = {
                let mut waiting = self.waiting();
                if waiting.changes.is_empty() {
                    waiting.writing = false;
                    self.idle.notify_all();
                    return;
                }
                std::mem::take(&mut waiting.changes)
            };
            let written = self
                .document
                .update_recovering_waiting(|kept: &mut Preferences| {
                    let before = kept.clone();
                    for change in changes {
                        change(kept);
                    }
                    if *kept == before {
                        Err(Kept::Already)
                    } else {
                        Ok(())
                    }
                });
            if let Err(Kept::Failed(error)) = written {
                eprintln!("how files are shown could not be written down: {error}");
            }
        }
    }
}

/// The kept preferences of one app's state directory.
#[derive(Clone)]
pub struct Memory {
    shared: Arc<Shared>,
}

impl Memory {
    /// The preferences of the app whose state directory is called `directory`
    /// in this session; nothing for a session that names no state directory
    /// and no home to find one below.
    #[must_use]
    pub fn of_session(directory: &str) -> Option<Self> {
        Document::of_session(Home::State, directory, FILE).map(Self::of_document)
    }

    #[must_use]
    pub fn at(path: impl Into<std::path::PathBuf>) -> Self {
        Self::of_document(Document::at(path))
    }

    fn of_document(document: Document<Preferences>) -> Self {
        Self {
            shared: Arc::new(Shared {
                document,
                waiting: Mutex::default(),
                idle: Condvar::new(),
            }),
        }
    }

    /// What was kept, read while a window is opened. A file that cannot be
    /// read leaves the window as it ordinarily starts and stays untouched.
    #[must_use]
    pub fn recall(&self) -> Preferences {
        self.shared
            .document
            .load_or_default()
            .unwrap_or_else(|error| {
                eprintln!("how files are shown could not be read: {error}");
                Preferences::default()
            })
    }

    /// Write one change down on a worker, over what the file holds then. The
    /// program ends only once it is written.
    pub fn change_later(&self, change: impl FnOnce(&mut Preferences) + Send + 'static) {
        {
            let mut waiting = self.shared.waiting();
            waiting.changes.push(Box::new(change));
            if std::mem::replace(&mut waiting.writing, true) {
                return;
            }
        }
        let shared = Arc::clone(&self.shared);
        match ReadTask::start_cancellable_named("writing down how files are shown", move |_| {
            shared.write_waiting();
            Ok(())
        }) {
            Ok(task) => seeddesk_app_storage::drains::finish_after_windows(task),
            Err(error) => {
                // The change waits for the next one to start a worker.
                self.shared.waiting().writing = false;
                self.shared.idle.notify_all();
                eprintln!("how files are shown could not be written down: {error}");
            }
        }
    }

    /// Wait until every change made so far has been written.
    #[cfg(any(test, feature = "test-support"))]
    pub fn finish_for_test(&self) {
        let mut waiting = self.shared.waiting();
        while waiting.writing {
            waiting = self
                .shared
                .idle
                .wait(waiting)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::Directory;

    #[track_caller]
    fn written(home: &Directory) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(home.join(FILE)).expect("the preferences")).unwrap()
    }

    #[test]
    fn nothing_is_written_until_a_choice_changes_and_then_only_that_choice() {
        let home = Directory::new("preferences-changes");
        let memory = Memory::at(home.join(FILE));
        assert_eq!(memory.recall(), Preferences::default());
        memory.change_later(|kept| kept.set_view(View::default()));
        memory.finish_for_test();
        assert!(!home.join(FILE).exists(), "an unchanged choice is not kept");

        memory.change_later(|kept| kept.set_sort(Sort::new(Column::Size, false)));
        memory.finish_for_test();
        // Another window, which never saw the order change.
        let other = Memory::at(home.join(FILE));
        other.change_later(|kept| kept.show_hidden = true);
        other.finish_for_test();
        let kept = memory.recall();
        assert_eq!(kept.sort(), Sort::new(Column::Size, false));
        assert!(kept.show_hidden && kept.directories_first);
        assert_eq!(
            written(&home),
            serde_json::json!({
                "schema": 1,
                "view": View::default().name(),
                "sort_column": "size",
                "sort_descending": true,
                "show_hidden": true,
                "directories_first": true,
            })
        );
    }

    #[test]
    fn what_a_newer_file_explorer_keeps_survives_and_unknown_names_read_as_ordinary() {
        let home = Directory::new("preferences-newer");
        home.write(
            FILE,
            r#"{"schema": 1, "view": "carousel", "sort_column": "colour",
                "sort_descending": true, "column_widths": {"name": 300}}"#,
        );
        let memory = Memory::at(home.join(FILE));
        let kept = memory.recall();
        assert_eq!(kept.view(), View::default());
        assert_eq!(kept.sort(), Sort::default());
        memory.change_later(|kept| kept.directories_first = false);
        memory.finish_for_test();
        let written = written(&home);
        assert_eq!(written["column_widths"]["name"], 300);
        assert_eq!(written["view"], "carousel");
        assert_eq!(written["directories_first"], false);
    }

    #[test]
    fn column_widths_are_kept_one_by_one_and_an_impossible_one_reads_as_none() {
        let home = Directory::new("preferences-widths");
        home.write(
            FILE,
            r#"{"schema": 1, "column_widths": {"size": "wide", "modified": -4, "owner": 90}}"#,
        );
        let memory = Memory::at(home.join(FILE));
        let kept = memory.recall();
        assert_eq!(kept.column_width(Column::Size), None);
        assert_eq!(kept.column_width(Column::Modified), None);

        memory.change_later(|kept| kept.set_column_width(Column::Size, Some(140)));
        let other = Memory::at(home.join(FILE));
        memory.finish_for_test();
        other.change_later(|kept| kept.set_column_width(Column::Location, Some(300)));
        other.finish_for_test();
        let kept = memory.recall();
        assert_eq!(kept.column_width(Column::Size), Some(140));
        assert_eq!(kept.column_width(Column::Location), Some(300));
        assert_eq!(kept.column_width(Column::Name), None);
        assert_eq!(written(&home)["column_widths"]["owner"], 90);

        memory.change_later(|kept| kept.set_column_width(Column::Size, None));
        memory.finish_for_test();
        assert!(written(&home)["column_widths"].get("size").is_none());
    }

    #[test]
    fn a_folder_column_of_a_search_is_never_kept() {
        let mut kept = Preferences::default();
        kept.set_sort(Sort::new(Column::Modified, false));
        kept.set_sort(Sort::new(Column::Location, true));
        assert_eq!(kept.sort(), Sort::new(Column::Modified, false));
    }
}

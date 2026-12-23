//! How a window shows its list and its graphs, kept for the next one.
//!
//! One document in this app's state directory holds what the person last
//! chose: how the list is arranged and sorted, its columns and their widths,
//! which disk the disk graph draws and how much time the graphs show. What is
//! typed into the filter and whether the view is frozen are about one look at
//! the machine, and are not kept.
//!
//! The reader loads it with a window's first reading. It is written only when
//! the person changes something, off the window's thread, and each change
//! writes only what it changed, so two windows do not undo each other. A
//! document this version cannot read shows the window as it comes: one that is
//! damaged is set aside by the next change, and one a newer version wrote is
//! left for that version.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use seeddesk_app_storage::homes::Home;
use seeddesk_app_storage::saved::{self, Format, ReadTask, Saved};
use serde::{Deserialize, Serialize};

use crate::app::{
    default_columns, sort_among, Arrangement, Column, DiskChoice, Shown, Sort, TimeWindow,
    BUSIEST_FIRST, COLUMN_MINIMUM,
};

const DIRECTORY: &str = "seeddesk-task-manager";
const FILE: &str = "preferences.json";

/// The widest a column is read as: past any screen, and a stop for a file
/// somebody wrote a nonsense number into.
const WIDEST_COLUMN: i32 = 1 << 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortedBy {
    pub column: Column,
    pub ascending: bool,
}

impl From<Sort> for SortedBy {
    fn from(sort: Sort) -> Self {
        Self {
            column: sort.column,
            ascending: sort.ascending,
        }
    }
}

impl From<SortedBy> for Sort {
    fn from(sorted: SortedBy) -> Self {
        Self::new(sorted.column, sorted.ascending)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub arrangement: Arrangement,
    pub sort: SortedBy,
    /// The columns the list shows, in their order.
    pub columns: Vec<Shown>,
    pub disk: DiskChoice,
    pub time_window: TimeWindow,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            arrangement: Arrangement::default(),
            sort: BUSIEST_FIRST.into(),
            columns: default_columns(),
            disk: DiskChoice::default(),
            time_window: TimeWindow::default(),
        }
    }
}

impl Preferences {
    /// The same with everything put right that no window could have left: a
    /// column twice, a list without names, a width or a disk that is none, or
    /// a sort by a column that is not shown.
    fn put_right(mut self) -> Self {
        let mut columns: Vec<Shown> = Vec::new();
        for mut shown in self.columns {
            if columns.iter().any(|each| each.column == shown.column) {
                continue;
            }
            shown.width = shown.width.filter(|width| {
                shown.column.optional() && (COLUMN_MINIMUM..=WIDEST_COLUMN).contains(width)
            });
            columns.push(shown);
        }
        if !columns.iter().any(|each| each.column == Column::Name) {
            let (column, width) = (Column::Name, None);
            columns.insert(0, Shown { column, width });
        }
        let names: Vec<Column> = columns.iter().map(|each| each.column).collect();
        self.sort = sort_among(self.sort.into(), &names).into();
        self.columns = columns;
        if matches!(&self.disk, DiskChoice::Disk(name) if !crate::disks::valid_name(name)) {
            self.disk = DiskChoice::MostBusy;
        }
        self
    }
}

impl Saved for Preferences {
    const FORMAT: Format = Format::versioned("schema", 1, 64 * 1024).owner_only();

    fn settled(self) -> Result<Self, String> {
        Ok(self.put_right())
    }
}

/// What the person changed: how the window was shown before, and after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub before: Preferences,
    pub after: Preferences,
}

impl Change {
    /// Put what was changed into `kept`, leaving the rest of it as it is.
    pub fn apply(self, kept: &mut Preferences) {
        fn take<T: PartialEq>(kept: &mut T, before: &T, after: T) {
            if *before != after {
                *kept = after;
            }
        }
        let Self { before, after } = self;
        take(
            &mut kept.arrangement,
            &before.arrangement,
            after.arrangement,
        );
        take(&mut kept.sort, &before.sort, after.sort);
        take(&mut kept.columns, &before.columns, after.columns);
        take(&mut kept.disk, &before.disk, after.disk);
        take(
            &mut kept.time_window,
            &before.time_window,
            after.time_window,
        );
        *kept = std::mem::take(kept).put_right();
    }
}

type Document = saved::Document<Preferences>;

fn document() -> Option<Document> {
    // A recording shows the window as it comes, and leaves nothing behind.
    if crate::footage::recording() {
        return None;
    }
    Document::of_session(Home::State, DIRECTORY, FILE)
}

/// How the last window to change something was shown, or how a window comes
/// where there is nothing to read.
#[must_use]
pub fn load() -> Preferences {
    document().map_or_else(Preferences::default, |document| load_from(&document))
}

fn load_from(document: &Document) -> Preferences {
    document.load_or_default().unwrap_or_else(|unreadable| {
        eprintln!("task-manager: {unreadable}");
        Preferences::default()
    })
}

fn write(document: &Document, change: Change) -> Result<(), String> {
    if matches!(document.load(), Err(unreadable) if unreadable.is_newer()) {
        return Ok(());
    }
    document
        .update_recovering_waiting(|kept| -> Result<(), String> {
            change.apply(kept);
            Ok(())
        })
        .map(|_| ())
}

type Work = Box<dyn FnOnce() + Send>;

/// Writes each change on a thread of its own, one at a time, and lets the
/// process end only once the last one is written.
pub struct Keeper {
    document: Arc<Document>,
    waiting: Arc<Mutex<Waiting>>,
    start: fn(Work) -> Result<(), String>,
}

#[derive(Default)]
struct Waiting {
    /// Everything changed since a writer last took something.
    change: Option<Change>,
    writing: bool,
}

impl Keeper {
    /// The keeper of this session's document, where it has a place for one.
    #[must_use]
    pub fn of_session() -> Option<Self> {
        document().map(|document| Self::at(document, start_thread))
    }

    fn at(document: Document, start: fn(Work) -> Result<(), String>) -> Self {
        Self {
            document: Arc::new(document),
            waiting: Arc::default(),
            start,
        }
    }

    pub fn keep(&self, change: Change) {
        {
            let mut waiting = locked(&self.waiting);
            waiting.change = Some(match waiting.change.take() {
                Some(earlier) => Change {
                    before: earlier.before,
                    after: change.after,
                },
                None => change,
            });
            if std::mem::replace(&mut waiting.writing, true) {
                return;
            }
        }
        let (document, waiting) = (self.document.clone(), self.waiting.clone());
        let started = (self.start)(Box::new(move || write_waiting(&document, &waiting)));
        if let Err(error) = started {
            // The change waits for the next one.
            locked(&self.waiting).writing = false;
            eprintln!("task-manager: how the window was left could not be kept: {error}");
        }
    }
}

fn locked(waiting: &Mutex<Waiting>) -> MutexGuard<'_, Waiting> {
    waiting.lock().unwrap_or_else(PoisonError::into_inner)
}

fn write_waiting(document: &Document, waiting: &Mutex<Waiting>) {
    loop {
        let change = {
            let mut waiting = locked(waiting);
            let Some(change) = waiting.change.take() else {
                waiting.writing = false;
                return;
            };
            change
        };
        if let Err(error) = write(document, change) {
            eprintln!("task-manager: how the window was left could not be kept: {error}");
        }
    }
}

fn start_thread(work: Work) -> Result<(), String> {
    let task = ReadTask::start_cancellable_named("keeping how the window was left", move |_| {
        work();
        Ok(())
    })?;
    seeddesk_app_storage::drains::finish_after_windows(task);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_app_storage::test_support::Directory;

    fn shown(column: Column, width: Option<i32>) -> Shown {
        Shown { column, width }
    }

    fn chosen() -> Preferences {
        Preferences {
            arrangement: Arrangement::Apps,
            sort: SortedBy {
                column: Column::Vram,
                ascending: true,
            },
            columns: vec![
                shown(Column::Vram, None),
                shown(Column::Name, None),
                shown(Column::CpuTime, Some(140)),
            ],
            disk: DiskChoice::Disk("nvme1n1".to_owned()),
            time_window: TimeWindow::OneHour,
        }
    }

    fn from_default(after: Preferences) -> Change {
        Change {
            before: Preferences::default(),
            after,
        }
    }

    fn at(scratch: &Directory) -> Document {
        Document::in_directory(scratch.path.as_path(), FILE)
    }

    fn inline(work: Work) -> Result<(), String> {
        work();
        Ok(())
    }

    #[test]
    fn a_window_left_one_way_is_found_that_way_again() {
        let scratch = Directory::new("preferences");
        let document = at(&scratch);
        assert_eq!(load_from(&document), Preferences::default());
        write(&document, from_default(chosen())).expect("written");
        assert_eq!(load_from(&document), chosen());

        let text = std::fs::read_to_string(document.path()).expect("the document");
        let json: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(
            json,
            serde_json::json!({
                "schema": 1,
                "arrangement": "apps",
                "sort": {"column": "vram", "ascending": true},
                "columns": [
                    {"column": "vram"},
                    {"column": "name"},
                    {"column": "cpu_time", "width": 140},
                ],
                "disk": {"disk": "nvme1n1"},
                "time_window": "1h",
            }),
            "what is filtered for and whether the view is frozen are not in it"
        );
    }

    #[test]
    fn two_windows_keep_what_each_of_them_changed() {
        let scratch = Directory::new("preferences-two-windows");
        let document = at(&scratch);
        let change = |edit: fn(&mut Preferences)| {
            let mut after = Preferences::default();
            edit(&mut after);
            from_default(after)
        };
        write(
            &document,
            change(|all| all.time_window = TimeWindow::OneHour),
        )
        .expect("written");
        write(&document, change(|all| all.arrangement = Arrangement::Tree)).expect("written");
        let kept = load_from(&document);
        assert_eq!(kept.time_window, TimeWindow::OneHour);
        assert_eq!(kept.arrangement, Arrangement::Tree);

        // One sorted by a column the other then hid.
        write(&document, change(|all| all.sort.column = Column::Disk)).expect("written");
        write(
            &document,
            change(|all| all.columns.retain(|each| each.column != Column::Disk)),
        )
        .expect("written");
        assert_eq!(load_from(&document).sort, BUSIEST_FIRST.into());
    }

    #[test]
    fn a_document_that_cannot_be_read_is_neither_followed_nor_written_over() {
        let scratch = Directory::new("preferences-unreadable");
        let document = at(&scratch);
        let newer = r#"{"schema": 2, "arrangement": "tree", "columns": "another shape"}"#;
        scratch.write(FILE, newer);
        assert_eq!(load_from(&document), Preferences::default());
        write(&document, from_default(chosen())).expect("left alone");
        assert_eq!(std::fs::read_to_string(document.path()).unwrap(), newer);

        for damaged in ["not json", r#"{"schema": 1, "arrangement": "sideways"}"#] {
            let scratch = Directory::new("preferences-damaged");
            let document = at(&scratch);
            scratch.write(FILE, damaged);
            assert_eq!(load_from(&document), Preferences::default());
            assert_eq!(std::fs::read_to_string(document.path()).unwrap(), damaged);
            write(&document, from_default(chosen())).expect("written beside it");
            assert_eq!(load_from(&document), chosen());
            let aside = scratch.join(format!("{FILE}.unreadable"));
            assert_eq!(std::fs::read_to_string(aside).unwrap(), damaged);
        }
    }

    #[test]
    fn what_no_window_could_have_left_is_put_right() {
        let scratch = Directory::new("preferences-by-hand");
        let document = at(&scratch);
        scratch.write(
            FILE,
            r#"{"schema": 1, "sort": {"column": "gpu", "ascending": false},
                "columns": [{"column": "pid", "width": 3}, {"column": "pid"},
                            {"column": "user", "width": 2000000000}],
                "disk": {"disk": "/dev/../sda"}}"#,
        );
        let read = load_from(&document);
        assert_eq!(
            read.columns,
            [Column::Name, Column::Pid, Column::User].map(|column| shown(column, None))
        );
        assert_eq!(
            read.sort,
            SortedBy {
                column: Column::Name,
                ascending: true
            }
        );
        assert_eq!(read.disk, DiskChoice::MostBusy);
        assert_eq!(read.time_window, TimeWindow::FiveMinutes);
    }

    #[test]
    fn changes_are_written_off_the_windows_thread_and_one_that_waited_is_not_lost() {
        let scratch = Directory::new("preferences-keeper");
        let refusing = Keeper::at(at(&scratch), |_| Err("no thread".to_owned()));
        refusing.keep(from_default(Preferences {
            arrangement: Arrangement::Tree,
            ..Preferences::default()
        }));
        assert_eq!(load_from(&refusing.document), Preferences::default());

        let keeper = Keeper {
            start: inline,
            ..refusing
        };
        keeper.keep(Change {
            before: Preferences {
                arrangement: Arrangement::Tree,
                ..Preferences::default()
            },
            after: Preferences {
                arrangement: Arrangement::Tree,
                time_window: TimeWindow::ThreeHours,
                ..Preferences::default()
            },
        });
        let kept = load_from(&keeper.document);
        assert_eq!(kept.arrangement, Arrangement::Tree);
        assert_eq!(kept.time_window, TimeWindow::ThreeHours);
        assert!(!locked(&keeper.waiting).writing);
    }
}

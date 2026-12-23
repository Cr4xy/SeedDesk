//! The folders a person pinned to the sidebar, kept from one window to the next in one document
//! that File Explorer's own windows and the windows answering another program's file question share.
//!
//! Every change is made on a worker over what the file says then, so windows open together add to
//! each other's pins rather than undo them, and the window is told what the file says afterwards.
//! A folder that is not there, on a drive that is not connected for one, stays pinned: whether it
//! is there is looked up beside the document and never written into it.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

use seeddesk_app_storage::homes::Home;
use serde::{Deserialize, Serialize};

use crate::saved::{Document, Format, ReadTask, Saved, Unreadable, Unwritable};
use crate::widget::WidgetSource;
use crate::widget_source;

const FILE: &str = "pinned.json";

pub const PINNED_DEFINITION: WidgetSource = widget_source!(Definition);

/// What names one pin for as long as it is pinned. It is never given to
/// another one, so a press or a menu about a pin can only ever act on it.
pub type Id = u64;

type Other = serde_json::Map<String, serde_json::Value>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    #[serde(default)]
    pub id: Id,
    #[serde(with = "crate::saved::unix_path")]
    pub path: PathBuf,
    /// What the person calls it in the sidebar, where that is not the
    /// folder's own name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    /// What a newer File Explorer keeps here, written back as it was read.
    #[serde(flatten)]
    other: Other,
}

impl Pin {
    /// What the sidebar calls it, on one line whatever the folder's name is.
    #[must_use]
    pub fn name(&self) -> String {
        let name = self
            .label
            .clone()
            .unwrap_or_else(|| crate::files::display_name(&self.path));
        crate::hidden_characters::on_one_line(&name).into_owned()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Pinned {
    /// The name the next pin is given.
    next: Id,
    folders: Vec<Pin>,
    #[serde(flatten)]
    other: Other,
}

impl Default for Pinned {
    fn default() -> Self {
        Self {
            next: 1,
            folders: Vec::new(),
            other: Other::new(),
        }
    }
}

impl Saved for Pinned {
    const FORMAT: Format = Format::versioned("schema", 1, 16 * 1024 * 1024);
}

/// Where a pin is put among the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    /// Behind the others, or where it stands when it is pinned already.
    Anywhere,
    Before(Id),
    End,
}

/// One change a person made, said by what it is about rather than by where
/// that stood: another window may have moved it since.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Pin {
        paths: Vec<PathBuf>,
        at: At,
    },
    /// Call it something else in the sidebar, or nothing for the folder's
    /// own name. The folder itself is never renamed.
    Label {
        id: Id,
        label: Option<String>,
    },
    Move {
        id: Id,
        up: bool,
    },
    Unpin {
        id: Id,
    },
}

impl Pinned {
    /// A file edited by hand can name two pins alike, or none; every pin here
    /// has a name of its own.
    fn settled(mut self) -> Self {
        let highest = self.folders.iter().map(|pin| pin.id).max().unwrap_or(0);
        self.next = self.next.max(highest.saturating_add(1)).max(1);
        for index in 0..self.folders.len() {
            let id = self.folders[index].id;
            if id == 0 || self.folders[..index].iter().any(|pin| pin.id == id) {
                self.folders[index].id = self.take_id();
            }
        }
        self
    }

    fn take_id(&mut self) -> Id {
        let id = self.next;
        self.next = self.next.saturating_add(1);
        id
    }

    fn place(&self, id: Id) -> Option<usize> {
        self.folders.iter().position(|pin| pin.id == id)
    }

    fn apply(&mut self, change: Change) {
        match change {
            Change::Pin { paths, at } => {
                let mut moved = Vec::new();
                for path in paths {
                    let known = self.folders.iter().position(|pin| pin.path == path);
                    match known {
                        Some(_) if at == At::Anywhere => {}
                        // The pin something is put before stays where it is.
                        Some(index) if at != At::Before(self.folders[index].id) => {
                            moved.push(self.folders.remove(index));
                        }
                        Some(_) => {}
                        None if moved.iter().any(|pin: &Pin| pin.path == path) => {}
                        None => {
                            let id = self.take_id();
                            moved.push(Pin {
                                id,
                                path,
                                label: None,
                                other: Other::new(),
                            });
                        }
                    }
                }
                let index = match at {
                    At::Before(id) => self.place(id),
                    At::Anywhere | At::End => None,
                }
                .unwrap_or(self.folders.len());
                self.folders.splice(index..index, moved);
            }
            Change::Label { id, label } => {
                if let Some(index) = self.place(id) {
                    let pin = &mut self.folders[index];
                    pin.label = label
                        .map(|label| label.trim().to_owned())
                        .filter(|label| !label.is_empty())
                        .filter(|label| *label != crate::files::display_name(&pin.path));
                }
            }
            Change::Move { id, up } => {
                let Some(from) = self.place(id) else {
                    return;
                };
                let to = if up {
                    from.checked_sub(1)
                } else {
                    Some(from + 1).filter(|to| *to < self.folders.len())
                };
                if let Some(to) = to {
                    self.folders.swap(from, to);
                }
            }
            Change::Unpin { id } => self.folders.retain(|pin| pin.id != id),
        }
    }
}

/// What a window asks about the pinned folders. All of it can wait for a
/// disk, so none of it is done on the window's thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Read the document again: somebody else may have written it.
    Read(Store),
    Change(Store, Change),
    /// See which of these folders are there.
    Probe(Vec<PathBuf>),
}

/// What the window is told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Pins {
        pins: Result<Vec<Pin>, Trouble>,
        /// Whether this answers a change made in the window itself, which is
        /// shown at once.
        own: bool,
    },
    Probed {
        path: PathBuf,
        present: Result<bool, String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    Unreadable(String),
    Unwritable(String),
}

/// Where answers go: the asking window's event channel. It answers false
/// once that window is gone.
pub type Sink = Arc<dyn Fn(Found) -> bool + Send + Sync>;

/// Why a change left the file as it was.
enum Kept {
    Already,
    Failed(Trouble),
}

impl From<Unreadable> for Kept {
    fn from(error: Unreadable) -> Self {
        Self::Failed(Trouble::Unreadable(error.into()))
    }
}

impl From<Unwritable> for Kept {
    fn from(error: Unwritable) -> Self {
        Self::Failed(Trouble::Unwritable(error.into()))
    }
}

struct Queued {
    change: Option<Change>,
    sink: Sink,
}

#[derive(Default)]
struct Waiting {
    work: VecDeque<Queued>,
    /// Whether a worker is at it; it takes what arrives meanwhile.
    working: bool,
}

struct Shared {
    document: Document<Pinned>,
    waiting: Mutex<Waiting>,
    idle: Condvar,
}

impl Shared {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&self) -> Result<Vec<Pin>, Trouble> {
        self.document
            .load_or_default()
            .map(|pinned| pinned.settled().folders)
            .map_err(|error| Trouble::Unreadable(error.into()))
    }

    fn change(&self, change: Change) -> Result<Vec<Pin>, Trouble> {
        let written = self
            .document
            .update_recovering_waiting(|pinned: &mut Pinned| {
                let before = pinned.clone();
                *pinned = std::mem::take(pinned).settled();
                pinned.apply(change);
                if pinned.folders == before.folders {
                    Err(Kept::Already)
                } else {
                    Ok(())
                }
            });
        match written {
            Ok((pinned, ())) => Ok(pinned.folders),
            Err(Kept::Already) => self.read(),
            Err(Kept::Failed(trouble)) => Err(trouble),
        }
    }

    fn work_off(&self) {
        loop {
            let queued = {
                let mut waiting = self.waiting();
                let Some(queued) = waiting.work.pop_front() else {
                    waiting.working = false;
                    self.idle.notify_all();
                    return;
                };
                queued
            };
            let own = queued.change.is_some();
            let pins = match queued.change {
                Some(change) => self.change(change),
                None => self.read(),
            };
            (queued.sink)(Found::Pins { pins, own });
        }
    }
}

/// The pinned folders of one app's state directory.
#[derive(Clone)]
pub struct Store {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("pinned::Store")
    }
}

impl PartialEq for Store {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }
}

impl Eq for Store {}

impl Store {
    /// The pinned folders of the app whose state directory is called
    /// `directory` in this session; nothing for a session that names no state
    /// directory and no home to find one below.
    #[must_use]
    pub fn of_session(directory: &str) -> Option<Self> {
        Document::of_session(Home::State, directory, FILE).map(Self::of_document)
    }

    #[must_use]
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self::of_document(Document::at(path))
    }

    fn of_document(document: Document<Pinned>) -> Self {
        Self {
            shared: Arc::new(Shared {
                document,
                waiting: Mutex::default(),
                idle: Condvar::new(),
            }),
        }
    }

    /// The document, for a window to follow ([`crate::watch`]).
    #[must_use]
    pub fn path(&self) -> &Path {
        self.shared.document.path()
    }

    /// What was pinned, read while a window is opened, so the sidebar stands
    /// as it will stay.
    pub fn recall(&self) -> Result<Vec<Pin>, Trouble> {
        self.shared.read()
    }

    fn queue(&self, change: Option<Change>, sink: Sink) {
        {
            let mut waiting = self.shared.waiting();
            waiting.work.push_back(Queued { change, sink });
            if std::mem::replace(&mut waiting.working, true) {
                return;
            }
        }
        let shared = Arc::clone(&self.shared);
        match ReadTask::start_cancellable_named("keeping pinned folders", move |_| {
            shared.work_off();
            Ok(())
        }) {
            // The program ends only once what was changed is written.
            Ok(task) => seeddesk_app_storage::drains::finish_after_windows(task),
            Err(error) => {
                let error = error.to_string();
                let refused = {
                    let mut waiting = self.shared.waiting();
                    waiting.working = false;
                    std::mem::take(&mut waiting.work)
                };
                self.shared.idle.notify_all();
                for queued in refused {
                    let own = queued.change.is_some();
                    (queued.sink)(Found::Pins {
                        pins: Err(if own {
                            Trouble::Unwritable(error.clone())
                        } else {
                            Trouble::Unreadable(error.clone())
                        }),
                        own,
                    });
                }
            }
        }
    }

    /// Wait until everything asked so far has been done.
    #[cfg(any(test, feature = "test-support"))]
    pub fn finish_for_test(&self) {
        let mut waiting = self.shared.waiting();
        while waiting.working {
            waiting = self
                .shared
                .idle
                .wait(waiting)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Do what a window asked, each answer going to `sink` as it is found.
pub fn perform(ask: Ask, sink: &Sink) {
    match ask {
        Ask::Read(store) => store.queue(None, Arc::clone(sink)),
        Ask::Change(store, change) => store.queue(Some(change), Arc::clone(sink)),
        Ask::Probe(paths) => {
            for path in paths {
                Probes::shared().ask(path, Arc::clone(sink));
            }
        }
    }
}

/// [`perform`] on the calling thread, which a window never does.
#[cfg(test)]
pub(crate) fn perform_now(ask: Ask) -> Vec<Found> {
    match ask {
        Ask::Read(store) => vec![Found::Pins {
            pins: store.shared.read(),
            own: false,
        }],
        Ask::Change(store, change) => vec![Found::Pins {
            pins: store.shared.change(change),
            own: true,
        }],
        Ask::Probe(paths) => paths
            .into_iter()
            .map(|path| Found::Probed {
                present: crate::places::probe(&path),
                path,
            })
            .collect(),
    }
}

type Probe = dyn Fn(&Path) -> Result<bool, String> + Send + Sync;

/// Who waits for one folder to be looked at.
#[derive(Default)]
struct Looking {
    sinks: Vec<Sink>,
    /// Asked while the look was under way, which may have begun before
    /// whatever made them ask: they hear from another one.
    again: Vec<Sink>,
}

/// One look at a time for each folder, each on a thread of its own: a drive
/// that does not answer holds up neither the other folders nor, however often
/// it is asked about, more than one thread.
struct Probes {
    probe: Box<Probe>,
    looking: Mutex<HashMap<PathBuf, Looking>>,
}

impl Probes {
    fn shared() -> &'static Arc<Self> {
        static SHARED: OnceLock<Arc<Probes>> = OnceLock::new();
        SHARED.get_or_init(|| Self::with(crate::places::probe))
    }

    fn with(probe: impl Fn(&Path) -> Result<bool, String> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            probe: Box::new(probe),
            looking: Mutex::default(),
        })
    }

    fn looking(&self) -> MutexGuard<'_, HashMap<PathBuf, Looking>> {
        self.looking.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ask(self: &Arc<Self>, path: PathBuf, sink: Sink) {
        {
            let mut all = self.looking();
            if let Some(looking) = all.get_mut(&path) {
                looking.again.push(sink);
                return;
            }
            all.entry(path.clone()).or_default().sinks.push(sink);
        }
        let probes = Arc::clone(self);
        let about = path.clone();
        let started = std::thread::Builder::new()
            .name("file-explorer-pinned".into())
            .spawn(move || probes.look(&about));
        if let Err(error) = started {
            let refused = Err(error.to_string());
            while self.answer(&path, &refused) {}
        }
    }

    fn look(&self, path: &Path) {
        loop {
            let present = (self.probe)(path);
            if !self.answer(path, &present) {
                return;
            }
        }
    }

    /// Tell everybody waiting; answers whether somebody asked meanwhile.
    fn answer(&self, path: &Path, present: &Result<bool, String>) -> bool {
        let (sinks, more) = {
            let mut all = self.looking();
            let Some(looking) = all.get_mut(path) else {
                return false;
            };
            let again = std::mem::take(&mut looking.again);
            let sinks = std::mem::replace(&mut looking.sinks, again);
            let more = !looking.sinks.is_empty();
            if !more {
                all.remove(path);
            }
            (sinks, more)
        };
        for sink in sinks {
            sink(Found::Probed {
                path: path.to_path_buf(),
                present: present.clone(),
            });
        }
        more
    }
}

#[cfg(test)]
#[path = "pinned_tests.rs"]
mod tests;

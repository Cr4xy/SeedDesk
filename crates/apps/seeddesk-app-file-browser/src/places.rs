//! Sidebar starter places: localized names come from `user-dirs.dirs` and non-existent entries are
//! omitted.
//! A window must never read settings or probe directories synchronously because hung storage would
//! block showing Home; it starts with Home, Computer, and Trash and lets [`discover`] populate the
//! rest asynchronously.

use crate::base_directories::user_dir_in as user_dir;
use crate::explorer_locale as ui;
use crate::widget::WidgetSource;
use crate::widget_source;
pub use seeddesk_app_storage::homes::user_directory;
use seeddesk_app_storage::homes::{user_dirs_document, user_dirs_path as settings_path};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub name: String,
    pub path: PathBuf,
}

const WELL_KNOWN: [(&str, &str); 6] = [
    ("XDG_DESKTOP_DIR", "Desktop"),
    ("XDG_DOCUMENTS_DIR", "Documents"),
    ("XDG_DOWNLOAD_DIR", "Downloads"),
    ("XDG_PICTURES_DIR", "Pictures"),
    ("XDG_MUSIC_DIR", "Music"),
    ("XDG_VIDEOS_DIR", "Videos"),
];

/// The role of the Home place. Each sidebar place keeps a permanent role (`HOME`, `WELL_KNOWN` in
/// display order, [`COMPUTER`], [`TRASH`]) so async discovery or removal never shifts
/// row/held-press targets and two roles sharing a path stay distinct.
pub const HOME: usize = 0;
pub const COMPUTER: usize = WELL_KNOWN.len() + 1;
pub const TRASH: usize = COMPUTER + 1;

const fn well_known_role(index: usize) -> usize {
    index + 1
}

/// The catalogue key a generated place is called by, which follows the
/// window's language; a well-known directory is called what it is called on
/// disk and has none.
pub fn generated_name(role: usize) -> Option<&'static str> {
    match role {
        HOME => Some("Home"),
        COMPUTER => Some("Computer"),
        TRASH => Some("Trash"),
        _ => None,
    }
}

pub const PLACES_DEFINITION: WidgetSource = widget_source!(Definition);

/// Synchronously reads `user-dirs.dirs` and probes every directory for `home`; blocks on hung
/// storage, so window threads must use [`discover`] instead.
pub fn places(home: &Path) -> Vec<Place> {
    build(home, &user_dirs_document(home), |path| path.is_dir())
}

pub fn build(home: &Path, user_dirs: &str, exists: impl Fn(&Path) -> bool) -> Vec<Place> {
    let mut places = vec![Place {
        name: ui::text("Home").to_owned(),
        path: home.to_path_buf(),
    }];
    for (role, path) in candidates(home, user_dirs) {
        if exists(&path) {
            places.push(Place {
                name: well_known_name(role, &path),
                path,
            });
        }
    }
    places.push(Place {
        name: ui::text("Computer").to_owned(),
        path: PathBuf::from("/"),
    });
    places
}

/// Where each well-known directory is looked for, by role, according to one
/// `user-dirs.dirs` document. One that the document puts at home itself is
/// not looked for at all: home is already the first place.
fn candidates(home: &Path, document: &str) -> Vec<(usize, PathBuf)> {
    WELL_KNOWN
        .iter()
        .enumerate()
        .filter_map(|(index, (key, fallback))| {
            let path = user_dir(home, document, key).unwrap_or_else(|| home.join(fallback));
            (path != home).then(|| (well_known_role(index), path))
        })
        .collect()
}

fn well_known_name(role: usize, path: &Path) -> String {
    let fallback = role
        .checked_sub(1)
        .and_then(|index| WELL_KNOWN.get(index))
        .map_or("", |(_, fallback)| *fallback);
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

/// Which window's discovery an answer belongs to. Process-wide, so that an
/// answer can never be mistaken for one to a later window that took over
/// the same event channel.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovered {
    pub scope: PathBuf,
    pub generation: u64,
    pub finding: Finding,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finding {
    /// Result of reading `user-dirs.dirs`: a missing file probes all default directory names,
    /// whereas any `Err` suppresses probing/guessing any directory.
    Settings(Result<Vec<(usize, PathBuf)>, String>),
    Probed {
        role: usize,
        path: PathBuf,
        present: Result<bool, String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovery {
    home: PathBuf,
    generation: u64,
    settings: Settings,
    found: [Found; WELL_KNOWN.len()],
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Settings {
    Reading,
    Read,
    Unreadable(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Found {
    Unknown,
    Checking(PathBuf),
    Present(PathBuf),
    /// Not there; or, without a path, put at home itself by the settings.
    Absent(Option<PathBuf>),
    Failed(PathBuf, String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    Unchanged,
    Changed,
    /// It was about a different path than the one this window waits for,
    /// which means the settings changed after this window read them. Only a
    /// fresh reading of them can say which path is right now.
    Outdated,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    Settings(String),
    Places(Vec<(String, String)>),
}

impl Trouble {
    pub fn message(&self) -> String {
        match self {
            Self::Settings(_) => ui::text("Could not read where your folders are").to_owned(),
            Self::Places(failed) => ui::format(
                "Could not check {names}",
                &[(
                    "names",
                    &failed
                        .iter()
                        .map(|(name, _)| name.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                )],
            ),
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Settings(reason) => reason.clone(),
            Self::Places(failed) => failed
                .iter()
                .map(|(name, reason)| format!("{name}: {reason}"))
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
}

impl Discovery {
    pub fn new(home: PathBuf) -> Self {
        Self {
            home,
            generation: 0,
            settings: Settings::Reading,
            found: std::array::from_fn(|_| Found::Unknown),
        }
    }

    /// Starts a new discovery generation: already-found directories stay shown until contradicted,
    /// while previously failed slots are re-probed.
    pub fn begin(&mut self) -> u64 {
        self.generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        self.settings = Settings::Reading;
        for found in &mut self.found {
            if let Found::Failed(path, _) = found {
                let path = std::mem::take(path);
                *found = Found::Checking(path);
            }
        }
        self.generation
    }

    pub fn apply(&mut self, discovered: Discovered) -> Applied {
        if discovered.scope != self.home || discovered.generation != self.generation {
            return Applied::Unchanged;
        }
        match discovered.finding {
            Finding::Settings(Ok(candidates)) => {
                self.settings = Settings::Read;
                for (index, found) in self.found.iter_mut().enumerate() {
                    let role = well_known_role(index);
                    let next = match candidates.iter().find(|(each, _)| *each == role) {
                        None => Found::Absent(None),
                        Some((_, path)) => match found {
                            // What is already known about the same path
                            // stands until its own answer arrives.
                            Found::Present(known) | Found::Absent(Some(known))
                                if *known == *path =>
                            {
                                continue;
                            }
                            _ => Found::Checking(path.clone()),
                        },
                    };
                    *found = next;
                }
                Applied::Changed
            }
            Finding::Settings(Err(reason)) => {
                self.settings = Settings::Unreadable(reason);
                // Nothing will be looked for in this generation, and nothing
                // is guessed at: a place not yet found stays unshown.
                for found in &mut self.found {
                    if matches!(found, Found::Checking(_)) {
                        *found = Found::Unknown;
                    }
                }
                Applied::Changed
            }
            Finding::Probed {
                role,
                path,
                present,
            } => {
                let Some(found) = role
                    .checked_sub(1)
                    .and_then(|index| self.found.get_mut(index))
                else {
                    return Applied::Unchanged;
                };
                let expected = matches!(
                    found,
                    Found::Checking(known)
                        | Found::Present(known)
                        | Found::Absent(Some(known))
                        | Found::Failed(known, _)
                        if *known == path
                );
                if !expected {
                    return if matches!(found, Found::Checking(_)) {
                        Applied::Outdated
                    } else {
                        Applied::Unchanged
                    };
                }
                let next = match present {
                    Ok(true) => Found::Present(path),
                    Ok(false) => Found::Absent(Some(path)),
                    Err(reason) => Found::Failed(path, reason),
                };
                if *found == next {
                    return Applied::Unchanged;
                }
                *found = next;
                Applied::Changed
            }
        }
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub fn checking(&self) -> bool {
        self.settings == Settings::Reading
            || self
                .found
                .iter()
                .any(|found| matches!(found, Found::Checking(_)))
    }

    pub fn trouble(&self) -> Option<Trouble> {
        if let Settings::Unreadable(reason) = &self.settings {
            return Some(Trouble::Settings(reason.clone()));
        }
        let failed = self
            .found
            .iter()
            .enumerate()
            .filter_map(|(index, found)| match found {
                Found::Failed(path, reason) => Some((
                    well_known_name(well_known_role(index), path),
                    reason.clone(),
                )),
                _ => None,
            })
            .collect::<Vec<_>>();
        (!failed.is_empty()).then_some(Trouble::Places(failed))
    }

    pub fn found(&self) -> Vec<(usize, Place)> {
        self.found
            .iter()
            .enumerate()
            .filter_map(|(index, found)| match found {
                Found::Present(path) => {
                    let role = well_known_role(index);
                    Some((
                        role,
                        Place {
                            name: well_known_name(role, path),
                            path: path.clone(),
                        },
                    ))
                }
                _ => None,
            })
            .collect()
    }
}

/// Where discovery hands what it finds: the asking window's worker channel.
/// It answers false once that window is gone.
pub type Sink = Arc<dyn Fn(Discovered) -> bool + Send + Sync>;

/// At most one thread per (home, slot) so retries wait instead of piling up threads on kernel-hung
/// mounts.
pub fn discover(home: PathBuf, generation: u64, sink: Sink) {
    Lane::shared().discover(home, generation, sink);
}

fn read_settings(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(document) => Ok(document),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error.to_string()),
    }
}

pub(crate) fn probe(path: &Path) -> Result<bool, String> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error.to_string()),
    }
}

/// Every answer for one home, found at once on the calling thread. Test
/// executors use it to finish a fixture's discovery; a window never does.
#[cfg(test)]
pub(crate) fn discover_now(home: &Path, generation: u64) -> Vec<Discovered> {
    let settings = read_settings(&settings_path(home)).map(|document| candidates(home, &document));
    let mut found = vec![Discovered {
        scope: home.to_path_buf(),
        generation,
        finding: Finding::Settings(settings.clone()),
    }];
    for (role, path) in settings.into_iter().flatten() {
        let present = probe(&path);
        found.push(Discovered {
            scope: home.to_path_buf(),
            generation,
            finding: Finding::Probed {
                role,
                path,
                present,
            },
        });
    }
    found
}

/// One piece of discovery work that has a thread of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Settings,
    Place(usize),
}

type Spawn = dyn Fn(Slot, Box<dyn FnOnce() + Send>) -> Result<(), String> + Send + Sync;
type ReadSettings = dyn Fn(&Path) -> Result<String, String> + Send + Sync;
type Probe = dyn Fn(&Path) -> Result<bool, String> + Send + Sync;

struct Lane {
    read: Box<ReadSettings>,
    probe: Box<Probe>,
    spawn: Box<Spawn>,
    scopes: Mutex<HashMap<PathBuf, Scope>>,
}

/// The work under way for one home: at most one settings read and one look
/// at each well-known directory, and at most one newer piece waiting behind
/// each.
#[derive(Default)]
struct Scope {
    settings: Work,
    places: [Work; WELL_KNOWN.len()],
}

impl Scope {
    fn work(&mut self, slot: Slot) -> &mut Work {
        match slot {
            Slot::Settings => &mut self.settings,
            Slot::Place(index) => &mut self.places[index],
        }
    }

    fn idle(&self) -> bool {
        std::iter::once(&self.settings)
            .chain(&self.places)
            .all(|work| work.active.is_none() && work.pending.is_none())
    }
}

#[derive(Default)]
struct Work {
    active: Option<Job>,
    pending: Option<Job>,
}

impl Work {
    fn admit(&mut self, path: PathBuf, waiter: Waiter) -> bool {
        if let Some(job) = self.active.as_mut().filter(|job| job.path == path) {
            job.waiters.push(waiter);
            return false;
        }
        if let Some(job) = self.pending.as_mut().filter(|job| job.path == path) {
            job.waiters.push(waiter);
            return false;
        }
        if self.active.is_some() {
            // The newest path replaces the one that was waiting. Whoever
            // waited for that one hears about this one instead, which tells
            // them their reading of the settings is out of date.
            let mut waiters = self.pending.take().map_or_else(Vec::new, |job| job.waiters);
            waiters.push(waiter);
            self.pending = Some(Job { path, waiters });
            return false;
        }
        self.active = Some(Job {
            path,
            waiters: vec![waiter],
        });
        true
    }
}

struct Job {
    path: PathBuf,
    waiters: Vec<Waiter>,
}

#[derive(Clone)]
struct Waiter {
    generation: u64,
    sink: Sink,
}

enum Answer {
    Settings(Result<String, String>),
    Place(usize, Result<bool, String>),
}

impl Lane {
    fn shared() -> &'static Arc<Self> {
        static SHARED: OnceLock<Arc<Lane>> = OnceLock::new();
        SHARED.get_or_init(|| {
            Arc::new(Self {
                read: Box::new(read_settings),
                probe: Box::new(probe),
                spawn: Box::new(|_: Slot, work: Box<dyn FnOnce() + Send>| {
                    std::thread::Builder::new()
                        .name("file-explorer-places".into())
                        .spawn(work)
                        .map(drop)
                        .map_err(|error| error.to_string())
                }),
                scopes: Mutex::default(),
            })
        })
    }

    fn discover(self: &Arc<Self>, home: PathBuf, generation: u64, sink: Sink) {
        let path = settings_path(&home);
        self.admit(home, Slot::Settings, path, Waiter { generation, sink });
    }

    fn admit(self: &Arc<Self>, scope: PathBuf, slot: Slot, path: PathBuf, waiter: Waiter) {
        let start = self
            .scopes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(scope.clone())
            .or_default()
            .work(slot)
            .admit(path, waiter);
        if start {
            self.start(scope, slot);
        }
    }

    fn start(self: &Arc<Self>, scope: PathBuf, slot: Slot) {
        let lane = Arc::clone(self);
        let worker_scope = scope.clone();
        let Err(error) = (self.spawn)(slot, Box::new(move || lane.run(&worker_scope, slot))) else {
            return;
        };
        let reason = ui::format(
            "Could not start the background check: {error}",
            &[("error", &error)],
        );
        let jobs = {
            let mut scopes = self.scopes.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(state) = scopes.get_mut(&scope) else {
                return;
            };
            let work = state.work(slot);
            let jobs = work
                .active
                .take()
                .into_iter()
                .chain(work.pending.take())
                .collect::<Vec<_>>();
            if state.idle() {
                scopes.remove(&scope);
            }
            jobs
        };
        for job in jobs {
            let answer = match slot {
                Slot::Settings => Answer::Settings(Err(reason.clone())),
                Slot::Place(index) => Answer::Place(index, Err(reason.clone())),
            };
            self.answer(&scope, &job.path, &answer, job.waiters);
        }
    }

    fn run(self: &Arc<Self>, scope: &Path, slot: Slot) {
        loop {
            let path = {
                let mut scopes = self.scopes.lock().unwrap_or_else(PoisonError::into_inner);
                scopes
                    .get_mut(scope)
                    .and_then(|state| state.work(slot).active.as_ref().map(|job| job.path.clone()))
            };
            let Some(path) = path else {
                return;
            };
            let answer = match slot {
                Slot::Settings => Answer::Settings((self.read)(&path)),
                Slot::Place(index) => Answer::Place(index, (self.probe)(&path)),
            };
            let (waiters, more) = {
                let mut scopes = self.scopes.lock().unwrap_or_else(PoisonError::into_inner);
                let Some(state) = scopes.get_mut(scope) else {
                    return;
                };
                let work = state.work(slot);
                let finished = work.active.take();
                work.active = work.pending.take();
                let more = work.active.is_some();
                if state.idle() {
                    scopes.remove(scope);
                }
                (finished.map_or_else(Vec::new, |job| job.waiters), more)
            };
            self.answer(scope, &path, &answer, waiters);
            if !more {
                return;
            }
        }
    }

    fn answer(self: &Arc<Self>, scope: &Path, path: &Path, answer: &Answer, waiters: Vec<Waiter>) {
        for waiter in waiters {
            match answer {
                Answer::Settings(document) => {
                    let candidates = document
                        .as_ref()
                        .map(|document| candidates(scope, document))
                        .map_err(Clone::clone);
                    let heard = (waiter.sink)(Discovered {
                        scope: scope.to_path_buf(),
                        generation: waiter.generation,
                        finding: Finding::Settings(candidates.clone()),
                    });
                    if !heard {
                        continue;
                    }
                    for (role, candidate) in candidates.into_iter().flatten() {
                        self.admit(
                            scope.to_path_buf(),
                            Slot::Place(role - 1),
                            candidate,
                            waiter.clone(),
                        );
                    }
                }
                Answer::Place(index, present) => {
                    let _ = (waiter.sink)(Discovered {
                        scope: scope.to_path_buf(),
                        generation: waiter.generation,
                        finding: Finding::Probed {
                            role: well_known_role(*index),
                            path: path.to_path_buf(),
                            present: present.clone(),
                        },
                    });
                }
            }
        }
    }
}

pub use seeddesk_app_storage::homes::home;

#[cfg(test)]
use seeddesk_app_storage::homes::home_named;
/// This session's home directory, or `None` if unset. Apps storing documents under home must use
/// this instead of [`home`], which falls back to `/` when home is missing and would otherwise cause
/// writes under `/`.
pub use seeddesk_app_storage::homes::session_home;

#[cfg(test)]
mod tests {
    use super::{build, home, places, Place};
    use std::path::{Path, PathBuf};

    fn german() -> &'static str {
        "# This file is written by xdg-user-dirs-update\n\
         XDG_DESKTOP_DIR=\"$HOME/Schreibtisch\"\n\
         XDG_DOWNLOAD_DIR=\"$HOME/Downloads\"\n\
         XDG_DOCUMENTS_DIR=\"$HOME/Dokumente\"\n\
         XDG_PICTURES_DIR=\"$HOME/Bilder\"\n\
         XDG_MUSIC_DIR=\"$HOME/Musik\"\n\
         XDG_VIDEOS_DIR=\"$HOME/Videos\"\n"
    }

    #[test]
    fn the_list_starts_at_home_and_ends_at_the_whole_machine() {
        let list = build(Path::new("/home/seeddesk"), "", |_| true);
        assert_eq!(list.first().expect("home").name, "Home");
        assert_eq!(
            list.first().expect("home").path,
            PathBuf::from("/home/seeddesk")
        );
        let last = list.last().expect("the whole machine");
        assert_eq!(last.name, "Computer");
        assert_eq!(last.path, PathBuf::from("/"));
    }

    #[test]
    fn directories_are_called_what_this_machine_calls_them() {
        let list = build(Path::new("/home/seeddesk"), german(), |_| true);
        assert_eq!(
            place_names(&list),
            vec![
                "Home",
                "Schreibtisch",
                "Dokumente",
                "Downloads",
                "Bilder",
                "Musik",
                "Videos",
                "Computer",
            ]
        );
        assert_eq!(
            list[4].path,
            PathBuf::from("/home/seeddesk/Bilder"),
            "and the name is the directory that is really there"
        );
    }

    #[test]
    fn a_machine_that_names_none_falls_back_to_the_usual_names() {
        let list = build(Path::new("/home/seeddesk"), "", |_| true);
        assert_eq!(
            place_names(&list),
            vec![
                "Home",
                "Desktop",
                "Documents",
                "Downloads",
                "Pictures",
                "Music",
                "Videos",
                "Computer",
            ]
        );
    }

    #[test]
    fn a_directory_that_is_not_there_is_not_offered() {
        let list = build(Path::new("/home/seeddesk"), german(), |path| {
            path.ends_with("Bilder")
        });
        assert_eq!(place_names(&list), vec!["Home", "Bilder", "Computer"]);
    }

    #[test]
    fn a_directory_that_is_home_itself_is_not_listed_twice() {
        let document = "XDG_DESKTOP_DIR=\"$HOME/\"\n";
        let home = PathBuf::from("/home/seeddesk");
        let list = build(&home, document, |_| true);
        assert_eq!(list.iter().filter(|place| place.path == home).count(), 1);
    }

    #[test]
    fn a_line_this_reader_does_not_understand_is_left_to_the_fallback() {
        let document = "XDG_PICTURES_DIR=\"$(echo /tmp)\"\n\
                        # XDG_MUSIC_DIR=\"$HOME/Nope\"\n\
                        XDG_VIDEOS_DIR=\"/data/Filme\"\n";
        let list = build(Path::new("/home/seeddesk"), document, |_| true);
        let by_name = |name: &str| {
            list.iter()
                .find(|place| place.name == name)
                .map(|place| place.path.clone())
        };
        assert_eq!(
            by_name("Pictures"),
            Some(PathBuf::from("/home/seeddesk/Pictures"))
        );
        assert_eq!(
            by_name("Music"),
            Some(PathBuf::from("/home/seeddesk/Music"))
        );
        assert_eq!(by_name("Filme"), Some(PathBuf::from("/data/Filme")));
    }

    #[test]
    fn this_sessions_home_is_an_absolute_directory() {
        assert!(home().is_absolute());
        assert!(!places(&home()).is_empty());
    }

    #[test]
    fn a_session_names_a_home_only_with_an_absolute_path() {
        assert_eq!(
            super::home_named(Some("/home/jane".into())),
            Some(PathBuf::from("/home/jane"))
        );
        for unusable in [None, Some(""), Some("home/jane")] {
            assert_eq!(
                super::home_named(unusable.map(Into::into)),
                None,
                "{unusable:?} is no home, and no stand-in for one either"
            );
        }
    }

    fn place_names(list: &[Place]) -> Vec<&str> {
        list.iter().map(|place| place.name.as_str()).collect()
    }

    use super::{
        read_settings, Applied, Discovered, Discovery, Finding, Lane, Sink, Slot, Trouble,
    };
    use std::sync::{Arc, Mutex};

    fn answer(home: &Path, generation: u64, finding: Finding) -> Discovered {
        Discovered {
            scope: home.to_path_buf(),
            generation,
            finding,
        }
    }

    fn probed(home: &Path, generation: u64, role: usize, path: &str, present: bool) -> Discovered {
        answer(
            home,
            generation,
            Finding::Probed {
                role,
                path: PathBuf::from(path),
                present: Ok(present),
            },
        )
    }

    fn settings(home: &Path, generation: u64, named: &[(usize, &str)]) -> Discovered {
        answer(
            home,
            generation,
            Finding::Settings(Ok(named
                .iter()
                .map(|(role, path)| (*role, PathBuf::from(path)))
                .collect())),
        )
    }

    fn found(discovery: &Discovery) -> Vec<(usize, String, PathBuf)> {
        discovery
            .found()
            .into_iter()
            .map(|(role, place)| (role, place.name, place.path))
            .collect()
    }

    #[test]
    fn answers_in_any_order_build_the_same_places_and_stale_ones_change_nothing() {
        let home = Path::new("/home/jane");
        let mut discovery = Discovery::new(home.to_path_buf());
        let first = discovery.begin();
        assert!(discovery.checking());
        assert!(discovery.found().is_empty(), "nothing is guessed at");
        // A look cannot be taken before the settings saying where to look.
        assert_eq!(
            discovery.apply(probed(home, first, 2, "/home/jane/Dokumente", true)),
            Applied::Unchanged
        );
        assert_eq!(
            discovery.apply(settings(
                home,
                first,
                &[(2, "/home/jane/Dokumente"), (4, "/home/jane/Bilder")]
            )),
            Applied::Changed
        );
        assert!(discovery.checking());
        // The later directory answers first; the list keeps its own order.
        discovery.apply(probed(home, first, 4, "/home/jane/Bilder", true));
        assert_eq!(found(&discovery)[0].0, 4);
        discovery.apply(probed(home, first, 2, "/home/jane/Dokumente", true));
        assert!(!discovery.checking());
        assert_eq!(
            found(&discovery),
            vec![
                (2, "Dokumente".into(), PathBuf::from("/home/jane/Dokumente")),
                (4, "Bilder".into(), PathBuf::from("/home/jane/Bilder")),
            ]
        );
        let second = discovery.begin();
        assert_ne!(first, second);
        let before = discovery.clone();
        for stale in [
            probed(home, first, 2, "/home/jane/Dokumente", false),
            settings(home, first, &[]),
            settings(Path::new("/home/other"), second, &[]),
        ] {
            assert_eq!(discovery.apply(stale), Applied::Unchanged);
        }
        assert_eq!(discovery, before);
        assert_eq!(
            found(&before).len(),
            2,
            "found places stay while looking again"
        );
    }

    #[test]
    fn two_roles_on_one_path_are_two_places() {
        let home = Path::new("/home/jane");
        let mut discovery = Discovery::new(home.to_path_buf());
        let generation = discovery.begin();
        discovery.apply(settings(
            home,
            generation,
            &[(2, "/data/Ablage"), (3, "/data/Ablage")],
        ));
        discovery.apply(probed(home, generation, 3, "/data/Ablage", true));
        discovery.apply(probed(home, generation, 2, "/data/Ablage", true));
        assert_eq!(
            found(&discovery),
            vec![
                (2, "Ablage".into(), PathBuf::from("/data/Ablage")),
                (3, "Ablage".into(), PathBuf::from("/data/Ablage")),
            ]
        );
    }

    #[test]
    fn unreadable_settings_are_trouble_and_never_the_usual_names() {
        let home = Path::new("/home/jane");
        let mut discovery = Discovery::new(home.to_path_buf());
        let generation = discovery.begin();
        discovery.apply(answer(
            home,
            generation,
            Finding::Settings(Err("Input/output error".into())),
        ));
        assert!(!discovery.checking());
        assert!(discovery.found().is_empty());
        let trouble = discovery.trouble().expect("the failure is shown");
        assert_eq!(trouble, Trouble::Settings("Input/output error".into()));
        assert_eq!(trouble.message(), "Could not read where your folders are");
        assert_eq!(trouble.detail(), "Input/output error");
        discovery.begin();
        assert!(discovery.trouble().is_none());
        assert!(discovery.checking());
    }

    #[test]
    fn a_directory_that_cannot_be_looked_at_is_named_in_the_trouble() {
        let home = Path::new("/home/jane");
        let mut discovery = Discovery::new(home.to_path_buf());
        let generation = discovery.begin();
        discovery.apply(settings(home, generation, &[(2, "/remote/Dokumente")]));
        discovery.apply(answer(
            home,
            generation,
            Finding::Probed {
                role: 2,
                path: PathBuf::from("/remote/Dokumente"),
                present: Err("Transport endpoint is not connected".into()),
            },
        ));
        let trouble = discovery.trouble().expect("the failure is shown");
        assert_eq!(trouble.message(), "Could not check Dokumente");
        assert_eq!(
            trouble.detail(),
            "Dokumente: Transport endpoint is not connected"
        );
        assert!(discovery.found().is_empty());
    }

    #[test]
    fn an_answer_for_a_path_this_window_does_not_wait_for_asks_for_a_new_reading() {
        let home = Path::new("/home/jane");
        let mut discovery = Discovery::new(home.to_path_buf());
        let generation = discovery.begin();
        discovery.apply(settings(home, generation, &[(2, "/remote/Dokumente")]));
        assert_eq!(
            discovery.apply(probed(home, generation, 2, "/home/jane/Dokumente", true)),
            Applied::Outdated
        );
        assert!(discovery.found().is_empty());
    }

    #[test]
    fn missing_settings_name_nothing_and_unreadable_ones_are_errors() {
        let scratch = crate::test_support::Directory::new("places-settings");
        assert_eq!(
            read_settings(&scratch.path.join("user-dirs.dirs")),
            Ok(String::new())
        );
        // A directory where the document should be cannot be read as one.
        assert!(read_settings(&scratch.path).is_err());
    }

    type Queued = Arc<Mutex<Vec<(Slot, Box<dyn FnOnce() + Send>)>>>;

    /// A discovery lane whose threads are closures the test runs itself, in
    /// the order it chooses, with the settings and every look answered from
    /// the test's own values.
    struct Harness {
        lane: Arc<Lane>,
        queued: Queued,
        spawned: Arc<Mutex<Vec<Slot>>>,
        document: Arc<Mutex<String>>,
        heard: Arc<Mutex<Vec<Discovered>>>,
    }

    impl Harness {
        fn new(threads: bool) -> Self {
            let queued: Queued = Arc::default();
            let spawned: Arc<Mutex<Vec<Slot>>> = Arc::default();
            let document = Arc::new(Mutex::new(
                "XDG_DOCUMENTS_DIR=\"/remote/Dokumente\"\n".to_owned(),
            ));
            let (queue, count, read) = (
                Arc::clone(&queued),
                Arc::clone(&spawned),
                Arc::clone(&document),
            );
            let lane = Arc::new(Lane {
                read: Box::new(move |_: &Path| -> Result<String, String> {
                    Ok(read.lock().unwrap().clone())
                }),
                probe: Box::new(|path: &Path| -> Result<bool, String> {
                    Ok(!path.starts_with("/remote"))
                }),
                spawn: Box::new(
                    move |slot: Slot, work: Box<dyn FnOnce() + Send>| -> Result<(), String> {
                        if !threads {
                            return Err("no more threads".into());
                        }
                        count.lock().unwrap().push(slot);
                        queue.lock().unwrap().push((slot, work));
                        Ok(())
                    },
                ),
                scopes: Mutex::default(),
            });
            Self {
                lane,
                queued,
                spawned,
                document,
                heard: Arc::default(),
            }
        }

        fn sink(&self) -> Sink {
            let heard = Arc::clone(&self.heard);
            Arc::new(move |discovered: Discovered| {
                heard.lock().unwrap().push(discovered);
                true
            })
        }

        fn ask(&self, generation: u64) {
            self.lane
                .discover(PathBuf::from("/home/jane"), generation, self.sink());
        }

        fn run(&self, slot: Slot) {
            let work = {
                let mut queued = self.queued.lock().unwrap();
                let index = queued
                    .iter()
                    .position(|(each, _)| *each == slot)
                    .expect("a thread for that slot");
                queued.remove(index).1
            };
            work();
        }

        fn started(&self, slot: Slot) -> usize {
            self.spawned
                .lock()
                .unwrap()
                .iter()
                .filter(|each| **each == slot)
                .count()
        }

        fn heard(&self) -> Vec<Discovered> {
            std::mem::take(&mut *self.heard.lock().unwrap())
        }

        fn documents(&self) -> Vec<(u64, PathBuf)> {
            self.heard()
                .into_iter()
                .filter_map(|discovered| match discovered.finding {
                    Finding::Probed { role: 2, path, .. } => Some((discovered.generation, path)),
                    _ => None,
                })
                .collect()
        }
    }

    const DOCUMENTS: Slot = Slot::Place(1);

    #[test]
    fn retry_while_a_look_is_held_starts_nothing_and_answers_both() {
        let harness = Harness::new(true);
        harness.ask(1);
        assert_eq!(harness.started(Slot::Settings), 1);
        harness.run(Slot::Settings);
        assert!(matches!(
            harness.heard()[0].finding,
            Finding::Settings(Ok(_))
        ));
        for index in 0..6 {
            assert_eq!(harness.started(Slot::Place(index)), 1);
        }
        // Everything answers except Documents, whose storage is held.
        for index in [0, 2, 3, 4, 5] {
            harness.run(Slot::Place(index));
        }
        assert_eq!(harness.heard().len(), 5);
        harness.ask(2);
        harness.run(Slot::Settings);
        assert_eq!(
            harness.started(DOCUMENTS),
            1,
            "a retry waits for the held look rather than starting another"
        );
        assert_eq!(
            harness.started(Slot::Place(0)),
            2,
            "a finished one looks again"
        );
        harness.run(DOCUMENTS);
        assert_eq!(
            harness.documents(),
            vec![
                (1, PathBuf::from("/remote/Dokumente")),
                (2, PathBuf::from("/remote/Dokumente")),
            ]
        );
    }

    #[test]
    fn a_newer_path_waits_behind_a_held_look_without_another_thread() {
        let harness = Harness::new(true);
        harness.ask(1);
        harness.run(Slot::Settings);
        harness.heard();
        *harness.document.lock().unwrap() = "XDG_DOCUMENTS_DIR=\"$HOME/Dokumente\"\n".into();
        for generation in [2, 3] {
            harness.ask(generation);
            harness.run(Slot::Settings);
        }
        assert_eq!(harness.started(DOCUMENTS), 1);
        harness.heard();
        // The held thread answers what it was asked, then goes on to the
        // newest path for the same directory.
        harness.run(DOCUMENTS);
        assert_eq!(
            harness.documents(),
            vec![
                (1, PathBuf::from("/remote/Dokumente")),
                (2, PathBuf::from("/home/jane/Dokumente")),
                (3, PathBuf::from("/home/jane/Dokumente")),
            ]
        );
        assert_eq!(harness.started(DOCUMENTS), 1);
        for index in [0, 2, 3, 4, 5] {
            harness.run(Slot::Place(index));
        }
        assert!(
            harness.lane.scopes.lock().unwrap().is_empty(),
            "nothing is kept once every look has answered"
        );
    }

    #[test]
    fn a_thread_that_cannot_start_is_reported_to_whoever_waits() {
        let harness = Harness::new(false);
        harness.ask(1);
        let heard = harness.heard();
        let [Discovered {
            finding: Finding::Settings(Err(reason)),
            generation: 1,
            ..
        }] = heard.as_slice()
        else {
            panic!("the failure is reported: {heard:?}");
        };
        assert!(reason.contains("no more threads"), "{reason}");
        assert!(harness.lane.scopes.lock().unwrap().is_empty());
    }
}

//! Maps untrusted window identities (`app_id`/`WM_CLASS`) and installed `.desktop` entries to
//! names, icons, and launcher entries.
//! Window identities only touch the filesystem via `safe_lookup_name` (rejecting traversal/absolute
//! paths), and the initial scan starts at session-home handshake to keep cold I/O out of bounded
//! input exchanges.

use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        mpsc::{sync_channel, Receiver, TryRecvError},
        Arc,
    },
    thread,
    time::SystemTime,
};

use seeddesk_core::{
    desktop_protocol::SEEDDESK_DESKTOP_IDENTITY,
    window_menu_protocol::{valid_window_menu_label, MAX_WINDOW_MENU_ENTRIES},
};

pub mod autostart;
pub mod installed_source;
pub mod occupancy;

const ENTRY_SUBDIRECTORY: &str = "applications";

/// Freedesktop fallback data dirs; used in practice because the broker starts each generation with
/// an empty environment.
const DEFAULT_DATA_DIRECTORIES: &[&str] = &["/usr/local/share", "/usr/share"];
const DEFAULT_HOME_DATA_DIRECTORY: &str = ".local/share";
const HOME_FLATPAK_DATA_DIRECTORY: &str = ".local/share/flatpak/exports/share";
const SYSTEM_FLATPAK_DATA_DIRECTORY: &str = "/var/lib/flatpak/exports/share";
/// Where snapd exports the desktop entries and icons of installed snaps. It is
/// the last root, so a package installed natively keeps precedence over a snap
/// of the same name.
const SNAP_DATA_DIRECTORY: &str = "/var/lib/snapd/desktop";
const DEFAULT_CONFIG_DIRECTORIES: &[&str] = &["/etc/xdg"];
const DEFAULT_HOME_CONFIG_DIRECTORY: &str = ".config";

type DirectoryStamps = Vec<(PathBuf, Option<SystemTime>)>;

/// One watch fd per catalog capped at the scan budget, registered on the scan worker before reading
/// inputs.
/// Polling only drains the bounded kernel queue without filesystem walks, sleeping workers, or
/// per-frame stats.
struct CatalogWatch {
    descriptor: OwnedFd,
    scopes: HashMap<i32, Vec<WatchScope>>,
    dirty: std::cell::Cell<bool>,
}

enum WatchScope {
    Entries,
    Child(Vec<u8>),
}

impl CatalogWatch {
    fn new() -> Option<Self> {
        let descriptor = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        (descriptor >= 0).then(|| Self {
            descriptor: unsafe { OwnedFd::from_raw_fd(descriptor) },
            scopes: HashMap::new(),
            dirty: std::cell::Cell::new(false),
        })
    }

    /// Missing roots watch their nearest existing ancestor, restricted to the
    /// next component of the declared root. Creating it causes one rescan to
    /// move the watch inward. Unrelated files in the ancestor do no work.
    fn directory(&mut self, path: &Path) -> Option<()> {
        self.directory_with_entry(path, None)
    }

    /// Watch both replacement of the named table and writes through its current
    /// inode. Missing parents retain the same nearest-ancestor re-arm rule.
    fn file(&mut self, path: &Path) -> Option<()> {
        self.directory_with_entry(path.parent()?, Some(path.file_name()?.as_bytes()))?;
        if self.add(path, WatchScope::Entries).is_some()
            || matches!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ENOENT | libc::ENOTDIR)
            )
        {
            Some(())
        } else {
            None
        }
    }

    fn directory_with_entry(&mut self, path: &Path, entry: Option<&[u8]>) -> Option<()> {
        let mut ancestor = path;
        loop {
            let scope = if ancestor == path {
                entry.map_or(WatchScope::Entries, |name| WatchScope::Child(name.to_vec()))
            } else {
                WatchScope::Child(
                    path.strip_prefix(ancestor)
                        .ok()?
                        .components()
                        .next()?
                        .as_os_str()
                        .as_bytes()
                        .to_vec(),
                )
            };
            if self.add(ancestor, scope).is_some() {
                return Some(());
            }
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::ENOENT | libc::ENOTDIR) => ancestor = ancestor.parent()?,
                _ => return None,
            }
        }
    }

    fn add(&mut self, path: &Path, scope: WatchScope) -> Option<()> {
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let watch = unsafe {
            libc::inotify_add_watch(
                self.descriptor.as_raw_fd(),
                path.as_ptr(),
                libc::IN_CLOSE_WRITE
                    | libc::IN_CREATE
                    | libc::IN_DELETE
                    | libc::IN_MOVED_FROM
                    | libc::IN_MOVED_TO
                    | libc::IN_ATTRIB
                    | libc::IN_DELETE_SELF
                    | libc::IN_MOVE_SELF,
            )
        };
        if watch < 0 {
            return None;
        }
        self.scopes.entry(watch).or_default().push(scope);
        Some(())
    }

    fn relevant(&self, watch: i32, mask: u32, name: &[u8]) -> bool {
        if mask & libc::IN_Q_OVERFLOW != 0 {
            return true;
        }
        self.scopes.get(&watch).is_some_and(|scopes| {
            // Empty inotify name covers watch loss (e.g. IN_IGNORED) so it invalidates and re-arms
            // on rescan.
            name.is_empty()
                || scopes.iter().any(|scope| match scope {
                    WatchScope::Entries => {
                        mask & libc::IN_ISDIR != 0 || name.ends_with(b".desktop")
                    }
                    WatchScope::Child(child) => child == name,
                })
        })
    }

    fn changed(&self) -> bool {
        // Keep invalidation until the index is replaced, including when a
        // scan worker could not start or disconnected without publishing.
        if !self.dirty.get() {
            self.dirty.set(self.drain_changes());
        }
        self.dirty.get()
    }

    /// Transfer retry ownership to INVALIDATION. Later events on the same
    /// watch must still fence a scan that is already in flight.
    fn take_changes(&self) -> bool {
        let changed = self.changed();
        self.dirty.set(false);
        changed
    }

    fn drain_changes(&self) -> bool {
        let mut changed = false;
        let mut buffer = [0_u8; 8192];
        // Bounded drain coalesces storms; any rescan creates a fresh inotify descriptor.
        for _ in 0..4 {
            let count = unsafe {
                libc::read(
                    self.descriptor.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                )
            };
            if count < 0 {
                return changed
                    || std::io::Error::last_os_error().kind() != std::io::ErrorKind::WouldBlock;
            }
            if count == 0 {
                return true;
            }
            let mut offset = 0;
            while offset + std::mem::size_of::<libc::inotify_event>() <= count as usize {
                // inotify records need not align with this byte buffer.
                let event = unsafe {
                    std::ptr::read_unaligned(
                        buffer.as_ptr().add(offset).cast::<libc::inotify_event>(),
                    )
                };
                let start = offset + std::mem::size_of::<libc::inotify_event>();
                let end = start + event.len as usize;
                if end > count as usize {
                    return true;
                }
                let name = &buffer[start..end];
                let name = &name[..name
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(name.len())];
                changed |= self.relevant(event.wd, event.mask, name);
                offset = end;
            }
        }
        true
    }
}
struct FreshnessWorker {
    requests: std::sync::mpsc::Sender<(u64, DirectoryStamps)>,
    results: Receiver<(u64, bool)>,
}

#[derive(Default)]
struct Freshness {
    worker: Option<FreshnessWorker>,
    waiting: Option<u64>,
    terminal: Option<(u64, bool)>,
}

impl Freshness {
    fn poll(&mut self) -> bool {
        let received = self.worker.as_ref().map(|worker| worker.results.try_recv());
        match received {
            Some(Ok((revision, changed))) => {
                self.waiting = None;
                if revision == catalog_revision() {
                    self.terminal = Some((revision, changed));
                    return changed;
                }
            }
            Some(Err(TryRecvError::Disconnected)) => {
                self.worker = None;
                self.waiting = None;
            }
            _ => {}
        }
        false
    }

    fn answer(&self) -> Option<bool> {
        self.terminal
            .filter(|(revision, _)| *revision == catalog_revision())
            .map(|(_, changed)| changed)
    }

    fn request(
        &mut self,
        directories: &[(PathBuf, Option<SystemTime>)],
        catalog_read: bool,
    ) -> Option<bool> {
        self.request_with_fallback(directories, catalog_read, true)
    }

    fn request_with_fallback(
        &mut self,
        directories: &[(PathBuf, Option<SystemTime>)],
        catalog_read: bool,
        synchronous_fallback: bool,
    ) -> Option<bool> {
        if directories.is_empty() {
            self.terminal = Some((catalog_revision(), false));
            return Some(false);
        }
        if !catalog_read && self.answer().is_some() {
            return self.answer();
        }
        if self.waiting.is_some() {
            return self.answer();
        }
        let revision = catalog_revision();
        if self.worker.is_none() && (cfg!(test) || !seeddesk_core::clock::behaviour_is_real()) {
            let changed = directories_changed(directories);
            self.terminal = Some((revision, changed));
            return Some(changed);
        }
        if self.worker.is_none() {
            let (requests, incoming) = std::sync::mpsc::channel::<(u64, DirectoryStamps)>();
            let (answers, results) = sync_channel(1);
            let started = thread::Builder::new()
                .name("seeddesk-program-stamps".into())
                .spawn(move || {
                    while let Ok((revision, directories)) = incoming.recv() {
                        if answers
                            .send((revision, directories_changed(&directories)))
                            .is_err()
                        {
                            break;
                        }
                    }
                });
            if started.is_err() {
                if !synchronous_fallback {
                    return None;
                }
                // Preserve the prefetch's existing no-worker fallback.
                let changed = directories_changed(directories);
                self.terminal = Some((revision, changed));
                return Some(changed);
            }
            self.worker = Some(FreshnessWorker { requests, results });
        }
        if self
            .worker
            .as_ref()
            .unwrap()
            .requests
            .send((revision, directories.to_vec()))
            .is_err()
        {
            self.worker = None;
            return None;
        }
        self.waiting = Some(revision);
        self.answer()
    }
}

thread_local! { static FRESHNESS: RefCell<Freshness> = RefCell::new(Freshness::default()); }

fn check_directories(
    directories: &[(PathBuf, Option<SystemTime>)],
    catalog_read: bool,
) -> Option<bool> {
    FRESHNESS.with(|held| held.borrow_mut().request(directories, catalog_read))
}

thread_local! { static CATALOG_REVISION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) }; }
pub fn catalog_revision() -> u64 {
    CATALOG_REVISION.with(std::cell::Cell::get)
}

thread_local! {
    /// Session home from the broker handshake; read here rather than `HOME` because the broker
    /// starts generations with an empty environment and owns session identity.
    static SESSION_HOME: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

pub fn adopt_session_home(session_home: &Path) {
    INVALIDATION.with(|held| held.set(CatalogInvalidation::default()));
    SESSION_HOME.with(|home| *home.borrow_mut() = Some(session_home.to_path_buf()));
    FRESHNESS.with(|check| *check.borrow_mut() = Freshness::default());
    // Whatever was scanned before the session was named was scanned without
    // the user's own directory, so it is thrown away rather than kept.
    INDEX.with(|index| *index.borrow_mut() = None);
    ANSWERS.with(|answers| answers.borrow_mut().clear());
    CATALOG.with(|catalog| *catalog.borrow_mut() = None);
    LAUNCHES.with(|launches| launches.borrow_mut().clear());
    let directories = entry_directories();
    // Finish initial scan synchronously under deterministic test clock to avoid thread-timing races
    // in UI tests.
    if !seeddesk_core::clock::behaviour_is_real() {
        install_synchronous_index(scan_with_context(
            &directories,
            &program_search_path(),
            &data_directories(),
        ));
        return;
    }
    PREFETCH.with(|prefetch| {
        *prefetch.borrow_mut() = begin_catalog_prefetch(directories, program_search_path());
    });
}

/// Scan cap well above typical desktops (a few hundred entries) so script-populated directories
/// cannot blow shell frame time.
const MAX_SCANNED_ENTRIES: usize = 4096;

/// How deep under one `applications` directory the scan goes. The entry
/// specification allows subdirectories, naming the entry by its path, and one
/// level is as deep as any real installation puts them.
const MAX_SCAN_DEPTH: usize = 2;

/// System search path following `.local/bin`; must stay in sync with `program_search_path_suffix`
/// rather than reading this process's env so menus never offer binaries a launched app cannot
/// resolve, with `/snap/bin` last per snapd's login profile.
const PROGRAM_SEARCH_PATH: &[&str] = &[
    "/usr/local/sbin",
    "/usr/local/bin",
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
    "/snap/bin",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    /// What to call it: the desktop entry's own `Name` where there is one, and
    /// otherwise the declared identity made readable.
    pub name: String,
    /// True when an installed desktop entry supplied `name`; otherwise `name` is synthesized from
    /// the window ID (e.g. `sun-awt-X11-XFramePeer` -> "Sun Awt X11 XFramePeer"), so the window
    /// title is preferable.
    pub named: bool,
    /// Best-first icon-theme lookup candidates, because the desktop entry and the window identity
    /// may name different icons.
    pub icon_names: Vec<String>,
}

/// Menu-ready desktop entry with `command` pre-split/stripped and `search` pre-lowercased once per
/// scan so per-keystroke filtering does no parsing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Application {
    pub name: String,
    /// The one line under that name: the entry's `GenericName`, and its
    /// `Comment` when it states no generic name. Empty when it states neither.
    pub detail: String,
    pub icon: String,
    pub categories: Vec<String>,
    /// Everything a typed query is matched against, lowercased and joined:
    /// the name, the generic name, the comment, the declared keywords, and the
    /// program the command line starts.
    pub search: String,
    /// The command line, already split into arguments. The first is the
    /// program, named absolutely or looked for on the system search path.
    pub command: Vec<String>,
    /// Case-preserving relative path under the applications dir without `.desktop` (unlike
    /// association tables, which keep `.desktop`); used for xdg activation and D-Bus service names.
    pub desktop_id: String,
    /// The selected desktop file, retained independently of its lookup ID for `%k`.
    pub desktop_file: Option<PathBuf>,
    /// The standard application bus name when this entry requests D-Bus
    /// activation. A valid D-Bus-activatable entry does not need an `Exec`:
    /// its desktop-file identity is the service identity.
    pub dbus_name: Option<String>,
    pub terminal: bool,
    /// The absolute working directory requested by `Path`, if any. A launch
    /// must enter it successfully before executing the command.
    pub directory: Option<PathBuf>,
    /// Extra launches from the entry's `Actions` key, in declared order.
    pub actions: Vec<ApplicationAction>,
    /// Raw `Exec` line with field codes intact (empty if D-Bus-only); kept alongside `command` so
    /// file-opening launches know placeholder position and path-vs-URI format.
    pub exec: String,
    /// The MIME types the entry says the program opens, lowercased, in the
    /// order the entry lists them. Empty for a program that claims none.
    pub mime_types: Vec<String>,
    /// Whether a launch can hand the program a file at all: the command line
    /// has a place for one, or the program is D-Bus-activatable and so takes
    /// the standard `Open` call whatever its command line says.
    pub takes_file: bool,
    /// Terminal execution prefix from `ExecArg` when declared, or `None` when omitted or not a
    /// terminal.
    pub exec_arg: Option<String>,
    /// Sandbox identity declared by validated installed X-Flatpak metadata.
    /// Never inferred from a request or an Exec command line.
    pub flatpak: Option<String>,
}

pub const DESKTOP_ENTRY_SUFFIX: &str = ".desktop";

#[must_use]
pub fn launch_key(desktop_file_id: &str) -> &str {
    desktop_file_id
        .strip_suffix(DESKTOP_ENTRY_SUFFIX)
        .unwrap_or(desktop_file_id)
}

/// Static `[Desktop Action ...]` launch entry declared by `Actions`, rather than a live window
/// action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplicationAction {
    /// The stable identifier the parent entry lists in `Actions`. A shell does
    /// not draw it, but can use it to preserve an equivalent built-in launch
    /// for a system program it already starts specially.
    pub identifier: String,
    pub name: String,
    /// The action's `Exec`, already split and stripped of unfilled field codes.
    pub command: Vec<String>,
    pub desktop_id: String,
    /// The parent entry's standard application bus name. When present, this
    /// action is invoked with `ActivateAction` and `command` is ignored.
    pub dbus_name: Option<String>,
    /// Whether the parent entry asks all of its launches to run in a terminal.
    pub terminal: bool,
    /// Actions inherit the parent entry's working directory.
    pub directory: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Entry {
    email_profile: Option<installed_source::EmailProfile>,
    /// Metadata from the exact bounded read consumed by `parse`, never a
    /// second scanner or a launch/caller capability.
    selected_source: Option<installed_source::InstalledSource>,
    source_classified: bool,
    source_direct_exec: bool,
    name: Option<String>,
    icon: Option<String>,
    generic_name: Option<String>,
    comment: Option<String>,
    keywords: Option<String>,
    categories: Option<String>,
    exec: Option<String>,
    exec_arg: Option<String>,
    flatpak: Option<String>,
    flatpak_malformed: bool,
    try_exec: Option<String>,
    mime_type: Option<String>,
    desktop_id: Option<String>,
    desktop_file: Option<PathBuf>,
    /// What the entry says its own windows call themselves: its
    /// `StartupWMClass`, as it wrote it.
    window_class: Option<String>,
    dbus_activatable: bool,
    terminal: bool,
    directory: Option<PathBuf>,
    directory_malformed: bool,
    only_show_in: Option<Vec<String>>,
    not_show_in: Option<Vec<String>>,
    visibility_malformed: bool,
    action_order: Vec<String>,
    /// The action groups the main entry declares. Groups outside its bounded
    /// `Actions` list stay inert and consume no index space.
    actions: HashMap<String, EntryAction>,
    /// Whether the entry asks to be listed at all. `NoDisplay` marks a program
    /// that is installed to answer a file type rather than to be started by
    /// name, and `Hidden` marks one the user deleted; a menu shows neither.
    listed: bool,
    /// The two halves of `listed`, kept apart because they part ways for a
    /// file: a program installed to answer a file type is exactly what an
    /// **Open with...** list is for, while a deleted one is gone everywhere.
    no_display: bool,
    hidden: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct EntryAction {
    name: Option<String>,
    exec: Option<String>,
}

#[derive(Clone)]
struct CachedHandler {
    application: Application,
    selected_source: Option<installed_source::InstalledSource>,
    executable_search: Option<Arc<[PathBuf]>>,
    launch_declaration: Option<seeddesk_core::launch_image::LaunchImageDeclaration>,
    listed: bool,
    no_display: bool,
}

struct Index {
    occupancy: occupancy::CatalogOccupancy,
    handlers: Vec<CachedHandler>,
    mime_parents: HashMap<String, Vec<String>>,
    /// Every key one entry answers to, lowercased: the entry's own identifier,
    /// and whatever `StartupWMClass` it declares. Own IDs always win over
    /// aliases; within each kind the first occurrence in search order wins.
    entries: HashMap<String, Arc<Entry>>,
    /// One entry per installed program, in the order they were read: the file
    /// that claimed an identifier and not the ones a later directory holds for
    /// the same program. This is what a menu lists.
    catalog: Vec<Arc<Entry>>,
    directories: Vec<(PathBuf, Option<SystemTime>)>,
    observer: Option<CatalogWatch>,
}

#[cfg(any(test, feature = "test-support"))]
pub struct TestCatalog {
    index: Option<Index>,
    catalog: Option<Rc<Vec<Application>>>,
    prefetch: Option<Receiver<PrefetchedCatalog>>,
    invalidation: CatalogInvalidation,
}

/// Ordinary generation UI fixtures start after the catalog's initial reply.
/// Explicit prefetch fixtures retain ownership of their withheld completion.
#[cfg(any(test, feature = "test-support"))]
pub fn ensure_completed_test_catalog() {
    let installed = INDEX.with(|index| index.borrow().is_some())
        || PREFETCH.with(|prefetch| prefetch.borrow().is_some());
    if !installed {
        FRESHNESS.with(|check| *check.borrow_mut() = Freshness::default());
        install_synchronous_index(completed_test_index());
    }
}

#[cfg(any(test, feature = "test-support"))]
fn completed_test_index() -> Index {
    let mut index = Index {
        occupancy: occupancy::CatalogOccupancy::default(),
        entries: HashMap::new(),
        catalog: Vec::new(),
        directories: Vec::new(),
        observer: None,
        handlers: Vec::new(),
        mime_parents: HashMap::new(),
    };
    // Keep enough completed rows for the menu's scrolling fixtures, with a
    // description for the selected program's status line.
    for number in 0..48 {
        let key = format!("seeddesk-fixture-program-{number:02}");
        let entry = Arc::new(Entry {
            name: Some(format!("Fixture program {number:02}")),
            comment: Some("Tools for everyday work".to_owned()),
            exec: Some("/bin/sh".to_owned()),
            desktop_id: Some(key.clone()),
            categories: Some(if number % 2 == 0 { "Utility" } else { "Game" }.to_owned()),
            listed: true,
            ..Entry::default()
        });
        index.catalog.push(Arc::clone(&entry));
        index.entries.insert(key, entry);
    }
    index
}

#[cfg(any(test, feature = "test-support"))]
pub fn hold_test_catalog() -> TestCatalog {
    FRESHNESS.with(|held| *held.borrow_mut() = Freshness::default());
    let held = TestCatalog {
        index: INDEX.with(|held| held.borrow_mut().take()),
        catalog: CATALOG.with(|held| held.borrow_mut().take()),
        prefetch: PREFETCH.with(|held| held.borrow_mut().take()),
        invalidation: INVALIDATION.with(|held| held.replace(CatalogInvalidation::default())),
    };
    install_synchronous_index(Index {
        occupancy: occupancy::CatalogOccupancy::default(),
        entries: HashMap::new(),
        catalog: Vec::new(),
        directories: Vec::new(),
        observer: None,
        handlers: Vec::new(),
        mime_parents: HashMap::new(),
    });
    held
}

#[cfg(any(test, feature = "test-support"))]
pub struct TestPublication {
    sender: std::sync::mpsc::SyncSender<PrefetchedCatalog>,
    result: PrefetchedCatalog,
}
#[cfg(any(test, feature = "test-support"))]
impl TestPublication {
    pub fn publish(self) {
        self.sender.send(self.result).unwrap();
    }
}

#[cfg(any(test, feature = "test-support"))]
impl TestCatalog {
    pub fn pending(&self, directory: &Path) -> TestPublication {
        let publication = self.pending_refresh(directory);
        INDEX.with(|held| *held.borrow_mut() = None);
        CATALOG.with(|held| *held.borrow_mut() = None);
        publication
    }
    pub fn pending_refresh(&self, directory: &Path) -> TestPublication {
        let mut index = scan(&[directory.to_owned()]);
        index.directories.clear();
        index.observer = None;
        let catalog = catalog_from_index(&index);
        let (sender, receiver) = sync_channel(1);
        PREFETCH.with(|held| *held.borrow_mut() = Some(receiver));
        TestPublication {
            sender,
            result: PrefetchedCatalog { index, catalog },
        }
    }
    pub fn publish(&self, directory: &Path) {
        self.publish_with_context(&[directory.to_owned()], &program_search_path());
    }
    pub fn publish_with_context(&self, directories: &[PathBuf], search: &[PathBuf]) {
        let mut index = scan_with_context(directories, search, &[]);
        // Fixture changes arrive through prefetch, not the host's directories.
        index.directories.clear();
        index.observer = None;
        let catalog = catalog_from_index(&index);
        let (sender, receiver) = sync_channel(1);
        INDEX.with(|held| *held.borrow_mut() = None);
        PREFETCH.with(|held| *held.borrow_mut() = Some(receiver));
        sender.send(PrefetchedCatalog { index, catalog }).unwrap();
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for TestCatalog {
    fn drop(&mut self) {
        INDEX.with(|held| *held.borrow_mut() = self.index.take());
        CATALOG.with(|held| *held.borrow_mut() = self.catalog.take());
        PREFETCH.with(|held| *held.borrow_mut() = self.prefetch.take());
        INVALIDATION.with(|held| held.set(self.invalidation));
    }
}

struct PrefetchedCatalog {
    index: Index,
    catalog: Vec<Application>,
}

/// Scheduling state only; it says nothing about installation or caller trust.
#[derive(Clone, Copy, Default)]
struct CatalogInvalidation {
    unavailable: bool,
    rescan_needed: bool,
}

thread_local! {
    /// Per-generation-process caches (`INDEX`, `ANSWERS`, `CATALOG`); rebuilt on reload so
    /// long-running desktops pick up newly installed apps.
    static INDEX: RefCell<Option<Index>> = const { RefCell::new(None) };
    static ANSWERS: RefCell<HashMap<String, Rc<Program>>> =
        RefCell::new(HashMap::new());
    static CATALOG: RefCell<Option<Rc<Vec<Application>>>> = const { RefCell::new(None) };
    static LAUNCHES: RefCell<HashMap<String, Option<Rc<Application>>>> =
        RefCell::new(HashMap::new());
    /// Async initial scan so cold desktop-entry I/O on the first bare-Super release does not exceed
    /// the broker's bounded generation deadline; until ready, menus show generation/repo apps and
    /// recompose once swapped in.
    static PREFETCH: RefCell<Option<Receiver<PrefetchedCatalog>>> = const { RefCell::new(None) };
    static INVALIDATION: std::cell::Cell<CatalogInvalidation> = const { std::cell::Cell::new(CatalogInvalidation { unavailable: false, rescan_needed: false }) };
}

/// Start the initial desktop-entry scan without putting filesystem latency in
/// a shell input request. Failure to create the helper is recoverable: the
/// first catalog lookup uses the synchronous path that predates the prefetch.
fn begin_catalog_prefetch(
    directories: Vec<PathBuf>,
    search: Vec<PathBuf>,
) -> Option<Receiver<PrefetchedCatalog>> {
    let (sender, receiver) = sync_channel(1);
    let mime_roots = data_directories();
    // Like the handshake scan, a refresh under the manual behavior clock
    // publishes deterministically. Adoption still waits for the next poll.
    if !seeddesk_core::clock::behaviour_is_real() {
        let index = scan_with_context(&directories, &search, &mime_roots);
        let catalog = catalog_from_index_in(&index, &search);
        sender.send(PrefetchedCatalog { index, catalog }).ok()?;
        return Some(receiver);
    }
    thread::Builder::new()
        .name("seeddesk-program-index".to_owned())
        .spawn(move || {
            let index = scan_with_context(&directories, &search, &mime_roots);
            let catalog = catalog_from_index_in(&index, &search);
            let _ = sender.send(PrefetchedCatalog { index, catalog });
        })
        .ok()?;
    Some(receiver)
}

/// A catalog being replaced cannot yet validate an activation of its old rows.
pub fn catalog_refresh_pending() -> bool {
    INVALIDATION.with(|held| held.get().unavailable)
        || PREFETCH.with(|prefetch| prefetch.borrow().is_some())
}

/// Fences the current snapshot and schedules one rescan without spawning extra workers for repeated
/// invalidations; any in-flight scan's stale receipt is discarded while existing catalog rows stay
/// visible.
pub fn invalidate_catalog() {
    invalidate_catalog_with(|| begin_catalog_prefetch(entry_directories(), program_search_path()));
}

fn invalidate_catalog_with(start: impl FnOnce() -> Option<Receiver<PrefetchedCatalog>>) {
    INVALIDATION.with(|held| {
        held.set(CatalogInvalidation {
            unavailable: true,
            rescan_needed: true,
        })
    });
    refresh_catalog_with(start);
}

pub fn poll_catalog_prefetch() -> bool {
    if INDEX.with(|held| {
        held.borrow()
            .as_ref()
            .and_then(|index| index.observer.as_ref())
            .is_some_and(CatalogWatch::take_changes)
    }) {
        invalidate_catalog();
        // Defer even synchronous test-clock refresh publication until the next poll.
        return true;
    }
    let changed = FRESHNESS.with(|held| held.borrow_mut().poll());
    if changed {
        invalidate_catalog();
        return true;
    }
    poll_catalog_prefetch_with(|| {
        begin_catalog_prefetch(entry_directories(), program_search_path())
    })
}

fn poll_catalog_prefetch_with(start: impl FnOnce() -> Option<Receiver<PrefetchedCatalog>>) -> bool {
    let received = PREFETCH.with(|prefetch| {
        let mut prefetch = prefetch.borrow_mut();
        let Some(receiver) = prefetch.as_ref() else {
            return Ok(None);
        };
        match receiver.try_recv() {
            Ok(catalog) => {
                *prefetch = None;
                Ok(Some(catalog))
            }
            Err(TryRecvError::Empty) => Err(()),
            Err(TryRecvError::Disconnected) => {
                *prefetch = None;
                Ok(None)
            }
        }
    });
    match received {
        Err(()) => true,
        Ok(Some(prefetched)) => {
            if INVALIDATION.with(|held| held.get().rescan_needed) {
                // Never publish the scan that was already running when the
                // invalidation arrived, even if its rows look unchanged.
                drop(prefetched);
                refresh_catalog_with(start);
                return catalog_refresh_pending();
            }
            install_synchronous_index(prefetched.index);
            CATALOG.with(|catalog| {
                *catalog.borrow_mut() = Some(Rc::new(prefetched.catalog));
            });
            false
        }
        Ok(None) => {
            if INVALIDATION.with(|held| held.get().unavailable) {
                refresh_catalog_with(start);
            }
            catalog_refresh_pending()
        }
    }
}

fn refresh_catalog_with(start: impl FnOnce() -> Option<Receiver<PrefetchedCatalog>>) -> bool {
    PREFETCH.with(|prefetch| {
        let mut prefetch = prefetch.borrow_mut();
        if prefetch.is_none() {
            *prefetch = start();
            if prefetch.is_some() {
                INVALIDATION.with(|held| {
                    let mut state = held.get();
                    state.rescan_needed = false;
                    held.set(state);
                });
            }
        }
        prefetch.is_some()
    })
}

fn refresh_catalog() -> bool {
    refresh_catalog_with(|| begin_catalog_prefetch(entry_directories(), program_search_path()))
}

/// Installs the synchronous index and clears any cached `CATALOG` placeholder from a pending async
/// scan; otherwise an early window lookup would leave menus reusing an empty system catalog.
fn install_synchronous_index(index: Index) {
    INVALIDATION.with(|held| held.set(CatalogInvalidation::default()));
    CATALOG_REVISION.with(|revision| {
        revision.set(
            revision
                .get()
                .checked_add(1)
                .expect("catalog revision exhausted"),
        )
    });
    PREFETCH.with(|prefetch| *prefetch.borrow_mut() = None);
    INDEX.with(|held| *held.borrow_mut() = Some(index));
    ANSWERS.with(|answers| answers.borrow_mut().clear());
    LAUNCHES.with(|launches| launches.borrow_mut().clear());
    CATALOG.with(|catalog| *catalog.borrow_mut() = None);
}

fn catalog_from_index(index: &Index) -> Vec<Application> {
    catalog_from_index_in(index, &program_search_path())
}

fn catalog_from_index_in(index: &Index, search: &[PathBuf]) -> Vec<Application> {
    let mut sorted = index
        .catalog
        .iter()
        .filter_map(|entry| launchable_in(entry, search))
        .map(|application| (application.name.to_lowercase(), application))
        .collect::<Vec<_>>();
    sorted.sort_by(|(left_key, left), (right_key, right)| {
        left_key
            .cmp(right_key)
            .then_with(|| left.name.cmp(&right.name))
    });
    sorted
        .into_iter()
        .map(|(_, application)| application)
        .collect()
}

/// Returns installed applications sorted by display name, re-scanning directories only when
/// modified since the last scan.
/// While the initial background scan runs, returns an empty system catalog so the menu immediately
/// shows generation-owned and repository apps until the next event installs it.
pub fn applications() -> Rc<Vec<Application>> {
    let prefetch_pending = poll_catalog_prefetch();
    if prefetch_pending {
        return CATALOG.with(|catalog| {
            Rc::clone(
                catalog
                    .borrow_mut()
                    .get_or_insert_with(|| Rc::new(Vec::new())),
            )
        });
    }
    let stale = !prefetch_pending
        && INDEX.with(|index| {
            index.borrow().as_ref().is_none_or(|scanned| {
                scanned.observer.is_none()
                    && check_directories(&scanned.directories, true) == Some(true)
            })
        });
    if stale {
        if prefetch_pending || refresh_catalog() {
            return CATALOG.with(|catalog| {
                Rc::clone(
                    catalog
                        .borrow_mut()
                        .get_or_insert_with(|| Rc::new(Vec::new())),
                )
            });
        }
        let index = scan(&entry_directories());
        let catalog = catalog_from_index(&index);
        install_synchronous_index(index);
        CATALOG.with(|held| *held.borrow_mut() = Some(Rc::new(catalog)));
    }
    if let Some(built) = CATALOG.with(|catalog| catalog.borrow().clone()) {
        return built;
    }
    let built = Rc::new(INDEX.with(|index| {
        let index = index.borrow();
        catalog_from_index(index.as_ref().expect("the scan was just installed"))
    }));
    CATALOG.with(|catalog| *catalog.borrow_mut() = Some(Rc::clone(&built)));
    built
}

/// Converts a scanned entry into a launchable row, returning `None` if unnamed, unlisted, empty
/// after stripping field codes, or missing its binary.
/// Checking binary existence keeps the menu honest when a `.desktop` file outlives an uninstalled
/// package.
fn launchable(entry: &Entry) -> Option<Application> {
    launchable_in(entry, &program_search_path())
}

fn launchable_in(entry: &Entry, executable_search: &[PathBuf]) -> Option<Application> {
    if !entry.listed {
        return None;
    }
    let name = entry.name.clone().unwrap_or_default();
    if name.trim().is_empty() {
        return None;
    }
    let try_exec = unescape(entry.try_exec.as_deref().unwrap_or("")).ok()?;
    if !installed_in(&try_exec, executable_search) {
        return None;
    }
    let dbus_name = entry
        .dbus_activatable
        .then_some(entry.desktop_id.as_deref())
        .flatten()
        .filter(|name| valid_dbus_application_name(name))
        .map(str::to_owned);
    let command = exec_arguments(
        entry.exec.as_deref().unwrap_or(""),
        entry.exec_context(&name),
    );
    if dbus_name.is_none() && entry.directory_malformed {
        return None;
    }
    let program = if let Some(dbus_name) = dbus_name.as_deref() {
        dbus_name
    } else {
        let program = command.first()?;
        if !installed_in(program, executable_search) {
            return None;
        }
        program
    };
    let text = |value: &Option<String>| value.as_deref().unwrap_or("").trim().to_owned();
    let generic_name = text(&entry.generic_name);
    let comment = text(&entry.comment);
    let detail = if generic_name.is_empty() {
        comment.clone()
    } else {
        generic_name.clone()
    };
    let program_name = program.rsplit('/').next().unwrap_or(program).to_owned();
    let search = [
        name.as_str(),
        generic_name.as_str(),
        comment.as_str(),
        text(&entry.keywords).as_str(),
        program_name.as_str(),
    ]
    .join(" ")
    .to_lowercase();
    let actions = entry
        .action_order
        .iter()
        .take(MAX_WINDOW_MENU_ENTRIES)
        .filter_map(|identifier| launchable_action(entry, identifier, &name, executable_search))
        .collect();
    let exec = text(&entry.exec);
    let takes_file = dbus_name.is_some() || exec_takes_file(&exec);
    Some(Application {
        name,
        detail,
        icon: text(&entry.icon),
        categories: text(&entry.categories)
            .split(';')
            .map(str::trim)
            .filter(|category| !category.is_empty())
            .map(str::to_owned)
            .collect(),
        search,
        command,
        desktop_id: entry.desktop_id.clone().unwrap_or_default(),
        desktop_file: entry.desktop_file.clone(),
        dbus_name,
        terminal: entry.terminal,
        directory: entry.directory.clone(),
        actions,
        exec,
        mime_types: text(&entry.mime_type)
            .split(';')
            .map(str::trim)
            .filter(|mime_type| !mime_type.is_empty())
            .map(str::to_ascii_lowercase)
            .collect(),
        takes_file,
        exec_arg: entry.exec_arg.clone(),
        flatpak: (!entry.flatpak_malformed)
            .then(|| entry.flatpak.clone())
            .flatten(),
    })
}

/// Builds one declared desktop action, returning `None` if absent, unnamed, undrawable, or missing
/// its binary.
/// One invalid optional action must not hide the application itself or its other valid actions.
fn launchable_action(
    entry: &Entry,
    identifier: &str,
    application_name: &str,
    search: &[PathBuf],
) -> Option<ApplicationAction> {
    let action = entry.actions.get(identifier)?;
    let name = action.name.clone()?;
    if !valid_window_menu_label(&name) {
        return None;
    }
    let dbus_name = entry
        .dbus_activatable
        .then_some(entry.desktop_id.as_deref())
        .flatten()
        .filter(|name| valid_dbus_application_name(name))
        .map(str::to_owned);
    let command = exec_arguments(
        action.exec.as_deref().unwrap_or(""),
        entry.exec_context(application_name),
    );
    if dbus_name.is_none() && !installed_in(command.first()?, search) {
        return None;
    }
    Some(ApplicationAction {
        identifier: identifier.to_owned(),
        name,
        command,
        desktop_id: entry.desktop_id.clone().unwrap_or_default(),
        dbus_name,
        terminal: entry.terminal,
        directory: entry.directory.clone(),
    })
}

/// Whether a desktop-file identity can be used as the standard application
/// bus name. D-Bus well-known names are ASCII, contain at least one dot, have
/// no empty element, and never start an element with a digit.
pub fn valid_dbus_application_name(name: &str) -> bool {
    crate::dbus_activation_payload::valid_service_name(name)
}

/// Capture the session user's search context before handing work to a thread.
fn program_search_path() -> Vec<PathBuf> {
    SESSION_HOME.with(|home| {
        home.borrow()
            .as_deref()
            .map(autostart::search_path)
            .unwrap_or_else(|| PROGRAM_SEARCH_PATH.iter().map(PathBuf::from).collect())
    })
}

/// Whether the program `named` is installed: an absolute name is the file
/// itself, and a bare one is looked for along the same search path the launch
/// will use. An empty name states no requirement and is satisfied.
#[cfg(any(test, feature = "test-support"))]
pub fn installed(named: &str) -> bool {
    installed_in(named, &program_search_path())
}

fn installed_in(named: &str, search: &[PathBuf]) -> bool {
    if named.is_empty() {
        return true;
    }
    if named.contains('/') {
        return autostart::executable_file(Path::new(named));
    }
    search
        .iter()
        .any(|directory| autostart::executable_file(&directory.join(named)))
}

fn unescape(s: &str) -> Result<String, ()> {
    let mut result = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        result.push(if c == '\\' {
            match chars.next() {
                Some('s') => ' ',
                Some('n') => '\n',
                Some('t') => '\t',
                Some('r') => '\r',
                Some('\\') => '\\',
                _ => return Err(()),
            }
        } else {
            c
        });
    }
    Ok(result)
}

/// Metadata substituted after decoding the template. Values are never parsed
/// again, so spaces, percent signs and shell characters remain literal.
#[derive(Clone, Copy, Default)]
pub struct ExecContext<'a> {
    pub name: &'a str,
    pub icon: &'a str,
    pub desktop_file: Option<&'a Path>,
}

impl Application {
    pub fn exec_context(&self) -> ExecContext<'_> {
        ExecContext {
            name: &self.name,
            icon: &self.icon,
            desktop_file: self.desktop_file.as_deref(),
        }
    }
}

impl Entry {
    fn exec_context<'a>(&'a self, name: &'a str) -> ExecContext<'a> {
        ExecContext {
            name,
            icon: self.icon.as_deref().unwrap_or(""),
            desktop_file: self.desktop_file.as_deref(),
        }
    }
}

/// `%i` is the one metadata code that contributes two separate arguments.
fn exec_icon_arguments(icon: &str) -> Result<Vec<String>, ()> {
    if icon.is_empty() {
        Ok(Vec::new())
    } else {
        Ok(vec!["--icon".into(), unescape(icon)?])
    }
}

/// `%k` names the selected file, never its flattened lookup ID. A URI keeps
/// non-UTF-8 source paths exact even in ordinary recipes, whose argv is text.
fn desktop_file_location(path: Option<&Path>) -> String {
    path.map(|path| {
        path.to_str()
            .map(str::to_owned)
            .unwrap_or_else(|| file_uri(path.as_os_str().as_bytes()))
    })
    .unwrap_or_default()
}

/// Splits an ordinary launch using the same byte-safe expansion as resource
/// launches. With no resource, file/URI codes disappear; explicit `""` stays.
fn exec_arguments(exec: &str, context: ExecContext<'_>) -> Vec<String> {
    expand_exec(exec, context, None)
        .ok()
        .and_then(|(arguments, _)| {
            arguments
                .into_iter()
                .map(String::from_utf8)
                .collect::<Result<_, _>>()
                .ok()
        })
        .unwrap_or_default()
}

#[derive(Clone, Copy)]
enum ExecResource<'a> {
    File(&'a [u8]),
    Uri(&'a [u8]),
}

/// The existing ordinary Exec quoting rules, shared by program, action, file
/// and URI recipes. Autostart retains its stricter template validator and
/// uses the same metadata helpers. Substitutions enter only the output bytes.
fn expand_exec(
    exec: &str,
    context: ExecContext<'_>,
    resource: Option<ExecResource<'_>>,
) -> Result<(Vec<Vec<u8>>, bool), ()> {
    let exec = unescape(exec)?;
    let mut arguments = Vec::new();
    let mut argument = Vec::new();
    let mut started = false;
    let mut token_started = false;
    let mut quoted = false;
    let mut filled = false;
    let mut letters = exec.chars().peekable();
    let mut buffer = [0_u8; 4];
    while let Some(letter) = letters.next() {
        let continued = token_started;
        token_started = quoted || !letter.is_whitespace();
        match letter {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => {
                if let Some(escaped) = letters.next() {
                    argument.extend_from_slice(escaped.encode_utf8(&mut buffer).as_bytes());
                }
            }
            '%' => match letters.next() {
                Some('%') => {
                    argument.push(b'%');
                    started = true;
                }
                Some('c') => {
                    argument.extend_from_slice(context.name.as_bytes());
                    started = true;
                }
                Some('i') => {
                    // A multi-argument code cannot be embedded in another
                    // argument or a quoted token.
                    if continued || quoted || letters.peek().is_some_and(|c| !c.is_whitespace()) {
                        return Err(());
                    }
                    arguments.extend(
                        exec_icon_arguments(context.icon)?
                            .into_iter()
                            .map(String::into_bytes),
                    );
                }
                Some('k') => {
                    argument
                        .extend_from_slice(desktop_file_location(context.desktop_file).as_bytes());
                    started = true;
                }
                Some('f' | 'F') => {
                    if let Some(ExecResource::File(file)) = resource {
                        argument.extend_from_slice(file);
                        started = true;
                        filled = true;
                    }
                }
                Some('u' | 'U') => {
                    match resource {
                        Some(ExecResource::File(file)) => {
                            argument.extend_from_slice(file_uri(file).as_bytes())
                        }
                        Some(ExecResource::Uri(uri)) => argument.extend_from_slice(uri),
                        None => continue,
                    }
                    started = true;
                    filled = true;
                }
                Some(_) | None => {}
            },
            letter if letter.is_whitespace() && !quoted => {
                if started {
                    arguments.push(std::mem::take(&mut argument));
                }
                started = false;
            }
            letter => {
                argument.extend_from_slice(letter.encode_utf8(&mut buffer).as_bytes());
                started = true;
            }
        }
    }
    if started {
        arguments.push(argument);
    }
    Ok((arguments, filled))
}

/// Whether one `Exec` line has a place for a file: any of the four field
/// codes a launch fills with what it opens. `%%` is a percent sign and not a
/// code, so `100%%f` is not a place for a file.
pub fn exec_takes_file(exec: &str) -> bool {
    let mut letters = exec.chars();
    while let Some(letter) = letters.next() {
        if letter == '%' {
            if let Some('f' | 'F' | 'u' | 'U') = letters.next() {
                return true;
            }
        }
    }
    false
}

/// Expands `Exec` with a file (`%f`/`%F` as path, `%u`/`%U` as `file:` URI so `#` in names does not
/// break URI parsers), returning byte args since Linux filenames need not be UTF-8.
/// Reports whether a file code was filled; entries with no file placeholder are still started so
/// the caller can accurately report that the file was not passed.
pub fn exec_arguments_for_file(
    exec: &str,
    context: ExecContext<'_>,
    file: &[u8],
) -> (Vec<Vec<u8>>, bool) {
    expand_exec(exec, context, Some(ExecResource::File(file))).unwrap_or_default()
}

/// Expands `Exec` with a URI for `%u`/`%U` only (`%f`/`%F` require local paths; entries without URI
/// codes still start and report `filled = false`).
/// Passes raw bytes unchanged without UTF-8 validation or re-encoding so query strings, fragments,
/// spaces, and shell metacharacters reach argv verbatim.
pub fn exec_arguments_for_uri(
    exec: &str,
    context: ExecContext<'_>,
    uri: &[u8],
) -> (Vec<Vec<u8>>, bool) {
    expand_exec(exec, context, Some(ExecResource::Uri(uri))).unwrap_or_default()
}

/// Whether one `Exec` line has a place for a link: the two field codes that
/// stand for a URI. An entry with only `%f` opens files on this machine and
/// cannot be handed one.
pub fn exec_takes_uri(exec: &str) -> bool {
    let mut letters = exec.chars();
    while let Some(letter) = letters.next() {
        if letter == '%' {
            if let Some('u' | 'U') = letters.next() {
                return true;
            }
        }
    }
    false
}

/// One absolute path as a `file:` URI, with every byte outside the unreserved
/// set percent-encoded — the spelling a program reading `%u` expects.
pub fn file_uri(path: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut uri = String::from("file://");
    for byte in path {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
            uri.push(char::from(*byte));
        } else {
            write!(&mut uri, "%{byte:02X}").expect("writing into a String cannot fail");
        }
    }
    uri
}

/// Looks up program metadata for a window `app_id`, caching per identity so bar composition avoids
/// repeated directory walks.
/// A miss triggers one fresh rescan of the entry directories before caching absence, so newly
/// installed programs launched immediately are still recognized.
pub fn describe(app_id: &str) -> Rc<Program> {
    let key = app_id.trim();
    if let Some(answer) = ANSWERS.with(|answers| answers.borrow().get(key).cloned()) {
        return answer;
    }
    let Lookup::Complete(entry) = lookup(key) else {
        return Rc::new(assemble(key, None));
    };
    let answer = Rc::new(assemble(key, entry.as_deref()));
    ANSWERS.with(|answers| {
        answers
            .borrow_mut()
            .insert(key.to_owned(), Rc::clone(&answer))
    });
    answer
}

/// Resolves how to re-launch `app_id` using the same entry and menu filters as `describe`
/// (excluding unlisted, empty-Exec, or uninstalled entries).
/// Cached for menu composition with one fresh directory rescan behind a first miss.
pub fn launch_recipe(app_id: &str) -> Option<Rc<Application>> {
    let key = app_id.trim();
    if let Some(known) = LAUNCHES.with(|launches| launches.borrow().get(key).cloned()) {
        return known;
    }
    let Lookup::Complete(entry) = lookup(key) else {
        return None;
    };
    let recipe = entry.as_deref().and_then(launchable).map(Rc::new);
    LAUNCHES.with(|launches| launches.borrow_mut().insert(key.to_owned(), recipe.clone()));
    recipe
}

/// Concrete association types registered by installed, launchable entries,
/// including NoDisplay handlers. None means the initial catalog is pending.
pub fn handler_types() -> Option<Vec<String>> {
    poll_handler_catalog();
    INDEX.with(|index| {
        let index = index.borrow();
        let scanned = index.as_ref()?;
        let mut types = scanned
            .handlers
            .iter()
            .flat_map(|handler| handler.application.mime_types.iter().cloned())
            .collect::<Vec<_>>();
        types.sort_unstable();
        types.dedup();
        Some(types)
    })
}

/// Poll or request catalog freshness without a synchronous production fallback.
/// Test/manual-clock scans preserve the existing deterministic publication rule.
pub fn poll_handler_catalog() {
    let pending = poll_catalog_prefetch();
    if pending {
        return;
    }
    let directories = INDEX.with(|index| {
        index
            .borrow()
            .as_ref()
            .filter(|index| index.observer.is_none())
            .map(|index| index.directories.clone())
    });
    let Some(directories) = directories else {
        return;
    };
    let changed = FRESHNESS.with(|check| {
        check.borrow_mut().request_with_fallback(
            &directories,
            true,
            cfg!(test) || !seeddesk_core::clock::behaviour_is_real(),
        )
    });
    if changed == Some(true) {
        invalidate_catalog();
    }
}

/// Handler recipes prepared by the index worker. This performs no IO and never
/// falls back to a synchronous scan if the initial catalog is not ready.
pub fn cached_handlers_for(
    mime_types: &[String],
    default: Option<&str>,
) -> Option<Vec<Application>> {
    INDEX.with(|index| {
        let index = index.borrow();
        let scanned = index.as_ref()?;
        Some(
            scanned
                .handlers
                .iter()
                .filter(|handler| {
                    handler.listed
                        || handler.no_display
                            && handler
                                .application
                                .mime_types
                                .iter()
                                .any(|claimed| mime_types.contains(claimed))
                        || default.is_some_and(|id| {
                            launch_key(id) == launch_key(&handler.application.desktop_id)
                        })
                })
                .map(|handler| handler.application.clone())
                .collect(),
        )
    })
}

/// Resolve an exact recorded entry from the prepared catalog, without checking
/// the filesystem again. `handler_types().is_none()` distinguishes initial
/// catalog unavailability from an identity absent from a completed snapshot.
pub fn cached_entry_launch(desktop_id: &str) -> Option<Application> {
    let wanted = launch_key(desktop_id);
    INDEX.with(|index| {
        index
            .borrow()
            .as_ref()?
            .handlers
            .iter()
            .find(|handler| launch_key(&handler.application.desktop_id) == wanted)
            .map(|handler| handler.application.clone())
    })
}

/// Exact-ID recipe and selected-source metadata from one completed snapshot.
/// This only clones cached data: no scan, stat, open, hash or worker starts.
/// Pending refresh, hidden entries and unclassified sources fail closed.
pub fn cached_entry_source(desktop_id: &str) -> Option<installed_source::SelectedApplication> {
    let wanted = launch_key(desktop_id);
    if wanted.len() > installed_source::MAX_DESKTOP_ID_BYTES || catalog_refresh_pending() {
        return None;
    }
    INDEX.with(|index| {
        let index = index.borrow();
        let handler = index
            .as_ref()?
            .handlers
            .iter()
            .find(|handler| handler.application.desktop_id == wanted)?;
        Some(installed_source::SelectedApplication::new(
            handler.application.clone(),
            handler.selected_source.clone()?,
            handler.executable_search.clone()?,
            handler.launch_declaration.clone(),
        ))
    })
}

/// Returns raw collision candidates from the last completed scan; returns `None` if a refresh is
/// pending.
/// An empty list proves absence only in that snapshot, never file ownership or
/// reservation—publication still rechecks its rooted destination on the IO worker.
pub fn cached_entry_occupants(desktop_id: &str) -> Option<Vec<occupancy::EntryOccupant>> {
    if catalog_refresh_pending() {
        return None;
    }
    INDEX.with(|index| index.borrow().as_ref()?.occupancy.occupants(desktop_id))
}

/// MIME ancestry prepared with the same catalog snapshot; only a graph walk,
/// never a file read, belongs in the generation's type query.
pub fn cached_mime_ancestors(mime_type: &str) -> Vec<String> {
    INDEX.with(|index| {
        index.borrow().as_ref().map_or_else(Vec::new, |index| {
            ancestors_from(&index.mime_parents, mime_type)
        })
    })
}

/// Returns installed `NoDisplay` entries matching `mime_types` for "Open with..." lists, while
/// still excluding `Hidden` (user-deleted) entries.
/// Reads from the same scan snapshot as `applications()`, returning empty while the initial scan is
/// pending.
pub fn unlisted_handlers(mime_types: &[String]) -> Vec<Application> {
    let _ = applications();
    INDEX.with(|index| {
        let index = index.borrow();
        let Some(scanned) = index.as_ref() else {
            return Vec::new();
        };
        scanned
            .catalog
            .iter()
            .filter(|entry| entry.no_display && !entry.hidden)
            .filter_map(|entry| launchable_whether_listed(entry))
            .filter(|application| {
                application
                    .mime_types
                    .iter()
                    .any(|claimed| mime_types.iter().any(|wanted| wanted == claimed))
            })
            .collect()
    })
}

/// Resolves an "Open with..." selection by exact `desktop_id` (listed or not) from the same scan
/// snapshot the list was drawn from so an intervening rescan cannot swap the target.
/// Accepts either the activation identity or the Desktop File ID spelling so recorded user
/// associations remain launchable.
pub fn entry_launch(desktop_id: &str) -> Option<Application> {
    let _ = applications();
    let wanted = launch_key(desktop_id);
    INDEX.with(|index| {
        let index = index.borrow();
        let scanned = index.as_ref()?;
        scanned
            .catalog
            .iter()
            .filter(|entry| !entry.hidden)
            .find(|entry| entry.desktop_id.as_deref().map(launch_key) == Some(wanted))
            .and_then(|entry| launchable_whether_listed(entry))
    })
}

/// Returns `StartupWMClass` for an exact `desktop_id` (either ID spelling) from the current
/// catalog.
/// Needed because reverse `StartupWMClass` lookup resolves shared window classes (e.g.
/// `brave-browser` vs `com.brave.Browser`) to only the first claiming entry.
pub fn declared_window_class(desktop_id: &str) -> Option<String> {
    let _ = applications();
    let wanted = launch_key(desktop_id);
    INDEX.with(|index| {
        let index = index.borrow();
        index
            .as_ref()?
            .catalog
            .iter()
            .filter(|entry| !entry.hidden)
            .find(|entry| entry.desktop_id.as_deref().map(launch_key) == Some(wanted))?
            .window_class
            .as_deref()
            .map(str::trim)
            .filter(|class| !class.is_empty())
            .map(str::to_owned)
    })
}

fn launchable_whether_listed(entry: &Entry) -> Option<Application> {
    if entry.listed {
        return launchable(entry);
    }
    let mut shown = Entry::clone(entry);
    shown.listed = true;
    launchable(&shown)
}

/// Forgets every scan and every answer. A test that installs entries under a
/// root of its own calls this between roots; nothing in the running desktop
/// does, because a generation is the lifetime of the table.
#[cfg(any(test, feature = "test-support"))]
fn forget() {
    INVALIDATION.with(|held| held.set(CatalogInvalidation::default()));
    FRESHNESS.with(|check| *check.borrow_mut() = Freshness::default());
    INDEX.with(|index| *index.borrow_mut() = None);
    ANSWERS.with(|answers| answers.borrow_mut().clear());
    CATALOG.with(|catalog| *catalog.borrow_mut() = None);
    LAUNCHES.with(|launches| launches.borrow_mut().clear());
    PREFETCH.with(|prefetch| *prefetch.borrow_mut() = None);
}

/// Desktop entry lookup result for an `app_id`, matching exact ID then last dotted segment (e.g.
/// `org.gnome.Nautilus` -> `nautilus.desktop`), retrying once on miss against a fresh scan.
enum Lookup {
    Pending,
    Complete(Option<Arc<Entry>>),
}

/// Whether a system identity has only a provisional answer. Generation caches
/// must not retain that answer as final.
pub fn resolution_pending(app_id: &str) -> bool {
    safe_lookup_name(app_id).is_some()
        && (PREFETCH.with(|prefetch| prefetch.borrow().is_some())
            || FRESHNESS.with(|check| {
                let check = check.borrow();
                check.waiting.is_some() && check.answer().is_none()
            }))
        && INDEX.with(|index| {
            index.borrow().as_ref().is_none_or(|scanned| {
                !entry_keys(app_id)
                    .iter()
                    .any(|key| scanned.entries.contains_key(key))
            })
        })
}

fn lookup(app_id: &str) -> Lookup {
    if safe_lookup_name(app_id).is_none() {
        return Lookup::Complete(None);
    }
    let keys = entry_keys(app_id);
    let pending = poll_catalog_prefetch();
    if INDEX.with(|index| index.borrow().is_none()) {
        if pending {
            return Lookup::Pending;
        }
        install_synchronous_index(scan(&entry_directories()));
    }
    let found = INDEX.with(|index| {
        let index = index.borrow();
        keys.iter()
            .find_map(|key| index.as_ref()?.entries.get(key).cloned())
    });
    if found.is_some() {
        return Lookup::Complete(found);
    }
    if pending {
        return Lookup::Pending;
    }
    let changed = INDEX.with(|index| {
        index.borrow().as_ref().and_then(|scanned| {
            if scanned.observer.is_some() {
                Some(false)
            } else {
                check_directories(&scanned.directories, false)
            }
        })
    });
    let Some(stale) = changed else {
        return Lookup::Pending;
    };
    if stale && refresh_catalog() {
        return Lookup::Pending;
    }
    if stale {
        install_synchronous_index(scan(&entry_directories()));
    }
    Lookup::Complete(INDEX.with(|index| {
        let index = index.borrow();
        keys.iter()
            .find_map(|key| index.as_ref()?.entries.get(key).cloned())
    }))
}

/// Whether any scanned directory has been written since it was scanned.
/// Installing or removing an entry writes its directory, so this is what a
/// missing program is worth rescanning for.
fn directories_changed(directories: &[(PathBuf, Option<SystemTime>)]) -> bool {
    directories
        .iter()
        .any(|(path, stamp)| directory_stamp(path) != *stamp)
}

fn directory_stamp(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

fn entry_keys(app_id: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let whole = app_id.to_lowercase();
    if whole.is_empty() {
        return keys;
    }
    keys.push(whole);
    for extra in [reverse_dns_tail(app_id), trailing_part_dropped(app_id)]
        .into_iter()
        .flatten()
    {
        let extra = extra.to_lowercase();
        if !extra.is_empty() && !keys.contains(&extra) {
            keys.push(extra);
        }
    }
    keys
}

/// Drops the final hyphenated suffix (e.g. `gnome-terminal-server` -> `gnome-terminal`,
/// `gimp-2.10`, `firefox-bin`) as a last-resort lookup key.
/// Stops after dropping one segment so an identity never resolves to an unrelated program.
fn trailing_part_dropped(app_id: &str) -> Option<&str> {
    let (leading, _) = app_id.rsplit_once('-')?;
    (!leading.is_empty()).then_some(leading)
}

/// Extracts the trailing segment of a reverse-DNS identity (>= 2 dots, every segment starting with
/// a letter).
/// The leading-letter rule distinguishes `org.gnome.Nautilus` from versioned names like
/// `gimp-2.10`.
fn reverse_dns_tail(app_id: &str) -> Option<&str> {
    let segments = app_id.split('.').collect::<Vec<_>>();
    let reverse_dns = segments.len() >= 3
        && segments
            .iter()
            .all(|segment| segment.starts_with(|letter: char| letter.is_ascii_alphabetic()));
    reverse_dns
        .then(|| segments[segments.len() - 1])
        .filter(|tail| !tail.is_empty())
}

fn assemble(app_id: &str, entry: Option<&Entry>) -> Program {
    let stated = entry
        .and_then(|entry| entry.name.clone())
        .filter(|name| !name.trim().is_empty());
    let named = stated.is_some();
    let name = stated.unwrap_or_else(|| readable_name(app_id));
    let mut icon_names = Vec::new();
    // The entry's own icon first: it is what the system installed the program
    // as, and it is the one name that is right even when the identity a window
    // declares looks nothing like the program's own.
    if let Some(icon) = entry
        .and_then(|entry| entry.icon.as_deref())
        .and_then(|icon| unescape(icon).ok())
    {
        if !icon.is_empty() {
            icon_names.push(icon);
        }
    }
    // Falls back to `app_id` and its shortened forms as candidate theme icon names when no desktop
    // entry (or no entry icon) was found.
    for candidate in [app_id.to_owned(), app_id.to_lowercase()]
        .into_iter()
        .chain(reverse_dns_tail(app_id).map(str::to_lowercase))
        .chain(trailing_part_dropped(app_id).map(str::to_lowercase))
    {
        if let Some(safe) = safe_lookup_name(&candidate) {
            if !icon_names.contains(&safe) {
                icon_names.push(safe);
            }
        }
    }
    Program {
        name,
        named,
        icon_names,
    }
}

/// Validates a client-declared `app_id` before icon-directory lookups: unlike trusted desktop-entry
/// `Icon` values, client strings cannot name absolute paths or dot-segments and must be bare
/// theme-alphabet names.
fn safe_lookup_name(name: &str) -> Option<String> {
    let name = name.trim();
    let usable = !name.is_empty()
        && !name.starts_with('.')
        && name.chars().all(|letter| {
            letter.is_ascii_alphanumeric() || matches!(letter, '.' | '-' | '_' | '+')
        });
    usable.then(|| name.to_owned())
}

/// Formats an unmatched `app_id` into a readable title from its reverse-DNS tail, turning `-`/`_`
/// into spaces and capitalizing all-lowercase words.
/// Preserves words that already contain capitals (such as `LibreOffice`).
pub fn readable_name(app_id: &str) -> String {
    let base = reverse_dns_tail(app_id).unwrap_or(app_id);
    let words = base
        .split(['-', '_', ' '])
        .filter(|word| !word.is_empty())
        .map(|word| {
            if word.chars().any(char::is_uppercase) {
                return word.to_owned();
            }
            let mut letters = word.chars();
            match letters.next() {
                Some(first) => first.to_uppercase().collect::<String>() + letters.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>();
    if words.is_empty() {
        app_id.to_owned()
    } else {
        words.join(" ")
    }
}

/// Returns desktop-entry `applications` directories in precedence order (user first, then system),
/// using the broker handshake's session home.
/// Ignores `XDG_DATA_HOME`/`XDG_DATA_DIRS` because the generation starts with an empty environment
/// and honoring them would create a test-only code path.
fn entry_directories() -> Vec<PathBuf> {
    data_directories()
        .into_iter()
        .map(|root| root.join(ENTRY_SUBDIRECTORY))
        .collect()
}

pub fn data_directories() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    SESSION_HOME.with(|home| {
        if let Some(home) = home.borrow().as_ref() {
            roots.push(home.join(DEFAULT_HOME_DATA_DIRECTORY));
            roots.push(home.join(HOME_FLATPAK_DATA_DIRECTORY));
        }
    });
    roots.extend(DEFAULT_DATA_DIRECTORIES.iter().map(PathBuf::from));
    roots.push(PathBuf::from(SYSTEM_FLATPAK_DATA_DIRECTORY));
    roots.push(PathBuf::from(SNAP_DATA_DIRECTORY));
    roots
}

/// The broker prefixes the declared home to this environment value, keeping
/// launched applications and private service helpers on the catalog's roots.
/// The user's ordinary data home is separate in XDG and always comes first.
pub fn data_directory_suffix() -> String {
    format!(
        "/{HOME_FLATPAK_DATA_DIRECTORY}:{}",
        DEFAULT_DATA_DIRECTORIES
            .iter()
            .copied()
            .chain([SYSTEM_FLATPAK_DATA_DIRECTORY, SNAP_DATA_DIRECTORY])
            .collect::<Vec<_>>()
            .join(":")
    )
}

/// The broker prefixes the declared home to this environment value, giving
/// every launched program the `PATH` the catalog resolved its entries along:
/// the user's `.local/bin`, then [`PROGRAM_SEARCH_PATH`].
pub fn program_search_path_suffix() -> String {
    std::iter::once("/.local/bin")
        .chain(PROGRAM_SEARCH_PATH.iter().copied())
        .collect::<Vec<_>>()
        .join(":")
}

/// The same declared installation roots supply launcher pictures. This is
/// passed explicitly to the icon loader, never inherited from the worker's
/// deliberately empty environment.
pub fn icon_search_path() -> String {
    data_directories()
        .iter()
        .map(|root| root.join("icons").to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(":")
}

/// Returns freedesktop config directories in precedence order (user first, then system) from the
/// broker's session home rather than `XDG_CONFIG_HOME`/`XDG_CONFIG_DIRS` (unset in empty worker
/// env).
/// Launched applications inherit the same config paths so files they write are read here.
pub fn config_directories() -> Vec<PathBuf> {
    SESSION_HOME
        .with(|home| home.borrow().clone())
        .map(|home| home.join(DEFAULT_HOME_CONFIG_DIRECTORY))
        .into_iter()
        .chain(DEFAULT_CONFIG_DIRECTORIES.iter().map(PathBuf::from))
        .collect()
}

/// The `subclasses` table of the shared MIME database, relative to each data
/// directory: one `child parent` pair per line, stating that a program which
/// opens the parent opens the child too.
const MIME_SUBCLASSES: &str = "mime/subclasses";
/// How much of one `subclasses` table is read. The whole installed table is a
/// few tens of kilobytes; this stands far above it while keeping a file
/// somebody filled from a script out of a request's time.
const MAX_MIME_SUBCLASSES_BYTES: u64 = 1024 * 1024;
/// How many ancestors one type is followed through. The real tree is three
/// or four deep; the bound is what makes a cyclic table a finite walk.
const MAX_MIME_ANCESTORS: usize = 32;

/// Returns `mime_type` parent types from installed `mime/subclasses` tables, nearest first, rather
/// than a hardcoded table so package-installed types are honored.
/// Unreadable tables contribute nothing, safely falling back to exact-type matching.
pub fn mime_ancestors(mime_type: &str) -> Vec<String> {
    mime_ancestors_in(&data_directories(), mime_type)
}

fn mime_ancestors_in(roots: &[PathBuf], mime_type: &str) -> Vec<String> {
    ancestors_from(&mime_parents_in(roots), mime_type)
}

fn mime_parents_in(roots: &[PathBuf]) -> HashMap<String, Vec<String>> {
    let mut parents: HashMap<String, Vec<String>> = HashMap::new();
    for root in roots {
        let path = root.join(MIME_SUBCLASSES);
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        use std::io::Read as _;
        let mut text = String::new();
        if file
            .take(MAX_MIME_SUBCLASSES_BYTES)
            .read_to_string(&mut text)
            .is_err()
        {
            continue;
        }
        for line in text.lines() {
            let mut words = line.split_whitespace();
            let (Some(child), Some(parent)) = (words.next(), words.next()) else {
                continue;
            };
            let child = child.to_ascii_lowercase();
            let parent = parent.to_ascii_lowercase();
            let known = parents.entry(child).or_default();
            if !known.contains(&parent) {
                known.push(parent);
            }
        }
    }
    parents
}

fn ancestors_from(parents: &HashMap<String, Vec<String>>, mime_type: &str) -> Vec<String> {
    let mut ancestors: Vec<String> = Vec::new();
    let mut next = 0;
    let start = mime_type.to_ascii_lowercase();
    let mut frontier = vec![start.clone()];
    while next < frontier.len() && ancestors.len() < MAX_MIME_ANCESTORS {
        let current = frontier[next].clone();
        next += 1;
        for parent in parents.get(&current).into_iter().flatten() {
            if *parent == start || ancestors.contains(parent) {
                continue;
            }
            ancestors.push(parent.clone());
            frontier.push(parent.clone());
            if ancestors.len() >= MAX_MIME_ANCESTORS {
                break;
            }
        }
    }
    ancestors
}

fn scan(directories: &[PathBuf]) -> Index {
    scan_with_context(directories, &program_search_path(), &[])
}

fn scan_with_context(directories: &[PathBuf], search: &[PathBuf], mime_roots: &[PathBuf]) -> Index {
    let mut scanned = Scanned {
        observer: CatalogWatch::new(),
        ..Scanned::default()
    };
    let mut budget = MAX_SCANNED_ENTRIES;
    for directory in directories {
        scanned
            .directories
            .push((directory.clone(), directory_stamp(directory)));
        scan_directory(directory, directory, 0, &mut budget, &mut scanned);
    }
    for (key, entry) in scanned.aliases {
        scanned.entries.entry(key).or_insert(entry);
    }
    let executable_search = installed_source::bounded_executable_search(search);
    let handlers = scanned
        .catalog
        .iter()
        .filter(|entry| !entry.hidden)
        .filter_map(|entry| {
            let mut shown = Entry::clone(entry);
            shown.listed = true;
            let application = launchable_in(&shown, search)?;
            let launch_declaration = entry.selected_source.as_ref().and_then(|source| {
                installed_source::snapshot_launch_declaration(
                    &application,
                    source,
                    executable_search.as_ref()?,
                )
            });
            Some(CachedHandler {
                application,
                selected_source: entry.selected_source.clone(),
                executable_search: executable_search.clone(),
                launch_declaration,
                listed: entry.listed,
                no_display: entry.no_display,
            })
        })
        .collect();
    // Observe the table before reading it, including in-place writes and
    // named replacement. A failed watch keeps the existing async stamp path.
    for root in mime_roots {
        if scanned
            .observer
            .as_mut()
            .is_some_and(|watch| watch.file(&root.join(MIME_SUBCLASSES)).is_none())
        {
            scanned.observer = None;
        }
        for path in [root.join("mime"), root.join(MIME_SUBCLASSES)] {
            scanned
                .directories
                .push((path.clone(), directory_stamp(&path)));
        }
    }
    Index {
        occupancy: scanned.occupancy,
        handlers,
        mime_parents: mime_parents_in(mime_roots),
        entries: scanned.entries,
        catalog: scanned.catalog,
        directories: scanned.directories,
        observer: scanned.observer,
    }
}

#[derive(Default)]
struct Scanned {
    occupancy: occupancy::CatalogOccupancy,
    directories: Vec<(PathBuf, Option<SystemTime>)>,
    entries: HashMap<String, Arc<Entry>>,
    aliases: HashMap<String, Arc<Entry>>,
    catalog: Vec<Arc<Entry>>,
    observer: Option<CatalogWatch>,
}

fn scan_directory(
    directory: &Path,
    root: &Path,
    depth: usize,
    budget: &mut usize,
    scanned: &mut Scanned,
) {
    if depth > MAX_SCAN_DEPTH || *budget == 0 {
        scanned.occupancy.incomplete();
        return;
    }
    if scanned
        .observer
        .as_mut()
        .is_some_and(|watch| watch.directory(directory).is_none())
    {
        scanned.observer = None;
    }
    if depth > 0 {
        scanned
            .directories
            .push((directory.to_path_buf(), directory_stamp(directory)));
    }
    let listing = match fs::read_dir(directory) {
        Ok(listing) => listing,
        Err(error) => {
            // A missing XDG applications directory contains no candidates.
            // Permission, traversal and IO failures leave unknown names.
            if error.kind() != std::io::ErrorKind::NotFound {
                scanned.occupancy.incomplete();
            }
            return;
        }
    };
    let mut directories = Vec::new();
    for listed in listing {
        if *budget == 0 {
            scanned.occupancy.incomplete();
            return;
        }
        *budget -= 1;
        let Ok(listed) = listed else {
            scanned.occupancy.incomplete();
            continue;
        };
        let path = listed.path();
        // Record namespace occupancy before parsing/visibility so dangling links and invalid
        // entries still block empty-namespace claims.
        let desktop = path
            .extension()
            .is_some_and(|extension| extension == "desktop");
        if desktop {
            scanned
                .occupancy
                .record(root, &path, entry_identifier(&path, root));
        }
        let Ok(kind) = listed.file_type() else {
            scanned.occupancy.incomplete();
            continue;
        };
        if kind.is_dir() {
            directories.push(path);
            continue;
        }
        if !desktop {
            // Directory symlinks are not traversed, so they mark occupancy incomplete rather than
            // proving raw absence.
            if kind.is_symlink() && !fs::metadata(&path).is_ok_and(|metadata| !metadata.is_dir()) {
                scanned.occupancy.incomplete();
            }
            continue;
        }
        // Watch symlink targets directly because inotify on the export directory misses target
        // inode writes.
        if kind.is_symlink()
            && scanned
                .observer
                .as_mut()
                .is_some_and(|watch| watch.add(&path, WatchScope::Entries).is_none())
        {
            scanned.observer = None;
        }
        scanned
            .directories
            .push((path.clone(), directory_stamp(&path)));
        let Ok((bytes, consistency)) = installed_source::read_selected_bytes(&path) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let Some((mut entry, wm_class)) = parse(&text) else {
            continue;
        };
        let identifier = entry_identifier(&path, root);
        entry.desktop_id.clone_from(&identifier);
        if entry.source_classified && !entry.hidden && entry_visible_on_seeddesk(&entry) {
            entry.selected_source = consistency.and_then(|consistency| {
                installed_source::InstalledSource::from_read(
                    root,
                    &path,
                    identifier.as_deref()?,
                    text.as_bytes(),
                    consistency,
                    entry.source_direct_exec,
                )
                .map(|source| source.with_email_profile(entry.email_profile))
            });
        }
        entry.desktop_file = Some(path.clone());
        entry.window_class.clone_from(&wm_class);
        let entry = Arc::new(entry);
        // Indexes the entry under its path-derived spec ID (which matches Wayland `app_id`) and
        // populates the menu on first claim.
        // Because directories are walked user-first, duplicate IDs in system directories are
        // automatically shadowed.
        if let Some(identifier) = identifier {
            if let std::collections::hash_map::Entry::Vacant(slot) =
                scanned.entries.entry(identifier.to_lowercase())
            {
                slot.insert(Arc::clone(&entry));
                scanned.catalog.push(Arc::clone(&entry));
            }
        }
        // What the entry says its own windows call themselves. This is the key
        // that resolves a program whose windows carry a name nothing else
        // would connect to it — which is the ordinary case, not a rare one.
        if let Some(wm_class) = wm_class {
            let wm_class = wm_class.trim().to_lowercase();
            if !wm_class.is_empty() {
                scanned
                    .aliases
                    .entry(wm_class)
                    .or_insert_with(|| Arc::clone(&entry));
            }
        }
    }
    for directory in directories {
        scan_directory(&directory, root, depth + 1, budget, scanned);
    }
}

/// Derives the desktop entry's spec identifier (relative path without extension, `/` replaced with
/// `-`).
/// Preserves exact case for D-Bus activation while the lookup map separately folds case for
/// `app_id` matching.
fn entry_identifier(path: &Path, root: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut identifier = relative.with_extension("").to_str()?.to_owned();
    identifier = identifier.replace('/', "-");
    (!identifier.is_empty()).then_some(identifier)
}

/// Parses `[Desktop Entry]` and declared action groups for `Application` entries, reading
/// unlocalized keys only (single-language shell).
/// Evaluates visibility against SeedDesk's canonical case-sensitive identity and fails closed on
/// malformed or duplicate visibility keys.
fn parse(text: &str) -> Option<(Entry, Option<String>)> {
    enum Group {
        Other,
        Entry,
        Action(String),
    }

    let mut entry = Entry {
        listed: true,
        ..Entry::default()
    };
    let mut wm_class = None;
    let mut kind = None;
    let mut group = Group::Other;
    let mut seen = false;
    let mut ambiguous = false;
    let mut source_keys = [false; 10];
    let mut email_profile_seen = false;
    let mut email_profile_invalid = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            group = match line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            {
                Some("Desktop Entry") => {
                    ambiguous |= seen;
                    seen = true;
                    Group::Entry
                }
                Some(name) => match name.strip_prefix("Desktop Action ") {
                    Some(identifier) if !identifier.trim().is_empty() => {
                        Group::Action(identifier.trim().to_owned())
                    }
                    _ => Group::Other,
                },
                None => Group::Other,
            };
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().to_owned();
        let states_true = value.eq_ignore_ascii_case("true");
        if matches!(&group, Group::Entry) {
            // The ordinary parser keeps its existing last-key behavior.
            // A stronger source recipe requires unambiguous main keys.
            if let Some(index) = [
                "Type",
                "Exec",
                "Terminal",
                "DBusActivatable",
                "Path",
                "TryExec",
                "X-Flatpak",
                "ExecArg",
                "Hidden",
                "NoDisplay",
            ]
            .iter()
            .position(|candidate| *candidate == key.trim())
            {
                ambiguous |= source_keys[index];
                source_keys[index] = true;
            }
            if matches!(
                key.trim(),
                "Terminal" | "DBusActivatable" | "Hidden" | "NoDisplay"
            ) && !value.eq_ignore_ascii_case("true")
                && !value.eq_ignore_ascii_case("false")
            {
                ambiguous = true;
            }
        }
        match &group {
            Group::Entry => match key.trim() {
                "X-SeedDesk-Email" => {
                    email_profile_invalid |= email_profile_seen;
                    email_profile_seen = true;
                    entry.email_profile = match value.as_str() {
                        "mailto-v1" => Some(installed_source::EmailProfile::Mailto),
                        "mailto-attachments-v1" => {
                            Some(installed_source::EmailProfile::MailtoAttachments)
                        }
                        _ => {
                            email_profile_invalid = true;
                            None
                        }
                    };
                }
                "Name" => entry.name = unescape(&value).ok(),
                "Icon" => entry.icon = Some(value),
                "GenericName" => entry.generic_name = unescape(&value).ok(),
                "Comment" => entry.comment = unescape(&value).ok(),
                "Keywords" => entry.keywords = Some(value.replace(';', " ")),
                "Categories" => entry.categories = Some(value),
                "Exec" => entry.exec = Some(value),
                // Reads `ExecArg` for every entry regardless of `Terminal`, because restricting it
                // to entries already marked `Terminal=true` would make the belief decide the fact.
                "ExecArg" => entry.exec_arg = Some(value),
                "X-Flatpak" => {
                    if entry.flatpak.is_some()
                        || !valid_dbus_application_name(&value)
                        || value.split('.').count() < 3
                    {
                        entry.flatpak_malformed = true;
                    } else {
                        entry.flatpak = Some(value);
                    }
                }
                "TryExec" => entry.try_exec = Some(value),
                "MimeType" => entry.mime_type = Some(value),
                "DBusActivatable" => entry.dbus_activatable = states_true,
                "Terminal" => entry.terminal = states_true,
                "Path" => {
                    entry.directory = None;
                    entry.directory_malformed = false;
                    if !value.is_empty() {
                        match unescape(&value) {
                            Ok(path) if Path::new(&path).is_absolute() && !path.contains('\0') => {
                                entry.directory = Some(PathBuf::from(path));
                            }
                            _ => entry.directory_malformed = true,
                        }
                    }
                }
                "NoDisplay" => entry.no_display |= states_true,
                "Hidden" => entry.hidden |= states_true,
                "OnlyShowIn" => {
                    if entry.only_show_in.is_some() {
                        entry.visibility_malformed = true;
                    } else {
                        match parse_string_list(&value) {
                            Some(desktops) => entry.only_show_in = Some(desktops),
                            None => entry.visibility_malformed = true,
                        }
                    }
                }
                "NotShowIn" => {
                    if entry.not_show_in.is_some() {
                        entry.visibility_malformed = true;
                    } else {
                        match parse_string_list(&value) {
                            Some(desktops) => entry.not_show_in = Some(desktops),
                            None => entry.visibility_malformed = true,
                        }
                    }
                }
                "StartupWMClass" => wm_class = Some(value),
                "Type" => kind = Some(value),
                "Actions" => {
                    entry.action_order.clear();
                    for identifier in value
                        .split(';')
                        .map(str::trim)
                        .filter(|identifier| !identifier.is_empty())
                    {
                        if entry.action_order.len() >= MAX_WINDOW_MENU_ENTRIES {
                            break;
                        }
                        if !entry.action_order.iter().any(|known| known == identifier) {
                            entry.action_order.push(identifier.to_owned());
                        }
                    }
                    entry
                        .actions
                        .retain(|identifier, _| entry.action_order.contains(identifier));
                }
                _ => {}
            },
            Group::Action(identifier) => {
                if !entry.action_order.contains(identifier) {
                    continue;
                }
                let action = entry.actions.entry(identifier.clone()).or_default();
                match key.trim() {
                    "Name" => action.name = unescape(&value).ok(),
                    "Exec" => action.exec = Some(value),
                    _ => {}
                }
            }
            Group::Other => {}
        }
    }
    entry.listed = !entry.no_display && !entry.hidden;
    if email_profile_invalid {
        entry.email_profile = None;
    }
    if !seen {
        return None;
    }
    // A link or a directory entry names something that is not a program, so it
    // can never be what a window belongs to.
    if kind.as_ref().is_some_and(|kind| kind != "Application") {
        return None;
    }
    entry.source_classified = kind.as_deref() == Some("Application") && !ambiguous;
    entry.source_direct_exec = entry.source_classified
        && !entry.terminal
        && entry.flatpak.is_none()
        && !entry.flatpak_malformed
        && !source_keys[4] // cwd recipes belong to the Exec/directory owner
        && !source_keys[7]; // terminal command wrappers
    entry.listed &= entry_visible_on_seeddesk(&entry);
    Some((entry, wm_class))
}

/// Parses a Desktop Entry `string(s)` list (optional trailing `;`, preserving explicit empty
/// elements) while unescaping `\;` before splitting.
/// Rejects unknown escape sequences and dangling backslashes as malformed.
fn parse_string_list(value: &str) -> Option<Vec<String>> {
    let mut values = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for character in value.chars() {
        if escaped {
            current.push(match character {
                's' => ' ',
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                '\\' => '\\',
                ';' => ';',
                _ => return None,
            });
            escaped = false;
            continue;
        }
        match character {
            '\\' => escaped = true,
            ';' => {
                values.push(std::mem::take(&mut current));
            }
            // Reject non-ASCII in Desktop Entry strings so malformed NotShowIn lists fail closed.
            character if !character.is_ascii() || character.is_control() => return None,
            character => current.push(character),
        }
    }
    if escaped {
        return None;
    }
    if !current.is_empty() {
        values.push(current);
    }
    Some(values)
}

fn entry_visible_on_seeddesk(entry: &Entry) -> bool {
    // The current Desktop Entry Specification permits both keys but forbids
    // the same desktop name in both. Refuse any such contradictory list rather
    // than inventing precedence for it.
    if entry.visibility_malformed
        || entry.only_show_in.as_ref().is_some_and(|only| {
            entry
                .not_show_in
                .as_ref()
                .is_some_and(|not| only.iter().any(|desktop| not.contains(desktop)))
        })
    {
        return false;
    }
    let only_matches = entry.only_show_in.as_ref().is_some_and(|desktops| {
        desktops
            .iter()
            .any(|desktop| desktop == SEEDDESK_DESKTOP_IDENTITY)
    });
    let not_matches = entry.not_show_in.as_ref().is_some_and(|desktops| {
        desktops
            .iter()
            .any(|desktop| desktop == SEEDDESK_DESKTOP_IDENTITY)
    });
    if only_matches {
        return true;
    }
    if not_matches {
        return false;
    }
    entry.only_show_in.is_none()
}

#[cfg(any(test, feature = "test-support"))]
pub fn check_deferred_missing_identity(
    probe_count: impl Fn() -> usize,
    observe: impl Fn(&str) -> (bool, usize, bool),
) {
    let root = tempfile::tempdir().unwrap();
    forget();
    install_synchronous_index(scan(&[root.path().to_owned()]));
    // This fixture exercises the fallback worker, independently of the
    // event-driven observer used by an ordinary catalog.
    INDEX.with(|held| held.borrow_mut().as_mut().unwrap().observer = None);
    let (requests, incoming) = std::sync::mpsc::channel();
    let (answers, results) = sync_channel(1);
    FRESHNESS.with(|held| held.borrow_mut().worker = Some(FreshnessWorker { requests, results }));
    let identity = "seeddesk-missing-freshness-fixture";
    let probes = probe_count();
    assert!(!describe(identity).named);
    assert!(launch_recipe(identity).is_none());
    assert!(!observe(identity).0);
    assert_eq!(probe_count(), probes);
    let (revision, directories) = incoming.try_recv().unwrap();
    assert_eq!(directories.len(), 1);
    assert!(
        incoming.try_recv().is_err(),
        "all waiting readers share the one check"
    );
    assert!(resolution_pending(identity));
    answers.send((revision, false)).unwrap();
    let described = describe(identity);
    assert!(!resolution_pending(identity));
    assert!(launch_recipe(identity).is_none());
    let declared = observe(identity).1;
    let probes = probe_count();
    for _ in 0..8 {
        assert!(Rc::ptr_eq(&described, &describe(identity)));
        assert!(launch_recipe(identity).is_none());
        assert_eq!(declared, observe(identity).1);
        poll_catalog_prefetch();
    }
    assert_eq!(probe_count(), probes);
    assert!(ANSWERS.with(|held| held.borrow().contains_key(identity)));
    assert!(LAUNCHES.with(|held| held.borrow().contains_key(identity)));
    assert!(observe(identity).2);
    assert!(
        incoming.try_recv().is_err(),
        "a completed miss creates no later freshness work"
    );
    assert!(FRESHNESS.with(|held| held.borrow().waiting.is_none()));
    forget();
}

#[cfg(test)]
mod tests {
    fn context(name: &str) -> ExecContext<'_> {
        ExecContext {
            name,
            ..ExecContext::default()
        }
    }

    #[test]
    fn snap_exports_and_commands_are_found_where_launches_look() {
        let home = tempfile::tempdir().unwrap();
        forget();
        SESSION_HOME.with(|held| *held.borrow_mut() = Some(home.path().to_owned()));
        let roots = data_directories();
        assert_eq!(roots.last(), Some(&PathBuf::from(SNAP_DATA_DIRECTORY)));
        let declared_path = format!("{}{}", home.path().display(), program_search_path_suffix());
        assert_eq!(
            declared_path
                .split(':')
                .map(PathBuf::from)
                .collect::<Vec<_>>(),
            program_search_path()
        );
        assert_eq!(
            program_search_path().last(),
            Some(&PathBuf::from("/snap/bin"))
        );
        forget();
    }

    #[test]
    fn flatpak_exports_use_declared_roots_and_keep_user_override_precedence() {
        let home = tempfile::tempdir().unwrap();
        forget();
        SESSION_HOME.with(|held| *held.borrow_mut() = Some(home.path().to_owned()));
        let export = home
            .path()
            .join(HOME_FLATPAK_DATA_DIRECTORY)
            .join("applications");
        install(
            &export,
            "org.example.Exported.desktop",
            "[Desktop Entry]\nName=Exported\nExec=/bin/sh\nMimeType=text/plain;\n",
        );
        let roots = data_directories();
        assert_eq!(roots[1], home.path().join(HOME_FLATPAK_DATA_DIRECTORY));
        assert!(roots.contains(&PathBuf::from(SYSTEM_FLATPAK_DATA_DIRECTORY)));
        let declared = format!("{}{}", home.path().display(), data_directory_suffix());
        assert_eq!(
            declared.split(':').map(PathBuf::from).collect::<Vec<_>>(),
            roots[1..]
        );
        assert!(icon_search_path()
            .split(':')
            .any(|root| Path::new(root) == export.parent().unwrap().join("icons")));
        let catalog = catalog_from_index(&scan(&entry_directories()));
        let app = catalog
            .iter()
            .find(|app| app.desktop_id == "org.example.Exported")
            .unwrap();
        assert_eq!(app.name, "Exported");
        assert_eq!(app.mime_types, ["text/plain"]);
        let user = home
            .path()
            .join(DEFAULT_HOME_DATA_DIRECTORY)
            .join("applications");
        install(
            &user,
            "org.example.Exported.desktop",
            "[Desktop Entry]\nName=Personal\nExec=/bin/sh --personal\n",
        );
        let catalog = catalog_from_index(&scan(&entry_directories()));
        let matches = catalog
            .iter()
            .filter(|app| app.desktop_id == "org.example.Exported")
            .collect::<Vec<_>>();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].name, "Personal");
        forget();
        SESSION_HOME.with(|held| *held.borrow_mut() = None);
    }

    #[test]
    fn in_place_recipe_edits_publish_once_and_invalidate_cached_launches() {
        seeddesk_test_seal::seal_test!();
        let home = tempfile::tempdir().unwrap();
        seeddesk_core::clock::harness::HarnessClock::install(home.path());
        let root = home
            .path()
            .join(DEFAULT_HOME_DATA_DIRECTORY)
            .join("applications");
        let body = |argument| {
            format!("[Desktop Entry]\nName=Recipe\nExec=/bin/sh {argument}\nActions=New;\n[Desktop Action New]\nName=New\nExec=/bin/sh {argument}\n")
        };
        install(&root, "recipe.desktop", &body("--old"));
        forget();
        SESSION_HOME.with(|held| *held.borrow_mut() = Some(home.path().to_owned()));
        install_synchronous_index(scan(&entry_directories()));
        let old = applications();
        let old_recipe = launch_recipe("recipe").unwrap();
        let stamp = directory_stamp(&root);
        // Write the existing inode: no rename and no directory timestamp change.
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt this fixture proves edits to the existing inode invalidate the catalog without a directory change
        fs::write(root.join("recipe.desktop"), body("--new")).unwrap();
        assert_eq!(directory_stamp(&root), stamp);
        assert!(Rc::ptr_eq(&old, &applications()));
        assert!(catalog_refresh_pending());
        assert!(refresh_catalog_with(|| panic!(
            "coalesce into the existing scan"
        )));
        assert!(!poll_catalog_prefetch());
        let current = launch_recipe("recipe").unwrap();
        assert!(!Rc::ptr_eq(&old_recipe, &current));
        assert_eq!(current.desktop_id, old_recipe.desktop_id);
        assert_eq!(current.command, ["/bin/sh", "--new"]);
        assert_eq!(current.actions[0].command, ["/bin/sh", "--new"]);
        let revision = catalog_revision();
        for _ in 0..8 {
            assert!(!poll_catalog_prefetch());
        }
        assert_eq!(catalog_revision(), revision, "idle polls do not rescan");
        forget();
        SESSION_HOME.with(|held| *held.borrow_mut() = None);
    }

    #[test]
    fn edits_after_scan_completion_remain_pending_on_the_published_watch() {
        seeddesk_test_seal::seal_test!();
        let home = tempfile::tempdir().unwrap();
        seeddesk_core::clock::harness::HarnessClock::install(home.path());
        let root = home
            .path()
            .join(DEFAULT_HOME_DATA_DIRECTORY)
            .join("applications");
        install(
            &root,
            "late.desktop",
            "[Desktop Entry]\nName=Late\nExec=/bin/sh --old\n",
        );
        forget();
        SESSION_HOME.with(|held| *held.borrow_mut() = Some(home.path().to_owned()));
        let index = scan(&entry_directories());
        let catalog = catalog_from_index(&index);
        let (sender, receiver) = sync_channel(1);
        PREFETCH.with(|held| *held.borrow_mut() = Some(receiver));
        // A write after the worker read its inputs but before publication.
        seeddesk_atomic_file::write(
            root.join("late.desktop"),
            "[Desktop Entry]\nName=Late\nExec=/bin/sh --new\n",
        )
        .unwrap();
        sender.send(PrefetchedCatalog { index, catalog }).unwrap();
        assert!(!poll_catalog_prefetch());
        assert!(
            poll_catalog_prefetch(),
            "the published watch retained the later write"
        );
        assert!(!poll_catalog_prefetch());
        assert_eq!(launch_recipe("late").unwrap().command, ["/bin/sh", "--new"]);
        forget();
        SESSION_HOME.with(|held| *held.borrow_mut() = None);
    }

    #[test]
    fn missing_root_observation_ignores_unrelated_files_and_follows_creation() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("exports/share/applications");
        let mut watch = CatalogWatch::new().unwrap();
        watch.directory(&missing).unwrap();
        seeddesk_atomic_file::write(root.path().join("unrelated"), "unchanged catalog").unwrap();
        assert!(!watch.changed());
        fs::create_dir_all(&missing).unwrap();
        assert!(watch.changed());
        let mut watch = CatalogWatch::new().unwrap();
        watch.directory(&missing).unwrap();
        seeddesk_atomic_file::write(missing.join("new.desktop"), "entry").unwrap();
        assert!(watch.changed());
        assert!(
            watch.changed(),
            "invalidation stays set until a replacement scan"
        );
        assert!(watch.relevant(-1, libc::IN_Q_OVERFLOW, b""));
    }

    #[test]
    fn exported_symlink_targets_and_fallback_stamps_observe_in_place_edits() {
        let root = tempfile::tempdir().unwrap();
        let exports = root.path().join("exports");
        fs::create_dir(&exports).unwrap();
        let target = root.path().join("target.desktop");
        seeddesk_atomic_file::write(
            &target,
            "[Desktop Entry]\nName=Export\nExec=/bin/sh --old\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(&target, exports.join("export.desktop")).unwrap();
        set_stamp(&target, 100);
        let index = scan(std::slice::from_ref(&exports));
        let stamp = directory_stamp(&exports);
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt this fixture proves in-place edits of a symlink target invalidate its watch and fallback stamp
        fs::write(
            &target,
            "[Desktop Entry]\nName=Export\nExec=/bin/sh --new\n",
        )
        .unwrap();
        set_stamp(&target, 200);
        assert_eq!(directory_stamp(&exports), stamp);
        assert!(index.observer.as_ref().unwrap().changed());
        assert!(
            directories_changed(&index.directories),
            "fallback includes entry content stamps"
        );
    }

    #[test]
    fn working_directory_metadata_is_absolute_decoded_and_inherited_by_actions() {
        let root = tempfile::tempdir().unwrap();
        install(root.path(), "working.desktop", "[Desktop Entry]\nName=Working\nExec=/bin/sh\nPath=/a\\sb/it's\\s$HOME\nActions=New;\n[Desktop Action New]\nName=New\nExec=/bin/sh --new\n");
        let app = catalog_under(&[root.path()]).remove(0);
        assert_eq!(app.directory.as_deref(), Some(Path::new("/a b/it's $HOME")));
        assert_eq!(app.actions[0].directory, app.directory);
        for value in ["relative", "/invalid\\q", "/contains\0nul"] {
            install(
                root.path(),
                "working.desktop",
                &format!("[Desktop Entry]\nName=Working\nExec=/bin/sh\nPath={value}\n"),
            );
            assert!(catalog_under(&[root.path()]).is_empty());
        }
    }

    #[test]
    fn desktop_ids_win_over_wm_class_aliases_without_losing_catalog_rows() {
        let alias = tempfile::tempdir().unwrap();
        let own = tempfile::tempdir().unwrap();
        let duplicate = tempfile::tempdir().unwrap();
        install(alias.path(), "first.desktop", &format!("[Desktop Entry]\nType=Application\nName=First\nExec={REAL_PROGRAM}\nStartupWMClass=SECOND\n"));
        install(
            own.path(),
            "second.desktop",
            &format!("[Desktop Entry]\nType=Application\nName=Second\nExec={REAL_PROGRAM}\n"),
        );
        install(duplicate.path(), "first.desktop", &format!("[Desktop Entry]\nType=Application\nName=Duplicate\nExec={REAL_PROGRAM}\nStartupWMClass=other-alias\n"));
        for roots in [
            [alias.path(), own.path(), duplicate.path()],
            [own.path(), alias.path(), duplicate.path()],
        ] {
            let index = scan(&roots.map(Path::to_path_buf));
            assert_eq!(index.catalog.len(), 2);
            assert_eq!(index.entries["second"].name.as_deref(), Some("Second"));
            assert_eq!(index.entries["first"].name.as_deref(), Some("First"));
            assert_eq!(
                index.entries["other-alias"].name.as_deref(),
                Some("Duplicate"),
                "duplicate-ID aliases remain available"
            );
        }
        // Hidden own IDs still mask lower-precedence copies and beat aliases.
        install(own.path(), "second.desktop", &format!("[Desktop Entry]\nType=Application\nName=Hidden\nExec={REAL_PROGRAM}\nHidden=true\n"));
        install(
            duplicate.path(),
            "second.desktop",
            &format!("[Desktop Entry]\nType=Application\nName=Lower\nExec={REAL_PROGRAM}\n"),
        );
        let index = scan(&[
            alias.path().to_owned(),
            own.path().to_owned(),
            duplicate.path().to_owned(),
        ]);
        assert!(index.entries["second"].hidden);
        assert_eq!(index.catalog.len(), 2);
    }

    use super::*;

    fn describe_under(root: &Path, app_id: &str) -> Program {
        forget();
        let program = INDEX.with(|index| {
            *index.borrow_mut() = Some(scan(&[root.to_path_buf()]));
            let entry = {
                let index = index.borrow();
                let scanned = index.as_ref().expect("the scan was just installed");
                entry_keys(app_id)
                    .iter()
                    .find_map(|key| scanned.entries.get(key).cloned())
            };
            assemble(app_id, entry.as_deref())
        });
        forget();
        program
    }

    fn install(root: &Path, file: &str, body: &str) {
        fs::create_dir_all(root).unwrap();
        seeddesk_atomic_file::write(root.join(file), body).unwrap();
    }

    fn catalog_under(roots: &[&Path]) -> Vec<Application> {
        forget();
        let listed = INDEX.with(|index| {
            *index.borrow_mut() = Some(scan(
                &roots
                    .iter()
                    .map(|root| root.to_path_buf())
                    .collect::<Vec<_>>(),
            ));
            let index = index.borrow();
            let scanned = index.as_ref().expect("the scan was just installed");
            let mut sorted = scanned
                .catalog
                .iter()
                .filter_map(|entry| launchable(entry))
                .collect::<Vec<_>>();
            sorted.sort_by(|left, right| left.name.cmp(&right.name));
            sorted
        });
        forget();
        listed
    }

    const REAL_PROGRAM: &str = "/bin/sh";

    #[test]
    fn desktop_entry_scan_skips_fifos_and_oversized_files() {
        use std::os::unix::ffi::OsStrExt;
        let root = tempfile::tempdir().unwrap();
        let fifo =
            std::ffi::CString::new(root.path().join("blocked.desktop").as_os_str().as_bytes())
                .unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        install(
            root.path(),
            "ready.desktop",
            &format!("[Desktop Entry]\nType=Application\nName=Ready\nExec={REAL_PROGRAM}\n"),
        );
        install(
            root.path(),
            "oversized.desktop",
            &"x".repeat(1024 * 1024 + 1),
        );
        install(
            root.path(),
            "invalid.desktop",
            "[Desktop Entry]\nType=Application\n",
        );
        let index = scan(&[root.path().to_path_buf()]);
        assert_eq!(
            catalog_from_index(&index)
                .iter()
                .map(|app| app.name.as_str())
                .collect::<Vec<_>>(),
            ["Ready"]
        );
        assert!(index.entries.contains_key("ready"));
        assert!(!index.entries.contains_key("blocked"));
    }

    #[test]
    fn the_user_s_own_entries_are_read_from_the_home_the_broker_named() {
        let home = tempfile::tempdir().unwrap();
        forget();
        adopt_session_home(home.path());
        let directories = entry_directories();
        assert_eq!(
            directories.first(),
            Some(&home.path().join(".local/share/applications")),
            "the user's own directory is looked at first: {directories:?}"
        );
        assert!(
            directories.contains(&PathBuf::from("/usr/share/applications")),
            "and the system's is looked at too: {directories:?}"
        );
        install(
            &home.path().join(".local/share/applications"),
            "mine.desktop",
            &format!("[Desktop Entry]\nType=Application\nName=Mine\nExec={REAL_PROGRAM}\n"),
        );
        // This assertion is about the session-home path. Leave the background
        // behavior to its focused test below and take the established
        // synchronous fallback so the catalog includes the entry just written.
        install_synchronous_index(scan(&entry_directories()));
        assert!(
            applications().iter().any(|listed| listed.name == "Mine"),
            "a program installed for this user alone must be offered"
        );
        forget();
        SESSION_HOME.with(|home| *home.borrow_mut() = None);
    }

    /// Config directories derive from the broker-declared session home because generations launch
    /// with an empty environment, and launched apps inherit the same roots so written config is
    /// readable here.
    #[test]
    fn the_configuration_directories_come_from_the_home_the_broker_named() {
        let home = tempfile::tempdir().unwrap();
        forget();
        adopt_session_home(home.path());
        let directories = config_directories();
        assert_eq!(directories.first(), Some(&home.path().join(".config")));
        assert!(directories.contains(&PathBuf::from("/etc/xdg")));
        forget();
        SESSION_HOME.with(|home| *home.borrow_mut() = None);
    }

    #[test]
    fn a_link_fills_only_the_uri_codes_and_arrives_unchanged() {
        let uri = b"https://example.com/search?q=one+two&a=b#top";
        let (arguments, filled) =
            exec_arguments_for_uri("/usr/bin/browser --new %u --keep", context("Browser"), uri);
        assert!(filled);
        assert_eq!(
            arguments,
            vec![
                b"/usr/bin/browser".to_vec(),
                b"--new".to_vec(),
                uri.to_vec(),
                b"--keep".to_vec(),
            ]
        );

        // An entry that only opens files on this machine has no place for a
        // link, and is started without one rather than on a made-up path.
        let (arguments, filled) =
            exec_arguments_for_uri("/usr/bin/viewer %f", context("Viewer"), uri);
        assert!(!filled);
        assert_eq!(arguments, vec![b"/usr/bin/viewer".to_vec()]);

        assert!(exec_takes_uri("/usr/bin/browser %U"));
        assert!(!exec_takes_uri("/usr/bin/viewer %f"));
        assert!(!exec_takes_uri("/usr/bin/thing 100%%u"));
    }

    /// Verifies cold-catalog prefetch returns immediately when the channel is empty (never blocking
    /// broker input) and updates catalog identity on completion so an open menu recomposes.
    #[test]
    fn the_initial_catalog_is_nonblocking_and_replaces_its_placeholder() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "ready.desktop",
            &format!("[Desktop Entry]\nType=Application\nName=Ready\nExec={REAL_PROGRAM}\n"),
        );
        let index = scan(&[root.path().to_path_buf()]);
        let catalog = catalog_from_index(&index);
        let (sender, receiver) = sync_channel(1);
        forget();
        PREFETCH.with(|prefetch| *prefetch.borrow_mut() = Some(receiver));

        let pending = applications();
        assert!(
            pending.is_empty(),
            "a pending scan has one empty placeholder"
        );

        sender.send(PrefetchedCatalog { index, catalog }).unwrap();
        let ready = applications();
        assert!(
            ready.iter().any(|application| application.name == "Ready"),
            "the completed scan must replace the placeholder"
        );
        assert!(
            !Rc::ptr_eq(&pending, &ready),
            "a new catalog identity makes an open menu rebuild its rows"
        );
        forget();
    }

    fn set_stamp(path: &Path, seconds: u64) {
        fs::File::open(path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
            .unwrap();
    }

    #[test]
    fn adding_a_nested_entry_changes_the_catalog_without_a_root_stamp_change() {
        let root = tempfile::tempdir().unwrap();
        let vendor = root.path().join("vendor");
        fs::create_dir(&vendor).unwrap();
        set_stamp(root.path(), 100);
        set_stamp(&vendor, 100);
        let index = scan(&[root.path().to_owned()]);
        install(
            &vendor,
            "new.desktop",
            "[Desktop Entry]\nType=Application\nName=New\nExec=/bin/sh\n",
        );
        set_stamp(root.path(), 100);
        set_stamp(&vendor, 200);
        assert!(directories_changed(&index.directories));
        assert!(scan(&[root.path().to_owned()])
            .entries
            .contains_key("vendor-new"));
    }

    #[test]
    fn removing_a_nested_entry_changes_the_catalog_without_a_root_stamp_change() {
        let root = tempfile::tempdir().unwrap();
        let vendor = root.path().join("vendor");
        install(
            &vendor,
            "new.desktop",
            "[Desktop Entry]\nType=Application\nName=New\nExec=/bin/sh\n",
        );
        set_stamp(root.path(), 100);
        set_stamp(&vendor, 100);
        let index = scan(&[root.path().to_owned()]);
        fs::remove_file(vendor.join("new.desktop")).unwrap();
        set_stamp(root.path(), 100);
        set_stamp(&vendor, 200);
        assert!(directories_changed(&index.directories));
        assert!(!scan(&[root.path().to_owned()])
            .entries
            .contains_key("vendor-new"));
    }

    #[test]
    fn unchanged_scanned_directories_keep_their_freshness() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("vendor")).unwrap();
        let index = scan(&[root.path().to_owned()]);
        assert!(!directories_changed(&index.directories));
        assert_eq!(index.directories.len(), 2);
    }

    #[test]
    fn a_missing_catalog_root_is_stamped_before_it_can_be_created() {
        let root = tempfile::tempdir().unwrap();
        let absent = root.path().join("absent");
        let index = scan(std::slice::from_ref(&absent));
        assert_eq!(index.directories, [(absent.clone(), None)]);
        fs::create_dir(absent).unwrap();
        assert!(directories_changed(&index.directories));
    }

    #[test]
    fn a_refresh_keeps_the_old_catalog_until_its_explicit_completion() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "old.desktop",
            "[Desktop Entry]\nType=Application\nName=Old\nExec=/bin/sh\n",
        );
        forget();
        install_synchronous_index(scan(&[root.path().to_owned()]));
        let old = applications();
        let (sender, receiver) = sync_channel(1);
        assert!(refresh_catalog_with(|| Some(receiver)));
        assert!(catalog_refresh_pending());
        assert!(refresh_catalog_with(|| panic!(
            "a running scan cannot be replaced"
        )));
        assert!(Rc::ptr_eq(&old, &applications()));
        assert!(matches!(lookup("new"), Lookup::Pending));
        install(
            root.path(),
            "new.desktop",
            "[Desktop Entry]\nType=Application\nName=New\nExec=/bin/sh\n",
        );
        let index = scan(&[root.path().to_owned()]);
        let catalog = catalog_from_index(&index);
        sender.send(PrefetchedCatalog { index, catalog }).unwrap();
        // This fixture controls a current completion directly. The observer's
        // stale-receipt fence is covered separately by installed_source tests.
        assert!(!poll_catalog_prefetch_with(|| panic!(
            "current completion needs no rescan"
        )));
        assert!(!catalog_refresh_pending());
        let new = applications();
        assert!(!Rc::ptr_eq(&old, &new));
        assert!(new.iter().any(|app| app.name == "New"));
        assert!(launch_recipe("new").is_some());
        forget();
    }

    #[test]
    fn a_deferred_unchanged_check_caches_a_missing_identity_without_more_work() {
        check_deferred_missing_identity(|| 0, |_| (false, 0, true));
    }

    #[test]
    fn a_nested_stamp_refresh_keeps_the_old_catalog_until_poll_publication() {
        seeddesk_test_seal::seal_test!();
        let home = tempfile::tempdir().unwrap();
        seeddesk_core::clock::harness::HarnessClock::install(home.path());
        let root = home.path().join(".local/share/applications");
        let vendor = root.join("vendor");
        install(
            &vendor,
            "old.desktop",
            "[Desktop Entry]\nType=Application\nName=Old nested fixture\nExec=/bin/sh\n",
        );
        set_stamp(&root, 100);
        set_stamp(&vendor, 100);
        forget();
        SESSION_HOME.with(|held| *held.borrow_mut() = Some(home.path().to_owned()));
        install_synchronous_index(scan(&entry_directories()));
        let old = applications();
        install(
            &vendor,
            "new.desktop",
            "[Desktop Entry]\nType=Application\nName=New nested fixture\nExec=/bin/sh\n",
        );
        set_stamp(&root, 100);
        set_stamp(&vendor, 200);
        let waiting = applications();
        assert!(Rc::ptr_eq(&old, &waiting));
        assert!(catalog_refresh_pending());
        assert!(!waiting.iter().any(|entry| entry.desktop_id == "vendor-new"));
        assert!(!poll_catalog_prefetch());
        let current = applications();
        assert!(!Rc::ptr_eq(&old, &current));
        assert!(current.iter().any(|entry| entry.desktop_id == "vendor-new"));
        assert!(launch_recipe("vendor-new").is_some());
        forget();
        SESSION_HOME.with(|held| *held.borrow_mut() = None);
    }

    /// Under the test harness clock, initial catalog scanning completes synchronously during
    /// session-home adoption so background thread timing cannot flake menu scenarios.
    #[test]
    fn under_the_harness_the_initial_catalog_is_scanned_before_the_handshake_answers() {
        seeddesk_test_seal::seal_test!();
        let home = tempfile::tempdir().unwrap();
        seeddesk_core::clock::harness::HarnessClock::install(home.path());
        install(
            &home.path().join(".local/share/applications"),
            "mine.desktop",
            &format!("[Desktop Entry]\nType=Application\nName=Mine\nExec={REAL_PROGRAM}\n"),
        );
        forget();
        adopt_session_home(home.path());
        assert!(
            PREFETCH.with(|prefetch| prefetch.borrow().is_none()),
            "a scan was left running for the session's clock to race"
        );
        assert!(
            applications().iter().any(|listed| listed.name == "Mine"),
            "the first catalog under the harness is the scanned one"
        );
        forget();
        SESSION_HOME.with(|held| *held.borrow_mut() = None);
    }

    /// A window lookup keeps the existing scan and answers provisionally until
    /// its sender publishes the complete catalog.
    #[test]
    fn a_window_lookup_invalidates_the_pending_catalog_placeholder() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "mine.desktop",
            &format!("[Desktop Entry]\nType=Application\nName=Mine\nExec={REAL_PROGRAM}\n"),
        );
        let index = scan(&[root.path().to_path_buf()]);
        let catalog = catalog_from_index(&index);
        let (sender, receiver) = sync_channel(1);
        forget();
        PREFETCH.with(|prefetch| *prefetch.borrow_mut() = Some(receiver));
        let pending = applications();
        assert!(pending.is_empty());
        assert!(matches!(lookup("mine"), Lookup::Pending));
        assert!(!describe("mine").named);
        assert!(launch_recipe("mine").is_none());
        assert!(INDEX.with(|index| index.borrow().is_none()));
        assert!(PREFETCH.with(|prefetch| prefetch.borrow().is_some()));
        assert!(ANSWERS.with(|answers| !answers.borrow().contains_key("mine")));
        assert!(LAUNCHES.with(|launches| !launches.borrow().contains_key("mine")));
        assert!(matches!(lookup(""), Lookup::Complete(None)));
        assert!(matches!(lookup("/unsafe"), Lookup::Complete(None)));
        sender.send(PrefetchedCatalog { index, catalog }).unwrap();
        assert_eq!(describe("mine").name, "Mine");
        assert!(launch_recipe("mine").is_some());
        let ready = applications();
        assert!(!Rc::ptr_eq(&pending, &ready));
        let missing = describe("absent");
        assert!(Rc::ptr_eq(&missing, &describe("absent")));
        forget();
    }

    #[test]
    fn an_installed_entry_becomes_one_launchable_row() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "writer.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nName=Writer\nGenericName=Word Processor\n\
                 Comment=Write documents\nIcon=writer\nCategories=Office;WordProcessor;\n\
                 Keywords=text;document;\nExec={REAL_PROGRAM} --writer %U\n"
            ),
        );
        let listed = catalog_under(&[root.path()]);
        assert_eq!(listed.len(), 1, "{listed:?}");
        let writer = &listed[0];
        assert_eq!(writer.name, "Writer");
        assert_eq!(writer.detail, "Word Processor");
        assert_eq!(writer.icon, "writer");
        assert_eq!(writer.categories, vec!["Office", "WordProcessor"]);
        assert_eq!(
            writer.command,
            vec![REAL_PROGRAM.to_owned(), "--writer".to_owned()],
            "the field code names a file this launch does not have, so it is dropped"
        );
        assert!(!writer.terminal);
        assert!(writer.actions.is_empty());
        for word in ["writer", "word processor", "write documents", "document"] {
            assert!(
                writer.search.contains(word),
                "a search must reach {word:?} through {:?}",
                writer.search
            );
        }
    }

    /// Verifies action ordering comes from the `Actions` key list rather than INI group order, and
    /// each action keeps its own group's `Exec`.
    #[test]
    fn an_installed_entry_contributes_its_declared_actions() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "terminal.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nName=Terminal\nExec={REAL_PROGRAM}\n\
                 Terminal=true\nActions=new-window;preferences;missing;new-window;\n\
                 [Desktop Action preferences]\nName=Preferences\nExec={REAL_PROGRAM} --preferences\n\
                 [Desktop Action new-window]\nName=New Window\nExec={REAL_PROGRAM} --window %U\n\
                 [Desktop Action undeclared]\nName=Never shown\nExec={REAL_PROGRAM} --undeclared\n"
            ),
        );
        let listed = catalog_under(&[root.path()]);
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(
            listed[0].actions,
            vec![
                ApplicationAction {
                    identifier: "new-window".to_owned(),
                    name: "New Window".to_owned(),
                    command: vec![REAL_PROGRAM.to_owned(), "--window".to_owned()],
                    desktop_id: "terminal".to_owned(),
                    dbus_name: None,
                    terminal: true,
                    directory: None,
                },
                ApplicationAction {
                    identifier: "preferences".to_owned(),
                    name: "Preferences".to_owned(),
                    command: vec![REAL_PROGRAM.to_owned(), "--preferences".to_owned()],
                    desktop_id: "terminal".to_owned(),
                    dbus_name: None,
                    terminal: true,
                    directory: None,
                },
            ],
            "only complete declared groups are offered, in declaration order"
        );
    }

    #[test]
    fn an_invalid_desktop_action_is_left_out_without_hiding_the_program() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "reader.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nName=Reader\nExec={REAL_PROGRAM}\n\
                 Actions=empty;control;missing-program;good;\n\
                 [Desktop Action empty]\nName=\nExec={REAL_PROGRAM}\n\
                 [Desktop Action control]\nName=First\tSecond\nExec={REAL_PROGRAM}\n\
                 [Desktop Action missing-program]\nName=Missing\nExec=/seeddesk-no-such-program-19f03\n\
                 [Desktop Action good]\nName=Open another\nExec={REAL_PROGRAM} --another\n"
            ),
        );
        let listed = catalog_under(&[root.path()]);
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(
            listed[0].actions,
            vec![ApplicationAction {
                identifier: "good".to_owned(),
                name: "Open another".to_owned(),
                command: vec![REAL_PROGRAM.to_owned(), "--another".to_owned()],
                desktop_id: "reader".to_owned(),
                dbus_name: None,
                terminal: false,
                directory: None,
            }]
        );
    }

    #[test]
    fn desktop_visibility_uses_the_canonical_case_sensitive_identity() {
        let root = tempfile::tempdir().unwrap();
        let body = |name: &str, visibility: &str| {
            format!(
                "[Desktop Entry]\nType=Application\nName={name}\nExec={REAL_PROGRAM}\n{visibility}"
            )
        };
        install(
            root.path(),
            "visible.desktop",
            &body("Visible", "OnlyShowIn=GNOME;SeedDesk;\n"),
        );
        install(
            root.path(),
            "wrong-case.desktop",
            &body("Wrong case", "OnlyShowIn=seeddesk;\n"),
        );
        install(
            root.path(),
            "excluded.desktop",
            &body("Excluded", "NotShowIn=SeedDesk;\n"),
        );
        install(
            root.path(),
            "other-exclusion.desktop",
            &body("Other exclusion", "NotShowIn=GNOME;KDE\n"),
        );
        let names = catalog_under(&[root.path()])
            .into_iter()
            .map(|application| application.name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["Other exclusion", "Visible"]);
    }

    /// Guards against malformed or conflicting visibility lists widening a restricted entry into an
    /// unrestricted launcher row, while preserving `NoDisplay`/`Hidden` exclusions.
    #[test]
    fn malformed_or_conflicting_visibility_never_widens_an_entry() {
        let root = tempfile::tempdir().unwrap();
        let body = |name: &str, visibility: &str| {
            format!(
                "[Desktop Entry]\nType=Application\nName={name}\nExec={REAL_PROGRAM}\n{visibility}"
            )
        };
        for (file, visibility) in [
            ("dangling.desktop", "OnlyShowIn=SeedDesk\\\n"),
            ("unknown-escape.desktop", "OnlyShowIn=SeedDesk\\q;\n"),
            ("non-ascii.desktop", "NotShowIn=GNOMÉ;\n"),
            (
                "duplicate.desktop",
                "OnlyShowIn=SeedDesk;\nOnlyShowIn=SeedDesk;\n",
            ),
            (
                "conflict.desktop",
                "OnlyShowIn=SeedDesk;\nNotShowIn=SeedDesk;\n",
            ),
            (
                "nodisplay.desktop",
                "OnlyShowIn=SeedDesk;\nNoDisplay=true\n",
            ),
            ("hidden.desktop", "OnlyShowIn=SeedDesk;\nHidden=true\n"),
        ] {
            install(root.path(), file, &body(file, visibility));
        }
        assert!(catalog_under(&[root.path()]).is_empty());
        assert_eq!(
            parse_string_list(r"GNOME;Seed\;Desk;KDE"),
            Some(vec![
                "GNOME".to_owned(),
                "Seed;Desk".to_owned(),
                "KDE".to_owned()
            ])
        );
    }

    #[test]
    fn disjoint_visibility_lists_and_explicit_empty_values_follow_the_spec() {
        let root = tempfile::tempdir().unwrap();
        let body = |name: &str, visibility: &str| {
            format!(
                "[Desktop Entry]\nType=Application\nName={name}\nExec={REAL_PROGRAM}\n{visibility}"
            )
        };
        install(
            root.path(),
            "disjoint.desktop",
            &body("Disjoint", "OnlyShowIn=SeedDesk;\nNotShowIn=GNOME;KDE;\n"),
        );
        install(
            root.path(),
            "empty-only.desktop",
            &body("Empty only", "OnlyShowIn=\n"),
        );
        install(
            root.path(),
            "empty-not.desktop",
            &body("Empty not", "NotShowIn=\n"),
        );
        install(
            root.path(),
            "explicit-empty.desktop",
            &body("Explicit empty", "OnlyShowIn=SeedDesk;;GNOME;\n"),
        );
        let names = catalog_under(&[root.path()])
            .into_iter()
            .map(|application| application.name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["Disjoint", "Empty not", "Explicit empty"]);
        assert_eq!(parse_string_list(""), Some(Vec::new()));
        assert_eq!(
            parse_string_list("SeedDesk;;GNOME;"),
            Some(vec![
                "SeedDesk".to_owned(),
                String::new(),
                "GNOME".to_owned()
            ])
        );
    }

    #[test]
    fn type_queries_use_prepared_recipes_and_ancestry_after_sources_are_removed() {
        let _held = hold_test_catalog();
        let root = tempfile::tempdir().unwrap();
        let entries = root.path().join("applications");
        let data = root.path().join("data");
        fs::create_dir_all(&entries).unwrap();
        fs::create_dir_all(data.join("mime")).unwrap();
        install(&entries, "reader.desktop", "[Desktop Entry]\nType=Application\nName=Reader\nExec=/bin/sh %u\nNoDisplay=true\nMimeType=application/x-parent;\n");
        seeddesk_atomic_file::write(
            data.join(MIME_SUBCLASSES),
            "application/x-child application/x-parent\napplication/x-parent application/x-root\n",
        )
        .unwrap();
        let mut index = scan_with_context(
            std::slice::from_ref(&entries),
            &[PathBuf::from("/bin")],
            std::slice::from_ref(&data),
        );
        index.directories.clear();
        index.observer = None;
        install_synchronous_index(index);
        fs::remove_file(entries.join("reader.desktop")).unwrap();
        fs::remove_file(data.join(MIME_SUBCLASSES)).unwrap();
        let ancestors = cached_mime_ancestors("application/x-child");
        assert_eq!(ancestors, ["application/x-parent", "application/x-root"]);
        let recipes = cached_handlers_for(&ancestors, None).unwrap();
        assert_eq!(recipes.len(), 1);
        assert_eq!(recipes[0].name, "Reader");
        assert!(exec_takes_uri(&recipes[0].exec));
        assert_eq!(
            cached_entry_launch("reader.desktop").unwrap().name,
            "Reader"
        );
        assert!(cached_entry_launch("missing.desktop").is_none());
        assert_eq!(handler_types().unwrap(), ["application/x-parent"]);
        assert!(cached_handlers_for(&["unrelated/type".to_owned()], None)
            .unwrap()
            .is_empty());
        assert_eq!(
            cached_handlers_for(&[], Some("reader.desktop"))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn flatpak_identity_comes_only_from_unambiguous_installed_metadata() {
        let root = tempfile::tempdir().unwrap();
        for (id, metadata, expected) in [
            (
                "valid",
                "X-Flatpak=org.example.Reader\n",
                Some("org.example.Reader"),
            ),
            ("missing", "", None),
            ("invalid", "X-Flatpak=../org.example.Reader\n", None),
            (
                "duplicate",
                "X-Flatpak=org.example.Reader\nX-Flatpak=org.example.Other\n",
                None,
            ),
            ("empty", "X-Flatpak=\n", None),
        ] {
            install(root.path(), &format!("{id}.desktop"), &format!(
                "[Desktop Entry]\nType=Application\nName={id}\nExec={REAL_PROGRAM} --app-id=org.example.Forged %u\n{metadata}"));
            let listed = catalog_under(&[root.path()]);
            let app = listed.iter().find(|app| app.name == id).unwrap();
            assert_eq!(app.flatpak.as_deref(), expected, "{id}");
        }
    }

    /// A valid `DBusActivatable` entry is startable without `Exec` and keeps
    /// the case-preserving desktop-file identity as its service name. An
    /// invalid service identity falls back to the ordinary `Exec` contract.
    #[test]
    fn dbus_activatable_entries_use_valid_desktop_file_identities() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "org.example.Reader.desktop",
            "[Desktop Entry]\nType=Application\nName=Reader\nDBusActivatable=true\n",
        );
        install(
            root.path(),
            "invalid.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nName=Fallback\nDBusActivatable=true\nExec={REAL_PROGRAM}\n"
            ),
        );
        let listed = catalog_under(&[root.path()]);
        let reader = listed
            .iter()
            .find(|application| application.name == "Reader")
            .unwrap();
        assert_eq!(reader.dbus_name.as_deref(), Some("org.example.Reader"));
        assert!(reader.command.is_empty(), "D-Bus activation needs no Exec");
        let fallback = listed
            .iter()
            .find(|application| application.name == "Fallback")
            .unwrap();
        assert_eq!(fallback.dbus_name, None);
        assert_eq!(fallback.command, [REAL_PROGRAM]);
        for name in [
            "org.example.Reader",
            "org.example.Reader-2",
            "org.example._Reader",
        ] {
            assert!(valid_dbus_application_name(name), "{name}");
        }
        for name in ["Reader", "org..Reader", "org.2Reader", "org.example/Reader"] {
            assert!(!valid_dbus_application_name(name), "{name}");
        }
    }

    #[test]
    fn an_entry_that_starts_nothing_is_never_offered() {
        let root = tempfile::tempdir().unwrap();
        let body = |extra: &str| {
            format!("[Desktop Entry]\nType=Application\nName=Thing\nExec={REAL_PROGRAM}\n{extra}")
        };
        install(root.path(), "hidden.desktop", &body("NoDisplay=true\n"));
        install(root.path(), "deleted.desktop", &body("Hidden=true\n"));
        install(
            root.path(),
            "missing.desktop",
            "[Desktop Entry]\nType=Application\nName=Thing\n\
             Exec=/usr/bin/seeddesk-no-such-program-7f3a\n",
        );
        install(
            root.path(),
            "untried.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nName=Thing\nExec={REAL_PROGRAM}\n\
                 TryExec=/usr/bin/seeddesk-no-such-program-7f3a\n"
            ),
        );
        install(
            root.path(),
            "commandless.desktop",
            "[Desktop Entry]\nType=Application\nName=Thing\nExec=%U\n",
        );
        install(
            root.path(),
            "nameless.desktop",
            &format!("[Desktop Entry]\nType=Application\nExec={REAL_PROGRAM}\n"),
        );
        assert!(catalog_under(&[root.path()]).is_empty());
    }

    #[test]
    fn one_program_installed_twice_is_listed_once() {
        let user = tempfile::tempdir().unwrap();
        let system = tempfile::tempdir().unwrap();
        install(
            user.path(),
            "reader.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nName=Reader\nExec={REAL_PROGRAM} --mine\n"
            ),
        );
        install(
            system.path(),
            "reader.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nName=Reader\nExec={REAL_PROGRAM} --theirs\n"
            ),
        );
        let listed = catalog_under(&[user.path(), system.path()]);
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].command.last().map(String::as_str), Some("--mine"));
    }

    #[test]
    fn desktop_text_values_decode_once_and_preserve_escaped_name_edges() {
        let name = " Approved\\s%c ";
        let (entry, _) = parse(
            r#"[Desktop Entry]
Type=Application
Name=\sApproved\\s%c\s
GenericName=Default\slaunch
Comment=Keep\\ntext
Exec=/usr/bin/true %c
Actions=Show;
[Desktop Action Show]
Name=Action\s%u\\s
Exec=/usr/bin/true %c
"#,
        )
        .unwrap();
        let app = launchable_in(&entry, &[]).unwrap();
        assert_eq!(app.name, name);
        assert_eq!(app.detail, "Default launch");
        assert_eq!(entry.comment.as_deref(), Some(r"Keep\ntext"));
        assert_eq!(app.command, vec!["/usr/bin/true", name]);
        assert_eq!(app.actions[0].name, r"Action %u\s");
        assert_eq!(app.actions[0].command, app.command);
        let (invalid, _) =
            parse("[Desktop Entry]\nType=Application\nName=invalid\\q\nExec=/usr/bin/true\n")
                .unwrap();
        assert!(launchable_in(&invalid, &[]).is_none());
    }

    #[test]
    fn rendered_launcher_icon_and_try_exec_paths_decode_once_in_the_existing_catalog() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let pictures = root.path().join(r"pictures \s");
        fs::create_dir(&pictures).unwrap();
        let icon = pictures.join(r"approved %i\s.png");
        let png = seeddesk_core::png::encode_rgba(1, 1, &[31, 47, 59, 255]).unwrap();
        seeddesk_atomic_file::write(&icon, png).unwrap();
        let executable = root.path().join(r"tool \s ");
        seeddesk_atomic_file::write(&executable, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let escaped = executable
            .to_str()
            .unwrap()
            .replace('\\', "\\\\")
            .replace(' ', "\\s");
        let input = format!("[Desktop Entry]\nType=Application\nName=Input\nExec=/usr/bin/true %i %c\nTryExec={escaped}\n");
        let parsed = crate::dynamic_launcher::entry::parse(input.as_bytes()).unwrap();
        let name = r" Chosen \s%c ";
        let rendered = parsed.render(name, &icon).unwrap();
        install(root.path(), "Org.Writer.desktop", &rendered);
        let index = scan(&[root.path().into()]);
        let catalog = catalog_from_index_in(&index, &[]);
        assert_eq!(catalog.len(), 1);
        let application = &catalog[0];
        assert_eq!(application.name, name);
        assert_eq!(
            application.command,
            ["/usr/bin/true", "--icon", icon.to_str().unwrap(), name]
        );
        let entry = index.entries.get("org.writer").unwrap();
        assert_eq!(
            assemble("Org.Writer", Some(entry)).icon_names[0],
            icon.to_str().unwrap()
        );
        // ExecContext keeps the original encoded icon and expands it once.
        assert_ne!(application.icon, icon.to_str().unwrap());
        assert_eq!(
            exec_arguments("/usr/bin/true %i %c", application.exec_context()),
            application.command
        );
        fs::remove_file(executable).unwrap();
        assert!(catalog_from_index_in(&index, &[]).is_empty());
        let (invalid, _) = parse("[Desktop Entry]\nType=Application\nName=Invalid\nExec=/usr/bin/true\nTryExec=broken\\q\n").unwrap();
        assert!(launchable_in(&invalid, &[]).is_none());
    }

    #[test]
    fn desktop_metadata_is_literal_in_every_exec_expansion() {
        let path = Path::new(r"/entries/a %c '$\file.desktop");
        let context = ExecContext {
            name: r"Name %i '$\",
            icon: r"an\sicon\\%k'$",
            desktop_file: Some(path),
        };
        let template = r#"/fixture %i --source=%k %c "" %%"#;
        let expected = vec![
            "/fixture".to_owned(),
            "--icon".to_owned(),
            r"an icon\%k'$".to_owned(),
            format!("--source={}", path.display()),
            context.name.to_owned(),
            String::new(),
            "%".to_owned(),
        ];
        assert_eq!(exec_arguments(template, context), expected);
        assert_eq!(
            autostart::startup_arguments(template, context.name, context.icon, path).unwrap(),
            expected
        );
        let mut expected = expected
            .into_iter()
            .map(String::into_bytes)
            .collect::<Vec<_>>();
        let resource = b"/a %i '$\\\xff";
        expected.push(resource.to_vec());
        assert_eq!(
            exec_arguments_for_file(&format!("{template} %f"), context, resource),
            (expected.clone(), true)
        );
        assert_eq!(
            exec_arguments_for_uri(&format!("{template} %u"), context, resource),
            (expected, true)
        );
        assert_eq!(
            exec_arguments(
                "/fixture %i %k \"\"",
                ExecContext {
                    name: "Name",
                    ..ExecContext::default()
                }
            ),
            ["/fixture", "", ""],
            "an absent icon adds nothing; an unknown source expands to an empty argument"
        );
    }

    #[test]
    fn catalog_metadata_uses_selected_file_for_main_and_action_recipes() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("fixture-executable");
        seeddesk_atomic_file::write(&executable, "fixture").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let user = root.path().join("user");
        let system = root.path().join("system");
        let filename = "nested/Reader %c '$.desktop";
        let directory = root.path().join("working place");
        let body = format!(
            "[Desktop Entry]\nType=Application\nName=Parent\nIcon=an\\sicon%k\n\
             Exec={} %i %k %c \"\" %f %U\nPath={}\nTerminal=true\nActions=good;bad;\n\
             [Desktop Action good]\nName=New window\nExec={} --action %i %k %c \"\"\n\
             [Desktop Action bad]\nName=Broken\nExec={} %i \\q\n",
            executable.display(),
            directory.display(),
            executable.display(),
            executable.display()
        );
        fs::create_dir_all(user.join("nested")).unwrap();
        fs::create_dir_all(system.join("nested")).unwrap();
        install(&user, filename, &body);
        install(
            &system,
            filename,
            "[Desktop Entry]\nName=Shadowed\nExec=missing\n",
        );
        let apps = catalog_under(&[&user, &system]);
        assert_eq!(apps.len(), 1);
        let app = &apps[0];
        let path = user.join(filename);
        assert_eq!(app.desktop_file.as_deref(), Some(path.as_path()));
        assert_eq!(app.desktop_id, "nested-Reader %c '$");
        let expected = vec![
            executable.to_str().unwrap().to_owned(),
            "--icon".into(),
            "an icon%k".into(),
            path.to_str().unwrap().to_owned(),
            "Parent".into(),
            String::new(),
        ];
        assert_eq!(app.command, expected);
        assert_eq!(app.directory.as_deref(), Some(directory.as_path()));
        assert!(app.terminal);
        assert_eq!(app.actions.len(), 1);
        let action = &app.actions[0];
        assert_eq!(action.identifier, "good");
        assert_eq!(action.desktop_id, app.desktop_id);
        assert_eq!(action.directory, app.directory);
        assert!(action.terminal);
        let mut action_expected = expected;
        action_expected.insert(1, "--action".into());
        assert_eq!(action.command, action_expected);
    }

    #[test]
    fn exec_metadata_refuses_malformed_icon_and_embedded_icon_codes() {
        let path = Path::new("/entry.desktop");
        let context = ExecContext {
            name: "Name",
            icon: "icon",
            desktop_file: Some(path),
        };
        for invalid in [
            "/fixture prefix%i",
            "/fixture %isuffix",
            "/fixture %f%i",
            "/fixture \"%i\"",
        ] {
            assert!(exec_arguments(invalid, context).is_empty(), "{invalid}");
            assert_eq!(
                exec_arguments_for_file(invalid, context, b"/a"),
                (Vec::new(), false)
            );
            assert_eq!(
                exec_arguments_for_uri(invalid, context, b"file:///a"),
                (Vec::new(), false)
            );
            assert!(autostart::startup_arguments(invalid, "Name", "icon", path).is_err());
        }
        let malformed = ExecContext {
            icon: r"bad\q",
            ..context
        };
        assert!(exec_arguments("/fixture %i", malformed).is_empty());
        assert_eq!(
            exec_arguments_for_file("/fixture %f %i", malformed, b"/a"),
            (Vec::new(), false)
        );
        assert_eq!(
            exec_arguments_for_uri("/fixture %u %i", malformed, b"file:///a"),
            (Vec::new(), false)
        );
        assert!(autostart::startup_arguments("/fixture %i", "Name", malformed.icon, path).is_err());
        assert_eq!(
            exec_arguments("/fixture --keep", malformed),
            ["/fixture", "--keep"]
        );
    }

    #[test]
    fn desktop_file_locations_keep_non_text_source_bytes() {
        let path = Path::new(std::ffi::OsStr::from_bytes(b"/entries/\xff %c.desktop"));
        let context = ExecContext {
            desktop_file: Some(path),
            ..context("Name")
        };
        let expected = ["/fixture", "file:///entries/%FF%20%25c.desktop"];
        assert_eq!(exec_arguments("/fixture %k", context), expected);
        assert_eq!(
            autostart::startup_arguments("/fixture %k", "Name", "", path).unwrap(),
            expected
        );
        let expected = expected.map(|s| s.as_bytes().to_vec()).to_vec();
        assert_eq!(
            exec_arguments_for_file("/fixture %k", context, b"/a"),
            (expected.clone(), false)
        );
        assert_eq!(
            exec_arguments_for_uri("/fixture %k", context, b"file:///a"),
            (expected, false)
        );
    }

    #[test]
    fn all_exec_launches_decode_the_same_two_escape_stages() {
        let template = r#"/bin/sh "\\$HOME \\\\ \\` \\" \s \t %% " """#;
        let expected = vec!["/bin/sh", "$HOME \\ ` \"   \t % ", ""];
        assert_eq!(exec_arguments(template, context("a")), expected);
        assert_eq!(
            autostart::startup_arguments(template, "a", "", Path::new("/a")).unwrap(),
            expected
        );
        let bytes = expected
            .iter()
            .map(|arg| arg.as_bytes().to_vec())
            .collect::<Vec<_>>();
        assert_eq!(
            exec_arguments_for_file(template, context("a"), b"/a").0,
            bytes
        );
        assert_eq!(
            exec_arguments_for_uri(template, context("a"), b"file:///a").0,
            bytes
        );
        for invalid in [r"/bin/sh \q", "/bin/sh \\"] {
            assert!(unescape(invalid).is_err());
            assert!(exec_arguments(invalid, context("a")).is_empty());
            assert_eq!(
                exec_arguments_for_file(invalid, context("a"), b"/a"),
                (Vec::new(), false)
            );
            assert_eq!(
                exec_arguments_for_uri(invalid, context("a"), b"file:///a"),
                (Vec::new(), false)
            );
        }
        let replacement = b"/a\\% ' $ \xff";
        assert_eq!(
            exec_arguments_for_file("/bin/sh %f", context(r"a\%$"), replacement).0[1],
            replacement
        );
        assert_eq!(
            exec_arguments_for_uri("/bin/sh %u", context(r"a\%$"), replacement).0[1],
            replacement
        );
        let root = tempfile::tempdir().unwrap();
        let body = format!("[Desktop Entry]\nType=Application\nName=Parent\nExec={template}\nActions=Good;Bad;\n[Desktop Action Good]\nName=Good\nExec={template}\n[Desktop Action Bad]\nName=Bad\nExec=/bin/sh \\q\n");
        install(root.path(), "parent.desktop", &body);
        install(
            root.path(),
            "org.example.Bus.desktop",
            "[Desktop Entry]\nType=Application\nName=Bus\nDBusActivatable=true\nExec=/bin/sh \\q\n",
        );
        let listed = catalog_under(&[root.path()]);
        let parent = listed.iter().find(|app| app.name == "Parent").unwrap();
        assert_eq!(parent.exec, template);
        assert_eq!(parent.command, expected);
        assert_eq!(parent.actions.len(), 1);
        assert_eq!(parent.actions[0].command, expected);
        assert!(listed
            .iter()
            .any(|app| app.dbus_name.as_deref() == Some("org.example.Bus")));
    }

    #[test]
    fn a_command_line_is_split_the_way_the_specification_writes_it() {
        assert_eq!(
            exec_arguments(
                "/usr/bin/thing --flag \"one argument\" last",
                context("Thing")
            ),
            vec!["/usr/bin/thing", "--flag", "one argument", "last"]
        );
        assert_eq!(
            exec_arguments(r#"/usr/bin/thing "a \\"quoted\\" word""#, context("Thing")),
            vec!["/usr/bin/thing", "a \"quoted\" word"]
        );
        assert_eq!(
            exec_arguments("/usr/bin/thing %f %U %i --keep", context("Thing")),
            vec!["/usr/bin/thing", "--keep"]
        );
        assert_eq!(
            exec_arguments("/usr/bin/thing --title=%c 100%%", context("The Thing")),
            vec!["/usr/bin/thing", "--title=The Thing", "100%"]
        );
        assert_eq!(
            exec_arguments("   ", context("Thing")),
            Vec::<String>::new(),
            "an entry with nothing to run offers no first argument"
        );
    }

    #[test]
    fn a_file_fills_the_field_codes_the_entry_wrote_for_one() {
        let file = b"/home/person/My Notes/caf\xc3\xa9 #1.txt";
        let (arguments, filled) =
            exec_arguments_for_file("/usr/bin/thing --open %f %i --keep", context("Thing"), file);
        assert!(filled);
        assert_eq!(
            arguments,
            vec![
                b"/usr/bin/thing".to_vec(),
                b"--open".to_vec(),
                file.to_vec(),
                b"--keep".to_vec()
            ]
        );
        let (arguments, filled) =
            exec_arguments_for_file("/usr/bin/thing %U", context("Thing"), file);
        assert!(filled);
        assert_eq!(
            arguments,
            vec![
                b"/usr/bin/thing".to_vec(),
                b"file:///home/person/My%20Notes/caf%C3%A9%20%231.txt".to_vec()
            ]
        );
        let (arguments, filled) = exec_arguments_for_file(
            "/usr/bin/thing --title=%c 100%%",
            context("The Thing"),
            file,
        );
        assert!(!filled);
        assert_eq!(
            arguments,
            vec![
                b"/usr/bin/thing".to_vec(),
                b"--title=The Thing".to_vec(),
                b"100%".to_vec()
            ]
        );
        let (arguments, _) =
            exec_arguments_for_file("/usr/bin/thing \"%f\"", context("Thing"), b"/a b");
        assert_eq!(
            arguments,
            vec![b"/usr/bin/thing".to_vec(), b"/a b".to_vec()]
        );
        let (arguments, _) =
            exec_arguments_for_file("/usr/bin/thing %f", context("Thing"), b"\xff\xfe");
        assert_eq!(
            arguments,
            vec![b"/usr/bin/thing".to_vec(), b"\xff\xfe".to_vec()],
            "a name that is not text is handed over byte for byte"
        );
        assert!(exec_takes_file("/usr/bin/thing %F"));
        assert!(exec_takes_file("/usr/bin/thing --file=%u"));
        assert!(!exec_takes_file("/usr/bin/thing 100%%f"));
        assert!(!exec_takes_file("/usr/bin/thing %i"));
        assert!(!exec_takes_file(""));
    }

    #[test]
    fn an_entry_states_which_types_it_opens_and_whether_it_takes_a_file() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "editor.desktop",
            "[Desktop Entry]\nType=Application\nName=Editor\nMimeType=text/plain;Text/X-Rust;\n\
             Exec=/bin/sh --edit %F\n",
        );
        install(
            root.path(),
            "clock.desktop",
            "[Desktop Entry]\nType=Application\nName=Clock\nExec=/bin/sh --clock\n",
        );
        let listed = catalog_under(&[root.path()]);
        assert_eq!(listed.len(), 2, "{listed:?}");
        let clock = &listed[0];
        assert_eq!(clock.name, "Clock");
        assert!(clock.mime_types.is_empty());
        assert!(!clock.takes_file);
        assert_eq!(clock.exec, "/bin/sh --clock");
        let editor = &listed[1];
        assert_eq!(editor.name, "Editor");
        assert_eq!(editor.mime_types, vec!["text/plain", "text/x-rust"]);
        assert!(editor.takes_file);
        assert_eq!(editor.exec, "/bin/sh --edit %F");
        assert_eq!(editor.command, vec!["/bin/sh", "--edit"]);
    }

    /// The subclass table is followed upward, nearest parent first, through
    /// every data directory, without looping on a table that loops.
    #[test]
    fn a_type_is_followed_up_the_installed_subclass_table() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().to_path_buf();
        let mime = root.join("mime");
        fs::create_dir_all(&mime).unwrap();
        seeddesk_atomic_file::write(
            mime.join("subclasses"),
            "text/x-rust text/plain\nText/Plain application/octet-stream\n\
             application/x-loop application/x-loop\napplication/vnd.oasis.opendocument.text application/zip\n\
             application/zip application/octet-stream\n",
        )
        .unwrap();
        let roots = vec![root.clone(), root.join("absent")];
        assert_eq!(
            mime_ancestors_in(&roots, "text/x-rust"),
            vec!["text/plain", "application/octet-stream"]
        );
        assert_eq!(
            mime_ancestors_in(&roots, "application/vnd.oasis.opendocument.text"),
            vec!["application/zip", "application/octet-stream"]
        );
        assert_eq!(
            mime_ancestors_in(&roots, "application/x-loop"),
            Vec::<String>::new()
        );
        assert_eq!(mime_ancestors_in(&roots, "image/png"), Vec::<String>::new());
    }

    #[test]
    fn local_bin_commands_and_try_exec_survive_a_catalog_scan_on_another_thread() {
        use std::os::unix::fs::PermissionsExt;
        struct RestoreHome(Option<PathBuf>);
        impl Drop for RestoreHome {
            fn drop(&mut self) {
                SESSION_HOME.with(|home| *home.borrow_mut() = self.0.take());
            }
        }
        let home = tempfile::tempdir().unwrap();
        let _restore =
            RestoreHome(SESSION_HOME.with(|slot| slot.replace(Some(home.path().to_owned()))));
        let bin = home.path().join(".local/bin");
        fs::create_dir_all(&bin).unwrap();
        for name in ["seeddesk-local-editor", "seeddesk-local-check"] {
            let path = bin.join(name);
            seeddesk_atomic_file::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(installed(name));
        }
        let entries = home.path().join(".local/share/applications");
        install(&entries, "local.desktop", "[Desktop Entry]\nType=Application\nName=Local\nExec=seeddesk-local-editor\nTryExec=seeddesk-local-check\nActions=New;\n[Desktop Action New]\nName=New window\nExec=seeddesk-local-editor --new\n");
        let index = scan(std::slice::from_ref(&entries));
        let catalog = catalog_from_index(&index);
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0].command, ["seeddesk-local-editor"]);
        assert_eq!(catalog[0].actions.len(), 1);
        let search = program_search_path();
        let scanned = thread::spawn(move || {
            assert!(SESSION_HOME.with(|home| home.borrow().is_none()));
            let index = scan(&[entries]);
            catalog_from_index_in(&index, &search)
        })
        .join()
        .unwrap();
        assert_eq!(scanned, catalog);
    }

    #[test]
    fn catalog_exec_and_try_exec_require_an_executable_file() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let blocked = root.path().join("blocked");
        let allowed = root.path().join("allowed");
        fs::create_dir(&blocked).unwrap();
        fs::create_dir(&allowed).unwrap();
        for (directory, mode) in [(&blocked, 0o644), (&allowed, 0o755)] {
            let path = directory.join("tool");
            seeddesk_atomic_file::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
        let bad = blocked.join("tool");
        assert!(!installed_in(bad.to_str().unwrap(), &[]));
        assert!(installed_in(allowed.join("tool").to_str().unwrap(), &[]));
        assert!(installed_in("tool", &[blocked.clone(), allowed]));
        assert!(!installed_in("tool", &[blocked]));
        install(
            root.path(),
            "bad.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nName=Bad\nExec={}\n",
                bad.display()
            ),
        );
        install(
            root.path(),
            "try.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nName=Try\nExec=/bin/sh\nTryExec={}\n",
                bad.display()
            ),
        );
        install(root.path(), "parent.desktop", &format!("[Desktop Entry]\nType=Application\nName=Parent\nExec=/bin/sh\nActions=Bad;Good;\n[Desktop Action Bad]\nName=Bad\nExec={}\n[Desktop Action Good]\nName=Good\nExec=/bin/sh\n", bad.display()));
        let listed = catalog_from_index_in(&scan(&[root.path().to_owned()]), &[]);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "Parent");
        assert_eq!(listed[0].actions.len(), 1);
        assert_eq!(listed[0].actions[0].identifier, "Good");
    }

    #[test]
    fn a_bare_program_name_is_resolved_on_the_launch_search_path() {
        assert!(installed("sh"), "the launch path holds a shell");
        assert!(installed(REAL_PROGRAM));
        assert!(installed(""), "an entry stating no program requires none");
        assert!(!installed("seeddesk-no-such-program-7f3a"));
        assert!(!installed("/usr/bin/seeddesk-no-such-program-7f3a"));
        assert!(!installed("/usr/bin"), "a directory is not a program");
    }

    /// The case the whole module exists for: a browser started at a terminal's
    /// prompt declares itself, and what the shell reads back is the browser's
    /// own name and the browser's own picture — never the terminal's.
    #[test]
    fn a_program_is_named_and_pictured_by_its_own_desktop_entry() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "chromium.desktop",
            "[Desktop Entry]\nType=Application\nName=Chromium Web Browser\nIcon=chromium\n",
        );
        let program = describe_under(root.path(), "chromium");
        assert_eq!(program.name, "Chromium Web Browser");
        assert!(program.named, "the entry stated the name");
        assert_eq!(
            program.icon_names.first().map(String::as_str),
            Some("chromium")
        );
    }

    /// Guards `StartupWMClass` matching: without it, GTK apps whose window class differs from their
    /// `.desktop` ID would be unidentifiable when launched outside their entry.
    #[test]
    fn an_entry_is_found_by_the_class_its_own_windows_carry() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "org.gnome.Terminal.desktop",
            "[Desktop Entry]\nType=Application\nName=Terminal\nIcon=org.gnome.Terminal\n\
             StartupWMClass=gnome-terminal-server\n",
        );
        let program = describe_under(root.path(), "gnome-terminal-server");
        assert_eq!(program.name, "Terminal");
        assert!(program.named, "the entry the class led to stated the name");
        assert_eq!(
            program.icon_names.first().map(String::as_str),
            Some("org.gnome.Terminal")
        );
    }

    /// Guards single-suffix stripping (`-server`, version, `-bin`): without it, SeedDesk's session
    /// terminal would appear on the bar as "Gnome Terminal Server".
    #[test]
    fn an_identity_that_ends_in_something_the_entry_does_not_still_resolves() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "gnome-terminal.desktop",
            "[Desktop Entry]\nType=Application\nName=Terminal\nIcon=gnome-terminal\n",
        );
        let program = describe_under(root.path(), "gnome-terminal-server");
        assert_eq!(program.name, "Terminal");
        assert_eq!(
            program.icon_names.first().map(String::as_str),
            Some("gnome-terminal")
        );
        // One part and no further: a program is never resolved to a distant
        // relative of itself.
        assert_eq!(
            entry_keys("gnome-terminal-server-extra"),
            vec![
                "gnome-terminal-server-extra".to_owned(),
                "gnome-terminal-server".to_owned()
            ]
        );
        assert_eq!(trailing_part_dropped("chromium"), None);
        assert_eq!(trailing_part_dropped("-leading"), None);
    }

    #[test]
    fn a_reverse_dns_identity_finds_the_entry_named_after_its_program() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "nautilus.desktop",
            "[Desktop Entry]\nType=Application\nName=Files\nIcon=org.gnome.Nautilus\n",
        );
        let program = describe_under(root.path(), "org.gnome.Nautilus");
        assert_eq!(program.name, "Files");
    }

    /// Guards unknown-program fallback: returning `named: false` with a readable label prevents the
    /// bar from displaying the launching terminal's name and lets self-titled windows use their
    /// title.
    #[test]
    fn an_unknown_program_is_named_from_the_identity_it_declared() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "unrelated.desktop",
            "[Desktop Entry]\nName=Other\n",
        );
        let program = describe_under(root.path(), "libreoffice-writer");
        assert_eq!(program.name, "Libreoffice Writer");
        assert!(!program.named, "no entry stated a name: {program:?}");
        assert_eq!(
            program.icon_names,
            vec!["libreoffice-writer".to_owned(), "libreoffice".to_owned()],
            "the identity itself is the picture to look for, and the program it \
             belongs to the one to fall back on"
        );
    }

    /// An entry found for the identity whose `Name` is blank states no name,
    /// so the program is called what its identity reads as, and the answer
    /// says nothing named it — exactly as if no entry had been found.
    #[test]
    fn an_entry_with_a_blank_name_names_nothing() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "nameless.desktop",
            "[Desktop Entry]\nType=Application\nName=  \nIcon=nameless-picture\n",
        );
        let program = describe_under(root.path(), "nameless");
        assert_eq!(program.name, "Nameless");
        assert!(!program.named, "{program:?}");
        assert_eq!(
            program.icon_names.first().map(String::as_str),
            Some("nameless-picture"),
            "the entry was found all the same"
        );
    }

    #[test]
    fn a_readable_name_keeps_what_the_program_spelled_and_drops_nothing() {
        assert_eq!(readable_name("chromium"), "Chromium");
        assert_eq!(readable_name("org.gnome.Nautilus"), "Nautilus");
        assert_eq!(readable_name("GIMP"), "GIMP");
        // The version is kept whole rather than read as the reverse-DNS name
        // of a program called "10".
        assert_eq!(readable_name("gimp-2.10"), "Gimp 2.10");
        assert_eq!(readable_name("code_oss"), "Code Oss");
        assert_eq!(readable_name(""), "");
    }

    /// The trust boundary this module keeps: a client's declared identity is
    /// never joined onto an icon directory or read as a path of its own.
    #[test]
    fn a_declared_identity_that_could_name_a_path_is_never_looked_up() {
        for hostile in [
            "../../../etc/shadow",
            "/etc/shadow",
            ".ssh",
            "name with spaces",
            "semi;colon",
            "",
        ] {
            assert_eq!(safe_lookup_name(hostile), None, "{hostile} was looked up");
        }
        assert_eq!(
            safe_lookup_name("org.gnome.Nautilus"),
            Some("org.gnome.Nautilus".to_owned())
        );
        assert_eq!(
            safe_lookup_name("libreoffice-writer"),
            Some("libreoffice-writer".to_owned())
        );
    }

    /// A hostile identity still names the window it belongs to. Refusing to
    /// search the filesystem with it is not the same as refusing to show it,
    /// and a window whose program cannot be pictured must still be labelled.
    #[test]
    fn a_hostile_identity_is_shown_and_never_searched_with() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path()).unwrap();
        let program = describe_under(root.path(), "../../etc/shadow");
        assert!(program.icon_names.is_empty(), "{program:?}");
        assert!(!program.name.is_empty(), "{program:?}");
    }

    #[test]
    fn only_application_entries_are_indexed() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "somewhere.desktop",
            "[Desktop Entry]\nType=Link\nName=A Bookmark\nIcon=folder\n",
        );
        install(
            root.path(),
            "stray.desktop",
            "Name=A Fragment\nIcon=fragment\n",
        );
        for (identity, refused) in [("somewhere", "folder"), ("stray", "fragment")] {
            let program = describe_under(root.path(), identity);
            assert_eq!(
                program.name,
                readable_name(identity),
                "{identity} was named by a file that names no program"
            );
            assert!(
                !program.icon_names.iter().any(|name| name == refused),
                "{identity} was pictured by a file that names no program: {program:?}"
            );
        }
    }

    #[test]
    fn a_localized_name_and_another_group_are_both_left_alone() {
        let root = tempfile::tempdir().unwrap();
        install(
            root.path(),
            "reader.desktop",
            "[Desktop Entry]\nType=Application\nName=Reader\nName[de]=Leser\nIcon=reader\nExec=/bin/sh\n\
             [Desktop Action New]\nName=New Window\nIcon=new-window\n",
        );
        let program = describe_under(root.path(), "reader");
        assert_eq!(program.name, "Reader");
        assert_eq!(
            program.icon_names.first().map(String::as_str),
            Some("reader")
        );
        let listed = catalog_under(&[root.path()]);
        assert!(listed[0].actions.is_empty());
    }
}

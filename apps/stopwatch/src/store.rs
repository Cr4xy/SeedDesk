//! Single-JSON state store via seeddesk_app_storage::saved (atomic write-beside-and-rename so
//! half-written files are never read); windows send semantic requests and keep view drafts while
//! the background owner owns persistence, expiry, sound, and tray. Owner holds HALF_LOCK for its
//! lifetime; TRAY_LOCK keeps tray publication to one item.

use std::fs::{self, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::{SocketAddr, UnixListener};
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;

use seeddesk_app_storage::homes::Home;
use seeddesk_app_storage::lock::{HeldLock, LockPurpose};
use seeddesk_app_storage::saved::{make_directory, Document, Format, Saved, Why};

use crate::model::{Session, SCHEMA};

const DOCUMENT: &str = "session.json";

const SOCKET: &str = "owner.socket";

/// The longest socket path an address holds, with its terminating zero.
const SOCKET_PATH_BYTES: usize = 108;

#[derive(Clone, Copy, Debug)]
pub struct Lock {
    file: &'static str,
    purpose: LockPurpose,
    probe: LockPurpose,
}

pub const TRAY_LOCK: Lock = Lock {
    file: "tray.lock",
    purpose: LockPurpose::named("stopwatch_tray_item"),
    probe: LockPurpose::named("stopwatch_tray_item_probe"),
};

pub const HALF_LOCK: Lock = Lock {
    file: "half.lock",
    purpose: LockPurpose::named("stopwatch_background_half"),
    probe: LockPurpose::named("stopwatch_background_half_probe"),
};

/// Where a session keeps this, under `XDG_STATE_HOME` or the home directory.
pub const DIRECTORY: &str = "seeddesk-stopwatch";

/// Compatibility arg ignored by the shared reader; sessions have no size limit.
const MAX_DOCUMENT_BYTES: u64 = 4 * 1024 * 1024;

pub type Result<T> = std::result::Result<T, String>;

impl Saved for Session {
    // What somebody named their countdowns and when they run out is theirs
    // alone; the directory holding it is the owner's only, too.
    const FORMAT: Format = Format::versioned("schema", SCHEMA, MAX_DOCUMENT_BYTES)
        .reading_from(2)
        .owner_only();

    fn settled(mut self) -> Result<Self> {
        self.normalize();
        Ok(self)
    }
}

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
    lock_card_state_home: Option<PathBuf>,
}

impl Store {
    pub fn open_default() -> Result<Self> {
        Self::open_with_home(default_root()?, std::env::var_os("HOME").map(PathBuf::from))
    }

    pub fn open(root: PathBuf) -> Result<Self> {
        // Must stay owner-only (0o700): another user able to open the lock files could block the
        // owner from starting.
        make_directory(&root, Session::FORMAT).map_err(|error| error.to_string())?;
        Ok(Self {
            lock_card_state_home: root.parent().map(PathBuf::from),
            root,
        })
    }

    fn open_with_home(root: PathBuf, home: Option<PathBuf>) -> Result<Self> {
        let mut store = Self::open(root)?;
        // Desktop reads lock cards from $HOME/.local/state rather than XDG_STATE_HOME; None keeps
        // test stores isolated.
        if let Some(home) = home.filter(|home| home.is_absolute()) {
            store.lock_card_state_home = Some(home.join(".local/state"));
        }
        Ok(store)
    }

    #[must_use]
    #[cfg(test)]
    pub fn path(&self) -> PathBuf {
        self.root.join(DOCUMENT)
    }

    fn document(&self) -> Document<Session> {
        Document::in_directory(&self.root, DOCUMENT)
    }

    #[cfg(test)]
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Missing file yields a default session (first launch); an unreadable or corrupt file returns
    /// an error rather than guessing. Migrates prior schema versions.
    #[cfg(test)]
    pub fn load(&self) -> Result<Session> {
        Ok(self.document().load()?.unwrap_or_default())
    }

    pub fn read(&self) -> Reading {
        match self.document().load() {
            Ok(session) => Reading::Read(session.unwrap_or_default()),
            Err(unreadable) if matches!(unreadable.why(), Why::Unopenable(_) | Why::NoMemory) => {
                Reading::NotYet(unreadable.to_string())
            }
            Err(unreadable) => Reading::Unusable(unreadable.to_string()),
        }
    }

    /// Locate the store without touching storage; opening happens on the owner thread.
    pub fn locate_default() -> Result<Self> {
        let root = default_root()?;
        let lock_card_state_home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
            .map(|home| home.join(".local/state"));
        Ok(Self {
            root,
            lock_card_state_home,
        })
    }
    /// Passes reach the owner's socket inside this owner-only directory (so other accounts cannot
    /// squat its name). Directories too deep for a SocketAddr are reached via this process's open
    /// directory descriptor.
    pub fn with_service_address<T>(
        &self,
        reach: impl FnOnce(&SocketAddr) -> io::Result<T>,
    ) -> io::Result<T> {
        make_directory(&self.root, Session::FORMAT).map_err(io::Error::other)?;
        let path = self.root.join(SOCKET);
        if path.as_os_str().len() < SOCKET_PATH_BYTES {
            return reach(&SocketAddr::from_pathname(&path)?);
        }
        let directory = fs::File::open(&self.root)?;
        // descriptor-path: in-process bound or connected here while `directory` is open; never handed to a child
        let through = format!("/proc/self/fd/{}/{SOCKET}", directory.as_raw_fd());
        reach(&SocketAddr::from_pathname(through)?)
    }

    /// Caller must hold HALF_LOCK so unlinking a stale socket file is safe.
    pub fn listen(&self) -> io::Result<UnixListener> {
        match fs::remove_file(self.root.join(SOCKET)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        self.with_service_address(UnixListener::bind_addr)
    }

    pub fn save_session(&self, session: &Session) -> Result<()> {
        self.document()
            .save(session)
            .map_err(|error| error.to_string())
    }

    #[cfg(test)]
    pub fn save(&self, session: &Session) -> Result<()> {
        self.document().save(session)?;
        let _ = self.publish_lock_card(session);
        Ok(())
    }

    pub fn publish_lock_card(&self, session: &Session) -> bool {
        let Some(state_home) = self.lock_card_state_home.as_deref() else {
            return true;
        };
        match crate::lock_card::publish(
            state_home,
            "stopwatch",
            &crate::lockcard::document(session),
        ) {
            Ok(()) => true,
            Err(error) => {
                eprintln!("stopwatch: could not update the lock-screen display: {error}");
                false
            }
        }
    }

    /// Acquires lock for the lifetime of the returned Claim; returns Ok(None) when already held and
    /// Err only when opening the lock file fails (e.g., unwritable directory).
    pub fn claim(&self, lock: Lock) -> Result<Option<Claim>> {
        let path = self.root.join(lock.file);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        match HeldLock::try_exclusive_for(file, lock.purpose) {
            Ok(Ok(lock)) => Ok(Some(Claim { _lock: lock })),
            Ok(Err(_held_elsewhere)) => Ok(None),
            Err(error) => Err(format!("cannot lock {}: {error}", path.display())),
        }
    }

    #[cfg(test)]
    pub(crate) fn hold_for_test(&self, lock: Lock) -> Result<Claim> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join(lock.file))
            .map_err(|error| error.to_string())?;
        HeldLock::exclusive_for(file, lock.purpose)
            .map(|lock| Claim { _lock: lock })
            .map_err(|error| error.to_string())
    }

    /// Point-in-time probe (the holder may release immediately after). Callers only use it to
    /// arbitrate chime playback between processes, where a stale read at worst causes an unexpected
    /// chime.
    #[must_use]
    pub fn is_held(&self, lock: Lock) -> Option<bool> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join(lock.file))
            .ok()?;
        HeldLock::is_held_elsewhere_for(file, lock.probe).ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reading {
    Read(Session),
    /// Corrupt or newer-schema file: starts from empty clocks and reports why rather than refusing
    /// to run. Writes nothing until user action, then preserves the bad file as
    /// session.json.unreadable before writing.
    Unusable(String),
    /// There, but it could not be read just now; reading it again may work.
    NotYet(String),
}

#[derive(Debug)]
pub struct Claim {
    _lock: HeldLock,
}

/// Honours XDG_STATE_HOME (unlike the warning document) because only this app looks for its own
/// state directory.
fn default_root() -> Result<PathBuf> {
    Home::State
        .app_directory(DIRECTORY)
        .ok_or_else(|| "this session has no home directory to keep a clock in".to_owned())
}

/// Process-private test directory via the shared helper; avoids races when Flake Gate runs the same
/// test in parallel processes (a path under build output would collide).
#[cfg(test)]
pub(crate) fn scratch_directory(name: &str) -> PathBuf {
    seeddesk_app_storage::test_support::scratch_directory("stopwatch-store", name)
}

/// Store root nested inside scratch_directory(name) so tests can place a fake home or second root
/// beside it while staying isolated.
#[cfg(test)]
pub(crate) fn scratch(name: &str) -> PathBuf {
    scratch_directory(name).join(DIRECTORY)
}

#[cfg(test)]
mod tests {
    use super::{scratch, Reading, Store, DIRECTORY, DOCUMENT, HALF_LOCK, TRAY_LOCK};
    use crate::format::MINUTE;
    use crate::model::{Countdown, Session};

    fn store(name: &str) -> Store {
        Store::open(scratch(name)).expect("a store")
    }

    #[test]
    fn every_clock_is_written_in_this_versions_schema_and_comes_back_whole() {
        let schema = |store: &Store| {
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(store.path()).unwrap())
                .unwrap()["schema"]
                .clone()
        };
        let store = store("current-schema");
        let mut session = Session::default();
        store.save(&session).unwrap();
        assert_eq!(schema(&store), crate::model::SCHEMA);
        assert_eq!(store.load().unwrap(), session);
        session.countdowns[0].name = "界🕰".repeat(700);
        while session.countdowns.len() < 13 {
            session.add().unwrap();
        }
        store.save(&session).unwrap();
        assert_eq!(schema(&store), crate::model::SCHEMA);
        assert_eq!(store.load().unwrap(), session);
    }

    #[test]
    fn a_store_nobody_has_written_to_holds_a_clock_at_nothing() {
        let store = store("empty");
        let session = store.load().expect("a session");
        assert_eq!(session, Session::default());
        assert!(
            !store.path().exists(),
            "and nothing was written to find out"
        );
    }

    #[test]
    fn what_was_written_is_what_comes_back() {
        let store = store("round-trip");
        let mut session = Session::default();
        session.stopwatch.start(1_000);
        session.stopwatch.lap(4_000).expect("lap storage");
        session.countdowns[0].name = "Pasta".to_owned();
        session.countdowns[0].countdown = Countdown::started(60_000, 1_000);
        session.add().expect("timer storage");
        session.muted = true;
        store.save(&session).expect("a write");

        let card_path =
            crate::lock_card::directory(store.root().parent().unwrap()).join("stopwatch.json");
        let card: crate::lock_card::Document =
            serde_json::from_slice(&std::fs::read(card_path).unwrap()).unwrap();
        assert_eq!(card, crate::lockcard::document(&session));

        let read = Store::open(store.root().to_owned())
            .expect("the same store")
            .load()
            .expect("a session");
        assert_eq!(read, session);
        assert_eq!(store.path().file_name().expect("a name"), DOCUMENT);
    }

    #[test]
    fn another_test_process_cannot_clear_this_processes_clock_fixture() {
        const CHILD: &str = "SEEDDESK_STOPWATCH_FIXTURE_CHILD";
        let store = store("process-owned-clock");
        if std::env::var_os(CHILD).is_some() {
            store
                .save(&Session::default())
                .expect("the child's own clock");
            return;
        }
        let mut session = Session::default();
        session.stopwatch.start(1_000);
        store.save(&session).expect("the parent's clock");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "store::tests::another_test_process_cannot_clear_this_processes_clock_fixture",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdout(std::process::Stdio::null())
            .status()
            .expect("run the same fixture in another process");
        assert!(status.success(), "the fixture child exits successfully");
        assert_eq!(
            store.load().expect("the parent's clock remains"),
            session,
            "the other process wrote its clock somewhere of its own"
        );
    }

    #[test]
    fn custom_state_keeps_its_clock_but_publishes_to_the_account_home() {
        let scratch = scratch("custom-card-state");
        let account = scratch.parent().unwrap().join("account");
        let root = scratch
            .parent()
            .unwrap()
            .join("custom-state")
            .join(DIRECTORY);
        let store = Store::open_with_home(root.clone(), Some(account.clone())).unwrap();
        let mut session = Session::default();
        session.stopwatch.start(1_000);
        store.save(&session).unwrap();

        assert_eq!(store.path(), root.join(DOCUMENT));
        assert_eq!(store.load().unwrap(), session);
        let published =
            crate::lock_card::directory(&account.join(".local/state")).join("stopwatch.json");
        let card: crate::lock_card::Document =
            serde_json::from_slice(&std::fs::read(published).unwrap()).unwrap();
        assert_eq!(card, crate::lockcard::document(&session));
        assert!(!crate::lock_card::directory(root.parent().unwrap()).exists());
    }

    #[test]
    fn the_clock_its_locks_and_its_lock_card_are_the_accounts_alone() {
        use std::os::unix::fs::PermissionsExt;
        let mode =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let scratch = scratch("owner-only");
        let account = scratch.parent().unwrap().join("account");
        // A directory an earlier version left open to everybody is closed.
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o755)).unwrap();
        let store = Store::open_with_home(scratch.clone(), Some(account.clone())).unwrap();
        assert_eq!(mode(&scratch), 0o700);
        let _claim = store.claim(HALF_LOCK).unwrap().unwrap();
        let mut session = Session::default();
        session.countdowns[0].name = "Private".into();
        session.countdowns[0].countdown = crate::model::Countdown::started(MINUTE, 0);
        store.save(&session).unwrap();
        assert_eq!(mode(&store.path()), 0o600);
        let cards = crate::lock_card::directory(&account.join(".local/state"));
        assert_eq!(mode(&cards), 0o700);
        assert_eq!(mode(&cards.join("stopwatch.json")), 0o600);
        std::fs::set_permissions(&cards, std::fs::Permissions::from_mode(0o755)).unwrap();
        store.save(&session).unwrap();
        assert_eq!(mode(&cards), 0o700);
    }

    #[test]
    fn a_write_leaves_nothing_half_written_beside_it() {
        let store = store("atomic");
        store.save(&Session::default()).expect("a write");
        let mut leavings: Vec<String> = std::fs::read_dir(store.root())
            .expect("the directory")
            .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
            .collect();
        leavings.sort();
        assert_eq!(
            leavings,
            [DOCUMENT.to_owned(), format!("{DOCUMENT}.write-lock")]
        );
    }

    #[test]
    fn a_document_this_app_cannot_read_is_said_out_loud_and_left_alone() {
        let store = store("unreadable");
        seeddesk_atomic_file::write(store.path(), "{\"schema\": 9000}").expect("a file");
        assert!(store.load().is_err());
        let Reading::Unusable(complaint) = store.read() else {
            panic!("a newer version's clock is not one to read again");
        };
        assert!(complaint.contains("newer version"), "it says why in words");
        assert_eq!(
            std::fs::read_to_string(store.path()).expect("the file"),
            "{\"schema\": 9000}",
            "somebody's own record is still exactly where they left it"
        );

        seeddesk_atomic_file::write(store.path(), "not json at all").expect("a file");
        assert!(matches!(store.read(), Reading::Unusable(_)));
        seeddesk_atomic_file::write(store.path(), "{\"schema\": 2, \"colour\": \"red\"}")
            .expect("a file");
        assert!(store.load().is_err(), "this version's shape is held to");
    }

    #[test]
    fn a_clock_that_cannot_be_opened_just_now_is_one_to_read_again() {
        let store = store("unopenable");
        let mut session = Session::default();
        session.stopwatch.start(1_000);
        store.save(&session).expect("a clock");
        // Storage refusing the open is what a home not mounted yet looks like.
        let blocked = seeddesk_app_storage::test_support::Permissions::set(&store.path(), 0o000);
        let reading = store.read();
        drop(blocked);
        assert!(matches!(reading, Reading::NotYet(_)), "{reading:?}");
        assert_eq!(store.read(), Reading::Read(session));
    }

    #[test]
    fn a_document_with_no_countdown_on_it_is_given_one_to_show() {
        let store = store("bare");
        seeddesk_atomic_file::write(store.path(), r#"{"schema": 2, "countdowns": []}"#)
            .expect("a file");
        let session = store.load().expect("a session");
        assert_eq!(session.countdowns.len(), 1);
        assert_eq!(
            std::fs::read_to_string(store.path()).expect("the file"),
            r#"{"schema": 2, "countdowns": []}"#,
            "without the file being rewritten to say so"
        );
    }

    #[test]
    fn one_lock_is_held_by_one_holder_at_a_time() {
        let store = store("locks");
        assert_eq!(store.is_held(TRAY_LOCK), Some(false));
        let claim = store
            .claim(TRAY_LOCK)
            .expect("a lock")
            .expect("nobody else");
        assert_eq!(store.is_held(TRAY_LOCK), Some(true));
        assert!(store.claim(TRAY_LOCK).unwrap().is_none());
        assert_eq!(
            store.is_held(HALF_LOCK),
            Some(false),
            "the tray and background-half locks are independent"
        );
        let record =
            seeddesk_app_storage::lock::Acquisition::published(&store.root().join("tray.lock"))
                .expect("the holder says it holds the lock");
        assert_eq!(record.purpose, "stopwatch_tray_item");
        drop(claim);
        assert_eq!(store.is_held(TRAY_LOCK), Some(false));
        assert_eq!(
            seeddesk_app_storage::lock::Acquisition::published(&store.root().join("tray.lock")),
            Some(record),
            "probing a free lock does not overwrite the prior holder's record"
        );
        assert!(store.claim(TRAY_LOCK).unwrap().is_some());
    }
}

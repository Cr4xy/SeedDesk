//! The test clock: named watchdogs a test holds still, switched on by root
//! alone, in every build.
//!
//! A login on a test guest is otherwise decided by SeedDesk's own login
//! limits (a desktop that must report ready within 20 seconds, a watchdog of
//! 30) on a machine whose host may starve it at any moment. A test clock lets
//! the guest's test hold those limits: a held watchdog's clock stands still
//! while real time passes, and moves only when the test moves it. Everything
//! else, including every watchdog not named, runs on real time.
//!
//! It is part of the product, and two keys, both root's alone, switch it on:
//!
//! 1. the word [`KERNEL_WORD`] on the kernel command line, read once per
//!    process from `cmdline` of a `/proc` that is procfs, on procfs's own
//!    mount, so a file bound over `/proc/cmdline` does not count. Without it
//!    the clock is off for the life of the process and nothing else is ever
//!    opened. A person's machine never carries the word; the test harness
//!    boots its guests with it;
//! 2. the file `/run/seeddesk-test-clock/clock`, a regular file in a
//!    directory, both owned by root, writable by nobody else and readable by
//!    everyone (so root and the account read the same answer), under a `/run`
//!    alike. Anything else, a link, a line outside the grammar or an
//!    oversized file is refused, and a refused clock is off.
//!
//! The process environment is never read: a variable can be set by anyone
//! who starts a program, and no key can come from one. Each process reads both
//! keys itself; no process passes the answer to another. The root spawner has
//! an independent copy of this reader (`root/spawner/held_clock.rs`), since
//! root and user space share no code.
//!
//! The file is printable ASCII, one rule a line, words split at single
//! spaces, written whole by an atomic rename, and it holds only the login
//! limits ([`LOGIN_LIMITS`]):
//!
//! - `hold NAME` holds the limit `NAME`; `hold login.*` holds the root
//!   spawner's named login waits;
//! - `advance NAME MILLISECONDS` moves the held clock of what `NAME` names:
//!   the total move so far, at most an hour a line. A test moves time by
//!   writing a larger total.
//!
//! A held watchdog's "now" is the instant this process first saw the hold,
//! plus the name's whole move, plus the real time that passed while it was
//! not held. Releasing a hold resumes real time from where the held clock stood,
//! so a release never fires a deadline at once.
//!
//! Every process honouring a hold says so in the journal once per name, and a
//! held wait announces itself from the first look that sees it held, and its
//! end ([`HeldWait`]), so a test whose own deadline ends a hang can name the
//! waits still held.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use rustix::fs::{FileType, Mode, OFlags};

const KERNEL_WORD: &str = "seeddesk.test_clock=allowed";

const DIRECTORY: &str = "seeddesk-test-clock";

const FILE: &str = "clock";

/// procfs's file-system magic number: `/proc` must be the kernel's own.
const PROC_SUPER_MAGIC: u64 = 0x9fa0;

const PROC_ROOT_INODE: u64 = 1;

/// The only limits the test clock may hold: the account supervisor's and
/// the root spawner's named login waits. A file naming any other is refused.
const LOGIN_LIMITS: [&str; 8] = [
    "account_broker.supervision",
    "login.preparation",
    "login.dm_request",
    "login.opened",
    "login.logind_call",
    "login.supervisor_handoff",
    "login.mounts",
    "login.cleanup",
];

const LOGIN_FAMILY: &str = "login.*";

/// The largest move one `advance` line may state, one hour: more than any
/// test needs, and the sum of a whole file stays far below an overflow.
const LARGEST_MOVE_MS: u64 = 3_600_000;

/// What a person is told about the clock while it is on: who switched it on
/// and how it goes off. No path leaves this module but in this sentence.
pub fn switch_off_notice() -> String {
    format!(
        "This machine's administrator switched on the test clock that test machines run with. It goes off when the administrator deletes /run/{DIRECTORY}/{FILE} or the machine restarts."
    )
}

const LARGEST_FILE: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// The kernel command line lacks [`KERNEL_WORD`]: off for good.
    NotAllowed,
    Absent,
    Refused(String),
    On(Rules),
}

impl State {
    pub fn describe(&self) -> String {
        match self {
            State::NotAllowed => format!(
                "Test clock off: the kernel command line does not allow it ({KERNEL_WORD})."
            ),
            State::Absent => format!(
                "Test clock off: allowed by the kernel command line, but /run/{DIRECTORY}/{FILE} does not exist."
            ),
            State::Refused(why) => format!("Test clock off: its file was refused: {why}."),
            State::On(rules) => format!(
                "Test clock on: SeedDesk will not end a login or desktop that hangs. {}",
                rules.describe()
            ),
        }
    }

    pub fn is_on(&self) -> bool {
        matches!(self, State::On(rules) if !rules.holds.is_empty())
    }
}

/// One of [`LOGIN_LIMITS`], or the family [`LOGIN_FAMILY`] of those
/// starting `login.`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Pattern(&'static str);

impl Pattern {
    fn parse(text: &str) -> Option<Self> {
        if text == LOGIN_FAMILY {
            return Some(Self(LOGIN_FAMILY));
        }
        LOGIN_LIMITS
            .iter()
            .find(|limit| **limit == text)
            .map(|limit| Self(limit))
    }

    fn matches(&self, name: &str) -> bool {
        LOGIN_LIMITS.contains(&name)
            && if self.0 == LOGIN_FAMILY {
                name.starts_with("login.")
            } else {
                name == self.0
            }
    }

    fn text(&self) -> String {
        self.0.to_owned()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    holds: Vec<Pattern>,
    advances: Vec<(Pattern, Duration)>,
}

impl Rules {
    /// Reads a clock file's text; Err names the first invalid line. Grammar must match all readers:
    /// printable ASCII (\n), empty, # comment, hold NAME or advance NAME MS (single spaces,
    /// LOGIN_LIMITS/LOGIN_FAMILY, 1-7 digits <= LARGEST_MOVE_MS).
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut rules = Self::default();
        for (number, line) in text.split('\n').enumerate() {
            let refused = || format!("line {} is not a rule", number + 1);
            if !line.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
                return Err(refused());
            }
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let words: Vec<&str> = line.split(' ').collect();
            match words.as_slice() {
                ["hold", name] => rules.holds.push(Pattern::parse(name).ok_or_else(refused)?),
                ["advance", name, digits]
                    if (1..=7).contains(&digits.len())
                        && digits.bytes().all(|byte| byte.is_ascii_digit()) =>
                {
                    let milliseconds: u64 = digits.parse().map_err(|_| refused())?;
                    if milliseconds > LARGEST_MOVE_MS {
                        return Err(refused());
                    }
                    rules.advances.push((
                        Pattern::parse(name).ok_or_else(refused)?,
                        Duration::from_millis(milliseconds),
                    ));
                }
                _ => return Err(refused()),
            }
        }
        Ok(rules)
    }

    /// `Some(move)` when `name` is held: the total move of every advance
    /// that names it. A total that does not fit holds nothing.
    pub fn held(&self, name: &str) -> Option<Duration> {
        if !self.holds.iter().any(|hold| hold.matches(name)) {
            return None;
        }
        self.advances
            .iter()
            .filter(|(pattern, _)| pattern.matches(name))
            .try_fold(Duration::ZERO, |total, (_, moved)| {
                total.checked_add(*moved)
            })
    }

    fn describe(&self) -> String {
        if self.holds.is_empty() {
            return "It holds nothing.".to_owned();
        }
        let holds: Vec<String> = self.holds.iter().map(Pattern::text).collect();
        let advances: Vec<String> = self
            .advances
            .iter()
            .map(|(pattern, moved)| format!("{} by {} ms", pattern.text(), moved.as_millis()))
            .collect();
        if advances.is_empty() {
            format!("Held: {}.", holds.join(", "))
        } else {
            format!(
                "Held: {}; moved: {}.",
                holds.join(", "),
                advances.join(", ")
            )
        }
    }
}

/// Where the two keys are read, and whose they must be: `/proc/cmdline`,
/// `/run` and root in every process; a test's own files and user in tests.
#[derive(Debug)]
struct Keys {
    /// The directory holding `cmdline`: `/proc`, which must be procfs and
    /// on the same mount as its `cmdline` (`procfs`), so a file bound over
    /// it never carries the word.
    proc: PathBuf,
    procfs: bool,
    run: PathBuf,
    owner: u32,
}

#[derive(Clone, Copy, Debug)]
struct Track {
    held: bool,
    /// The name's clock at the last change of `held` or of the move.
    stood: Instant,
    /// The real instant of that change.
    real: Instant,
    /// The total move the file stated at that change.
    moved: Duration,
}

impl Track {
    fn now(&self, real: Instant, moved: Duration) -> Option<Instant> {
        if self.held {
            self.stood.checked_add(moved.saturating_sub(self.moved))
        } else {
            self.stood
                .checked_add(real.saturating_duration_since(self.real))
        }
    }
}

#[derive(Debug, Default)]
struct Inner {
    /// The watcher's count of changes when the file was last read; `None`
    /// before the first read.
    read_at: Option<u64>,
    state: Option<State>,
    /// Every name ever held in this process. A name never held reads the
    /// real clock directly.
    tracks: HashMap<String, Track>,
    announced: HashSet<String>,
}

#[derive(Debug)]
pub struct Switch {
    keys: Keys,
    allowed: OnceLock<bool>,
    inner: Mutex<Inner>,
    watcher: OnceLock<Option<Watcher>>,
    /// Whether a watcher keeps the file's reading current; without one the
    /// file is read at every look.
    watched: bool,
    held_waits: AtomicU64,
}

/// The thread that turns changes to the clock's directory into a count and
/// a wake for every wait on a held watchdog.
#[derive(Debug)]
struct Watcher {
    /// Whether the thread still counts changes; once it ended, the file is
    /// read at every look again.
    alive: Arc<std::sync::atomic::AtomicBool>,
    changes: Arc<AtomicU64>,
    moves: Arc<seeddesk_wait::Signal>,
}

impl Switch {
    fn new(keys: Keys, watched: bool) -> Self {
        Self {
            keys,
            allowed: OnceLock::new(),
            inner: Mutex::new(Inner::default()),
            watcher: OnceLock::new(),
            watched,
            held_waits: AtomicU64::new(0),
        }
    }

    fn of_process() -> Self {
        Self::new(
            Keys {
                proc: PathBuf::from("/proc"),
                procfs: true,
                run: PathBuf::from("/run"),
                owner: 0,
            },
            true,
        )
    }

    fn allowed(&self) -> bool {
        *self.allowed.get_or_init(|| {
            command_line(&self.keys.proc, self.keys.procfs)
                .map(|line| {
                    line.split_ascii_whitespace()
                        .any(|word| word == KERNEL_WORD)
                })
                .unwrap_or(false)
        })
    }

    pub fn state(&self) -> State {
        if !self.allowed() {
            return State::NotAllowed;
        }
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        self.current(&mut inner).clone()
    }

    /// The state as of the last change the watcher saw, reading the file
    /// again only after one.
    fn current<'a>(&self, inner: &'a mut Inner) -> &'a State {
        let count = self
            .watcher()
            .filter(|watcher| watcher.alive.load(Ordering::Acquire))
            .map(|watcher| watcher.changes.load(Ordering::Acquire));
        if count.is_none() || inner.read_at != count || inner.state.is_none() {
            inner.state = Some(read_clock(&self.keys));
            inner.read_at = count;
        }
        inner.state.get_or_insert(State::Absent)
    }

    fn watcher(&self) -> Option<&Watcher> {
        if !self.watched {
            return None;
        }
        self.watcher
            .get_or_init(|| Watcher::start(&self.keys.run))
            .as_ref()
    }

    /// `name`'s clock at the real instant `real`: `None` while the name was
    /// never held in this process, which then reads the real clock.
    pub fn now_at(&self, name: &str, real: Instant) -> Option<Instant> {
        if !self.allowed() {
            return None;
        }
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let held = match self.current(&mut inner) {
            State::On(rules) => rules.held(name),
            _ => None,
        };
        let inner = &mut *inner;
        let track = match (inner.tracks.get_mut(name), held) {
            (Some(track), _) => track,
            (None, None) => return None,
            // First seen held: the name's whole move counts from here, so a
            // move written before this look is not lost.
            (None, Some(_)) => inner.tracks.entry(name.to_owned()).or_insert(Track {
                held: true,
                stood: real,
                real,
                moved: Duration::ZERO,
            }),
        };
        let moved = held.unwrap_or(track.moved);
        // A clock that cannot be stated is no clock: the real one.
        let now = track.now(real, moved)?;
        // A change of hold or of the total starts a new stretch from where
        // the clock stands: a total that went down (a rewritten file) never
        // moves it back, and a release never moves it forward.
        if held.is_some() != track.held || moved != track.moved {
            *track = Track {
                held: held.is_some(),
                stood: now,
                real,
                moved,
            };
        }
        if held.is_some() && inner.announced.insert(name.to_owned()) {
            eprintln!(
                "seeddesk: test clock on: {name} is held in process {}; SeedDesk will not end what waits on it unless a test moves it",
                std::process::id()
            );
        }
        Some(now)
    }

    /// A wake readable whenever the clock's directory or file changes, for a
    /// wait on a watchdog: `None` without the kernel word or a watcher.
    pub fn moves(&self) -> Option<Arc<seeddesk_wait::Wake>> {
        if !self.allowed() {
            return None;
        }
        self.watcher()?.moves.subscribe().ok()
    }

    pub fn holds(&self, name: &str) -> bool {
        if !self.allowed() {
            return false;
        }
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        matches!(self.current(&mut inner), State::On(rules) if rules.held(name).is_some())
    }
}

impl Watcher {
    /// Watches `run` and the clock's directory below it before returning, so
    /// no change made after this returns is missed.
    fn start(run: &Path) -> Option<Self> {
        let changes = seeddesk_wait::Changes::new().ok()?;
        changes.watch(run).ok()?;
        let directory = run.join(DIRECTORY);
        // Absent until root makes it; a change in `run` adds it.
        let _ = changes.watch(&directory);
        let count = Arc::new(AtomicU64::new(0));
        let moves = Arc::new(seeddesk_wait::Signal::new());
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (counting, announcing, living) =
            (Arc::clone(&count), Arc::clone(&moves), Arc::clone(&alive));
        std::thread::Builder::new()
            .name("test-clock-moves".to_owned())
            .spawn(move || {
                while changes.wait(&seeddesk_wait::Forever).is_ok() {
                    let _ = changes.watch(&directory);
                    counting.fetch_add(1, Ordering::AcqRel);
                    announcing.notify();
                }
                living.store(false, Ordering::Release);
                announcing.notify();
            })
            .ok()?;
        Some(Self {
            alive,
            changes: count,
            moves,
        })
    }
}

/// Reads proc/cmdline without following symlinks; with procfs enabled, requires proc to be procfs
/// on the same mount as cmdline so fake filesystems or bind-mounted files cannot supply the word.
fn command_line(proc: &Path, procfs: bool) -> Result<String, String> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC;
    let directory = rustix::fs::open(proc, flags | OFlags::DIRECTORY, Mode::empty())
        .map_err(|error| format!("{}: {error}", proc.display()))?;
    let file = rustix::fs::openat(
        &directory,
        "cmdline",
        flags | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(|error| format!("cmdline: {error}"))?;
    if procfs {
        let kind = rustix::fs::fstatfs(&directory).map_err(|error| error.to_string())?;
        if kind.f_type as u64 != PROC_SUPER_MAGIC {
            return Err(format!("{} is not procfs", proc.display()));
        }
        // Only procfs's root directory (inode 1) holds the kernel's cmdline;
        // a process's own directory bound over /proc holds its argv.
        let root = rustix::fs::fstat(&directory).map_err(|error| error.to_string())?;
        if root.st_ino != PROC_ROOT_INODE {
            return Err(format!("{} is not the root of procfs", proc.display()));
        }
        let mount = |fd: &OwnedFd| {
            rustix::fs::statx(
                fd,
                "",
                rustix::fs::AtFlags::EMPTY_PATH,
                rustix::fs::StatxFlags::MNT_ID,
            )
            .ok()
            .filter(|status| status.stx_mask & rustix::fs::StatxFlags::MNT_ID.bits() != 0)
            .map(|status| status.stx_mnt_id)
        };
        match (mount(&directory), mount(&file)) {
            (Some(proc_mount), Some(file_mount)) if proc_mount == file_mount => {}
            _ => return Err("cmdline is not on the mount of procfs".to_owned()),
        }
    }
    let mut text = String::new();
    std::fs::File::from(file)
        .take(LARGEST_FILE)
        .read_to_string(&mut text)
        .map_err(|error| format!("cmdline: {error}"))?;
    Ok(text)
}

fn read_clock(keys: &Keys) -> State {
    match open_clock(keys) {
        Ok(None) => State::Absent,
        Ok(Some(text)) => match Rules::parse(&text) {
            Ok(rules) => State::On(rules),
            Err(why) => State::Refused(why),
        },
        Err(why) => State::Refused(why),
    }
}

fn admit(what: &str, descriptor: &OwnedFd, kind: FileType, owner: u32) -> Result<(), String> {
    let status = rustix::fs::fstat(descriptor).map_err(|error| format!("{what}: {error}"))?;
    if FileType::from_raw_mode(status.st_mode) != kind {
        return Err(format!("{what} is not a {}", kind_name(kind)));
    }
    if status.st_uid != owner {
        return Err(format!(
            "{what} is owned by user {}, not root",
            status.st_uid
        ));
    }
    let mode = Mode::from_raw_mode(status.st_mode);
    if mode.intersects(Mode::WGRP | Mode::WOTH) {
        return Err(format!("{what} is writable by its group or by others"));
    }
    // Every reader, root or the account, must read the same answer.
    let readable = if kind == FileType::Directory {
        Mode::ROTH | Mode::XOTH
    } else {
        Mode::ROTH
    };
    if !mode.contains(readable) {
        return Err(format!("{what} is not readable by others"));
    }
    Ok(())
}

fn kind_name(kind: FileType) -> &'static str {
    if kind == FileType::Directory {
        "directory"
    } else {
        "regular file"
    }
}

/// The opened step, or `None` when it does not exist; a link is refused.
fn open_step(
    at: Option<&OwnedFd>,
    path: &Path,
    what: &str,
    flags: OFlags,
) -> Result<Option<OwnedFd>, String> {
    let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let opened = match at {
        Some(at) => rustix::fs::openat(at, path, flags, Mode::empty()),
        None => rustix::fs::open(path, flags, Mode::empty()),
    };
    match opened {
        Ok(descriptor) => Ok(Some(descriptor)),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
            Err(format!("{what} is a link or not a directory"))
        }
        Err(error) => Err(format!("{what}: {error}")),
    }
}

fn open_clock(keys: &Keys) -> Result<Option<String>, String> {
    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY;
    let Some(run) = open_step(None, &keys.run, "/run", directory_flags)? else {
        return Ok(None);
    };
    admit("/run", &run, FileType::Directory, keys.owner)?;
    let what = format!("/run/{DIRECTORY}");
    let Some(directory) = open_step(Some(&run), Path::new(DIRECTORY), &what, directory_flags)?
    else {
        return Ok(None);
    };
    admit(&what, &directory, FileType::Directory, keys.owner)?;
    let what = format!("/run/{DIRECTORY}/{FILE}");
    let Some(file) = open_step(
        Some(&directory),
        Path::new(FILE),
        &what,
        OFlags::RDONLY | OFlags::NONBLOCK,
    )?
    else {
        return Ok(None);
    };
    admit(&what, &file, FileType::RegularFile, keys.owner)?;
    let mut text = String::new();
    std::fs::File::from(file)
        .take(LARGEST_FILE + 1)
        .read_to_string(&mut text)
        .map_err(|error| format!("{what}: {error}"))?;
    if text.len() as u64 > LARGEST_FILE {
        return Err(format!("{what} is larger than {LARGEST_FILE} bytes"));
    }
    Ok(Some(text))
}

fn process() -> &'static Switch {
    static SWITCH: OnceLock<Switch> = OnceLock::new();
    SWITCH.get_or_init(Switch::of_process)
}

pub fn state() -> State {
    process().state()
}

/// The watchdog `name`'s held clock, `None` unless this process ever saw it
/// held. Without the kernel word this is one memory read.
#[inline]
pub(super) fn now(name: &str) -> Option<Instant> {
    let switch = process();
    if switch.allowed.get() == Some(&false) {
        return None;
    }
    switch.now_at(name, super::real_instant())
}

pub fn moves() -> Option<Arc<seeddesk_wait::Wake>> {
    process().moves()
}

pub fn holds(name: &str) -> bool {
    process().holds(name)
}

/// A wait on a watchdog the test clock may hold, announced in the journal
/// from the first look that sees it held, at its start or mid-wait, to its
/// end, so a test can name the waits a hang left held.
#[derive(Debug)]
#[must_use = "the wait is announced as ended when this is dropped"]
pub struct HeldWait {
    name: &'static str,
    switch: &'static Switch,
    number: Option<u64>,
}

impl HeldWait {
    pub fn start(name: &'static str) -> Self {
        Self::start_in(process(), name)
    }

    fn start_in(switch: &'static Switch, name: &'static str) -> Self {
        let mut wait = Self {
            name,
            switch,
            number: None,
        };
        wait.look();
        wait
    }

    pub fn look(&mut self) {
        if self.number.is_some() || !self.switch.holds(self.name) {
            return;
        }
        let number = self.switch.held_waits.fetch_add(1, Ordering::Relaxed) + 1;
        eprintln!(
            "seeddesk: test clock: held wait {} {}.{number} started",
            self.name,
            std::process::id()
        );
        self.number = Some(number);
    }
}

impl Drop for HeldWait {
    fn drop(&mut self) {
        if let Some(number) = self.number {
            eprintln!(
                "seeddesk: test clock: held wait {} {}.{number} ended",
                self.name,
                std::process::id(),
            );
        }
    }
}

#[cfg(test)]
#[path = "held_tests.rs"]
mod tests;

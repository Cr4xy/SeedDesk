//! The test clock in the root spawner: the login waits a test guest's root
//! holds still. An independent copy of user space's reader
//! (`crates/seeddesk-core/src/clock/held.rs`): root and user space share no
//! code.
//!
//! Two keys, both root's, switch it on:
//!
//! 1. the word `seeddesk.test_clock=allowed` on the kernel command line, read
//!    once per process from procfs's own `cmdline` (a file bound over it, or
//!    a `/proc` that is not procfs, does not count). Without it the clock is
//!    off for the life of the process and nothing else is ever opened;
//! 2. the file `/run/seeddesk-test-clock/clock`, a regular file in a
//!    directory, both owned by root, writable by nobody else and readable by
//!    everyone, under a `/run` alike. Anything else, an unknown line or an
//!    oversized file is refused, and a refused clock is off.
//!
//! The environment is never read. The file holds only the login limits
//! ([`LOGIN_LIMITS`]): `hold NAME` (`login.*` for the root spawner's waits)
//! and `advance NAME MILLISECONDS`, the total move so far, at most an hour a
//! line. A held wait's clock is the instant this process first saw the hold,
//! plus the name's whole move, plus the real time that passed while it was
//! not held; a release resumes from where it stood. A held wait is judged on
//! that clock alone: the machine's busy time is not subtracted from a move.
//!
//! The file is read at every look of a wait, so a change is seen at the
//! wait's next look; no test moves a root wait. Each held wait says in the
//! journal when it is first seen held and when it ends, so a test whose own
//! deadline ends a hang can name the waits that were still held.
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ffi::CString,
    fs,
    io::{self, Read},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

use super::sys;

const KERNEL_WORD: &str = "seeddesk.test_clock=allowed";
const DIRECTORY: &str = "seeddesk-test-clock";
const FILE: &str = "clock";
const LARGEST_FILE: u64 = 64 * 1024;
const PROC_SUPER_MAGIC: u64 = 0x9fa0;
const PROC_ROOT_INODE: u64 = 1;
/// The only limits the clock may hold; a file naming any other is refused.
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
/// One hour: the most one `advance` line may move.
const LARGEST_MOVE_MS: u64 = 3_600_000;

/// The name a logout's cleanup waits are held under: the cleanup child's
/// kill deadline, the opener's whole logout, its reaping and the return to
/// the previous login. The VM cases hold it with the `login.*` family.
pub const CLEANUP: &str = "login.cleanup";

/// What root's clock file says, or why it is off.
#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    #[cfg(test)]
    NotAllowed,
    Absent,
    Refused(String),
    On(Rules),
}

/// One of [`LOGIN_LIMITS`], or [`LOGIN_FAMILY`].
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
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Rules {
    holds: Vec<Pattern>,
    advances: Vec<(Pattern, Duration)>,
}

impl Rules {
    /// The grammar every reader shares: printable ASCII lines split at
    /// `\n`; empty, `#` comment, `hold NAME` or `advance NAME MS`, words
    /// split at single spaces, a move of 1 to 7 digits up to an hour.
    fn parse(text: &str) -> Result<Self, String> {
        let mut rules = Self::default();
        for (number, line) in text.split('\n').enumerate() {
            let refused = || format!("line {} is not a rule", number + 1);
            if !line.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
                return Err(refused());
            }
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            match line.split(' ').collect::<Vec<_>>().as_slice() {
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

    /// `Some(total move)` when `name` is held; a total that does not fit
    /// holds nothing.
    fn held(&self, name: &str) -> Option<Duration> {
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

    #[cfg(test)]
    fn is_on(&self) -> bool {
        !self.holds.is_empty()
    }
}

/// Where the keys are read, and whose they must be.
#[derive(Debug)]
struct Keys {
    proc: PathBuf,
    procfs: bool,
    run: PathBuf,
    owner: u32,
}

#[derive(Clone, Copy, Debug)]
struct Track {
    held: bool,
    stood: Instant,
    real: Instant,
    moved: Duration,
}

#[derive(Debug, Default)]
struct Inner {
    tracks: HashMap<String, Track>,
    announced: HashSet<String>,
    waits: u64,
}

/// One process's test clock. The file is read at every look: only a guest
/// with the kernel word reads it at all.
#[derive(Debug)]
struct Switch {
    keys: Keys,
    allowed: OnceLock<bool>,
    inner: Mutex<Inner>,
}

impl Switch {
    fn new(keys: Keys) -> Self {
        Self {
            keys,
            allowed: OnceLock::new(),
            inner: Mutex::new(Inner::default()),
        }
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

    #[cfg(test)]
    fn state(&self) -> State {
        if !self.allowed() {
            return State::NotAllowed;
        }
        read_clock(&self.keys)
    }

    /// `name`'s clock at the real instant `real`, and whether it is held
    /// now: `None` for a name never held in this process, or a clock that
    /// does not fit an instant.
    fn look_at(&self, name: &str, real: Instant) -> (Option<Instant>, bool) {
        if !self.allowed() {
            return (None, false);
        }
        let held = match read_clock(&self.keys) {
            State::On(rules) => rules.held(name),
            _ => None,
        };
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let inner = &mut *inner;
        let track = match (inner.tracks.get_mut(name), held) {
            (Some(track), _) => track,
            (None, None) => return (None, false),
            // First seen held: the name's whole move counts from here.
            (None, Some(_)) => inner.tracks.entry(name.to_owned()).or_insert(Track {
                held: true,
                stood: real,
                real,
                moved: Duration::ZERO,
            }),
        };
        let moved = held.unwrap_or(track.moved);
        let now = if track.held {
            track.stood.checked_add(moved.saturating_sub(track.moved))
        } else {
            track
                .stood
                .checked_add(real.saturating_duration_since(track.real))
        };
        let Some(now) = now else {
            return (None, false);
        };
        // A change of hold or of the total starts a new stretch where the
        // clock stands: never back, and never forward on a release.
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
        (Some(now), held.is_some())
    }
}

/// The kernel command line from `proc`'s `cmdline`, not following a link;
/// with `procfs`, only when `proc` is procfs and `cmdline` on its mount.
fn command_line(proc: &Path, procfs: bool) -> Result<String, String> {
    let directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(sys::O_DIRECTORY | sys::O_CLOEXEC)
        .open(proc)
        .map_err(|error| format!("{}: {error}", proc.display()))?;
    let file = open_step(directory.as_raw_fd(), "cmdline", "cmdline", false)?
        .ok_or_else(|| "cmdline is missing".to_owned())?;
    if procfs {
        if sys::file_system_type(directory.as_fd()).map_err(|error| error.to_string())?
            != PROC_SUPER_MAGIC
        {
            return Err(format!("{} is not procfs", proc.display()));
        }
        // Only procfs's root directory (inode 1) holds the kernel's cmdline;
        // a process's own directory bound over /proc holds its argv.
        if directory
            .metadata()
            .map_err(|error| error.to_string())?
            .ino()
            != PROC_ROOT_INODE
        {
            return Err(format!("{} is not the root of procfs", proc.display()));
        }
        match (
            sys::mount_id(directory.as_raw_fd()),
            sys::mount_id(file.as_raw_fd()),
        ) {
            (Ok(proc_mount), Ok(file_mount)) if proc_mount == file_mount => {}
            _ => return Err("cmdline is not on the mount of procfs".to_owned()),
        }
    }
    let mut text = String::new();
    file.take(LARGEST_FILE)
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

/// Whether an opened object is of `directory` kind, the owner's, writable
/// by nobody else and readable by everyone: root and the account must read
/// the same answer.
fn admit(what: &str, file: &fs::File, directory: bool, owner: u32) -> Result<(), String> {
    let metadata = file
        .metadata()
        .map_err(|error| format!("{what}: {error}"))?;
    if directory && !metadata.is_dir() {
        return Err(format!("{what} is not a directory"));
    }
    if !directory && !metadata.is_file() {
        return Err(format!("{what} is not a regular file"));
    }
    if metadata.uid() != owner {
        return Err(format!(
            "{what} is owned by user {}, not root",
            metadata.uid()
        ));
    }
    if metadata.mode() & 0o022 != 0 {
        return Err(format!("{what} is writable by its group or by others"));
    }
    let readable = if directory { 0o005 } else { 0o004 };
    if metadata.mode() & readable != readable {
        return Err(format!("{what} is not readable by others"));
    }
    Ok(())
}

/// The opened step, `None` when it does not exist; a link is refused.
fn open_step(at: i32, name: &str, what: &str, directory: bool) -> Result<Option<fs::File>, String> {
    let name = CString::new(name).map_err(|_| format!("{what}: a name with a NUL"))?;
    let kind = if directory {
        sys::O_DIRECTORY
    } else {
        sys::O_NONBLOCK
    };
    // SAFETY: `name` is a NUL-terminated path and `at` an open directory.
    let fd = unsafe { sys::openat(at, name.as_ptr(), kind | sys::O_NOFOLLOW | sys::O_CLOEXEC) };
    if fd >= 0 {
        // SAFETY: openat returned a new descriptor this process owns.
        return Ok(Some(fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) })));
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(ENOENT) => Ok(None),
        Some(ELOOP | ENOTDIR) => Err(format!("{what} is a link or not a directory")),
        _ => Err(format!("{what}: {error}")),
    }
}

const ENOENT: i32 = 2;
const ENOTDIR: i32 = 20;
const ELOOP: i32 = 40;

fn open_clock(keys: &Keys) -> Result<Option<String>, String> {
    let run = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(sys::O_DIRECTORY | sys::O_NOFOLLOW | sys::O_CLOEXEC)
        .open(&keys.run)
    {
        Ok(run) => run,
        Err(error) if error.raw_os_error() == Some(ENOENT) => return Ok(None),
        Err(error) if matches!(error.raw_os_error(), Some(ELOOP | ENOTDIR)) => {
            return Err("/run is a link or not a directory".to_owned());
        }
        Err(error) => return Err(format!("/run: {error}")),
    };
    admit("/run", &run, true, keys.owner)?;
    let what = format!("/run/{DIRECTORY}");
    let Some(directory) = open_step(run.as_raw_fd(), DIRECTORY, &what, true)? else {
        return Ok(None);
    };
    admit(&what, &directory, true, keys.owner)?;
    let what = format!("/run/{DIRECTORY}/{FILE}");
    let Some(file) = open_step(directory.as_raw_fd(), FILE, &what, false)? else {
        return Ok(None);
    };
    admit(&what, &file, false, keys.owner)?;
    let mut text = String::new();
    file.take(LARGEST_FILE + 1)
        .read_to_string(&mut text)
        .map_err(|error| format!("{what}: {error}"))?;
    if text.len() as u64 > LARGEST_FILE {
        return Err(format!("{what} is larger than {LARGEST_FILE} bytes"));
    }
    Ok(Some(text))
}

fn process() -> &'static Switch {
    static SWITCH: OnceLock<Switch> = OnceLock::new();
    SWITCH.get_or_init(|| {
        Switch::new(Keys {
            proc: PathBuf::from("/proc"),
            procfs: true,
            run: PathBuf::from("/run"),
            owner: 0,
        })
    })
}

/// `name`'s clock in `switch` at the real instant `real`: held, or `real`.
#[cfg(test)]
fn now_in(switch: &Switch, name: &str, real: Instant) -> Instant {
    switch.look_at(name, real).0.unwrap_or(real)
}

/// The clock a logout's cleanup waits read: [`CLEANUP`]'s, held or real.
pub fn cleanup_now() -> Instant {
    cleanup_look().0
}

/// [`cleanup_now`], and whether the cleanup is held now.
pub fn cleanup_look() -> (Instant, bool) {
    let real = sys::watchdog();
    match process().look_at(CLEANUP, real) {
        (Some(now), held) => (now, held),
        (None, _) => (real, false),
    }
}

/// One named login wait on the test clock: its clock and whether it is
/// held, announced in the journal from the first look that sees it held.
#[derive(Debug)]
pub struct Wait {
    name: &'static str,
    switch: &'static Switch,
    number: Cell<Option<u64>>,
}

impl Wait {
    /// A wait named `name`.
    pub fn start(name: &'static str) -> Self {
        Self::start_in(process(), name)
    }

    fn start_in(switch: &'static Switch, name: &'static str) -> Self {
        let wait = Self {
            name,
            switch,
            number: Cell::new(None),
        };
        wait.look();
        wait
    }

    /// The wait's clock now, and whether it is held: a held wait is judged
    /// on its clock alone, without the machine's busy time.
    pub fn look(&self) -> (Instant, bool) {
        let real = sys::watchdog();
        let (now, held) = self.switch.look_at(self.name, real);
        if held && self.number.get().is_none() {
            let mut inner = self
                .switch
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            inner.waits += 1;
            let number = inner.waits;
            drop(inner);
            eprintln!(
                "seeddesk: test clock: held wait {} {}.{number} started",
                self.name,
                std::process::id()
            );
            self.number.set(Some(number));
        }
        (now.unwrap_or(real), held)
    }
}

impl Drop for Wait {
    fn drop(&mut self) {
        if let Some(number) = self.number.get() {
            eprintln!(
                "seeddesk: test clock: held wait {} {}.{number} ended",
                self.name,
                std::process::id()
            );
        }
    }
}

#[cfg(test)]
#[path = "held_clock_tests.rs"]
mod tests;

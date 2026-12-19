//! The locks every writer of the configuration and the store meets at.
//!
//! The kernel lock is the only authority. Each is an exclusive `flock` on a
//! file in the store's `.locks/` directory, taken for one typed purpose:
//!
//! - [`LockPurpose::ConfigurationWrite`]: reading, changing and writing back
//!   the configuration, so two changes made at once both survive.
//! - [`LockPurpose::StatusWrite`]: the same for the status file.
//! - [`LockPurpose::CloneMaintenance`], one per repository: making, fetching,
//!   moving or retiring its clone. Only one program does that to a clone at a
//!   time, whichever SeedDesk checkout it belongs to.
//! - [`LockPurpose::HoldsChange`], one per repository: adding or releasing a
//!   hold on its clone, and retiring it once no hold is left.
//! - [`LockPurpose::Installation`], one for every repository at once:
//!   installing, replacing and removing repositories' apps in SeedDesk's user
//!   application layer, and the record of what is installed. One lock for all
//!   of them, because the layer is one: two repositories' apps meet there by
//!   ID, title and the files they open.
//! - [`LockPurpose::Builder`], one for each SeedDesk repository, held for as
//!   long as a guardian builds: two guardians of one repository share one
//!   checkout and one record of what was handed over.
//!
//! Readers take none of them: every file here is replaced whole, and a clone
//! is read as Git reads any repository. Only what decides on the list, the
//! approvals and the theme modules together reads them under the first
//! ([`crate::snapshot`]), which nothing that holds it adds another to.
//!
//! Letting go ends the lock outright, with `LOCK_UN`, rather than by closing
//! the descriptor: a `fork` another thread makes copies every descriptor until
//! the child's `exec`, and a lock ended only by closing would stay held by that
//! child meanwhile. This crate reaches nothing of SeedDesk's root crate, so
//! [`HeldLock`] is `seeddesk::lock_diagnostics::HeldFlock`'s twin, and the
//! record it publishes is in the shape that crate's diagnostics read, under a
//! purpose from its closed set.

use crate::{locations::Locations, name::RepositoryName};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Must match CrossProcessLockPurpose names in the root crate for lock diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockPurpose {
    ConfigurationWrite,
    StatusWrite,
    CloneMaintenance,
    HoldsChange,
    Installation,
    Builder,
}

impl LockPurpose {
    pub const ALL: [Self; 6] = [
        Self::ConfigurationWrite,
        Self::StatusWrite,
        Self::CloneMaintenance,
        Self::HoldsChange,
        Self::Installation,
        Self::Builder,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConfigurationWrite => "app_repository_configuration_write",
            Self::StatusWrite => "app_repository_status_write",
            Self::CloneMaintenance => "app_repository_clone_maintenance",
            Self::HoldsChange => "app_repository_holds_change",
            Self::Installation => "app_repository_installation",
            Self::Builder => "app_repository_builder",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// Answer `None` at once. For work that is done again on its next turn
    /// anyway, such as fetching a clone.
    No,
    /// Wait for it. Only for work every holder finishes in bounded time: the
    /// short read-change-write of one file, or handing a build over to be
    /// installed, which waits out one change to the user application layer.
    Yes,
}

/// A lock this process took, ended for every copy of its descriptor when
/// dropped.
#[derive(Debug)]
pub struct HeldLock {
    file: File,
    purpose: LockPurpose,
}

impl HeldLock {
    pub fn purpose(&self) -> LockPurpose {
        self.purpose
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        loop {
            // SAFETY: the file is open until this value is gone.
            #[allow(clippy::disallowed_methods)] // HeldFlock's twin, see `HeldLock`
            let unlocked = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
            if unlocked == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                return;
            }
        }
    }
}

pub fn configuration_lock(locations: &Locations) -> PathBuf {
    locations.locks().join("configuration.lock")
}

pub fn status_lock(locations: &Locations) -> PathBuf {
    locations.locks().join("status.lock")
}

/// The lock of everything that makes, moves or retires one clone.
pub fn clone_lock(locations: &Locations, name: &RepositoryName) -> PathBuf {
    locations.locks().join(format!("{name}.clone.lock"))
}

pub fn holds_lock(locations: &Locations, name: &RepositoryName) -> PathBuf {
    locations.locks().join(format!("{name}.holds.lock"))
}

/// The lock of everything installed from every repository.
pub fn installation_lock(locations: &Locations) -> PathBuf {
    locations.locks().join("installation.lock")
}

pub fn acquire(path: &Path, purpose: LockPurpose, wait: Wait) -> io::Result<Option<HeldLock>> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    let mut operation = libc::LOCK_EX;
    if wait == Wait::No {
        operation |= libc::LOCK_NB;
    }
    loop {
        // SAFETY: `file` is an open descriptor for the length of the call.
        #[allow(clippy::disallowed_methods)] // held through `HeldLock`, HeldFlock's twin
        let locked = unsafe { libc::flock(file.as_raw_fd(), operation) };
        if locked == 0 {
            break;
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EWOULDBLOCK) if wait == Wait::No => return Ok(None),
            _ => return Err(error),
        }
    }
    let held = HeldLock { file, purpose };
    // The record explains a live lock to whoever meets it; the lock stands
    // whether or not anything could be written about it.
    let _ = publish_acquisition(&held.file, purpose);
    Ok(Some(held))
}

/// Diagnostic record (purpose=... pid=... acquired_unix_ms=...) of the last lock acquisition, or
/// None if unreadable.
/// May outlive the lock or lag a newly taken one; never treat it as proof of current ownership.
pub fn published_acquisition(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_RECORD_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let record: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let field = |name: &str| record.get(name).map(|value| value.to_string());
    Some(format!(
        "purpose={} pid={} start_ticks={} acquired_unix_ms={}",
        record.get("purpose")?.as_str()?,
        field("pid")?,
        field("start_ticks")?,
        field("acquired_unix_ms")?,
    ))
}

/// The root crate's bound on an acquisition record.
const MAX_RECORD_BYTES: u64 = 16 * 1024;

/// Replace the lock file's content with one bounded, content-free record of
/// this acquisition, in the shape the root crate's lock diagnostics read.
/// Not synced: it explains a live lock and is not anything to recover from.
fn publish_acquisition(file: &File, purpose: LockPurpose) -> io::Result<()> {
    let stat = fs::read_to_string("/proc/self/stat")?;
    let start_ticks = process_start_ticks(&stat)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unreadable process start"))?;
    let executable = fs::metadata("/proc/self/exe")?;
    // The real moment of acquisition, which only a person reading a live lock
    // uses. This crate cannot reach `seeddesk::clock`.
    #[allow(clippy::disallowed_methods)]
    let acquired_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();
    let mut entropy = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut entropy)?;
    let nonce: String = entropy.iter().map(|byte| format!("{byte:02x}")).collect();
    // SAFETY: both calls take no arguments and cannot fail.
    let (uid, tid) = unsafe { (libc::geteuid(), libc::syscall(libc::SYS_gettid)) };
    let record = format!(
        "{{\"schema\":1,\"purpose\":\"{purpose}\",\"mode\":\"exclusive\",\
         \"provenance\":\"exclusive_acquisition\",\"acquired_unix_ms\":{acquired_unix_ms},\
         \"nonce\":\"{nonce}\",\"uid\":{uid},\"pid\":{pid},\"tid\":{tid},\
         \"start_ticks\":{start_ticks},\"executable_device\":{device},\
         \"executable_inode\":{inode}}}\n",
        purpose = purpose.as_str(),
        pid = std::process::id(),
        device = executable.dev(),
        inode = executable.ino(),
    );
    let mut writer = file.try_clone()?;
    writer.set_len(0)?;
    writer.seek(SeekFrom::Start(0))?;
    writer.write_all(record.as_bytes())
}

/// Parses after the last ')' because comm can contain spaces and ')'; start time is the 20th field
/// after it.
pub(crate) fn process_start_ticks(stat: &str) -> Option<u64> {
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
        .filter(|ticks| *ticks != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_lock_refuses_a_second_taker_until_it_is_dropped() {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        let name = RepositoryName::parse("apps").unwrap();
        let path = clone_lock(&locations, &name);
        let held = acquire(&path, LockPurpose::CloneMaintenance, Wait::No)
            .unwrap()
            .expect("nobody holds a new lock");
        assert!(
            acquire(&path, LockPurpose::CloneMaintenance, Wait::No)
                .unwrap()
                .is_none(),
            "an open file description of its own is a second taker even in this process"
        );
        drop(held);
        assert!(acquire(&path, LockPurpose::CloneMaintenance, Wait::No)
            .unwrap()
            .is_some());
    }

    #[test]
    fn an_acquisition_publishes_its_purpose_and_process_and_nothing_of_the_repository() {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        let name = RepositoryName::parse("private-apps").unwrap();
        let path = holds_lock(&locations, &name);
        let _held = acquire(&path, LockPurpose::HoldsChange, Wait::Yes)
            .unwrap()
            .unwrap();
        let record = fs::read_to_string(&path).unwrap();
        assert!(!record.contains("private-apps"), "{record}");
        let described = published_acquisition(&path).unwrap();
        assert!(
            described.starts_with("purpose=app_repository_holds_change pid="),
            "{described}"
        );
        assert!(described.contains(&format!("pid={}", std::process::id())));
    }

    #[test]
    fn the_start_time_is_read_after_a_command_name_holding_brackets() {
        let fields = (3..=22)
            .map(|field| field.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            process_start_ticks(&format!("7 (a) b (c)) {fields}")),
            Some(22)
        );
        assert_eq!(process_start_ticks("7 (a) S 1"), None);
    }

    #[test]
    fn every_purpose_has_a_distinct_word() {
        let words = LockPurpose::ALL.map(LockPurpose::as_str);
        let mut unique = words.to_vec();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), words.len());
        assert!(words.iter().all(|word| word.starts_with("app_repository_")));
    }
}

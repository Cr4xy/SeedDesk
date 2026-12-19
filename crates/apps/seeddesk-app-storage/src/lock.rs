//! Holding a file lock so that letting it go ends it.
//!
//! A `flock` belongs to the open file description, and every `fork` copies
//! every descriptor the process has open until the child's `exec` closes the
//! close-on-exec ones. Every `Command::spawn` is such a fork. A lock ended
//! only by closing this process's descriptor therefore stays held by
//! whichever child another thread was spawning at that moment, for as long as
//! that child takes to reach its exec — seconds on a loaded machine, and a
//! refusal for whoever claims the lock meanwhile. [`HeldLock`] ends the lock
//! itself when it is dropped, for every copy of its descriptor at once.
//!
//! Every lock an app takes is held through this type; `apps/clippy.toml`
//! refuses the raw calls. It is the apps' twin of SeedDesk's own
//! `lock_diagnostics::HeldFlock`, which no app reaches.
//!
//! # Who holds it
//!
//! A lock somebody meets held — a second copy of a background half that ends
//! at once, a window that waits — is explained by a record of the acquisition
//! the holder published in the lock file: [`HeldLock::try_exclusive_for`] and
//! [`HeldLock::exclusive_for`] take the lock for one [`LockPurpose`] and write
//! it, and [`Acquisition::published`] reads it back. The record is in the
//! shape SeedDesk's own lock diagnostics publish (`docs/agents/development.md`,
//! "Cross-process lock diagnostics"): the purpose, the mode, when and in which process and
//! thread it was taken, that process's start and its executable's identity,
//! and nothing else — no path, no command line, nothing a person typed.
//!
//! The kernel lock stays the only authority. A record can lag a lock just
//! taken, outlive one let go, or name a process whose forked children still
//! hold the open file description, so it is what was published, never proof
//! of who holds the lock now. A lock file whose content means something else —
//! a claim listing what a window shows — is taken without overwriting it with a
//! record, through [`HeldLock::try_exclusive_data_for`],
//! [`HeldLock::exclusive_data_for`] or [`HeldLock::shared_read_for`], because a
//! diagnostic never overwrites what a file is for. Probing whether another
//! process holds a lock goes through [`HeldLock::is_held_elsewhere_for`], which
//! also requires a [`LockPurpose`] and leaves the file's bytes untouched.
//! Data-file leases instead publish content-free acquisition events in the
//! application log. Shared acquisitions are holder-set members, not a single
//! supposed owner; the kernel lock is their only exclusion authority too.

use rustix::fs::{flock, FlockOperation};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::MetadataExt,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

/// The one shape of an acquisition record, the same number SeedDesk's own
/// records state.
const RECORD_SCHEMA: u32 = 1;
/// SeedDesk's own bound on an acquisition record.
const MAX_RECORD_BYTES: u64 = 16 * 1024;
const MAX_PURPOSE_BYTES: usize = 64;

/// Typed lock purpose encoded as lowercase_words (1..=64 ASCII bytes, matching SeedDesk records).
/// Apps declare these as constants so invalid names fail to compile rather than failing at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockPurpose(&'static str);

impl LockPurpose {
    /// Constructs a lock purpose; panics (at compile time in const) unless name is 1..=64 bytes of
    /// lowercase ASCII letters, digits, and single underscores.
    #[must_use]
    pub const fn named(name: &'static str) -> Self {
        assert!(is_purpose_name(name), "a lock purpose is lowercase_words");
        Self(name)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

const fn is_purpose_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_PURPOSE_BYTES {
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let underscore = byte == b'_';
        if !(byte.is_ascii_lowercase() || byte.is_ascii_digit() || underscore) {
            return false;
        }
        if underscore && (index == 0 || index + 1 == bytes.len() || bytes[index - 1] == b'_') {
            return false;
        }
        index += 1;
    }
    bytes[0].is_ascii_lowercase()
}

/// A shared or exclusive lock on a file, ended for every copy of its descriptor when
/// this value is dropped.
#[derive(Debug)]
pub struct HeldLock {
    file: File,
    purpose: Option<LockPurpose>,
}

impl HeldLock {
    fn acquire_try_exclusive(
        file: File,
        purpose: Option<LockPurpose>,
    ) -> io::Result<Result<Self, File>> {
        loop {
            // The one place an app takes a lock; this type ends it.
            #[allow(clippy::disallowed_methods)]
            let taken = flock(&file, FlockOperation::NonBlockingLockExclusive);
            return match taken {
                Ok(()) => Ok(Ok(Self { file, purpose })),
                Err(rustix::io::Errno::WOULDBLOCK) => Ok(Err(file)),
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => Err(error.into()),
            };
        }
    }

    fn acquire_exclusive(file: File, purpose: Option<LockPurpose>) -> io::Result<Self> {
        loop {
            // The one place an app waits for a lock; this type ends it.
            #[allow(clippy::disallowed_methods)]
            let taken = flock(&file, FlockOperation::LockExclusive);
            return match taken {
                Ok(()) => Ok(Self { file, purpose }),
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => Err(error.into()),
            };
        }
    }

    /// Waits for a shared read lease without modifying file bytes, publishing a content-free
    /// acquisition record to the app log.
    /// The log is diagnostic evidence only, never exclusion authority.
    pub fn shared_read_for(file: File, purpose: LockPurpose) -> io::Result<Self> {
        loop {
            #[allow(clippy::disallowed_methods)]
            match flock(&file, FlockOperation::LockShared) {
                Ok(()) => {
                    return Ok(Self {
                        file,
                        purpose: Some(purpose),
                    }
                    .data_recorded(purpose, "shared", "holder_set_member"))
                }
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Tries an exclusive lease on a data-carrying file without modifying its bytes, publishing the
    /// acquisition to the app's diagnostic log.
    pub fn try_exclusive_data_for(
        file: File,
        purpose: LockPurpose,
    ) -> io::Result<Result<Self, File>> {
        Ok(Self::acquire_try_exclusive(file, Some(purpose))?
            .map(|held| held.data_recorded(purpose, "exclusive", "exclusive_acquisition")))
    }

    /// Blocks for an exclusive lease on a data-carrying file without modifying its bytes,
    /// publishing the acquisition to the app log (used by multi-holder fixtures).
    pub fn exclusive_data_for(file: File, purpose: LockPurpose) -> io::Result<Self> {
        Ok(Self::acquire_exclusive(file, Some(purpose))?.data_recorded(
            purpose,
            "exclusive",
            "exclusive_acquisition",
        ))
    }
    fn data_recorded(self, purpose: LockPurpose, mode: &str, provenance: &str) -> Self {
        if let Ok(mut record) = Acquisition::capture(purpose) {
            record.mode = mode.into();
            record.provenance = provenance.into();
            eprintln!("app_lock_acquired {}", record.describe());
        }
        self
    }

    /// Probes whether another open file description holds the exclusive lock by briefly taking and
    /// immediately releasing it.
    /// Leaves file bytes and any prior holder's published record intact.
    pub fn is_held_elsewhere_for(file: File, purpose: LockPurpose) -> io::Result<bool> {
        Ok(Self::acquire_try_exclusive(file, Some(purpose))?.is_err())
    }

    /// Legacy untyped wrapper kept only while external asset repositories migrate to LockPurpose.
    /// SeedDesk callers must use try_exclusive_for (dedicated lock files) or try_exclusive_data_for
    /// (data files).
    pub fn try_exclusive(file: File) -> io::Result<Result<Self, File>> {
        Self::acquire_try_exclusive(file, None)
    }

    /// Legacy untyped wrapper kept only while external asset repositories migrate to LockPurpose.
    /// SeedDesk callers must use exclusive_for (dedicated lock files) or exclusive_data_for (data
    /// files).
    pub fn exclusive(file: File) -> io::Result<Self> {
        Self::acquire_exclusive(file, None)
    }

    /// Legacy untyped wrapper kept only while external asset repositories migrate to LockPurpose;
    /// SeedDesk callers must use is_held_elsewhere_for.
    pub fn is_held_elsewhere(file: File) -> io::Result<bool> {
        Ok(Self::acquire_try_exclusive(file, None)?.is_err())
    }

    /// Tries an exclusive lock on a dedicated lock file and overwrites it with an Acquisition
    /// record (returning File on contention for Acquisition::published).
    /// Use only for lock-only files; the lock remains valid even if writing the record fails.
    pub fn try_exclusive_for(file: File, purpose: LockPurpose) -> io::Result<Result<Self, File>> {
        Ok(Self::acquire_try_exclusive(file, Some(purpose))?.map(|held| held.recorded(purpose)))
    }

    /// Blocking counterpart of try_exclusive_for; overwrites a dedicated lock file with the
    /// acquisition record and keeps the lock if writing fails.
    pub fn exclusive_for(file: File, purpose: LockPurpose) -> io::Result<Self> {
        Ok(Self::acquire_exclusive(file, Some(purpose))?.recorded(purpose))
    }

    #[must_use]
    pub fn file(&self) -> &File {
        &self.file
    }

    #[must_use]
    pub const fn purpose(&self) -> Option<LockPurpose> {
        self.purpose
    }

    fn recorded(self, purpose: LockPurpose) -> Self {
        // The record explains a live lock to whoever meets it; a lock about
        // which nothing could be written is held all the same.
        let _ = Acquisition::capture(purpose).and_then(|record| record.publish(&self.file));
        self
    }
}

/// Lock acquisition record using SeedDesk's own schema and field names so one reader parses both
/// SeedDesk and app locks (only purpose is app-defined).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Acquisition {
    pub schema: u32,
    pub purpose: String,
    pub mode: String,
    pub provenance: String,
    pub acquired_unix_ms: u64,
    /// Thirty-two hexadecimal digits no other acquisition shares.
    pub nonce: String,
    pub uid: u32,
    pub pid: u32,
    pub tid: u32,
    /// The kernel's start time of the process, which tells it from a later
    /// process given the same number.
    pub start_ticks: u64,
    pub executable_device: u64,
    pub executable_inode: u64,
}

impl Acquisition {
    pub fn capture(purpose: LockPurpose) -> io::Result<Self> {
        let unreadable = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
        let start_ticks = process_start_ticks(&fs::read_to_string("/proc/self/stat")?)
            .ok_or_else(|| unreadable("unreadable process start"))?;
        let tid = fs::read_to_string("/proc/thread-self/stat")?
            .split_whitespace()
            .next()
            .and_then(|tid| tid.parse().ok())
            .ok_or_else(|| unreadable("unreadable thread"))?;
        let executable = fs::metadata("/proc/self/exe")?;
        let mut entropy = [0u8; 16];
        File::open("/dev/urandom")?.read_exact(&mut entropy)?;
        Ok(Self {
            schema: RECORD_SCHEMA,
            purpose: purpose.as_str().to_owned(),
            mode: "exclusive".to_owned(),
            provenance: "exclusive_acquisition".to_owned(),
            acquired_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_millis()
                .try_into()
                .map_err(io::Error::other)?,
            nonce: entropy.iter().map(|byte| format!("{byte:02x}")).collect(),
            uid: fs::metadata("/proc/self")?.uid(),
            pid: std::process::id(),
            tid,
            start_ticks,
            executable_device: executable.dev(),
            executable_inode: executable.ino(),
        })
    }

    /// Intentionally unsynced diagnostic metadata; fsync here would create lock contention.
    fn publish(&self, file: &File) -> io::Result<()> {
        let mut record = serde_json::to_vec(self).map_err(io::Error::other)?;
        record.push(b'\n');
        let mut writer = file.try_clone()?;
        writer.set_len(0)?;
        writer.seek(SeekFrom::Start(0))?;
        writer.write_all(&record)
    }

    #[must_use]
    pub fn published(path: &Path) -> Option<Self> {
        let mut bytes = Vec::new();
        File::open(path)
            .ok()?
            .take(MAX_RECORD_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return None;
        }
        serde_json::from_slice::<Self>(&bytes)
            .ok()
            .filter(|record| record.schema == RECORD_SCHEMA)
    }

    /// The record in one diagnostic line, in the words SeedDesk's own lock
    /// diagnostics use.
    #[must_use]
    pub fn describe(&self) -> String {
        format!(
            "purpose={} mode={} provenance={} uid={} pid={} tid={} start_ticks={} \
             executable_device={} executable_inode={} acquired_unix_ms={} nonce={}",
            self.purpose,
            self.mode,
            self.provenance,
            self.uid,
            self.pid,
            self.tid,
            self.start_ticks,
            self.executable_device,
            self.executable_inode,
            self.acquired_unix_ms,
            self.nonce,
        )
    }
}

/// Parses field 22 from /proc/<pid>/stat after the last ')' because comm may contain spaces and
/// parentheses.
fn process_start_ticks(stat: &str) -> Option<u64> {
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
        .filter(|ticks| *ticks != 0)
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        // The unlock this type exists for.
        #[allow(clippy::disallowed_methods)]
        while flock(&self.file, FlockOperation::Unlock) == Err(rustix::io::Errno::INTR) {}
    }
}

#[cfg(test)]
mod tests {
    use super::{is_purpose_name, process_start_ticks, Acquisition, HeldLock, LockPurpose};
    use rustix::fs::{flock, FlockOperation};
    use std::{
        fs::File,
        path::{Path, PathBuf},
    };

    struct Scratch {
        path: PathBuf,
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            crate::remove_test_scratch(&self.path);
        }
    }

    fn scratch(name: &str) -> Scratch {
        let path = crate::test_scratch_directory("lock", name);
        Scratch { path }
    }

    fn open(path: &Path) -> File {
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .expect("the lock file")
    }

    /// What a child between its fork and its exec holds: another reference to
    /// the same open file description.
    fn forked_copy(file: &File) -> File {
        file.try_clone()
            .expect("a second reference to the same open file")
    }

    #[test]
    fn shared_data_leases_coexist_preserve_payload_and_release_every_forked_copy() {
        let scratch = scratch("shared-data");
        let path = scratch.path.join("data");
        seeddesk_atomic_file::write(&path, "sample bytes").unwrap();
        let first = HeldLock::shared_read_for(File::open(&path).unwrap(), PURPOSE).unwrap();
        let child = forked_copy(first.file());
        let second = HeldLock::shared_read_for(File::open(&path).unwrap(), PURPOSE).unwrap();
        assert!(HeldLock::try_exclusive_data_for(open(&path), PURPOSE)
            .unwrap()
            .is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "sample bytes");
        drop(first);
        assert!(HeldLock::try_exclusive_data_for(open(&path), PURPOSE)
            .unwrap()
            .is_err());
        drop(second);
        assert!(
            HeldLock::try_exclusive_data_for(open(&path), PURPOSE)
                .unwrap()
                .is_ok(),
            "the first holder's forked descriptor keeps no lease after its owner drops"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "sample bytes");
        drop(child);
    }

    #[test]
    fn a_second_description_is_refused_and_handed_its_file_back() {
        let scratch = scratch("refused");
        let path = scratch.path.join("lock");
        let held = HeldLock::try_exclusive_data_for(open(&path), PURPOSE)
            .expect("asked")
            .expect("free");
        assert_eq!(held.purpose(), Some(PURPOSE));
        assert!(HeldLock::try_exclusive_data_for(open(&path), PURPOSE)
            .expect("asked")
            .is_err());
        assert!(HeldLock::is_held_elsewhere_for(open(&path), PROBE_PURPOSE).expect("asked"));
        drop(held);
        assert!(!HeldLock::is_held_elsewhere_for(open(&path), PROBE_PURPOSE).expect("asked"));
    }

    #[test]
    fn letting_go_ends_the_lock_while_a_fork_still_holds_its_descriptor() {
        let scratch = scratch("ended");
        let path = scratch.path.join("lock");
        let held = HeldLock::exclusive_data_for(open(&path), PURPOSE).expect("free");
        assert_eq!(held.purpose(), Some(PURPOSE));
        let _child = forked_copy(held.file());
        drop(held);
        assert!(
            HeldLock::try_exclusive_data_for(open(&path), PURPOSE)
                .expect("asked")
                .is_ok(),
            "a child forked while the lock was held keeps no hold on it"
        );
    }

    #[test]
    fn a_lock_only_closed_stays_held_while_a_fork_holds_its_descriptor() {
        let scratch = scratch("closed");
        let path = scratch.path.join("lock");
        let file = open(&path);
        // The close-only lock this module replaces.
        #[allow(clippy::disallowed_methods)]
        flock(&file, FlockOperation::NonBlockingLockExclusive).expect("free");
        let child = forked_copy(&file);
        drop(file);
        assert!(
            HeldLock::is_held_elsewhere_for(open(&path), PROBE_PURPOSE).expect("asked"),
            "this is the window HeldLock exists for"
        );
        drop(child);
        assert!(!HeldLock::is_held_elsewhere_for(open(&path), PROBE_PURPOSE).expect("asked"));
    }

    const PURPOSE: LockPurpose = LockPurpose::named("test_half");
    const PROBE_PURPOSE: LockPurpose = LockPurpose::named("test_half_probe");

    #[test]
    fn a_lock_taken_for_a_purpose_says_who_took_it() {
        let scratch = scratch("recorded");
        let path = scratch.path.join("lock");
        seeddesk_atomic_file::write(&path, "whatever a dead holder left").unwrap();
        let held = HeldLock::try_exclusive_for(open(&path), PURPOSE)
            .expect("asked")
            .expect("free");
        let record = Acquisition::published(&path).expect("a record");
        assert_eq!(record.schema, 1);
        assert_eq!(record.purpose, "test_half");
        assert_eq!(record.mode, "exclusive");
        assert_eq!(record.provenance, "exclusive_acquisition");
        assert_eq!(record.pid, std::process::id());
        assert_ne!(record.tid, 0);
        assert_ne!(record.start_ticks, 0);
        assert_ne!(record.acquired_unix_ms, 0);
        assert_eq!(record.nonce.len(), 32);
        assert!(record
            .nonce
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
        let executable = std::fs::metadata("/proc/self/exe").unwrap();
        assert_eq!(
            (record.executable_device, record.executable_inode),
            (
                std::os::unix::fs::MetadataExt::dev(&executable),
                std::os::unix::fs::MetadataExt::ino(&executable)
            )
        );
        drop(held);
    }

    /// `docs/agents/development.md`, "Cross-process lock diagnostics": the record carries these
    /// fields and nothing else, in the names SeedDesk's own records use.
    #[test]
    fn the_record_states_only_the_fields_seeddesks_own_records_state() {
        let scratch = scratch("fields");
        let path = scratch.path.join("lock");
        let _held = HeldLock::exclusive_for(open(&path), PURPOSE).expect("free");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with('\n'), "{text}");
        let record: serde_json::Value = serde_json::from_str(&text).unwrap();
        let mut fields = record
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        fields.sort_unstable();
        assert_eq!(
            fields,
            [
                "acquired_unix_ms",
                "executable_device",
                "executable_inode",
                "mode",
                "nonce",
                "pid",
                "provenance",
                "purpose",
                "schema",
                "start_ticks",
                "tid",
                "uid"
            ]
        );
    }

    #[test]
    fn somebody_refused_the_lock_reads_what_its_holder_published() {
        let scratch = scratch("refused-record");
        let path = scratch.path.join("lock");
        let held = HeldLock::try_exclusive_for(open(&path), PURPOSE)
            .expect("asked")
            .expect("free");
        let first = Acquisition::published(&path).expect("a record");
        assert!(HeldLock::try_exclusive_for(open(&path), PURPOSE)
            .expect("asked")
            .is_err());
        assert!(HeldLock::is_held_elsewhere_for(open(&path), PROBE_PURPOSE).expect("asked"));
        assert_eq!(
            Acquisition::published(&path),
            Some(first.clone()),
            "neither a refused taker nor a probe touches the holder's record"
        );
        let line = first.describe();
        assert!(
            line.starts_with("purpose=test_half mode=exclusive"),
            "{line}"
        );
        assert!(
            line.contains(&format!("pid={}", std::process::id())),
            "{line}"
        );

        drop(held);
        assert!(!HeldLock::is_held_elsewhere_for(open(&path), PROBE_PURPOSE).expect("asked"));
        assert_eq!(
            Acquisition::published(&path),
            Some(first.clone()),
            "a probe that finds the lock free also leaves the last published record alone"
        );
        let _again = HeldLock::try_exclusive_for(open(&path), PURPOSE)
            .expect("asked")
            .expect("free");
        assert_ne!(
            Acquisition::published(&path).expect("a record").nonce,
            first.nonce,
            "every acquisition is its own"
        );
    }

    #[test]
    fn a_lock_whose_file_says_nothing_readable_publishes_nothing_to_read() {
        let scratch = scratch("unreadable");
        let path = scratch.path.join("lock");
        assert_eq!(Acquisition::published(&path), None, "no file");
        for unreadable in ["", "{", r#"{"schema":2}"#, "a claim listing documents"] {
            seeddesk_atomic_file::write(&path, unreadable).unwrap();
            assert_eq!(Acquisition::published(&path), None, "{unreadable:?}");
        }
        let held = HeldLock::try_exclusive_data_for(open(&path), PURPOSE)
            .expect("asked")
            .expect("free");
        assert_eq!(held.purpose(), Some(PURPOSE));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "a claim listing documents",
            "a typed data lease leaves semantic file bytes alone"
        );
        assert!(HeldLock::is_held_elsewhere_for(open(&path), PROBE_PURPOSE).expect("asked"));
        drop(held);
        assert!(!HeldLock::is_held_elsewhere_for(open(&path), PROBE_PURPOSE).expect("asked"));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "a claim listing documents",
            "probing a free data file also leaves semantic file bytes alone"
        );
    }

    #[test]
    fn a_purpose_is_lowercase_words() {
        for name in ["half", "fixture_syncing_half", "recorder_v11", "a"] {
            assert!(is_purpose_name(name), "{name}");
        }
        for name in [
            "",
            "Half",
            "_half",
            "half_",
            "two__underscores",
            "1st",
            "with space",
            "dash-ed",
            &"x".repeat(65),
        ] {
            assert!(!is_purpose_name(name), "{name:?}");
        }
    }

    #[test]
    fn a_process_start_is_read_after_the_last_bracket_of_its_name() {
        let fields = (4..=21)
            .map(|field| field.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let stat = format!("4242 (a) (tricky name) S {fields} 987654 rest");
        assert_eq!(process_start_ticks(&stat), Some(987_654));
        assert_eq!(process_start_ticks("4242 (no start"), None);
    }
}

//! What keeps a clone after its repository was removed from the list.
//!
//! Removing a repository retires its clone, but only once nothing uses it: a
//! chat's worktree in it, an install being built from it or a landing moving
//! it each put a *hold* on the clone first and release it when done. A hold is
//! a small record in the store's `.holds/<name>/`, one per holder, so it
//! outlives the program that made it: a chat's worktree is there whether or
//! not its Mutator runs. A hold made with [`Binding::ThisProcess`] ends with
//! its process instead, for work that is over when its process is.
//!
//! A clone that holds commits only this computer has is retired only once
//! the person confirmed deleting them ([`local_work`]).
//!
//! Holding and retiring meet at the clone's [`LockPurpose::HoldsChange`]
//! lock, so a hold is either made before the clone is retired, and keeps it,
//! or finds the clone already gone. Retiring also needs the clone's
//! [`LockPurpose::CloneMaintenance`] lock, which nothing that moves the clone
//! lets go of half way.

use crate::{
    local_work,
    locations::Locations,
    lock::{self, HeldLock, LockPurpose, Wait},
    name::RepositoryName,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

pub const HOLD_SCHEMA: u32 = 1;

pub const MAX_HOLDER_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldKind {
    ChatWorktree,
    Installation,
    Landing,
    /// A gate testing the clone's checked-out commit: the merge manager's
    /// validation, a canonical checkout's `make check`, the flake hunt.
    Gate,
}

impl HoldKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ChatWorktree => "chat_worktree",
            Self::Installation => "installation",
            Self::Landing => "landing",
            Self::Gate => "gate",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binding {
    Durable,
    ThisProcess,
    /// Until it is released or the process with this number, as it runs
    /// now, is gone: a short-lived helper holding a clone for the program
    /// that started it.
    Process(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessBinding {
    pub pid: u32,
    /// The kernel's start time of that process, so a later process given the
    /// same number is not mistaken for it.
    pub start_ticks: u64,
}

impl ProcessBinding {
    fn of_this_process() -> io::Result<Self> {
        Self::of_process(std::process::id())
    }

    fn of_process(pid: u32) -> io::Result<Self> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
        Ok(Self {
            pid,
            start_ticks: lock::process_start_ticks(&stat).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "unreadable process start")
            })?,
        })
    }

    pub fn alive(&self) -> bool {
        fs::read_to_string(format!("/proc/{}/stat", self.pid))
            .ok()
            .and_then(|stat| lock::process_start_ticks(&stat))
            == Some(self.start_ticks)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HoldRecord {
    pub schema: u32,
    pub kind: HoldKind,
    pub holder: String,
    pub created_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<ProcessBinding>,
}

/// Unreadable records (record: None) still keep the clone for forward compatibility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hold {
    pub path: PathBuf,
    pub record: Option<HoldRecord>,
}

impl Hold {
    pub fn live(&self) -> bool {
        self.record
            .as_ref()
            .and_then(|record| record.process)
            .is_none_or(|process| process.alive())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldOutcome {
    Held,
    NoClone,
}

pub fn valid_holder(holder: &str) -> bool {
    !holder.is_empty()
        && holder.len() <= MAX_HOLDER_BYTES
        && !holder.starts_with('.')
        && holder
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn record_path(
    locations: &Locations,
    name: &RepositoryName,
    kind: HoldKind,
    holder: &str,
) -> PathBuf {
    locations
        .holds_directory(name)
        .join(format!("{}.{holder}.json", kind.as_str()))
}

fn invalid_holder(holder: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{holder:?} cannot name a holder"),
    )
}

pub fn hold(
    locations: &Locations,
    name: &RepositoryName,
    kind: HoldKind,
    holder: &str,
    binding: Binding,
    now_unix_ms: u64,
) -> io::Result<HoldOutcome> {
    if !valid_holder(holder) {
        return Err(invalid_holder(holder));
    }
    let held = lock::acquire(
        &lock::holds_lock(locations, name),
        LockPurpose::HoldsChange,
        Wait::Yes,
    )?;
    if fs::symlink_metadata(locations.clone_directory(name)).is_err() {
        return Ok(HoldOutcome::NoClone);
    }
    let record = HoldRecord {
        schema: HOLD_SCHEMA,
        kind,
        holder: holder.to_owned(),
        created_unix_ms: now_unix_ms,
        process: match binding {
            Binding::Durable => None,
            Binding::ThisProcess => Some(ProcessBinding::of_this_process()?),
            Binding::Process(pid) => Some(ProcessBinding::of_process(pid)?),
        },
    };
    fs::create_dir_all(locations.holds_directory(name))?;
    let mut bytes = serde_json::to_vec_pretty(&record).expect("a hold record is plain data");
    bytes.push(b'\n');
    seeddesk_atomic_file::write(record_path(locations, name, kind, holder), bytes)?;
    drop(held);
    // Every gate and build that holds a clone for its process leaves that
    // record behind once the process is gone, so whoever makes a hold also
    // forgets a bounded share of those. Failing to forget them only keeps a
    // record longer.
    let _ = prune_dead_process_holds(locations, name, PRUNE_RECORDS_PER_PASS);
    Ok(HoldOutcome::Held)
}

pub fn release(
    locations: &Locations,
    name: &RepositoryName,
    kind: HoldKind,
    holder: &str,
) -> io::Result<bool> {
    if !valid_holder(holder) {
        return Err(invalid_holder(holder));
    }
    let _held = lock::acquire(
        &lock::holds_lock(locations, name),
        LockPurpose::HoldsChange,
        Wait::Yes,
    )?;
    match fs::remove_file(record_path(locations, name, kind, holder)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether a record of `holder`'s hold of `kind` is on the clone of `name`,
/// readable or not. Only that one record's path is looked at, however many
/// other holds the clone has: a record there was written by something that
/// meant to keep the clone, so one this version cannot read counts.
pub fn has_hold(
    locations: &Locations,
    name: &RepositoryName,
    kind: HoldKind,
    holder: &str,
) -> io::Result<bool> {
    if !valid_holder(holder) {
        return Err(invalid_holder(holder));
    }
    match fs::symlink_metadata(record_path(locations, name, kind, holder)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Reads holder's hold of kind from its path alone without scanning other holds; Hold.record is
/// None if unreadable by this version.
pub fn read_hold(
    locations: &Locations,
    name: &RepositoryName,
    kind: HoldKind,
    holder: &str,
) -> io::Result<Option<Hold>> {
    if !has_hold(locations, name, kind, holder)? {
        return Ok(None);
    }
    let path = record_path(locations, name, kind, holder);
    let record = read_record(&path);
    Ok(Some(Hold { path, record }))
}

/// The holder of every hold of `kind` recorded on the clone of `name`, as
/// its record's name says, without reading any record: a clone held by
/// thousands costs one directory listing, not thousands of reads.
pub fn holders_of_kind(
    locations: &Locations,
    name: &RepositoryName,
    kind: HoldKind,
) -> io::Result<Vec<String>> {
    let prefix = format!("{}.", kind.as_str());
    let mut holders = record_leaves(&locations.holds_directory(name))?
        .into_iter()
        .filter_map(|leaf| {
            let holder = leaf.strip_prefix(&prefix)?.strip_suffix(".json")?;
            valid_holder(holder).then(|| holder.to_owned())
        })
        .collect::<Vec<_>>();
    holders.sort();
    Ok(holders)
}

fn record_leaves(directory: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut leaves = Vec::new();
    for entry in entries {
        let leaf = entry?.file_name();
        let Some(leaf) = leaf.to_str() else {
            continue;
        };
        // A record being published is a hidden sibling until it is renamed,
        // and the pruning cursor is hidden too.
        if leaf.starts_with('.') || !leaf.ends_with(".json") {
            continue;
        }
        leaves.push(leaf.to_owned());
    }
    Ok(leaves)
}

pub const PRUNE_RECORDS_PER_PASS: usize = 256;

/// Where a pruning pass that stopped short of the end of a clone's holds
/// says how far it got: the last record it read. Hidden, so it is no record.
const PRUNE_CURSOR: &str = ".prune-cursor";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pruned {
    pub read: usize,
    pub removed: usize,
    /// Whether it reached the last record. The next pass starts from the
    /// first again when it did, and after the last one this pass read when
    /// it did not.
    pub reached_end: bool,
}

/// Prunes up to budget dead-process holds from the cursor, re-reading each under HoldsChange before
/// deleting in case it was refreshed.
pub fn prune_dead_process_holds(
    locations: &Locations,
    name: &RepositoryName,
    budget: usize,
) -> io::Result<Pruned> {
    let directory = locations.holds_directory(name);
    let mut leaves = record_leaves(&directory)?;
    let cursor_path = directory.join(PRUNE_CURSOR);
    if budget == 0 || leaves.is_empty() {
        return Ok(Pruned {
            reached_end: leaves.is_empty(),
            ..Pruned::default()
        });
    }
    leaves.sort_unstable();
    let start = if leaves.len() > budget {
        fs::read_to_string(&cursor_path)
            .ok()
            .map(|cursor| {
                let cursor = cursor.trim();
                leaves.partition_point(|leaf| leaf.as_str() <= cursor)
            })
            .filter(|&start| start < leaves.len())
            .unwrap_or(0)
    } else {
        0
    };
    let end = start.saturating_add(budget).min(leaves.len());
    let window = &leaves[start..end];
    let dead_process = |path: &Path| {
        read_record(path)
            .and_then(|record| record.process)
            .is_some_and(|process| !process.alive())
    };
    let dead = window
        .iter()
        .map(|leaf| directory.join(leaf))
        .filter(|path| dead_process(path))
        .collect::<Vec<_>>();
    let mut removed = 0;
    if !dead.is_empty() {
        let Some(_held) = lock::acquire(
            &lock::holds_lock(locations, name),
            LockPurpose::HoldsChange,
            Wait::No,
        )?
        else {
            return Ok(Pruned {
                read: window.len(),
                removed: 0,
                reached_end: false,
            });
        };
        for path in dead {
            if !dead_process(&path) {
                continue;
            }
            match fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    let reached_end = end >= leaves.len();
    // The cursor only saves rereading what was read; losing it, or two
    // passes racing over it, costs a pass some repeated reads.
    if reached_end {
        match fs::remove_file(&cursor_path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    } else if let Some(last) = window.last() {
        seeddesk_atomic_file::write(&cursor_path, last)?;
    }
    Ok(Pruned {
        read: window.len(),
        removed,
        reached_end,
    })
}

pub fn holds(locations: &Locations, name: &RepositoryName) -> io::Result<Vec<Hold>> {
    let directory = locations.holds_directory(name);
    let mut holds = record_leaves(&directory)?
        .into_iter()
        .map(|leaf| {
            let path = directory.join(leaf);
            let record = read_record(&path);
            Hold { path, record }
        })
        .collect::<Vec<_>>();
    holds.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(holds)
}

fn read_record(path: &Path) -> Option<HoldRecord> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(16 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;
    serde_json::from_slice::<HoldRecord>(&bytes)
        .ok()
        .filter(|record| record.schema == HOLD_SCHEMA)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Retirement {
    /// The clone was moved to the returned path in the staging directory,
    /// which the caller deletes.
    Retired(PathBuf),
    Held(usize),
    /// It holds commits only this computer has that the person has not
    /// confirmed deleting: that many commits in all, which its removal record
    /// now names ([`local_work`]). It is kept until they confirm.
    Unconfirmed(u64),
    Absent,
}

/// Requires caller to hold LockPurpose::CloneMaintenance for an unlisted repo; moves clone to
/// staging unless live holds exist or branches reach commits past confirmed tips
/// (Retirement::Unconfirmed). Unreadable Git clones error and are kept; retiring or finding Absent
/// clears the removal record.
pub fn retire_unless_held(
    locations: &Locations,
    name: &RepositoryName,
    maintenance: &HeldLock,
) -> io::Result<Retirement> {
    if maintenance.purpose() != LockPurpose::CloneMaintenance {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "retiring a clone needs its maintenance lock",
        ));
    }
    let _held = lock::acquire(
        &lock::holds_lock(locations, name),
        LockPurpose::HoldsChange,
        Wait::Yes,
    )?;
    let mut live = 0;
    for hold in holds(locations, name)? {
        if hold.live() {
            live += 1;
        } else {
            match fs::remove_file(&hold.path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
    }
    let clone = locations.clone_directory(name);
    if live > 0 {
        return Ok(Retirement::Held(live));
    }
    let _ = fs::remove_file(locations.holds_directory(name).join(PRUNE_CURSOR));
    let _ = fs::remove_dir(locations.holds_directory(name));
    if fs::symlink_metadata(&clone).is_err() {
        // A record left behind confirms nothing more; one that cannot be
        // removed is forgotten by the next retirement or Add of the name.
        let _ = local_work::forget_locked(locations, name);
        return Ok(Retirement::Absent);
    }
    let confirmed = local_work::read(locations, name)
        .map(|record| record.confirmed)
        .unwrap_or_default();
    let unconfirmed = local_work::measure(locations, &clone, &confirmed)?;
    if unconfirmed.commits > 0 {
        // The person is told every commit the deletion would take, not only
        // those their last confirmation missed.
        let found = local_work::measure(locations, &clone, &[])?;
        let commits = found.commits;
        local_work::refuse_locked(locations, name, found)?;
        return Ok(Retirement::Unconfirmed(commits));
    }
    let retired = staging_path(locations, "retired", name)?;
    fs::create_dir_all(locations.staging())?;
    fs::rename(&clone, &retired)?;
    let _ = local_work::forget_locked(locations, name);
    Ok(Retirement::Retired(retired))
}

#[derive(Debug)]
pub struct RetiredRemoved {
    /// What became of the clone. A [`Retirement::Retired`] clone waits in
    /// staging for its caller, or the next sweep of staging, to delete it.
    pub retirement: Retirement,
    /// Whether the clone's status entry was removed, for a clone retired or
    /// absent; `Ok` for a held one, whose entry stays.
    pub status: Result<(), crate::status::StatusError>,
    /// Whether its saved sign-in was forgotten, likewise.
    pub signin: Result<(), crate::credentials::KeepError>,
}

/// Caller must hold maintenance and NOT hold the configuration lock (forgetting the sign-in
/// acquires it).
pub fn retire_removed(
    locations: &Locations,
    name: &RepositoryName,
    maintenance: &HeldLock,
) -> io::Result<RetiredRemoved> {
    let retirement = retire_unless_held(locations, name, maintenance)?;
    if let Retirement::Held(_) | Retirement::Unconfirmed(_) = retirement {
        return Ok(RetiredRemoved {
            retirement,
            status: Ok(()),
            signin: Ok(()),
        });
    }
    let status = crate::status::update(locations, |recorded| {
        recorded.repositories.remove(name);
    });
    let signin = crate::credentials::forget_unlisted(locations, name);
    Ok(RetiredRemoved {
        retirement,
        status,
        signin,
    })
}

/// Tries the maintenance lock without blocking so Settings' Remove yields to an active fetch or
/// Mutator retirement; None means the clone stays for the Mutator.
pub fn retire_removed_unless_busy(
    locations: &Locations,
    name: &RepositoryName,
) -> io::Result<Option<RetiredRemoved>> {
    let Some(maintenance) = lock::acquire(
        &lock::clone_lock(locations, name),
        LockPurpose::CloneMaintenance,
        Wait::No,
    )?
    else {
        return Ok(None);
    };
    retire_removed(locations, name, &maintenance).map(Some)
}

/// A fresh path in the staging directory for `purpose` of the clone of
/// `name`: `<purpose>-<name>-<16 hex digits>`. [`staged_name`] reads the name
/// back.
pub fn staging_path(
    locations: &Locations,
    purpose: &str,
    name: &RepositoryName,
) -> io::Result<PathBuf> {
    let mut entropy = [0u8; 8];
    fs::File::open("/dev/urandom")?.read_exact(&mut entropy)?;
    let nonce: String = entropy.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(locations
        .staging()
        .join(format!("{purpose}-{name}-{nonce}")))
}

pub fn staged_name(leaf: &str) -> Option<(&str, RepositoryName)> {
    let (purpose, rest) = leaf.split_once('-')?;
    let (name, nonce) = rest.rsplit_once('-')?;
    if nonce.len() != 16 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some((purpose, RepositoryName::parse(name).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Locations, RepositoryName) {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        let name = RepositoryName::parse("apps").unwrap();
        (home, locations, name)
    }

    fn init_clone(clone: &Path) {
        fs::create_dir_all(clone).unwrap();
        local_work::tests::run(clone, &["init", "--quiet"]);
    }

    fn maintenance(locations: &Locations, name: &RepositoryName) -> HeldLock {
        lock::acquire(
            &lock::clone_lock(locations, name),
            LockPurpose::CloneMaintenance,
            Wait::No,
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn there_is_nothing_to_hold_before_the_clone_is_made() {
        let (_home, locations, name) = setup();
        assert_eq!(
            hold(
                &locations,
                &name,
                HoldKind::ChatWorktree,
                "chat-1",
                Binding::Durable,
                1
            )
            .unwrap(),
            HoldOutcome::NoClone
        );
        assert!(holds(&locations, &name).unwrap().is_empty());
    }

    #[test]
    fn a_held_clone_is_kept_and_retired_once_its_last_hold_is_released() {
        let (_home, locations, name) = setup();
        let clone = locations.clone_directory(&name);
        init_clone(&clone);
        for holder in ["chat-1", "chat-2"] {
            assert_eq!(
                hold(
                    &locations,
                    &name,
                    HoldKind::ChatWorktree,
                    holder,
                    Binding::Durable,
                    5
                )
                .unwrap(),
                HoldOutcome::Held
            );
        }
        let lock = maintenance(&locations, &name);
        assert_eq!(
            retire_unless_held(&locations, &name, &lock).unwrap(),
            Retirement::Held(2)
        );
        assert!(clone.exists());
        assert!(release(&locations, &name, HoldKind::ChatWorktree, "chat-1").unwrap());
        assert!(!release(&locations, &name, HoldKind::ChatWorktree, "chat-1").unwrap());
        assert_eq!(
            retire_unless_held(&locations, &name, &lock).unwrap(),
            Retirement::Held(1)
        );
        release(&locations, &name, HoldKind::ChatWorktree, "chat-2").unwrap();
        let Retirement::Retired(retired) = retire_unless_held(&locations, &name, &lock).unwrap()
        else {
            panic!("an unheld clone is retired");
        };
        assert!(!clone.exists());
        assert!(retired.join(".git").exists());
        let leaf = retired.file_name().unwrap().to_str().unwrap();
        assert_eq!(staged_name(leaf), Some(("retired", name.clone())));
        assert_eq!(
            hold(
                &locations,
                &name,
                HoldKind::Landing,
                "landing-1",
                Binding::Durable,
                6
            )
            .unwrap(),
            HoldOutcome::NoClone,
            "a retired clone cannot be held again"
        );
        assert_eq!(
            retire_unless_held(&locations, &name, &lock).unwrap(),
            Retirement::Absent
        );
    }

    #[test]
    fn a_hold_of_a_process_that_is_gone_keeps_nothing_and_an_unreadable_one_keeps_the_clone() {
        let (_home, locations, name) = setup();
        fs::create_dir_all(locations.clone_directory(&name)).unwrap();
        hold(
            &locations,
            &name,
            HoldKind::Installation,
            "build",
            Binding::ThisProcess,
            1,
        )
        .unwrap();
        let held = holds(&locations, &name).unwrap();
        assert_eq!(held.len(), 1);
        assert!(held[0].live(), "this process runs");
        let mut record = held[0].record.clone().unwrap();
        record.process = Some(ProcessBinding {
            start_ticks: record.process.unwrap().start_ticks + 1,
            ..record.process.unwrap()
        });
        seeddesk_atomic_file::write(&held[0].path, serde_json::to_vec(&record).unwrap()).unwrap();
        let lock = maintenance(&locations, &name);
        seeddesk_atomic_file::write(
            locations.holds_directory(&name).join("future_kind.x.json"),
            "{\"schema\": 9}",
        )
        .unwrap();
        assert_eq!(
            retire_unless_held(&locations, &name, &lock).unwrap(),
            Retirement::Held(1),
            "a record from a newer SeedDesk still holds the clone"
        );
        assert_eq!(
            holds(&locations, &name).unwrap().len(),
            1,
            "the hold of a process that is gone was forgotten"
        );
    }

    #[test]
    fn retiring_needs_the_maintenance_lock_and_holders_are_one_path_component() {
        let (_home, locations, name) = setup();
        let other = lock::acquire(
            &lock::status_lock(&locations),
            LockPurpose::StatusWrite,
            Wait::No,
        )
        .unwrap()
        .unwrap();
        assert!(retire_unless_held(&locations, &name, &other).is_err());
        for holder in ["", ".x", "a/b", &"a".repeat(MAX_HOLDER_BYTES + 1)] {
            assert!(!valid_holder(holder), "{holder:?}");
            assert!(hold(
                &locations,
                &name,
                HoldKind::Landing,
                holder,
                Binding::Durable,
                1
            )
            .is_err());
        }
        assert!(valid_holder("00000000000000000000000000000005"));
    }

    fn record(
        locations: &Locations,
        name: &RepositoryName,
        kind: HoldKind,
        holder: &str,
        process: Option<ProcessBinding>,
    ) -> PathBuf {
        let path = record_path(locations, name, kind, holder);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let record = HoldRecord {
            schema: HOLD_SCHEMA,
            kind,
            holder: holder.to_owned(),
            created_unix_ms: 1,
            process,
        };
        seeddesk_atomic_file::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        path
    }

    fn gone() -> Option<ProcessBinding> {
        let this = ProcessBinding::of_this_process().unwrap();
        Some(ProcessBinding {
            start_ticks: this.start_ticks + 1,
            ..this
        })
    }

    fn running() -> Option<ProcessBinding> {
        Some(ProcessBinding::of_this_process().unwrap())
    }

    #[test]
    fn one_holders_hold_is_found_by_its_own_path_whatever_else_is_recorded() {
        let (_home, locations, name) = setup();
        for index in 0..2_000 {
            record(
                &locations,
                &name,
                HoldKind::Gate,
                &format!("canonical-check-{index}"),
                gone(),
            );
        }
        // A record nobody can read sits among them, and would fail any
        // look that read it.
        seeddesk_atomic_file::write(
            record_path(&locations, &name, HoldKind::Gate, "broken"),
            "not json",
        )
        .unwrap();
        assert!(!has_hold(&locations, &name, HoldKind::ChatWorktree, "chat-1").unwrap());
        assert_eq!(
            read_hold(&locations, &name, HoldKind::ChatWorktree, "chat-1").unwrap(),
            None
        );
        record(&locations, &name, HoldKind::ChatWorktree, "chat-1", None);
        assert!(has_hold(&locations, &name, HoldKind::ChatWorktree, "chat-1").unwrap());
        assert!(!has_hold(&locations, &name, HoldKind::Gate, "chat-1").unwrap());
        let found = read_hold(&locations, &name, HoldKind::ChatWorktree, "chat-1")
            .unwrap()
            .unwrap();
        assert_eq!(found.record.unwrap().holder, "chat-1");
        let broken = read_hold(&locations, &name, HoldKind::Gate, "broken")
            .unwrap()
            .unwrap();
        assert_eq!(broken.record, None, "a record that cannot be read is there");
        assert!(has_hold(&locations, &name, HoldKind::Gate, "broken").unwrap());
        assert!(has_hold(&locations, &name, HoldKind::Gate, "a/b").is_err());
        let gate = holders_of_kind(&locations, &name, HoldKind::Gate).unwrap();
        assert_eq!(gate.len(), 2_001);
        assert!(gate.contains(&"broken".to_owned()));
        assert_eq!(
            holders_of_kind(&locations, &name, HoldKind::ChatWorktree).unwrap(),
            ["chat-1"]
        );
    }

    #[test]
    fn pruning_forgets_holds_of_processes_that_are_gone_a_bounded_pass_at_a_time() {
        let (_home, locations, name) = setup();
        let budget = 16;
        let mut dead = Vec::new();
        for index in 0..100 {
            dead.push(record(
                &locations,
                &name,
                HoldKind::Gate,
                &format!("canonical-check-{index:03}"),
                gone(),
            ));
        }
        // Kept: a durable chat worktree hold sorting before every dead one,
        // enough of them to fill several passes, a live process's hold and a
        // record this version cannot read.
        let mut kept = Vec::new();
        for index in 0..40 {
            kept.push(record(
                &locations,
                &name,
                HoldKind::ChatWorktree,
                &format!("chat-{index:02}"),
                None,
            ));
        }
        kept.push(record(
            &locations,
            &name,
            HoldKind::Gate,
            "canonical-check-live",
            running(),
        ));
        let unreadable = record_path(&locations, &name, HoldKind::Gate, "future");
        seeddesk_atomic_file::write(&unreadable, "{\"schema\": 9}").unwrap();
        kept.push(unreadable);
        let total = dead.len() + kept.len();

        let mut passes = 0;
        let mut removed = 0;
        loop {
            let before = holds(&locations, &name).unwrap().len();
            let pruned = prune_dead_process_holds(&locations, &name, budget).unwrap();
            passes += 1;
            assert!(pruned.read <= budget, "{pruned:?}");
            assert!(pruned.removed <= budget, "{pruned:?}");
            assert_eq!(
                holds(&locations, &name).unwrap().len(),
                before - pruned.removed
            );
            removed += pruned.removed;
            if pruned.reached_end {
                break;
            }
            assert!(passes <= total.div_ceil(budget), "a round ends");
        }
        assert_eq!(removed, dead.len());
        assert!(dead.iter().all(|path| !path.exists()));
        assert!(kept.iter().all(|path| path.exists()));
        assert!(
            !locations.holds_directory(&name).join(PRUNE_CURSOR).exists(),
            "a round that reached the end starts the next one from the first record"
        );
        let again = prune_dead_process_holds(&locations, &name, budget).unwrap();
        assert_eq!(again.removed, 0);
        assert_eq!(again.read, budget);
    }

    #[test]
    fn making_a_hold_forgets_a_bounded_share_of_dead_ones_and_keeps_the_rest() {
        let (_home, locations, name) = setup();
        fs::create_dir_all(locations.clone_directory(&name)).unwrap();
        let backlog = PRUNE_RECORDS_PER_PASS * 2 + 10;
        for index in 0..backlog {
            record(
                &locations,
                &name,
                HoldKind::Gate,
                &format!("canonical-check-{index:04}"),
                gone(),
            );
        }
        let chat = record(&locations, &name, HoldKind::ChatWorktree, "chat-1", None);
        hold(
            &locations,
            &name,
            HoldKind::Gate,
            "canonical-check-live",
            Binding::ThisProcess,
            2,
        )
        .unwrap();
        let left = holds(&locations, &name).unwrap().len();
        assert_eq!(
            left,
            backlog + 2 - (PRUNE_RECORDS_PER_PASS - 1),
            "one pass read one budget's worth, the chat's hold first, and removed the dead"
        );
        assert!(chat.exists());
        assert!(has_hold(&locations, &name, HoldKind::Gate, "canonical-check-live").unwrap());
        assert!(release(&locations, &name, HoldKind::Gate, "canonical-check-live").unwrap());
    }

    #[test]
    fn a_staging_leaf_names_its_purpose_and_repository() {
        assert_eq!(
            staged_name("clone-our-apps-0123456789abcdef"),
            Some(("clone", RepositoryName::parse("our-apps").unwrap()))
        );
        assert_eq!(staged_name("clone-our-apps-0123"), None);
        assert_eq!(staged_name("clone-Bad-0123456789abcdef"), None);
        assert_eq!(staged_name("nonsense"), None);
    }

    fn removed_with_clone(locations: &Locations, name: &RepositoryName) {
        let url = format!("https://me:tok@example.invalid/team/{name}.git");
        crate::configuration::add(locations, &url, None).unwrap();
        assert!(crate::configuration::remove(locations, name).unwrap());
        init_clone(&locations.clone_directory(name));
        crate::status::update(locations, |recorded| {
            recorded.repositories.insert(
                name.clone(),
                crate::status::RepositoryStatus::new(&url, crate::status::CloneState::Ready, 1),
            );
        })
        .unwrap();
    }

    fn kept(locations: &Locations, name: &RepositoryName) -> (bool, bool, bool) {
        (
            locations.clone_directory(name).exists(),
            crate::status::read(locations)
                .unwrap()
                .repositories
                .contains_key(name),
            crate::credentials::read(locations)
                .unwrap()
                .repositories
                .contains_key(name),
        )
    }

    #[test]
    fn a_removed_repositorys_unheld_clone_is_retired_with_its_status_and_sign_in() {
        let (_home, locations, name) = setup();
        removed_with_clone(&locations, &name);
        assert_eq!(kept(&locations, &name), (true, true, true));
        let lock = maintenance(&locations, &name);
        let retired = retire_removed(&locations, &name, &lock).unwrap();
        let Retirement::Retired(staged) = &retired.retirement else {
            panic!("an unheld clone is retired: {retired:?}");
        };
        assert!(staged.join(".git").exists(), "it waits in staging");
        assert!(retired.status.is_ok() && retired.signin.is_ok());
        assert_eq!(kept(&locations, &name), (false, false, false));

        removed_with_clone(&locations, &name);
        fs::remove_dir_all(locations.clone_directory(&name)).unwrap();
        let absent = retire_removed(&locations, &name, &lock).unwrap();
        assert_eq!(absent.retirement, Retirement::Absent);
        assert_eq!(kept(&locations, &name), (false, false, false));
    }

    #[test]
    fn a_held_or_busy_clone_keeps_its_status_and_sign_in() {
        let (_home, locations, name) = setup();
        removed_with_clone(&locations, &name);
        hold(
            &locations,
            &name,
            HoldKind::ChatWorktree,
            "chat-1",
            Binding::Durable,
            1,
        )
        .unwrap();
        let held = retire_removed_unless_busy(&locations, &name)
            .unwrap()
            .unwrap();
        assert_eq!(held.retirement, Retirement::Held(1));
        assert_eq!(kept(&locations, &name), (true, true, true));
        release(&locations, &name, HoldKind::ChatWorktree, "chat-1").unwrap();
        let lock = maintenance(&locations, &name);
        assert!(retire_removed_unless_busy(&locations, &name)
            .unwrap()
            .is_none());
        assert_eq!(kept(&locations, &name), (true, true, true));
        drop(lock);
        assert!(matches!(
            retire_removed_unless_busy(&locations, &name)
                .unwrap()
                .unwrap()
                .retirement,
            Retirement::Retired(_)
        ));
        assert_eq!(kept(&locations, &name), (false, false, false));
    }

    #[test]
    fn a_clone_with_work_only_it_holds_is_retired_only_once_that_work_is_confirmed() {
        use local_work::tests::run;
        let (home, locations, name) = setup();
        removed_with_clone(&locations, &name);
        let clone = locations.clone_directory(&name);
        let remote = home.path().join("remote.git");
        fs::create_dir_all(&remote).unwrap();
        run(&remote, &["init", "--quiet", "--bare"]);
        run(
            &clone,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        run(
            &clone,
            &["commit", "--quiet", "--allow-empty", "-m", "pushed"],
        );
        run(
            &clone,
            &["push", "--quiet", "origin", "HEAD:refs/heads/main"],
        );
        run(&clone, &["fetch", "--quiet", "origin"]);
        run(
            &clone,
            &["commit", "--quiet", "--allow-empty", "-m", "landed"],
        );
        run(
            &clone,
            &["commit", "--quiet", "--allow-empty", "-m", "landed too"],
        );
        let lock = maintenance(&locations, &name);

        let kept_back = retire_removed(&locations, &name, &lock).unwrap();
        assert_eq!(kept_back.retirement, Retirement::Unconfirmed(2));
        assert_eq!(kept(&locations, &name), (true, true, true));
        let refused = local_work::read(&locations, &name)
            .unwrap()
            .refused
            .unwrap();
        assert_eq!(refused.commits, 2);

        local_work::confirm(&locations, &name, &refused.tips).unwrap();
        run(
            &clone,
            &["commit", "--quiet", "--allow-empty", "-m", "landed later"],
        );
        assert_eq!(
            retire_unless_held(&locations, &name, &lock).unwrap(),
            Retirement::Unconfirmed(3),
            "every commit the deletion takes is counted"
        );
        assert!(clone.exists());
        let refused = local_work::read(&locations, &name)
            .unwrap()
            .refused
            .unwrap();
        local_work::confirm(&locations, &name, &refused.tips).unwrap();
        let retired = retire_removed(&locations, &name, &lock).unwrap();
        assert!(matches!(retired.retirement, Retirement::Retired(_)));
        assert_eq!(kept(&locations, &name), (false, false, false));
        assert_eq!(local_work::read(&locations, &name), None, "forgotten");
    }

    /// A clone Git cannot read is kept: SeedDesk cannot tell what only it
    /// holds.
    #[test]
    fn a_clone_git_cannot_read_is_kept() {
        let (_home, locations, name) = setup();
        let clone = locations.clone_directory(&name);
        fs::create_dir_all(clone.join(".git")).unwrap();
        let lock = maintenance(&locations, &name);
        assert!(retire_unless_held(&locations, &name, &lock).is_err());
        assert!(clone.exists());
    }
}

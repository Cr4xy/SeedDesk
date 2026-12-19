//! Durable VM run records and orphan recovery.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

pub const RUN_RECORD_SCHEMA: u32 = 2;
pub(super) const MAX_RUN_RECORD_BYTES: u64 = 16 * 1024;
pub(super) const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a killed QEMU is waited for. Past this the slot is deliberately
/// still held: a slot is free when the process is gone, not when we gave up.
pub(super) const REAP_TIMEOUT: Duration = Duration::from_secs(60);

/// Content-free crash-recovery trace for a running guest (chat identity, lease epoch/nonce, PID,
/// and start ticks to detect PID reuse) so crashes do not leak slots.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VmRunRecord {
    pub schema: u32,
    pub chat: String,
    pub epoch: u64,
    pub incarnation: u64,
    pub nonce: String,
    /// Holds sandbox leader PID (not QEMU directly); field name kept for backward-compat reaping.
    pub qemu_pid: u32,
    pub qemu_start_ticks: u64,
    pub slot: usize,
    pub work: PathBuf,
    pub started_unix_ms: u64,
    pub revision_oid: String,
    pub profile: String,
}

pub struct VmRunPaths {
    pub directory: PathBuf,
    pub record: PathBuf,
}

pub const VM_STATE_DIRECTORY_NAME: &str =
    seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Vm.directory();

pub fn vm_state_directory(shared_state_directory: &Path) -> Result<PathBuf> {
    seeddesk_workflow::worktree_storage::artifacts::ensure_directory(
        &shared_state_directory.join(VM_STATE_DIRECTORY_NAME),
    )
}

#[must_use]
pub fn vm_run_paths(state_directory: &Path, identity: &str) -> VmRunPaths {
    VmRunPaths {
        directory: state_directory.join(identity),
        record: state_directory.join(format!("{identity}.run.json")),
    }
}

pub fn read_vm_run_record(path: &Path) -> Result<Option<VmRunRecord>> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open a Mutator VM run record"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.len() <= MAX_RUN_RECORD_BYTES,
        "Mutator VM run record is not a bounded regular file"
    );
    let mut contents = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_RUN_RECORD_BYTES + 1)
        .read_to_end(&mut contents)
        .context("read a Mutator VM run record")?;
    ensure!(
        contents.len() as u64 <= MAX_RUN_RECORD_BYTES,
        "Mutator VM run record grew beyond its size limit"
    );
    let record: VmRunRecord =
        serde_json::from_slice(&contents).context("decode a Mutator VM run record")?;
    ensure!(
        record.schema == RUN_RECORD_SCHEMA,
        "Mutator VM run record schema {} is unsupported",
        record.schema
    );
    Ok(Some(record))
}

pub(super) fn write_vm_run_record(path: &Path, record: &VmRunRecord) -> Result<()> {
    let encoded = serde_json::to_vec(record).context("encode a Mutator VM run record")?;
    ensure!(
        encoded.len() as u64 <= MAX_RUN_RECORD_BYTES,
        "Mutator VM run record exceeds its size limit"
    );
    let temporary = path.with_extension("json.new");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temporary)
        .with_context(|| format!("create {}", temporary.display()))?;
    let written = file
        .write_all(&encoded)
        .and_then(|()| file.sync_all())
        .context("write a Mutator VM run record");
    drop(file);
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temporary, path).context("publish a Mutator VM run record") {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Some(parent) = path.parent() {
        if let Ok(directory) = File::open(parent) {
            let _ = directory.sync_all();
        }
    }
    Ok(())
}

pub(super) fn parse_process_start_ticks(stat: &str) -> Option<u64> {
    // The executable name is parenthesized and may itself contain spaces, so
    // fields are counted from after the last closing parenthesis.
    let tail = &stat[stat.rfind(')')? + 1..];
    tail.split_whitespace().nth(19)?.parse().ok()
}

/// The process start ticks `/proc/<pid>/stat` reports, which is what tells one
/// process from a later one that happens to have the same number.
pub fn process_start_ticks(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_process_start_ticks(&stat)
}

const VM_ORPHAN_EXIT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_orphan_exit");

pub(super) fn process_identity_ended(pid: u32, start_ticks: u64, timeout: Duration) -> bool {
    let deadline = VM_ORPHAN_EXIT.deadline(crate::host_pressure::dilated(timeout));
    // pidfd wakes on exit, but process_start_ticks recheck ensures it is reaped (not a zombie).
    let ended = seeddesk_wait::Process::pin(pid).ok().flatten();
    loop {
        if process_start_ticks(pid) != Some(start_ticks) {
            return true;
        }
        if VM_ORPHAN_EXIT.expired(deadline) {
            return false;
        }
        match &ended {
            Some(process) if !process.ended().unwrap_or(true) => {
                let _ = process.wait(&VM_ORPHAN_EXIT.until(deadline));
            }
            _ => {
                #[allow(clippy::disallowed_methods)]
                // sleep: exempt a process that ended leaves the table when its parent reaps it, which
                // announces nothing to anyone else
                let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
                    VM_ORPHAN_EXIT
                        .remaining(deadline)
                        .min(Duration::from_millis(100)),
                ));
            }
        }
    }
}

/// Reaps an orphaned guest and deletes its record. The record is advisory: start ticks must match
/// before signalling so a reused PID belonging to another process is never killed.
pub fn reap_orphan_vm(record: &VmRunRecord, record_path: &Path) -> Result<bool> {
    let runtime = super::planning::private_runtime_folder().ok();
    reap_orphan_vm_in(record, record_path, runtime.as_deref())
}

/// Signals orphan without removing record/scratch/control dir (used when storage base is refused).
pub fn end_orphan_vm(record: &VmRunRecord, record_path: &Path) -> Result<bool> {
    validate_vm_run_record_location(record, record_path)?;
    let mut ended = false;
    if record.qemu_pid > 1 && process_start_ticks(record.qemu_pid) == Some(record.qemu_start_ticks)
    {
        let pid = record.qemu_pid as libc::pid_t;
        unsafe { libc::kill(pid, libc::SIGTERM) };
        if !process_identity_ended(record.qemu_pid, record.qemu_start_ticks, SHUTDOWN_TIMEOUT) {
            unsafe { libc::kill(pid, libc::SIGKILL) };
            ensure!(
                process_identity_ended(
                    record.qemu_pid,
                    record.qemu_start_ticks,
                    REAP_TIMEOUT,
                ),
                "orphaned guest process did not exit after it was killed; retaining its recovery record"
            );
        }
        ended = true;
    }
    Ok(ended)
}

/// [`reap_orphan_vm`], removing the lab's control folder from `runtime`, the
/// account's private runtime folder, once the process has ended. A process
/// without one has no such folder to remove.
fn reap_orphan_vm_in(
    record: &VmRunRecord,
    record_path: &Path,
    runtime: Option<&Path>,
) -> Result<bool> {
    let reaped = end_orphan_vm(record, record_path)?;
    if let Some(runtime) = runtime {
        let _ = super::planning::remove_lab_qmp_socket(&super::planning::recorded_lab_qmp_socket(
            runtime,
            &record.chat,
        ));
    }
    remove_vm_scratch(&record.work)?;
    match fs::remove_file(record_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("remove a Mutator VM run record"),
    }
    File::open(
        record_path
            .parent()
            .context("VM run record has no parent")?,
    )?
    .sync_all()?;
    Ok(reaped)
}

/// Remove only a validated owned scratch tree. Failure retains the caller's
/// run record; a later owner or archive pass can retry the same operation.
pub(super) fn remove_vm_scratch(path: &Path) -> Result<()> {
    if !seeddesk_workflow::worktree_storage::artifacts::validate_owned_path(path)? {
        return Ok(());
    }
    ensure!(
        fs::symlink_metadata(path)?.is_dir(),
        "VM scratch is not an owned real directory"
    );
    fs::remove_dir_all(path)
        .context("remove VM scratch; its recovery record is retained for retry")?;
    File::open(path.parent().context("VM scratch has no parent")?)?.sync_all()?;
    Ok(())
}

/// Starting another guest preserves the previous failed guest's diagnostics.
/// All such directories remain part of the chat inventory until archival.
pub(super) fn retain_previous_vm_scratch(paths: &VmRunPaths) -> Result<()> {
    ensure!(
        !paths.record.try_exists()?,
        "the previous VM still needs recovery"
    );
    if !seeddesk_workflow::worktree_storage::artifacts::validate_owned_path(&paths.directory)? {
        return Ok(());
    }
    ensure!(paths.directory.is_dir(), "VM scratch is not a directory");
    let leaf = paths
        .directory
        .file_name()
        .context("VM scratch has no name")?
        .to_string_lossy();
    let parent = paths
        .directory
        .parent()
        .context("VM scratch has no parent")?;
    let failures = seeddesk_workflow::worktree_storage::artifacts::ensure_directory(
        &parent.join(format!("{leaf}.failures")),
    )?;
    fs::rename(
        &paths.directory,
        failures.join(uuid::Uuid::new_v4().to_string()),
    )?;
    File::open(&failures)?.sync_all()?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

/// Validates the recursive cleanup target in a run record so corrupted JSON cannot authorize
/// deleting an arbitrary directory; record filename and scratch directory must derive from the same
/// chat identity.
pub(super) fn validate_vm_run_record_location(
    record: &VmRunRecord,
    record_path: &Path,
) -> Result<()> {
    let parent = record_path
        .parent()
        .context("Mutator VM run record has no state directory")?;
    ensure!(
        seeddesk_workflow::worktree_storage::artifacts::validate_owned_path(parent)?
            && parent.is_dir(),
        "VM recovery parent is not an owned real directory"
    );
    ensure!(
        record.chat.len() == 32
            && record
                .chat
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "Mutator VM run record has an invalid chat identity"
    );
    ensure!(
        record_path.file_name() == Some(std::ffi::OsStr::new(&format!("{}.run.json", record.chat))),
        "Mutator VM run record filename does not match its chat"
    );
    ensure!(
        record.work == parent.join(&record.chat),
        "Mutator VM run record names scratch outside its chat directory"
    );
    Ok(())
}

pub fn recorded_vm_runs(state_directory: &Path) -> Result<Vec<(String, VmRunRecord, PathBuf)>> {
    let mut runs = Vec::new();
    let entries = match fs::read_dir(state_directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(runs),
        Err(error) => return Err(error).context("list the Mutator VM state directory"),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(identity) = name
            .to_str()
            .and_then(|name| name.strip_suffix(".run.json"))
        else {
            continue;
        };
        let path = entry.path();
        match read_vm_run_record(&path) {
            Ok(Some(record))
                if record.chat == identity
                    && validate_vm_run_record_location(&record, &path).is_ok() =>
            {
                runs.push((identity.to_owned(), record, path));
            }
            // Invalid evidence grants no signal or deletion authority. Keep
            // it for diagnosis and for the independently fenced archive reaper.
            _ => {}
        }
    }
    Ok(runs)
}

/// Failed guests from older workers may have no run record. They still have
/// a chat owner and remain discoverable until fenced archive retirement.
pub fn recordless_vm_directories(state_directory: &Path) -> Result<Vec<String>> {
    let mut identities = Vec::new();
    if !seeddesk_workflow::worktree_storage::artifacts::validate_owned_path(state_directory)? {
        return Ok(identities);
    }
    for (count, entry) in fs::read_dir(state_directory)?.enumerate() {
        ensure!(count < 16384, "VM recovery directory exceeds its bound");
        let entry = entry?;
        let name = entry.file_name();
        let Some(identity) = name.to_str().filter(|s| crate::is_chat_identity(s)) else {
            continue;
        };
        if entry.file_type()?.is_dir()
            && !state_directory
                .join(format!("{identity}.run.json"))
                .try_exists()?
        {
            identities.push(identity.to_owned());
        }
    }
    Ok(identities)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::{fs, process::Command, time::Duration};

    #[test]
    fn an_orphan_record_names_a_process_by_more_than_its_number() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().to_path_buf();
        let identity = "0123456789abcdef0123456789abcdef";
        let record_path = state.join(format!("{identity}.run.json"));
        let work = state.join(identity);
        fs::create_dir(&work).unwrap();
        let record = VmRunRecord {
            schema: RUN_RECORD_SCHEMA,
            chat: identity.to_owned(),
            epoch: 3,
            incarnation: 4,
            nonce: "n".to_owned(),
            // This process exists, and its recorded start ticks are
            // deliberately wrong, so nothing may be signalled: a number that
            // has been reused belongs to something else.
            qemu_pid: std::process::id(),
            qemu_start_ticks: 1,
            slot: 2,
            work: work.clone(),
            started_unix_ms: 1,
            revision_oid: "c0ffee".to_owned(),
            profile: "normal".to_owned(),
        };
        write_vm_run_record(&record_path, &record).unwrap();
        assert_eq!(
            read_vm_run_record(&record_path)
                .unwrap()
                .map(|read| read.epoch),
            Some(3)
        );
        assert_eq!(recorded_vm_runs(&state).unwrap().len(), 1);
        // A stopped process is not proof that disk cleanup succeeded.
        // Exercise a real unlink refusal and verify the next pass retries it.
        use std::os::unix::fs::PermissionsExt;
        seeddesk_atomic_file::write(work.join("retained"), b"retry me").unwrap();
        fs::set_permissions(&work, fs::Permissions::from_mode(0o500)).unwrap();
        let failed = reap_orphan_vm(&record, &record_path);
        fs::set_permissions(&work, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(failed.is_err());
        assert!(record_path.exists());
        assert_eq!(recorded_vm_runs(&state).unwrap().len(), 1);
        assert!(
            !reap_orphan_vm(&record, &record_path).unwrap(),
            "a process whose identity does not match the record must not be signalled"
        );
        assert!(!record_path.exists(), "the record is forgotten either way");
        assert!(!work.exists(), "and its scratch is reclaimed");
        assert!(recorded_vm_runs(&state).unwrap().is_empty());
        assert!(process_start_ticks(std::process::id()).is_some());
        assert_eq!(process_start_ticks(u32::MAX), None);
    }

    #[test]
    fn reaping_an_ended_orphan_removes_its_labs_control_folder() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("vm");
        let runtime = directory.path().join("runtime");
        let identity = "0123456789abcdef0123456789abcdef";
        let record_path = state.join(format!("{identity}.run.json"));
        let work = state.join(identity);
        fs::create_dir_all(&work).unwrap();
        fs::create_dir(&runtime).unwrap();
        let socket = super::super::planning::recorded_lab_qmp_socket(&runtime, identity);
        fs::create_dir(socket.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&socket, b"left by a host that ended").unwrap();
        let record = VmRunRecord {
            schema: RUN_RECORD_SCHEMA,
            chat: identity.to_owned(),
            epoch: 3,
            incarnation: 4,
            nonce: "n".to_owned(),
            // Start ticks no process has: the recorded process has ended.
            qemu_pid: std::process::id(),
            qemu_start_ticks: 1,
            slot: 2,
            work,
            started_unix_ms: 1,
            revision_oid: "c0ffee".to_owned(),
            profile: "normal".to_owned(),
        };
        write_vm_run_record(&record_path, &record).unwrap();
        assert!(!reap_orphan_vm_in(&record, &record_path, Some(&runtime)).unwrap());
        assert!(!socket.parent().unwrap().exists());
        assert!(runtime.is_dir());
        assert!(!record_path.exists());
    }

    #[test]
    fn process_start_time_is_counted_after_a_name_that_contains_spaces() {
        let fields = std::iter::repeat_n("0", 19)
            .chain(std::iter::once("4242"))
            .collect::<Vec<_>>()
            .join(" ");
        let stat = format!("123 (a process name) {fields}");
        assert_eq!(parse_process_start_ticks(&stat), Some(4242));
    }

    #[test]
    fn killed_process_identity_is_confirmed_gone_before_cleanup_can_continue() {
        let mut child = Command::new("sleep").arg("infinity").spawn().unwrap();
        let pid = child.id();
        let start_ticks = process_start_ticks(pid).expect("the child has a process identity");
        let reaper = std::thread::spawn(move || {
            child.kill().unwrap();
            child.wait().unwrap();
        });

        assert!(process_identity_ended(
            pid,
            start_ticks,
            Duration::from_secs(2)
        ));
        reaper.join().unwrap();
    }

    #[test]
    fn a_run_record_cannot_choose_a_recursive_cleanup_target() {
        let directory = tempfile::tempdir().unwrap();
        let identity = "0123456789abcdef0123456789abcdef";
        let record_path = directory.path().join(format!("{identity}.run.json"));
        let outside = directory.path().join("must-survive");
        fs::create_dir(&outside).unwrap();
        seeddesk_atomic_file::write(outside.join("evidence"), "still here").unwrap();
        let record = VmRunRecord {
            schema: RUN_RECORD_SCHEMA,
            chat: identity.to_owned(),
            epoch: 3,
            incarnation: 4,
            nonce: "n".to_owned(),
            qemu_pid: std::process::id(),
            qemu_start_ticks: 1,
            slot: 2,
            work: outside.clone(),
            started_unix_ms: 1,
            revision_oid: "c0ffee".to_owned(),
            profile: "normal".to_owned(),
        };
        write_vm_run_record(&record_path, &record).unwrap();

        assert!(reap_orphan_vm(&record, &record_path).is_err());
        assert!(outside.join("evidence").is_file());
        assert!(record_path.is_file());
    }

    #[test]
    fn an_unreadable_record_is_retained_for_fenced_archive_cleanup() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().to_path_buf();
        let path = state.join("0123456789abcdef0123456789abcdef.run.json");
        seeddesk_atomic_file::write(&path, b"{").unwrap();
        assert!(recorded_vm_runs(&state).unwrap().is_empty());
        assert!(path.exists());
    }

    #[test]
    fn a_new_guest_keeps_recordless_failure_data_until_archive() {
        let temporary = tempfile::tempdir().unwrap();
        let identity = "0123456789abcdef0123456789abcdef";
        let paths = vm_run_paths(temporary.path(), identity);
        fs::create_dir(&paths.directory).unwrap();
        seeddesk_atomic_file::write(paths.directory.join("serial.log"), b"failed boot evidence")
            .unwrap();
        assert_eq!(
            recordless_vm_directories(temporary.path()).unwrap(),
            vec![identity.to_owned()]
        );
        retain_previous_vm_scratch(&paths).unwrap();
        assert!(!paths.directory.exists());
        let failures = temporary.path().join(format!("{identity}.failures"));
        let retained = fs::read_dir(failures)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(
            fs::read(retained.join("serial.log")).unwrap(),
            b"failed boot evidence"
        );
    }
}

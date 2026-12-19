//! Account-side native queries and updates. Shared profile consumers
//! depend on Backend's interface, never native command or version semantics.

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        io::{AsFd, AsRawFd},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use super::package_paths::{self, PackagePaths};
use crate::native_packages::Backend;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageUpdate {
    pub key: String,
    pub package: String,
    pub installed: String,
    pub available: String,
    pub held: bool,
    /// Empty for backends whose established notice needs no provenance suffix.
    pub notice_source: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub struct UpdateScan {
    pub program: &'static str,
    pub arguments: &'static [&'static str],
    pub refresh_program: Option<&'static str>,
    /// Network refreshes run independently of the desktop's other sources.
    pub background: bool,
    pub watched_paths: &'static [&'static str],
}

const REFRESH_INTERVAL: u64 = 60 * 60;
const FAILURE_BACKOFF: u64 = 15 * 60;
const MAX_FAILURE_BACKOFF: u64 = 6 * 60 * 60;
const REFRESH_STALL_TIMEOUT: Duration = Duration::from_secs(120);
const REFRESH_TOTAL_TIMEOUT: Duration = Duration::from_secs(6 * 60 * 60);
const CLEANUP_GRACE: Duration = Duration::from_secs(2);
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
const UPDATE_COMMAND_WAIT: crate::clock::Watchdog =
    crate::clock::Watchdog::named("package_updates.command");
const UPDATE_CLEANUP_WAIT: crate::clock::Watchdog =
    crate::clock::Watchdog::named("package_updates.cleanup");

/// A fallback can list updates, but cannot establish that a previously
/// refreshed update disappeared: the host may have older or empty indexes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageUpdateSnapshot {
    pub updates: Vec<PackageUpdate>,
    pub resolves_absence: bool,
}

impl std::ops::Deref for PackageUpdateSnapshot {
    type Target = [PackageUpdate];
    fn deref(&self) -> &Self::Target {
        &self.updates
    }
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, Deserialize)]
enum RefreshFailure {
    #[default]
    Download,
    Checkupdates,
    Fakeroot,
}

#[derive(Debug)]
struct MissingRefreshTool(RefreshFailure);
impl std::fmt::Display for MissingRefreshTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an optional package update tool is missing")
    }
}
impl std::error::Error for MissingRefreshTool {}

struct UpdateCommand<'a> {
    program: &'a str,
    arguments: Vec<String>,
    /// For checkupdates' environment; queries also put this in their argv.
    database: Option<PathBuf>,
    timeout: Option<Duration>,
    progress: Option<PathBuf>,
    lease: Option<&'a crate::lock_diagnostics::InheritedFlock>,
    optional_tools: Vec<(&'static str, RefreshFailure)>,
}

type UpdateProbe<'a> = dyn FnMut(&UpdateCommand<'_>) -> Result<ProbeResult> + 'a;

#[derive(Clone, Copy, Debug)]
enum UpdateStep {
    TrustedExecutable,
    OutputCapture,
    DownloadMeasure,
    DownloadWatch,
    Spawn,
    ChildMonitor,
    ChildWait,
    ProgressWait,
    ReadReply,
    DecodeReply,
    DownloadStalled,
    TotalLimit,
    QueryTimeout,
}

impl UpdateStep {
    fn code(self) -> &'static str {
        match self {
            Self::TrustedExecutable => "trusted_executable",
            Self::OutputCapture => "output_capture",
            Self::DownloadMeasure => "download_measure",
            Self::DownloadWatch => "download_watch",
            Self::Spawn => "spawn",
            Self::ChildMonitor => "child_pidfd",
            Self::ChildWait => "child_wait",
            Self::ProgressWait => "progress_wait",
            Self::ReadReply => "read_reply",
            Self::DecodeReply => "decode_reply",
            Self::DownloadStalled => "download_stalled",
            Self::TotalLimit => "total_limit",
            Self::QueryTimeout => "query_timeout",
        }
    }
}

impl std::fmt::Display for UpdateStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::TrustedExecutable => "resolve package update executable",
            Self::OutputCapture => "prepare package update output",
            Self::DownloadMeasure => "measure package update download",
            Self::DownloadWatch => "watch package update download",
            Self::Spawn => "start package update query",
            Self::ChildMonitor => "monitor package update child",
            Self::ChildWait => "wait for package update child",
            Self::ProgressWait => "wait for package update download progress",
            Self::ReadReply => "read package update reply",
            Self::DecodeReply => "decode package update reply",
            Self::DownloadStalled => "package update download stalled",
            Self::TotalLimit => "package update refresh reached its total time limit",
            Self::QueryTimeout => "package update query timed out",
        })
    }
}

impl std::error::Error for UpdateStep {}

/// Fallbacks answer successfully, so the warning collector cannot report their
/// failed native operation. Use its stderr channel, without package names,
/// configured mirrors, account paths or an unbounded native error message.
#[derive(serde::Serialize)]
struct UpdateFailureDiagnostic {
    step: &'static str,
    command: &'static str,
    exit_status: Option<i32>,
    stderr_tail: String,
}

impl UpdateFailureDiagnostic {
    fn new(step: &'static str, command: &'static str) -> Self {
        Self {
            step,
            command,
            exit_status: None,
            stderr_tail: String::new(),
        }
    }

    fn reply(&mut self, reply: &ProbeResult) {
        self.exit_status = reply.0;
        self.stderr_tail = update_stderr_tail(&reply.2);
    }

    fn record(&self, error: &anyhow::Error) -> String {
        let errno = error.chain().find_map(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .and_then(std::io::Error::raw_os_error)
        });
        let command_step = error.downcast_ref::<UpdateStep>().map(|step| step.code());
        format!(
            "package_update_fallback {}",
            serde_json::json!({
                "operation": self, "command_step": command_step, "errno": errno,
                "missing_tool": error.downcast_ref::<MissingRefreshTool>().map(|missing| match missing.0 {
                    RefreshFailure::Checkupdates => "checkupdates",
                    RefreshFailure::Fakeroot => "fakeroot",
                    RefreshFailure::Download => "unknown",
                }),
            })
        )
    }

    fn report(&self, error: &anyhow::Error) {
        eprintln!("{}", self.record(error));
    }
}

fn update_stderr_tail(stderr: &str) -> String {
    // Native errors can embed arbitrary repository names and URLs. Retain only
    // fixed failure phrases from the last eight lines; raw replies belong in
    // an explicitly requested diagnostic, never this automatic record.
    const PHRASES: &[&str] = &[
        "Cannot fetch updates",
        "Cannot find the fakeroot binary",
        "Operation not permitted",
        "Permission denied",
        "Function not implemented",
        "No such file or directory",
        "Connection refused",
        "Could not resolve host",
        "Could not resolve",
        "Temporary failure resolving",
        "Could not connect",
        "Connection timed out",
        "Failed to fetch",
        "Some index files failed to download",
        "is not signed",
        "signatures couldn't be verified",
        "NO_PUBKEY",
        "Unable to lock",
        "failed to synchronize all databases",
        "failed to create IPC key",
        "failed to start the daemon",
        "invalid option",
        "Cache-only enabled but no cache",
        "Curl error",
        "Cannot download",
    ];
    let mut lines: Vec<_> = stderr
        .lines()
        .rev()
        .take(8)
        .map(|line| {
            PHRASES
                .iter()
                .find(|phrase| line.contains(**phrase))
                .copied()
                .unwrap_or("<redacted>")
        })
        .collect();
    lines.reverse();
    lines.join("\n")
}

impl UpdateCommand<'_> {
    fn query(scan: UpdateScan, database: Option<&Path>) -> UpdateCommand<'static> {
        let mut arguments: Vec<_> = scan.arguments.iter().map(|s| (*s).to_owned()).collect();
        if let Some(database) = database {
            arguments.push("--dbpath".to_owned());
            arguments.push(database.to_string_lossy().into_owned());
        }
        UpdateCommand {
            program: scan.program,
            arguments,
            database: database.map(Path::to_owned),
            timeout: scan.background.then_some(QUERY_TIMEOUT),
            progress: None,
            lease: None,
            optional_tools: Vec::new(),
        }
    }
}

/// Captures through files so a helper retaining a pipe cannot outlive the
/// timeout. Dropping the guard retires the command's entire process group.
struct UpdateChild(Child);
impl Drop for UpdateChild {
    fn drop(&mut self) {
        let grace = UPDATE_CLEANUP_WAIT.within(CLEANUP_GRACE);
        // SAFETY: this child started its own group, containing only its helpers.
        unsafe {
            libc::kill(-(self.0.id() as i32), libc::SIGTERM);
        }
        // Leader can exit before helpers' EXIT traps finish; wait out grace for the group.
        let _ = seeddesk_wait::child_exit(&mut self.0, &grace);
        // SAFETY: the group belongs to this command, including its helpers.
        if unsafe { libc::kill(-(self.0.id() as i32), 0) } == 0 {
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt surviving helpers have no completion descriptor;
            // allow their TERM traps the remainder of the shared cleanup grace.
            let _ = seeddesk_wait::pause(&grace);
        }
        // SAFETY: the same private process group.
        unsafe {
            libc::kill(-(self.0.id() as i32), libc::SIGKILL);
        }
        let _ = self.0.wait();
    }
}

fn run_update_command(request: &UpdateCommand<'_>) -> Result<ProbeResult> {
    for &(program, missing) in &request.optional_tools {
        if std::fs::symlink_metadata(program)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(MissingRefreshTool(missing).into());
        }
        crate::system_executables::resolved_system_executable(program, "package update refresh")
            .context(UpdateStep::TrustedExecutable)?;
    }
    let program = crate::system_executables::resolved_system_executable(
        request.program,
        if request.progress.is_some() {
            "package update refresh"
        } else {
            "package update query"
        },
    )
    .context(UpdateStep::TrustedExecutable)?;
    let mut command = Command::new(program);
    command
        .args(&request.arguments)
        .current_dir("/")
        .env_clear()
        .envs([("PATH", "/usr/bin:/bin"), ("LC_ALL", "C"), ("LANG", "C")])
        .stdin(Stdio::null());
    if let Some(database) = &request.database {
        command.env("CHECKUPDATES_DB", database);
    }
    // Keep apt's established invocation and waiting behavior exactly.
    let Some(timeout) = request.timeout else {
        let output = command.output().context(UpdateStep::Spawn)?;
        return Ok((
            output.status.code(),
            String::from_utf8(output.stdout).context(UpdateStep::DecodeReply)?,
            String::from_utf8(output.stderr).context(UpdateStep::DecodeReply)?,
        ));
    };
    capture_update_output(command, timeout, request.progress.as_deref(), request.lease)
}

fn inherit_update_lease(command: &mut Command, lease: &crate::lock_diagnostics::InheritedFlock) {
    let fd = lease.as_raw_fd();
    // SAFETY: only async-signal-safe fcntl runs after fork. The parent keeps
    // CLOEXEC; this command and its helpers alone inherit the intended lease.
    unsafe {
        command.pre_exec(move || {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

fn download_sizes(
    directory: &Path,
    changes: Option<&seeddesk_wait::Changes>,
) -> Result<BTreeMap<PathBuf, u64>> {
    let mut sizes = BTreeMap::new();
    let mut pending = vec![(directory.to_owned(), PathBuf::new(), true)];
    let mut entries_seen = 0;
    while let Some((path, relative, descend)) = pending.pop() {
        // Watch pacman's temp download subdir before reading sizes so nested writes wake the stall
        // monitor.
        if !relative.as_os_str().is_empty() {
            if let Some(changes) = changes {
                match changes.watch(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error).context(UpdateStep::DownloadWatch),
                }
            }
        }
        let entries = match std::fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(error) if !descend && error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context(UpdateStep::DownloadMeasure),
        };
        for entry in entries {
            let entry = entry.context(UpdateStep::DownloadMeasure)?;
            entries_seen += 1;
            ensure!(entries_seen <= 4096, UpdateStep::DownloadMeasure);
            let metadata = match std::fs::symlink_metadata(entry.path()) {
                Ok(metadata) => metadata,
                // Native promotion can remove a sampled name while we list it.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error).context(UpdateStep::DownloadMeasure),
            };
            let name = relative.join(entry.file_name());
            if metadata.is_file() {
                sizes.insert(name, metadata.len());
            } else if metadata.is_dir() && descend {
                pending.push((entry.path(), name, false));
            } else {
                // Refuse symlinks, devices and a deeper directory tree; only
                // regular files in one real directory level are progress.
                return Err(UpdateStep::DownloadMeasure.into());
            }
        }
    }
    Ok(sizes)
}

fn capture_update_output(
    mut command: Command,
    timeout: Duration,
    progress: Option<&Path>,
    lease: Option<&crate::lock_diagnostics::InheritedFlock>,
) -> Result<ProbeResult> {
    let mut stdout = tempfile::tempfile().context(UpdateStep::OutputCapture)?;
    let mut stderr = tempfile::tempfile().context(UpdateStep::OutputCapture)?;
    if let Some(lease) = lease {
        inherit_update_lease(&mut command, lease);
    }
    let changes = progress
        .map(seeddesk_wait::Changes::of)
        .transpose()
        .context(UpdateStep::DownloadWatch)?;
    let mut sizes = progress
        .map(|directory| download_sizes(directory, changes.as_ref()))
        .transpose()?
        .unwrap_or_default();
    let started = UPDATE_COMMAND_WAIT.now();
    let total = UPDATE_COMMAND_WAIT.deadline(timeout);
    let mut last_progress = started;
    let mut child = UpdateChild(
        command
            .stdout(stdout.try_clone().context(UpdateStep::OutputCapture)?)
            .stderr(stderr.try_clone().context(UpdateStep::OutputCapture)?)
            .process_group(0)
            .spawn()
            .context(UpdateStep::Spawn)?,
    );
    let process = seeddesk_wait::Process::of_child(&child.0).context(UpdateStep::ChildMonitor)?;
    let status = if let Some(progress) = progress {
        loop {
            if let Some(status) = child.0.try_wait().context(UpdateStep::ChildWait)? {
                break status;
            }
            let current = download_sizes(progress, changes.as_ref())?;
            if current
                .iter()
                .any(|(name, size)| *size > sizes.get(name).copied().unwrap_or(0))
            {
                last_progress = UPDATE_COMMAND_WAIT.now();
            }
            sizes = current;
            ensure!(!UPDATE_COMMAND_WAIT.expired(total), UpdateStep::TotalLimit);
            ensure!(
                UPDATE_COMMAND_WAIT.since(last_progress) < REFRESH_STALL_TIMEOUT,
                UpdateStep::DownloadStalled
            );
            let until = total.min(last_progress + REFRESH_STALL_TIMEOUT);
            let changes = changes.as_ref().expect("download watch");
            seeddesk_wait::first_ready(
                &[
                    (process.as_fd(), seeddesk_wait::Interest::Readable),
                    (changes.as_fd(), seeddesk_wait::Interest::Readable),
                ],
                &UPDATE_COMMAND_WAIT.until(until),
            )
            .context(UpdateStep::ProgressWait)?;
            changes.forget().context(UpdateStep::ProgressWait)?;
        }
    } else {
        seeddesk_wait::child_exit(&mut child.0, &UPDATE_COMMAND_WAIT.until(total))
            .context(UpdateStep::ChildWait)?
            .context(UpdateStep::QueryTimeout)?
    };
    drop(child);
    let read = |file: &mut File| -> Result<String> {
        file.seek(SeekFrom::Start(0))
            .context(UpdateStep::ReadReply)?;
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .context(UpdateStep::ReadReply)?;
        ensure!(bytes.len() <= 1024 * 1024, UpdateStep::ReadReply);
        String::from_utf8(bytes).context(UpdateStep::DecodeReply)
    };
    Ok((status.code(), read(&mut stdout)?, read(&mut stderr)?))
}

#[derive(Default, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RefreshSchedule {
    next_refresh: u64,
    failures: u32,
    usable: bool,
    #[serde(default)]
    failure_notice: RefreshFailure,
}

impl RefreshSchedule {
    fn read(database: &Path, now: u64) -> Self {
        let mut bytes = Vec::new();
        let mut state = File::open(database.join(".refresh.json"))
            .and_then(|file| file.take(4096).read_to_end(&mut bytes))
            .ok()
            .and_then(|_| serde_json::from_slice::<Self>(&bytes).ok())
            .unwrap_or_default();
        // A corrected wall clock cannot postpone refresh indefinitely.
        if state.next_refresh > now.saturating_add(MAX_FAILURE_BACKOFF) {
            state.next_refresh = now;
        }
        state
    }
    fn due(&self, now: u64) -> bool {
        now >= self.next_refresh
    }
    fn completed(&mut self, now: u64, success: bool) {
        self.usable |= success;
        self.failures = if success {
            0
        } else {
            self.failures.saturating_add(1)
        };
        let delay = if success {
            REFRESH_INTERVAL
        } else {
            FAILURE_BACKOFF
                .saturating_mul(1u64 << self.failures.saturating_sub(1).min(5))
                .min(MAX_FAILURE_BACKOFF)
        };
        self.next_refresh = now.saturating_add(delay);
    }
    fn write(&self, database: &Path) -> Result<()> {
        seeddesk_atomic_file::write(database.join(".refresh.json"), serde_json::to_vec(self)?)?;
        Ok(())
    }
}

struct PrivateUpdateDatabase {
    path: PathBuf,
    lock: Option<crate::lock_diagnostics::HeldFlock>,
    lease: Option<crate::lock_diagnostics::InheritedFlock>,
}

impl PrivateUpdateDatabase {
    fn lease(&mut self) -> &crate::lock_diagnostics::InheritedFlock {
        self.lease
            .get_or_insert_with(|| self.lock.take().expect("cache lock").into_inherited())
    }

    fn prepare_refresh(&self) -> Result<PathBuf> {
        let staging = self.path.join("refresh");
        // Only the exclusive cache lease can reach this disposable download.
        match std::fs::remove_dir_all(&staging) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        std::fs::DirBuilder::new().mode(0o700).create(&staging)?;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(staging.join("sync"))?;
        std::os::unix::fs::symlink(Backend::Pacman.database().path, staging.join("local"))?;
        // Preserve mtimes so pacman reuses unchanged lists; never refresh the query DB.
        for entry in std::fs::read_dir(self.path.join("sync"))? {
            let entry = entry?;
            let metadata = std::fs::symlink_metadata(entry.path())?;
            ensure!(
                metadata.is_file(),
                "saved package list is not a regular file"
            );
            let destination = staging.join("sync").join(entry.file_name());
            std::fs::copy(entry.path(), &destination)?;
            File::open(destination)?
                .set_times(std::fs::FileTimes::new().set_modified(metadata.modified()?))?;
        }
        Ok(staging)
    }

    fn promote_refresh(&self, staging: &Path) -> Result<()> {
        // One atomic directory exchange keeps the previous successful lists
        // intact through a failed download or a generation crash.
        use std::os::unix::ffi::OsStrExt;
        let live = std::ffi::CString::new(self.path.join("sync").as_os_str().as_bytes())?;
        let downloaded = std::ffi::CString::new(staging.join("sync").as_os_str().as_bytes())?;
        for entry in std::fs::read_dir(staging.join("sync"))? {
            ensure!(
                entry?.file_type()?.is_file(),
                "downloaded package list is not a regular file"
            );
        }
        // SAFETY: both NUL-terminated paths name our locked private directories.
        ensure!(
            unsafe {
                libc::renameat2(
                    libc::AT_FDCWD,
                    live.as_ptr(),
                    libc::AT_FDCWD,
                    downloaded.as_ptr(),
                    libc::RENAME_EXCHANGE,
                )
            } == 0,
            "could not retain the downloaded package lists: {}",
            std::io::Error::last_os_error()
        );
        Ok(())
    }

    fn prepare_apt_refresh(&self) -> Result<(PathBuf, PathBuf, PathBuf)> {
        let staging = self.path.join("refresh");
        remove_private_staging(&staging)?;
        std::fs::DirBuilder::new().mode(0o700).create(&staging)?;
        let staging_lists = staging.join("lists");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&staging_lists)?;
        for sub in ["partial", "auxfiles"] {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(staging_lists.join(sub))?;
        }
        let config = staging.join("apt.conf");
        seeddesk_atomic_file::write(&config, APT_PRIVATE_CONFIG)?;
        // Preserve mtimes so apt-get reuses unchanged index files.
        for entry in std::fs::read_dir(self.path.join("lists"))? {
            let entry = entry?;
            let metadata = std::fs::symlink_metadata(entry.path())?;
            if !metadata.is_file() || entry.file_name() == "lock" {
                continue;
            }
            let destination = staging_lists.join(entry.file_name());
            std::fs::copy(entry.path(), &destination)?;
            File::open(destination)?
                .set_times(std::fs::FileTimes::new().set_modified(metadata.modified()?))?;
        }
        Ok((staging, staging_lists, config))
    }

    fn promote_apt_refresh(&self, staging: &Path) -> Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let staging_lists = staging.join("lists");
        match std::fs::remove_file(staging_lists.join("lock")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        verify_apt_lists_directory(&staging_lists)?;
        let live = std::ffi::CString::new(self.path.join("lists").as_os_str().as_bytes())?;
        let downloaded = std::ffi::CString::new(staging_lists.as_os_str().as_bytes())?;
        // SAFETY: both NUL-terminated paths name our locked private directories.
        ensure!(
            unsafe {
                libc::renameat2(
                    libc::AT_FDCWD,
                    live.as_ptr(),
                    libc::AT_FDCWD,
                    downloaded.as_ptr(),
                    libc::RENAME_EXCHANGE,
                )
            } == 0,
            "could not retain the downloaded apt package lists: {}",
            std::io::Error::last_os_error()
        );
        // Drop the displaced old lists so the private cache keeps only one copy.
        let _ = std::fs::remove_dir_all(staging);
        Ok(())
    }
}

fn remove_private_staging(staging: &Path) -> Result<()> {
    match std::fs::symlink_metadata(staging) {
        Ok(metadata) => {
            // SAFETY: geteuid reads the identity of this process.
            ensure!(
                metadata.is_dir() && metadata.uid() == unsafe { libc::geteuid() },
                "private refresh staging directory is unsafe"
            );
            std::fs::remove_dir_all(staging)?;
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn verify_apt_lists_directory(lists: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: geteuid reads the identity of this process.
    let uid = unsafe { libc::geteuid() };
    for entry in std::fs::read_dir(lists)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path)?;
        if metadata.is_file() {
            ensure!(metadata.uid() == uid, "private apt list file is unsafe");
            continue;
        }
        if metadata.is_dir() && matches!(entry.file_name().to_str(), Some("partial" | "auxfiles")) {
            ensure!(
                metadata.uid() == uid,
                "private apt list subdirectory is unsafe"
            );
            if metadata.mode() & 0o077 != 0 {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
            }
            for nested in std::fs::read_dir(&path)? {
                let nested = nested?;
                let nested_meta = std::fs::symlink_metadata(nested.path())?;
                ensure!(
                    nested_meta.is_file() && nested_meta.uid() == uid,
                    "private apt list subdirectory contains an unsafe entry"
                );
            }
            continue;
        }
        anyhow::bail!("private apt lists directory contains an unsafe entry");
    }
    Ok(())
}

fn private_apt_database(cache: &Path) -> Result<Option<PrivateUpdateDatabase>> {
    let Some(private) = private_update_directory(cache, "apt")? else {
        return Ok(None);
    };
    let lists = private.path.join("lists");
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(&lists) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let metadata = std::fs::symlink_metadata(&lists)?;
    // SAFETY: geteuid reads the identity of this process.
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o022 == 0,
        "private apt lists directory is unsafe"
    );
    verify_apt_lists_directory(&lists)?;
    Ok(Some(private))
}

fn host_apt_lists_newer_than(host_lists: Option<&Path>, private_lists: &Path, now: u64) -> bool {
    let Some(host_lists) = host_lists else {
        return false;
    };
    let (Ok(host_meta), Ok(private_meta)) = (
        std::fs::metadata(host_lists),
        std::fs::symlink_metadata(private_lists),
    ) else {
        return false;
    };
    if !host_meta.is_dir() || !private_meta.is_dir() {
        return false;
    }
    let (Ok(host_mtime), Ok(private_mtime)) = (host_meta.modified(), private_meta.modified())
    else {
        return false;
    };
    // Allow sub-second truncation on `now` while still rejecting future-skewed timestamps.
    let max_mtime = std::time::UNIX_EPOCH + Duration::from_secs(now.saturating_add(1));
    if host_mtime <= private_mtime || host_mtime > max_mtime {
        return false;
    }
    // Ignore empty host /var/lib/apt/lists so clearing it cannot hide saved updates.
    std::fs::read_dir(host_lists).ok().is_some_and(|entries| {
        entries.flatten().any(|entry| {
            entry.file_name() != "lock"
                && std::fs::symlink_metadata(entry.path())
                    .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
        })
    })
}

/// SeedDesk's own package-update directory for `backend` below the session
/// user's cache, `seeddesk/package-updates/<backend>`, holding the exclusive
/// `PackageUpdateCache` lock; `None` while another SeedDesk process holds it.
fn private_update_directory(cache: &Path, backend: &str) -> Result<Option<PrivateUpdateDatabase>> {
    use crate::lock_diagnostics::{
        publish_lock_context, read_lock_context, CrossProcessLockPurpose, HeldFlock, LockMode,
        LockProvenance,
    };
    ensure!(cache.is_absolute(), "package update cache must be absolute");
    // Strip trailing slashes via components() so symlink_metadata does not follow a directory
    // symlink; refuse symlinks at created levels.
    let mut directory: PathBuf = cache.components().collect();
    // The user's cache root may be a symlink or use a private group. The
    // shared `seeddesk` cache container may also already exist with a
    // user-private group write bit (for example `0775` from `umask 0002`),
    // so require it to be a real, user-owned, non-world-writable directory
    // and enforce strict private permissions from `package-updates` downward.
    std::fs::create_dir_all(&directory)?;
    for (component, forbid_mask) in [
        ("seeddesk", 0o002),
        ("package-updates", 0o022),
        (backend, 0o022),
    ] {
        directory.push(component);
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        let metadata = std::fs::symlink_metadata(&directory)?;
        // SAFETY: geteuid reads the identity of this process.
        ensure!(
            metadata.is_dir()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & forbid_mask == 0,
            "private package update cache is unsafe"
        );
    }
    // atomic-write: exempt the stable inode carrying this cache's lifetime lock.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(directory.join(".seeddesk.lock"))?;
    let metadata = file.metadata()?;
    // SAFETY: geteuid reads the identity of this process.
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o022 == 0,
        "private package update lock is unsafe"
    );
    let purpose = CrossProcessLockPurpose::PackageUpdateCache;
    let lock = match HeldFlock::acquire(file, LockMode::Exclusive, true, purpose)? {
        Ok(lock) => lock,
        Err((file, attempt)) => {
            let published = read_lock_context(&file)
                .ok()
                .flatten()
                .map(|context| context.describe());
            eprintln!(
                "package_update_cache_deferred purpose={} attempt={attempt:?} published_acquisition={published:?}",
                purpose.as_str()
            );
            return Ok(None);
        }
    };
    publish_lock_context(
        lock.file(),
        purpose,
        LockMode::Exclusive,
        LockProvenance::ExclusiveAcquisition,
    )?;
    Ok(Some(PrivateUpdateDatabase {
        path: directory,
        lock: Some(lock),
        lease: None,
    }))
}

fn private_update_database(cache: &Path) -> Result<Option<PrivateUpdateDatabase>> {
    let Some(private) = private_update_directory(cache, "pacman")? else {
        return Ok(None);
    };
    let directory = &private.path;
    let sync = directory.join("sync");
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(&sync) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let metadata = std::fs::symlink_metadata(&sync)?;
    // SAFETY: geteuid reads the identity of this process.
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o022 == 0,
        "private sync database is unsafe"
    );
    for entry in std::fs::read_dir(&sync)? {
        ensure!(
            !entry?.file_type()?.is_symlink(),
            "private sync database contains a symlink"
        );
    }
    let local = directory.join("local");
    let expected = Path::new(Backend::Pacman.database().path);
    match std::fs::read_link(&local) {
        Ok(target) => ensure!(
            target == expected,
            "private local database points elsewhere"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::os::unix::fs::symlink(expected, &local)?
        }
        Err(error) => return Err(error.into()),
    }
    // Safe to remove stale db.lck: private DB and exclusive flock prove no worker still writes it.
    match std::fs::remove_file(directory.join("db.lck")) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(Some(private))
}

struct NativeCommand<'a> {
    tool: &'a str,
    arguments: Vec<std::borrow::Cow<'a, str>>,
    environment: &'static [(&'static str, &'static str)],
}

impl NativeCommand<'_> {
    fn args(&self) -> Vec<&str> {
        self.arguments
            .iter()
            .map(|argument| argument.as_ref())
            .collect()
    }

    fn output(self) -> Result<(Option<i32>, String, String)> {
        let output = Command::new(self.tool)
            .args(self.arguments.iter().map(|argument| argument.as_ref()))
            .current_dir("/")
            .env_clear()
            .envs(self.environment.iter().copied())
            .stdin(Stdio::null())
            .output()
            .with_context(|| {
                format!(
                    "{} is unavailable or could not probe native packages",
                    self.tool
                )
            })?;
        Ok((
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }
}

type ProbeResult = (Option<i32>, String, String);
type Probe<'a> = dyn FnMut(&str, &[&str]) -> Result<ProbeResult> + 'a;

fn pacman_warning(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("warning: config file ") else {
        return false;
    };
    let Some((file, rest)) = rest.rsplit_once(", line ") else {
        return false;
    };
    let Some((number, rest)) = rest.split_once(": directive '") else {
        return false;
    };
    let Some((directive, section)) = rest.split_once("' in section '") else {
        return false;
    };
    !file.is_empty()
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && !directive.is_empty()
        && !directive.contains('\'')
        && section
            .strip_suffix("' not recognized.")
            .is_some_and(|s| !s.is_empty() && !s.contains('\''))
}

trait NativeBackend: Sync {
    fn paths(&self) -> &'static PackagePaths;
    fn update_source(&self) -> &'static str;
    fn update_command(&self) -> &'static str;
    fn update_scan(&self) -> UpdateScan;
    fn refresh_result(&self, code: Option<i32>, output: &str, stderr: &str) -> Result<()>;
    fn scan_updates(
        &self,
        _cache: Option<&Path>,
        _now: u64,
        _refresh: bool,
        run: &mut UpdateProbe<'_>,
    ) -> Result<PackageUpdateSnapshot> {
        let scan = self.update_scan();
        let (code, output, stderr) = run(&UpdateCommand::query(scan, None))?;
        Ok(PackageUpdateSnapshot {
            updates: self.parse_updates(code, &output, &stderr)?,
            resolves_absence: true,
        })
    }
    fn parse_updates(
        &self,
        code: Option<i32>,
        output: &str,
        stderr: &str,
    ) -> Result<Vec<PackageUpdate>>;
    fn satisfied(
        &self,
        dependencies: &[(&str, Option<&str>)],
        run: &mut Probe<'_>,
    ) -> Result<BTreeSet<String>> {
        let names: Vec<_> = dependencies.iter().map(|(name, _)| *name).collect();
        let query = self.query(&names);
        let (code, output, stderr) = run(query.tool, &query.args())?;
        self.query_result(code, &output, &stderr, &names)?;
        let versions = self.versions(&output);
        let mut present: BTreeSet<_> = names
            .iter()
            .filter(|name| versions.contains_key(**name))
            .map(|name| (*name).to_owned())
            .collect();
        for (name, minimum) in dependencies {
            if let Some(version) = versions.get(*name) {
                let sufficient = if let Some(minimum) = minimum {
                    let comparison = self.comparison(version, minimum);
                    let (code, output, stderr) = run(comparison.tool, &comparison.args())?;
                    self.comparison_result(code, &output, &stderr)?
                } else {
                    true
                };
                if !sufficient {
                    present.remove(*name);
                }
            }
        }
        Ok(present)
    }
    fn valid_name(&self, name: &str) -> bool;
    fn valid_version(&self, version: &str) -> bool;
    fn query_tool(&self) -> &'static str;
    fn query<'a>(&self, names: &[&'a str]) -> NativeCommand<'a>;
    fn query_result(
        &self,
        code: Option<i32>,
        output: &str,
        stderr: &str,
        names: &[&str],
    ) -> Result<()>;
    fn versions(&self, text: &str) -> BTreeMap<String, String>;
    fn comparison<'a>(&self, version: &'a str, minimum: &'a str) -> NativeCommand<'a>;
    fn comparison_result(&self, code: Option<i32>, output: &str, stderr: &str) -> Result<bool>;
    /// A read-only command, needing no sudo, asking this machine's configured
    /// repositories which of `names` they offer. Only a release of a known
    /// family that SeedDesk has not validated asks it.
    fn availability<'a>(&self, names: &[&'a str]) -> Result<NativeCommand<'a>>;
    /// The offered names among `names`, each with the version it would install.
    fn availability_result(
        &self,
        code: Option<i32>,
        output: &str,
        stderr: &str,
        names: &[&str],
    ) -> Result<BTreeMap<String, String>>;
    fn refresh_advice(&self) -> &'static str;
    fn install_prefix(&self) -> &'static str;
    fn reinstall_prefix(&self) -> &'static str;
    fn verify_prefix(&self) -> &'static str;
    fn native_commands(&self) -> (&'static str, &'static str, &'static str);
    fn repair_hint(&self, names: &[&str]) -> String;
}

impl Backend {
    fn implementation(self) -> &'static dyn NativeBackend {
        match self {
            Self::Dpkg => &Dpkg,
            Self::Pacman => &Pacman,
            Self::Dnf => &Dnf,
        }
    }

    pub fn update_source(self) -> &'static str {
        self.implementation().update_source()
    }
    pub fn update_command(self) -> &'static str {
        self.implementation().update_command()
    }
    pub fn update_scan(self) -> UpdateScan {
        self.implementation().update_scan()
    }
    pub fn is_update_source(source: &str) -> bool {
        Self::all()
            .iter()
            .any(|backend| backend.update_source() == source)
    }
    pub fn parse_updates(
        self,
        code: Option<i32>,
        output: &str,
        stderr: &str,
    ) -> Result<Vec<PackageUpdate>> {
        self.implementation().parse_updates(code, output, stderr)
    }

    /// Read the host's existing indexes without refreshing any database.
    pub fn scan_updates(self) -> Result<Vec<PackageUpdate>> {
        self.scan_updates_by(|tool, arguments| {
            run_update_command(&UpdateCommand {
                program: tool,
                arguments: arguments.iter().map(|s| (*s).to_owned()).collect(),
                database: None,
                timeout: self.update_scan().background.then_some(QUERY_TIMEOUT),
                progress: None,
                lease: None,
                optional_tools: Vec::new(),
            })
        })
    }

    /// Query injection for fixture tools; no profile or host identity is read.
    /// The backend owns how many native commands one scan runs.
    pub fn scan_updates_by(
        self,
        mut run: impl FnMut(&str, &[&str]) -> Result<ProbeResult>,
    ) -> Result<Vec<PackageUpdate>> {
        Ok(self
            .implementation()
            .scan_updates(None, 0, false, &mut |command| {
                let arguments: Vec<_> = command.arguments.iter().map(String::as_str).collect();
                run(command.program, &arguments)
            })?
            .updates)
    }

    /// The backend owns private refresh policy as well as query semantics.
    /// `cache` is the session user's cache directory, never a system database.
    pub fn scan_updates_cached(self, cache: &Path) -> Result<Vec<PackageUpdate>> {
        Ok(self.scan_update_snapshot_cached(cache, true)?.updates)
    }

    /// Read existing lists first with `refresh = false`; network work belongs
    /// to the independent worker's subsequent request.
    pub fn scan_update_snapshot_cached(
        self,
        cache: &Path,
        refresh: bool,
    ) -> Result<PackageUpdateSnapshot> {
        let now = crate::clock::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.implementation()
            .scan_updates(Some(cache), now, refresh, &mut run_update_command)
    }

    pub fn scan_update_snapshot_cached_by(
        self,
        cache: &Path,
        now: u64,
        refresh: bool,
        mut run: impl FnMut(&str, &[&str], Option<&Path>) -> Result<ProbeResult>,
    ) -> Result<PackageUpdateSnapshot> {
        self.implementation()
            .scan_updates(Some(cache), now, refresh, &mut |command| {
                let arguments: Vec<_> = command.arguments.iter().map(String::as_str).collect();
                run(command.program, &arguments, command.database.as_deref())
            })
    }

    pub fn satisfied_dependencies_by(
        self,
        dependencies: &[(&str, Option<&str>)],
        mut run: impl FnMut(&str, &[&str]) -> Result<ProbeResult>,
    ) -> Result<BTreeSet<String>> {
        ensure!(
            dependencies
                .iter()
                .all(|(name, minimum)| self.valid_name(name)
                    && minimum.is_none_or(|v| self.valid_version(v))),
            "invalid native dependency"
        );
        if dependencies.is_empty() {
            return Ok(BTreeSet::new());
        }
        self.implementation().satisfied(dependencies, &mut run)
    }

    pub fn satisfied_dependencies(
        self,
        dependencies: &[(&str, Option<&str>)],
    ) -> Result<BTreeSet<String>> {
        self.satisfied_dependencies_by(dependencies, |tool, arguments| {
            NativeCommand {
                tool,
                arguments: arguments
                    .iter()
                    .map(|argument| (*argument).into())
                    .collect(),
                environment: &[("PATH", "/usr/bin:/bin"), ("LC_ALL", "C")],
            }
            .output()
        })
    }

    /// Ask configured repositories (read-only, no sudo) which dependencies they offer at a
    /// sufficient version; `run` executes native commands and fixtures inject answers.
    pub fn available_dependencies_by(
        self,
        dependencies: &[(&str, Option<&str>)],
        run: impl FnMut(&str, &[&str]) -> Result<ProbeResult>,
    ) -> Result<BTreeSet<String>> {
        self.available_dependencies_with(dependencies, &[], run)
    }

    /// Uses a fresh dir under the cache lock because dnf seeds empty caches from /var/cache/libdnf5
    /// but never refreshes an existing cache-only dir.
    pub fn available_dependencies_cached_by(
        self,
        dependencies: &[(&str, Option<&str>)],
        cache: &Path,
        run: impl FnMut(&str, &[&str]) -> Result<ProbeResult>,
    ) -> Result<BTreeSet<String>> {
        if self != Self::Dnf {
            return self.available_dependencies_with(dependencies, &[], run);
        }
        // The lock is held until the query returns.
        let private = private_update_directory(cache, "dnf")?.context(
            "SeedDesk is refreshing its package lists right now; run this again in a moment",
        )?;
        // Only the exclusive cache lock reaches this disposable copy, so one
        // an interrupted check left behind is removed here.
        let query = private.path.join("availability");
        let remove = || match std::fs::remove_dir_all(&query) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        };
        remove()?;
        std::fs::DirBuilder::new().mode(0o700).create(&query)?;
        let options = Dnf::private_options(&query)?;
        let offered = self.available_dependencies_with(dependencies, &options, run);
        remove()?;
        offered
    }

    fn available_dependencies_with(
        self,
        dependencies: &[(&str, Option<&str>)],
        options: &[String],
        mut run: impl FnMut(&str, &[&str]) -> Result<ProbeResult>,
    ) -> Result<BTreeSet<String>> {
        ensure!(
            dependencies
                .iter()
                .all(|(name, minimum)| self.valid_name(name)
                    && minimum.is_none_or(|v| self.valid_version(v))),
            "invalid native dependency"
        );
        if dependencies.is_empty() {
            return Ok(BTreeSet::new());
        }
        let backend = self.implementation();
        let mut names: Vec<_> = Vec::new();
        for (name, _) in dependencies {
            if !names.contains(name) {
                names.push(*name);
            }
        }
        let query = backend.availability(&names)?;
        let arguments: Vec<&str> = options
            .iter()
            .map(String::as_str)
            .chain(query.args())
            .collect();
        let (code, output, stderr) = run(query.tool, &arguments)?;
        let offered = backend.availability_result(code, &output, &stderr, &names)?;
        let mut available = BTreeSet::new();
        for (name, minimum) in dependencies {
            let Some(version) = offered.get(*name) else {
                continue;
            };
            let sufficient = match minimum {
                Some(minimum) => {
                    let comparison = backend.comparison(version, minimum);
                    let (code, output, stderr) = run(comparison.tool, &comparison.args())?;
                    backend.comparison_result(code, &output, &stderr)?
                }
                None => true,
            };
            if sufficient {
                available.insert((*name).to_owned());
            }
        }
        Ok(available)
    }

    pub fn available_dependencies(
        self,
        dependencies: &[(&str, Option<&str>)],
        cache: Option<&Path>,
    ) -> Result<BTreeSet<String>> {
        let run = |tool: &str, arguments: &[&str]| {
            NativeCommand {
                tool,
                arguments: arguments
                    .iter()
                    .map(|argument| (*argument).into())
                    .collect(),
                environment: &[("PATH", "/usr/bin:/bin"), ("LC_ALL", "C")],
            }
            .output()
        };
        match cache {
            Some(cache) => self.available_dependencies_cached_by(dependencies, cache, run),
            None => self.available_dependencies_by(dependencies, run),
        }
    }

    pub fn repository_refresh_advice(self) -> &'static str {
        self.implementation().refresh_advice()
    }

    pub fn query_tool(self) -> &'static str {
        self.implementation().query_tool()
    }
    pub fn versions(self, text: &str) -> BTreeMap<String, String> {
        self.implementation().versions(text)
    }
    pub fn comparison_result(self, code: Option<i32>, output: &str) -> Result<bool> {
        self.implementation().comparison_result(code, output, "")
    }

    pub fn installed_versions_by(
        self,
        names: &[&str],
        run: impl FnOnce(&str, &[&str]) -> Result<(Option<i32>, String, String)>,
    ) -> Result<BTreeMap<String, String>> {
        ensure!(
            names.iter().all(|name| self.valid_name(name)),
            "invalid native package name"
        );
        if names.is_empty() {
            return Ok(BTreeMap::new());
        }
        let backend = self.implementation();
        let query = backend.query(names);
        let (code, output, stderr) = run(query.tool, &query.args())?;
        backend.query_result(code, &output, &stderr, names)?;
        Ok(backend.versions(&output))
    }

    pub fn installed_versions(self, names: &[&str]) -> Result<BTreeMap<String, String>> {
        self.installed_versions_by(names, |_, _| self.implementation().query(names).output())
    }

    pub fn version_at_least(self, version: &str, minimum: &str) -> Result<bool> {
        ensure!(
            self.valid_version(version) && self.valid_version(minimum),
            "invalid native package version"
        );
        let backend = self.implementation();
        let (code, stdout, stderr) = backend.comparison(version, minimum).output()?;
        backend.comparison_result(code, &stdout, &stderr)
    }

    pub fn version_at_least_by(
        self,
        version: &str,
        minimum: &str,
        run: impl FnOnce(&str, &[&str]) -> Result<(Option<i32>, String)>,
    ) -> Result<bool> {
        ensure!(
            self.valid_version(version) && self.valid_version(minimum),
            "invalid native package version"
        );
        let command = self.implementation().comparison(version, minimum);
        let (code, output) = run(command.tool, &command.args())?;
        self.comparison_result(code, &output)
    }

    fn named_command(self, prefix: &str, names: &[&str]) -> String {
        // Public hint methods take already validated profile names. Refuse
        // unsafe input rather than interpolating it into a shell suggestion.
        if !names.iter().all(|name| self.valid_name(name)) {
            return String::new();
        }
        let mut unique = Vec::new();
        for name in names {
            if !unique.contains(name) {
                unique.push(*name);
            }
        }
        if unique.is_empty() {
            String::new()
        } else {
            format!("{prefix} {}", unique.join(" "))
        }
    }

    pub fn install_command(self, names: &[&str]) -> String {
        self.named_command(self.implementation().install_prefix(), names)
    }
    pub fn reinstall_command(self, names: &[&str]) -> String {
        self.named_command(self.implementation().reinstall_prefix(), names)
    }
    pub fn verify_command(self, names: &[&str]) -> String {
        self.named_command(self.implementation().verify_prefix(), names)
    }
    pub fn native_commands(self) -> (&'static str, &'static str, &'static str) {
        self.implementation().native_commands()
    }
    pub(super) fn repair_hint(self, names: &[&str]) -> String {
        self.implementation().repair_hint(names)
    }
}

const APT_QUERY_TIMEOUT: Duration = Duration::from_secs(30);
/// Clears host update hooks (PackageKit, AppStream, command-not-found, D-Bus),
/// skips non-package index targets so private refreshes neither touch system
/// services nor download extra metadata, and makes failed index downloads exit
/// non-zero instead of succeeding with `W: Failed to fetch`.
const APT_PRIVATE_CONFIG: &str = "\
#clear APT::Update::Pre-Invoke;\n\
#clear APT::Update::Post-Invoke;\n\
#clear APT::Update::Post-Invoke-Success;\n\
#clear APT::Update::Post-Invoke-Stats;\n\
#clear Acquire::IndexTargets::deb::DEP-11;\n\
#clear Acquire::IndexTargets::deb::DEP-11-icons-small;\n\
#clear Acquire::IndexTargets::deb::DEP-11-icons;\n\
#clear Acquire::IndexTargets::deb::DEP-11-icons-hidpi;\n\
#clear Acquire::IndexTargets::deb::DEP-11-icons-large;\n\
#clear Acquire::IndexTargets::deb::DEP-11-icons-large-hidpi;\n\
#clear Acquire::IndexTargets::deb::CNF;\n\
#clear Acquire::IndexTargets::deb::Translations;\n\
#clear Acquire::IndexTargets::deb-src;\n\
Acquire::Languages \"none\";\n\
APT::Update::Error-Mode \"any\";\n";

struct Dpkg;
impl Dpkg {
    /// Leaves out the upgrades apt itself defers on this machine while their
    /// release is phased in: `apt upgrade` would not install them.
    const NOT_DEFERRED: &'static str = "?not(?phasing)";
    const HOST_LISTS_DIR: &'static str = "/var/lib/apt/lists";

    fn private_query_options(lists: &Path) -> Result<Vec<String>> {
        let lists = lists
            .to_str()
            .context("private apt lists directory is not a UTF-8 path")?;
        Ok(vec![
            "-o".to_owned(),
            format!("Dir::State::Lists={lists}"),
            "-o".to_owned(),
            "Dir::Cache::pkgcache=".to_owned(),
            "-o".to_owned(),
            "Dir::Cache::srcpkgcache=".to_owned(),
        ])
    }

    fn refresh_command<'a>(
        &self,
        config: &Path,
        staging_lists: &Path,
        lease: &'a crate::lock_diagnostics::InheritedFlock,
    ) -> Result<UpdateCommand<'a>> {
        let config = config
            .to_str()
            .context("private apt config path is not a UTF-8 path")?;
        let mut arguments = vec!["-qq".to_owned(), "-c".to_owned(), config.to_owned()];
        arguments.extend(Self::private_query_options(staging_lists)?);
        arguments.push("update".to_owned());
        Ok(UpdateCommand {
            program: self
                .update_scan()
                .refresh_program
                .expect("private refresh tool"),
            arguments,
            database: None,
            timeout: Some(REFRESH_TOTAL_TIMEOUT),
            progress: Some(staging_lists.to_owned()),
            lease: Some(lease),
            optional_tools: Vec::new(),
        })
    }

    fn query_updates(
        &self,
        lists: Option<&Path>,
        diagnostic: Option<&mut UpdateFailureDiagnostic>,
        run: &mut UpdateProbe<'_>,
    ) -> Result<Vec<PackageUpdate>> {
        let scan = self.update_scan();
        let mut base_arguments = match lists {
            Some(lists) => Self::private_query_options(lists)?,
            None => Vec::new(),
        };
        base_arguments.extend(scan.arguments.iter().map(|s| (*s).to_owned()));
        let mut filtered_arguments = base_arguments.clone();
        filtered_arguments.push(Self::NOT_DEFERRED.to_owned());
        let make = |arguments| UpdateCommand {
            program: scan.program,
            arguments,
            database: None,
            timeout: Some(APT_QUERY_TIMEOUT),
            progress: None,
            lease: None,
            optional_tools: Vec::new(),
        };
        let mut reply = run(&make(filtered_arguments))?;
        if reply.0 != Some(0) {
            // An apt older than the pattern refuses it; list every upgrade.
            reply = run(&make(base_arguments))?;
        }
        if let Some(diagnostic) = diagnostic {
            diagnostic.reply(&reply);
        }
        self.parse_updates(reply.0, &reply.1, &reply.2)
    }

    fn scan_updates_with_host_lists(
        &self,
        cache: Option<&Path>,
        host_lists: Option<&Path>,
        now: u64,
        allow_refresh: bool,
        run: &mut UpdateProbe<'_>,
    ) -> Result<PackageUpdateSnapshot> {
        let Some(cache) = cache else {
            return Ok(PackageUpdateSnapshot {
                updates: self.query_updates(None, None, run)?,
                resolves_absence: true,
            });
        };
        let started = UPDATE_COMMAND_WAIT.now();
        let source = match private_apt_database(cache) {
            Ok(Some(mut private)) => {
                let database = private.path.clone();
                let live_lists = database.join("lists");
                let mut refresh = RefreshSchedule::read(&database, now);
                if allow_refresh && refresh.due(now) {
                    let mut diagnostic =
                        UpdateFailureDiagnostic::new("prepare_private_database", "apt-get");
                    let mut cleanup_staging = None;
                    let result = (|| {
                        let (staging, staging_lists, config) = private.prepare_apt_refresh()?;
                        cleanup_staging = Some(staging.clone());
                        let command =
                            self.refresh_command(&config, &staging_lists, private.lease())?;
                        diagnostic.step = "run_refresh";
                        let reply = run(&command)?;
                        diagnostic.reply(&reply);
                        let (code, output, stderr) = reply;
                        diagnostic.step = "validate_refresh";
                        self.refresh_result(code, &output, &stderr)?;
                        // Validate the downloaded lists before replacing the last good copy.
                        diagnostic =
                            UpdateFailureDiagnostic::new("query_downloaded_database", "apt");
                        self.query_updates(Some(&staging_lists), Some(&mut diagnostic), run)?;
                        diagnostic.step = "publish_downloaded_database";
                        private.promote_apt_refresh(&staging)
                    })();
                    if let Err(error) = &result {
                        diagnostic.report(error);
                        if let Some(staging) = cleanup_staging {
                            let _ = std::fs::remove_dir_all(staging);
                        }
                    }
                    refresh.failure_notice = RefreshFailure::Download;
                    refresh.completed(
                        now.saturating_add(UPDATE_COMMAND_WAIT.since(started).as_secs()),
                        result.is_ok(),
                    );
                    let _ = refresh.write(&database);
                }
                if refresh.usable {
                    let fresh = refresh.failures == 0
                        && !refresh
                            .due(now.saturating_add(UPDATE_COMMAND_WAIT.since(started).as_secs()));
                    if host_apt_lists_newer_than(host_lists, &live_lists, now) {
                        let mut diagnostic =
                            UpdateFailureDiagnostic::new("query_host_database", "apt");
                        match self.query_updates(None, Some(&mut diagnostic), run) {
                            Ok(mut updates) => {
                                let source = if fresh {
                                    ""
                                } else if refresh.failures > 0 {
                                    "downloaded system package lists; the latest download failed"
                                } else {
                                    "downloaded system package lists; updates may be missing"
                                };
                                for update in &mut updates {
                                    update.notice_source = source;
                                }
                                return Ok(PackageUpdateSnapshot {
                                    updates,
                                    resolves_absence: fresh,
                                });
                            }
                            Err(error) => {
                                diagnostic.report(&error);
                            }
                        }
                    }
                    let mut diagnostic =
                        UpdateFailureDiagnostic::new("query_saved_database", "apt");
                    match self.query_updates(Some(&live_lists), Some(&mut diagnostic), run) {
                        Ok(mut updates) => {
                            let source = if fresh {
                                ""
                            } else if refresh.failures > 0 {
                                "saved package lists; the latest download failed"
                            } else {
                                "saved package lists; may be out of date"
                            };
                            for update in &mut updates {
                                update.notice_source = source;
                            }
                            return Ok(PackageUpdateSnapshot {
                                updates,
                                resolves_absence: fresh,
                            });
                        }
                        Err(error) => {
                            diagnostic.report(&error);
                            refresh.completed(now, false);
                            let _ = refresh.write(&database);
                        }
                    }
                }
                if !allow_refresh && refresh.failures == 0 {
                    "downloaded system package lists; updates may be missing"
                } else {
                    "downloaded system package lists; the latest download failed"
                }
            }
            Ok(None) => "downloaded system package lists; a newer list is still downloading",
            Err(error) => {
                UpdateFailureDiagnostic::new("open_private_database", "none").report(&error);
                "downloaded system package lists; SeedDesk could not use its saved list"
            }
        };
        let mut updates = self.query_updates(None, None, run)?;
        for update in &mut updates {
            update.notice_source = source;
        }
        Ok(PackageUpdateSnapshot {
            updates,
            resolves_absence: false,
        })
    }
}
impl NativeBackend for Dpkg {
    fn scan_updates(
        &self,
        cache: Option<&Path>,
        now: u64,
        refresh: bool,
        run: &mut UpdateProbe<'_>,
    ) -> Result<PackageUpdateSnapshot> {
        self.scan_updates_with_host_lists(
            cache,
            Some(Path::new(Self::HOST_LISTS_DIR)),
            now,
            refresh,
            run,
        )
    }

    fn refresh_result(&self, code: Option<i32>, _output: &str, stderr: &str) -> Result<()> {
        // Older apt releases ignore `APT::Update::Error-Mode "any"` and still
        // exit 0 while reporting failed index downloads on stderr.
        let failed_download = stderr.lines().any(|line| {
            line.starts_with("E: ")
                || line.starts_with("W: Failed to fetch ")
                || line.starts_with("W: Some index files failed to download")
        });
        ensure!(
            code == Some(0) && !failed_download,
            "private package update refresh failed (exit status {code:?}): {stderr}"
        );
        Ok(())
    }

    fn update_source(&self) -> &'static str {
        "apt"
    }
    fn update_command(&self) -> &'static str {
        "sudo apt update && sudo apt upgrade"
    }
    fn update_scan(&self) -> UpdateScan {
        UpdateScan {
            program: self.paths().program("apt"),
            arguments: &["-o", "APT::Color=0", "list", "--upgradable"],
            refresh_program: Some(self.paths().program("apt-get")),
            background: true,
            watched_paths: self.paths().update_watched_paths,
        }
    }
    fn parse_updates(
        &self,
        code: Option<i32>,
        output: &str,
        _stderr: &str,
    ) -> Result<Vec<PackageUpdate>> {
        ensure!(
            code == Some(0),
            "native package upgrade scan exited with {code:?}"
        );
        let mut updates = Vec::new();
        for line in output.lines() {
            let Some((package, rest)) = line.split_once('/') else {
                continue;
            };
            let mut fields = rest.split_whitespace();
            let (Some(_suite), Some(available), Some(architecture)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let Some((_, installed)) = line.split_once("[upgradable from: ") else {
                continue;
            };
            let Some(installed) = installed.strip_suffix(']') else {
                continue;
            };
            updates.push(PackageUpdate {
                key: format!("{package}:{architecture}"),
                package: package.to_owned(),
                installed: installed.to_owned(),
                available: available.to_owned(),
                held: false,
                notice_source: "",
            });
        }
        Ok(updates)
    }

    fn paths(&self) -> &'static PackagePaths {
        Backend::Dpkg.paths()
    }
    fn valid_name(&self, name: &str) -> bool {
        Backend::Dpkg.valid_name(name)
    }
    fn valid_version(&self, version: &str) -> bool {
        Backend::Dpkg.valid_version(version)
    }
    fn query_tool(&self) -> &'static str {
        self.paths().program("dpkg-query")
    }
    fn query<'a>(&self, names: &[&'a str]) -> NativeCommand<'a> {
        NativeCommand {
            tool: self.query_tool(),
            arguments: ["-W", "-f=${Package}\t${db:Status-Abbrev}\t${Version}\n"]
                .into_iter()
                .chain(names.iter().copied())
                .map(Into::into)
                .collect(),
            environment: &[("LC_ALL", "C")],
        }
    }
    fn query_result(
        &self,
        code: Option<i32>,
        _output: &str,
        stderr: &str,
        _names: &[&str],
    ) -> Result<()> {
        ensure!(
            matches!(code, Some(0 | 1)),
            "dpkg-query could not say which packages are installed: {stderr}"
        );
        Ok(())
    }
    fn versions(&self, text: &str) -> BTreeMap<String, String> {
        let mut versions = BTreeMap::new();
        for line in text.lines() {
            let fields: Vec<_> = line.split('\t').collect();
            if fields.len() == 3
                && (fields[1].trim().starts_with("ii") || fields[1].trim().starts_with("hi"))
                && !fields[2].is_empty()
            {
                versions.insert(
                    fields[0].split(':').next().unwrap_or(fields[0]).to_owned(),
                    fields[2].to_owned(),
                );
            }
        }
        versions
    }
    fn comparison<'a>(&self, version: &'a str, minimum: &'a str) -> NativeCommand<'a> {
        NativeCommand {
            tool: self.paths().program("dpkg"),
            arguments: ["--compare-versions", version, "ge", minimum]
                .map(Into::into)
                .into(),
            environment: &[("LC_ALL", "C")],
        }
    }
    fn comparison_result(&self, code: Option<i32>, _output: &str, stderr: &str) -> Result<bool> {
        ensure!(
            stderr.is_empty(),
            "dpkg could not compare package versions: {stderr}"
        );
        match code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => anyhow::bail!("dpkg could not compare package versions"),
        }
    }
    fn availability<'a>(&self, names: &[&'a str]) -> Result<NativeCommand<'a>> {
        Ok(NativeCommand {
            tool: self.paths().program("apt-cache"),
            arguments: std::iter::once("policy")
                .chain(names.iter().copied())
                .map(Into::into)
                .collect(),
            environment: &[("PATH", "/usr/bin:/bin"), ("LC_ALL", "C")],
        })
    }
    fn availability_result(
        &self,
        code: Option<i32>,
        output: &str,
        stderr: &str,
        names: &[&str],
    ) -> Result<BTreeMap<String, String>> {
        // apt-cache policy prints a "name:" record per known name and nothing
        // for an unknown one; a purely virtual name has Candidate: (none).
        ensure!(
            code == Some(0),
            "apt-cache could not say which packages this machine's repositories offer (exit status {code:?}): {stderr}"
        );
        let mut offered = BTreeMap::new();
        let mut record = None;
        for line in output.lines() {
            if !line.is_empty() && !line.starts_with(char::is_whitespace) {
                record = line.strip_suffix(':').filter(|name| names.contains(name));
                continue;
            }
            let Some((label, value)) = line.trim().split_once(':') else {
                continue;
            };
            let value = value.trim();
            if let Some(name) = record {
                if label == "Candidate" && value != "(none)" && self.valid_version(value) {
                    offered.insert(name.to_owned(), value.to_owned());
                }
            }
        }
        Ok(offered)
    }
    fn refresh_advice(&self) -> &'static str {
        "If this machine's package lists may be out of date, refresh them with sudo apt update and try again."
    }
    fn install_prefix(&self) -> &'static str {
        "sudo apt install"
    }
    fn reinstall_prefix(&self) -> &'static str {
        "sudo apt install --reinstall"
    }
    fn verify_prefix(&self) -> &'static str {
        "dpkg-query -W"
    }
    fn native_commands(&self) -> (&'static str, &'static str, &'static str) {
        (".deb", "sudo apt install --", "sudo apt remove")
    }
    fn repair_hint(&self, _names: &[&str]) -> String {
        // Both sudo commands install every claim, development included.
        "sudo make run-fast from the checkout".to_owned()
    }
}

struct Pacman;
impl NativeBackend for Pacman {
    fn refresh_result(&self, code: Option<i32>, output: &str, stderr: &str) -> Result<()> {
        ensure!(
            stderr.lines().all(pacman_warning)
                && (code == Some(0) || (code == Some(2) && output.trim().is_empty())),
            "private package update refresh failed (exit status {code:?}): {stderr}"
        );
        if code == Some(0) {
            self.parse_updates(code, output, stderr)?;
        }
        Ok(())
    }

    fn scan_updates(
        &self,
        cache: Option<&Path>,
        now: u64,
        allow_refresh: bool,
        run: &mut UpdateProbe<'_>,
    ) -> Result<PackageUpdateSnapshot> {
        let scan = self.update_scan();
        let started = UPDATE_COMMAND_WAIT.now();
        let mut source = "downloaded system package lists; updates may be missing";
        if let Some(cache) = cache {
            match private_update_database(cache) {
                Ok(Some(mut private)) => {
                    let database = private.path.clone();
                    let mut refresh = RefreshSchedule::read(&database, now);
                    if allow_refresh && refresh.due(now) {
                        let mut diagnostic = UpdateFailureDiagnostic::new(
                            "prepare_private_database",
                            "checkupdates",
                        );
                        let result = (|| {
                            let staging = private.prepare_refresh()?;
                            let command = UpdateCommand {
                                program: scan.refresh_program.expect("private refresh tool"),
                                arguments: vec!["--nocolor".to_owned()],
                                database: Some(staging.clone()),
                                timeout: Some(REFRESH_TOTAL_TIMEOUT),
                                progress: Some(staging.join("sync")),
                                lease: Some(private.lease()),
                                optional_tools: vec![
                                    (
                                        scan.refresh_program.expect("private refresh tool"),
                                        RefreshFailure::Checkupdates,
                                    ),
                                    (
                                        package_paths::PACMAN.program("fakeroot"),
                                        RefreshFailure::Fakeroot,
                                    ),
                                ],
                            };
                            diagnostic.step = "run_refresh";
                            let reply = run(&command)?;
                            diagnostic.reply(&reply);
                            let (code, output, stderr) = reply;
                            diagnostic.step = "validate_refresh";
                            self.refresh_result(code, &output, &stderr)?;
                            // Validate the downloaded database before it can replace
                            // the last good one, including the ignored packages.
                            diagnostic =
                                UpdateFailureDiagnostic::new("query_downloaded_database", "pacman");
                            let reply = run(&UpdateCommand::query(scan, Some(&staging)))?;
                            diagnostic.reply(&reply);
                            let (code, output, stderr) = reply;
                            diagnostic.step = "validate_downloaded_database";
                            self.parse_updates(code, &output, &stderr)?;
                            diagnostic.step = "publish_downloaded_database";
                            private.promote_refresh(&staging)
                        })();
                        if let Err(error) = &result {
                            diagnostic.report(error);
                        }
                        refresh.failure_notice = result
                            .as_ref()
                            .err()
                            .and_then(|error| error.downcast_ref::<MissingRefreshTool>())
                            .map_or(RefreshFailure::Download, |missing| missing.0);
                        refresh.completed(
                            now.saturating_add(UPDATE_COMMAND_WAIT.since(started).as_secs()),
                            result.is_ok(),
                        );
                        let _ = refresh.write(&database);
                    }
                    if refresh.usable {
                        let mut diagnostic =
                            UpdateFailureDiagnostic::new("query_saved_database", "pacman");
                        let result =
                            run(&UpdateCommand::query(scan, Some(&database))).and_then(|reply| {
                                diagnostic.reply(&reply);
                                self.parse_updates(reply.0, &reply.1, &reply.2)
                            });
                        match result {
                            Ok(mut updates) => {
                                let fresh = refresh.failures == 0
                                    && !refresh.due(now.saturating_add(
                                        UPDATE_COMMAND_WAIT.since(started).as_secs(),
                                    ));
                                let source = if fresh {
                                    "package lists checked within the last hour"
                                } else {
                                    match refresh.failure_notice {
                                        RefreshFailure::Download => "saved package lists; may be out of date",
                                        RefreshFailure::Checkupdates => "saved package lists; may be out of date; install pacman-contrib",
                                        RefreshFailure::Fakeroot => "saved package lists; may be out of date; install fakeroot",
                                    }
                                };
                                for update in &mut updates {
                                    update.notice_source = source;
                                }
                                return Ok(PackageUpdateSnapshot {
                                    updates,
                                    resolves_absence: fresh,
                                });
                            }
                            Err(error) => {
                                diagnostic.report(&error);
                                refresh.completed(now, false);
                                let _ = refresh.write(&database);
                            }
                        }
                    }
                    source = if !allow_refresh && refresh.failures == 0 {
                        "downloaded system package lists; updates may be missing"
                    } else {
                        match refresh.failure_notice {
                        RefreshFailure::Download => "downloaded system package lists; the latest download failed",
                        RefreshFailure::Checkupdates => "downloaded system package lists; install pacman-contrib for current updates",
                        RefreshFailure::Fakeroot => "downloaded system package lists; install fakeroot for current updates",
                    }
                    };
                }
                Ok(None) => {
                    source = "downloaded system package lists; a newer list is still downloading"
                }
                Err(error) => {
                    UpdateFailureDiagnostic::new("open_private_database", "none").report(&error);
                    source =
                        "downloaded system package lists; SeedDesk could not use its saved list"
                }
            }
        }
        let (code, output, stderr) = run(&UpdateCommand::query(scan, None))?;
        let mut updates = self.parse_updates(code, &output, &stderr)?;
        for update in &mut updates {
            update.notice_source = source;
        }
        Ok(PackageUpdateSnapshot {
            updates,
            resolves_absence: false,
        })
    }

    fn update_source(&self) -> &'static str {
        "pacman"
    }
    fn update_command(&self) -> &'static str {
        "sudo pacman -Syu"
    }
    fn update_scan(&self) -> UpdateScan {
        UpdateScan {
            program: self.paths().program("pacman"),
            arguments: &["-Qu", "--color", "never"],
            refresh_program: Some(self.paths().program("checkupdates")),
            background: true,
            watched_paths: self.paths().update_watched_paths,
        }
    }
    fn parse_updates(
        &self,
        code: Option<i32>,
        output: &str,
        stderr: &str,
    ) -> Result<Vec<PackageUpdate>> {
        ensure!(
            stderr.lines().all(pacman_warning),
            "pacman update query failed: {stderr}"
        );
        if code == Some(1) && output.is_empty() {
            return Ok(Vec::new());
        }
        ensure!(
            code == Some(0),
            "native package upgrade scan exited with {code:?}"
        );
        output
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                ensure!(
                    (fields.len() == 4 || (fields.len() == 5 && fields[4] == "[ignored]"))
                        && fields[2] == "->"
                        && self.valid_name(fields[0])
                        && self.valid_version(fields[1])
                        && self.valid_version(fields[3]),
                    "pacman returned an unrecognized upgrade line"
                );
                Ok(PackageUpdate {
                    key: fields[0].to_owned(),
                    package: fields[0].to_owned(),
                    installed: fields[1].to_owned(),
                    available: fields[3].to_owned(),
                    held: fields.len() == 5,
                    notice_source: "downloaded system package lists; updates may be missing",
                })
            })
            .collect()
    }

    fn satisfied(
        &self,
        dependencies: &[(&str, Option<&str>)],
        run: &mut Probe<'_>,
    ) -> Result<BTreeSet<String>> {
        let targets: BTreeMap<String, &str> = dependencies
            .iter()
            .map(|(name, minimum)| {
                (
                    minimum.map_or_else(|| (*name).to_owned(), |v| format!("{name}>={v}")),
                    *name,
                )
            })
            .collect();
        let arguments: Vec<_> = ["-T", "--"]
            .into_iter()
            .chain(targets.keys().map(String::as_str))
            .collect();
        let (code, output, stderr) = run(self.query_tool(), &arguments)?;
        let missing: BTreeSet<_> = output.lines().collect();
        ensure!(
            stderr.lines().all(pacman_warning)
                && ((code == Some(0) && missing.is_empty())
                    || (code == Some(127) && !missing.is_empty()))
                && missing.len() == output.lines().count()
                && missing.iter().all(|dep| targets.contains_key(*dep)),
            "pacman could not test dependencies (exit status {code:?}): {stderr}"
        );
        let absent: BTreeSet<_> = missing.iter().map(|dep| targets[*dep]).collect();
        Ok(dependencies
            .iter()
            .filter(|(name, _)| !absent.contains(name))
            .map(|(name, _)| (*name).to_owned())
            .collect())
    }

    fn paths(&self) -> &'static PackagePaths {
        Backend::Pacman.paths()
    }
    fn valid_name(&self, name: &str) -> bool {
        Backend::Pacman.valid_name(name)
    }
    fn valid_version(&self, version: &str) -> bool {
        Backend::Pacman.valid_version(version)
    }
    fn query_tool(&self) -> &'static str {
        self.paths().program("pacman")
    }
    fn query<'a>(&self, names: &[&'a str]) -> NativeCommand<'a> {
        NativeCommand {
            tool: self.query_tool(),
            arguments: ["-Q", "--"]
                .into_iter()
                .chain(names.iter().copied())
                .map(Into::into)
                .collect(),
            environment: &[("PATH", "/usr/bin:/bin"), ("LC_ALL", "C")],
        }
    }
    fn query_result(
        &self,
        code: Option<i32>,
        output: &str,
        stderr: &str,
        names: &[&str],
    ) -> Result<()> {
        let errors: Vec<_> = stderr
            .lines()
            .filter(|line| !pacman_warning(line))
            .collect();
        let missing: Vec<_> = names
            .iter()
            .map(|name| format!("error: package '{name}' was not found"))
            .collect();
        let accepted = match code {
            Some(0) => errors.is_empty(),
            Some(1) => {
                !errors.is_empty()
                    && errors
                        .iter()
                        .all(|line| missing.iter().any(|expected| expected == line))
            }
            _ => false,
        };
        ensure!(
            accepted,
            "pacman could not say which packages are installed (exit status {code:?}): {stderr}"
        );
        for line in output.lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            ensure!(
                fields.len() == 2 && self.valid_name(fields[0]) && self.valid_version(fields[1]),
                "pacman returned an invalid installed-package line: {line:?}"
            );
            ensure!(
                !errors.contains(&format!("error: package '{}' was not found", fields[0]).as_str()),
                "pacman reported package {} both installed and absent",
                fields[0]
            );
        }
        Ok(())
    }
    fn versions(&self, text: &str) -> BTreeMap<String, String> {
        text.lines()
            .filter_map(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                (fields.len() == 2).then(|| (fields[0].to_owned(), fields[1].to_owned()))
            })
            .collect()
    }
    fn comparison<'a>(&self, version: &'a str, minimum: &'a str) -> NativeCommand<'a> {
        NativeCommand {
            tool: self.paths().program("vercmp"),
            arguments: vec![version.into(), minimum.into()],
            environment: &[("PATH", "/usr/bin:/bin"), ("LC_ALL", "C")],
        }
    }
    fn comparison_result(&self, code: Option<i32>, output: &str, stderr: &str) -> Result<bool> {
        ensure!(
            code == Some(0) && stderr.is_empty(),
            "vercmp could not compare package versions"
        );
        let result = output.trim();
        ensure!(
            !result.is_empty()
                && result
                    .strip_prefix('-')
                    .unwrap_or(result)
                    .bytes()
                    .all(|b| b.is_ascii_digit()),
            "vercmp did not return a version ordering"
        );
        let result = result
            .parse::<i64>()
            .context("vercmp did not return a version ordering")?;
        Ok(result >= 0)
    }
    fn availability<'a>(&self, _names: &[&'a str]) -> Result<NativeCommand<'a>> {
        // Arch is a rolling release: every Arch host is its one validated
        // release, so no unvalidated release ever needs this query.
        anyhow::bail!("Arch is a rolling release with no unvalidated releases to check")
    }
    fn availability_result(
        &self,
        _code: Option<i32>,
        _output: &str,
        _stderr: &str,
        _names: &[&str],
    ) -> Result<BTreeMap<String, String>> {
        anyhow::bail!("Arch is a rolling release with no unvalidated releases to check")
    }
    fn refresh_advice(&self) -> &'static str {
        "Complete a full system upgrade with sudo pacman -Syu and try again."
    }
    fn install_prefix(&self) -> &'static str {
        "sudo pacman -Syu --needed"
    }
    fn reinstall_prefix(&self) -> &'static str {
        "sudo pacman -Syu"
    }
    fn verify_prefix(&self) -> &'static str {
        "pacman -T"
    }
    fn native_commands(&self) -> (&'static str, &'static str, &'static str) {
        (".pkg.tar.xz", "sudo pacman -U --", "sudo pacman -R")
    }
    fn repair_hint(&self, names: &[&str]) -> String {
        Backend::Pacman.install_command(names)
    }
}

/// Fedora's dnf over the rpm database. rpm answers installed-package and
/// version questions; dnf owns repositories, transactions and update scans.
struct Dnf;

/// Loading cached repository metadata takes seconds; a refresh may download it.
const DNF_QUERY_TIMEOUT: Duration = Duration::from_secs(60);
const DNF_REFRESH_TIMEOUT: Duration = Duration::from_secs(15 * 60);

impl Dnf {
    /// Keeps dnf's cache and log in SeedDesk's private dir so ~/.cache/libdnf5 and
    /// ~/.local/state/dnf5.log stay untouched; dnf seeds an empty cache from system lists while
    /// installed state stays read from the system.
    fn private_options(directory: &Path) -> Result<Vec<String>> {
        let mut options = Vec::new();
        for (option, name) in [("cachedir", "cache"), ("logdir", "log")] {
            let path = directory.join(name);
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
            let metadata = std::fs::symlink_metadata(&path)?;
            // SAFETY: geteuid reads the identity of this process.
            ensure!(
                metadata.is_dir()
                    && metadata.uid() == unsafe { libc::geteuid() }
                    && metadata.mode() & 0o022 == 0,
                "private dnf {name} directory is unsafe"
            );
            let path = path
                .to_str()
                .context("private dnf directory is not a UTF-8 path")?;
            options.push(format!("--setopt={option}={path}"));
        }
        Ok(options)
    }

    /// `[epoch:]version-release`, omitting a zero epoch as dnf prints it.
    const EVR: &'static str = "%|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}";

    /// check-upgrade names each upgrade but not the installed version it
    /// replaces; rpm reports that for exactly the named packages.
    fn installed_versions_of(
        &self,
        mut updates: Vec<PackageUpdate>,
        run: &mut UpdateProbe<'_>,
    ) -> Result<Vec<PackageUpdate>> {
        if updates.is_empty() {
            return Ok(updates);
        }
        let mut names: Vec<_> = updates
            .iter()
            .map(|update| update.package.as_str())
            .collect();
        names.sort_unstable();
        names.dedup();
        let format = format!("--queryformat=%{{NAME}}.%{{ARCH}}\t{}\n", Self::EVR);
        let arguments: Vec<String> = ["-q", format.as_str()]
            .into_iter()
            .chain(names.iter().copied())
            .map(str::to_owned)
            .collect();
        let (code, output, stderr) = run(&UpdateCommand {
            program: self.query_tool(),
            arguments,
            database: None,
            timeout: Some(QUERY_TIMEOUT),
            progress: None,
            lease: None,
            optional_tools: Vec::new(),
        })?;
        let installed = self.installed_architectures(code, &output, &stderr, &names)?;
        // A row rpm cannot place, such as a package obsoleting another, has
        // no installed version to describe and is left out.
        updates.retain_mut(|update| match installed.get(&update.key) {
            Some(version) => {
                update.installed.clone_from(version);
                true
            }
            None => false,
        });
        Ok(updates)
    }

    fn installed_architectures(
        &self,
        code: Option<i32>,
        output: &str,
        stderr: &str,
        names: &[&str],
    ) -> Result<BTreeMap<String, String>> {
        self.query_result(code, output, stderr, names)?;
        Ok(output
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(name, version)| (name.to_owned(), version.to_owned()))
            .collect())
    }
}

impl NativeBackend for Dnf {
    fn refresh_result(&self, _code: Option<i32>, _output: &str, _stderr: &str) -> Result<()> {
        anyhow::bail!("this backend has no private update refresh")
    }

    fn scan_updates(
        &self,
        cache: Option<&Path>,
        _now: u64,
        refresh: bool,
        run: &mut UpdateProbe<'_>,
    ) -> Result<PackageUpdateSnapshot> {
        let scan = self.update_scan();
        // An account's scan uses SeedDesk's own dnf cache under the cache
        // lock, never dnf's per-account ~/.cache/libdnf5 or its log.
        let mut private = None;
        let mut options = Vec::new();
        if let Some(cache) = cache {
            match private_update_directory(cache, "dnf")? {
                Some(directory) => {
                    options = Self::private_options(&directory.path)?;
                    private = Some(directory);
                }
                // Another SeedDesk process is refreshing that cache. Its
                // answer follows; this one claims nothing absent.
                None => {
                    return Ok(PackageUpdateSnapshot {
                        updates: Vec::new(),
                        resolves_absence: false,
                    })
                }
            }
        }
        let command = |arguments: &[&str], timeout, lease| UpdateCommand {
            program: scan.program,
            arguments: options
                .iter()
                .cloned()
                .chain(
                    scan.arguments
                        .iter()
                        .chain(arguments)
                        .map(|argument| (*argument).to_owned()),
                )
                .collect(),
            database: None,
            timeout: Some(timeout),
            progress: None,
            lease,
            optional_tools: Vec::new(),
        };
        let mut source = "";
        // Refreshes stale metadata into SeedDesk's cache without sudo, inheriting the cache lease
        // so an outliving download still excludes another generation; non-refresh queries read
        // cached metadata only.
        if let (true, Some(private)) = (refresh, private.as_mut()) {
            let mut diagnostic = UpdateFailureDiagnostic::new("run_refresh", "dnf");
            let lease = Some(private.lease());
            let result = run(&command(&[], DNF_REFRESH_TIMEOUT, lease)).and_then(|reply| {
                diagnostic.reply(&reply);
                self.parse_updates(reply.0, &reply.1, &reply.2)
            });
            match result.and_then(|updates| self.installed_versions_of(updates, run)) {
                Ok(updates) => {
                    return Ok(PackageUpdateSnapshot {
                        updates,
                        resolves_absence: true,
                    })
                }
                Err(error) => {
                    diagnostic.report(&error);
                    source = "saved package lists; the latest download failed";
                }
            }
        }
        let (code, output, stderr) = run(&command(&["--cacheonly"], DNF_QUERY_TIMEOUT, None))?;
        let mut updates =
            self.installed_versions_of(self.parse_updates(code, &output, &stderr)?, run)?;
        for update in &mut updates {
            update.notice_source = source;
        }
        Ok(PackageUpdateSnapshot {
            updates,
            resolves_absence: source.is_empty(),
        })
    }

    fn update_source(&self) -> &'static str {
        "dnf"
    }
    fn update_command(&self) -> &'static str {
        "sudo dnf upgrade"
    }
    fn update_scan(&self) -> UpdateScan {
        UpdateScan {
            program: self.paths().program("dnf"),
            arguments: &["--quiet", "check-upgrade"],
            refresh_program: None,
            // Loading repository metadata takes seconds and a refresh may
            // download it; keep both off the collector's publication path.
            background: true,
            watched_paths: self.paths().update_watched_paths,
        }
    }
    fn parse_updates(
        &self,
        code: Option<i32>,
        output: &str,
        _stderr: &str,
    ) -> Result<Vec<PackageUpdate>> {
        // dnf check-upgrade exits 100 when upgrades exist, 0 when none.
        match code {
            Some(0) => return Ok(Vec::new()),
            Some(100) => {}
            _ => anyhow::bail!("native package upgrade scan exited with {code:?}"),
        }
        let mut updates = Vec::new();
        for line in output.lines() {
            let line = line.trim_end();
            if line.is_empty() || line == "Upgrades" {
                continue;
            }
            // Obsoletes follow their own heading; they replace, rather than
            // upgrade, an installed package.
            if line == "Obsoleting packages" {
                break;
            }
            let fields: Vec<_> = line.split_whitespace().collect();
            let package = fields.first().and_then(|key| key.rsplit_once('.'));
            ensure!(
                fields.len() == 3
                    && package.is_some_and(|(name, arch)| self.valid_name(name)
                        && !arch.is_empty()
                        && arch.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
                    && self.valid_version(fields[1]),
                "dnf returned an unrecognized upgrade line"
            );
            let (name, _) = package.expect("checked upgrade line");
            updates.push(PackageUpdate {
                key: fields[0].to_owned(),
                package: name.to_owned(),
                installed: String::new(),
                available: fields[1].to_owned(),
                held: false,
                notice_source: "",
            });
        }
        Ok(updates)
    }

    fn paths(&self) -> &'static PackagePaths {
        Backend::Dnf.paths()
    }
    fn valid_name(&self, name: &str) -> bool {
        Backend::Dnf.valid_name(name)
    }
    fn valid_version(&self, version: &str) -> bool {
        Backend::Dnf.valid_version(version)
    }
    fn query_tool(&self) -> &'static str {
        self.paths().program("rpm")
    }
    fn query<'a>(&self, names: &[&'a str]) -> NativeCommand<'a> {
        static FORMAT: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| format!("--queryformat=%{{NAME}}\t{}\n", Dnf::EVR));
        NativeCommand {
            tool: self.query_tool(),
            arguments: ["-q", FORMAT.as_str()]
                .into_iter()
                .chain(names.iter().copied())
                .map(Into::into)
                .collect(),
            environment: &[("PATH", "/usr/bin:/bin"), ("LC_ALL", "C")],
        }
    }
    fn query_result(
        &self,
        code: Option<i32>,
        output: &str,
        stderr: &str,
        names: &[&str],
    ) -> Result<()> {
        // rpm prints "package NAME is not installed" on stdout for each
        // absent name and exits with the number of names it did not find.
        let mut absent = 0;
        let mut found = BTreeMap::new();
        for line in output.lines() {
            if let Some(name) = line
                .strip_prefix("package ")
                .and_then(|rest| rest.strip_suffix(" is not installed"))
            {
                ensure!(
                    names.contains(&name),
                    "rpm reported an unrequested package absent: {line:?}"
                );
                absent += 1;
                continue;
            }
            let fields: Vec<_> = line.split('\t').collect();
            ensure!(
                fields.len() == 2 && self.valid_name(fields[0]) && self.valid_version(fields[1]),
                "rpm returned an invalid installed-package line: {line:?}"
            );
            // Multilib packages appear once per architecture at one version.
            if let Some(previous) = found.insert(fields[0], fields[1]) {
                ensure!(
                    previous == fields[1],
                    "rpm contradicted installed package {}",
                    fields[0]
                );
            }
        }
        ensure!(
            stderr.is_empty()
                && match code {
                    Some(0) => absent == 0,
                    Some(count) => count > 0 && count as usize == absent.min(254),
                    None => false,
                },
            "rpm could not say which packages are installed (exit status {code:?}): {stderr}"
        );
        Ok(())
    }
    fn versions(&self, text: &str) -> BTreeMap<String, String> {
        text.lines()
            .filter_map(|line| line.split_once('\t'))
            .filter(|(_, version)| !version.contains('\t'))
            .map(|(name, version)| (name.to_owned(), version.to_owned()))
            .collect()
    }
    fn comparison<'a>(&self, version: &'a str, minimum: &'a str) -> NativeCommand<'a> {
        // Validated rpm versions admit no quotes, backslashes, or macros, so Lua string
        // interpolation is safe.
        let expression = format!("%{{lua:print(rpm.vercmp(\"{version}\", \"{minimum}\"))}}");
        NativeCommand {
            tool: self.paths().program("rpm"),
            arguments: vec!["--eval".into(), expression.into()],
            environment: &[("PATH", "/usr/bin:/bin"), ("LC_ALL", "C")],
        }
    }
    fn comparison_result(&self, code: Option<i32>, output: &str, stderr: &str) -> Result<bool> {
        ensure!(
            code == Some(0) && stderr.is_empty(),
            "rpm could not compare package versions"
        );
        match output.trim() {
            "-1" => Ok(false),
            "0" | "1" => Ok(true),
            _ => anyhow::bail!("rpm did not return a version ordering"),
        }
    }
    fn availability<'a>(&self, names: &[&'a str]) -> Result<NativeCommand<'a>> {
        Ok(NativeCommand {
            tool: self.paths().program("dnf"),
            arguments: [
                "--cacheonly",
                "--quiet",
                "repoquery",
                "--available",
                "--latest-limit=1",
                "--queryformat=%{name}\t%{evr}\n",
            ]
            .into_iter()
            .chain(names.iter().copied())
            .map(Into::into)
            .collect(),
            environment: &[("PATH", "/usr/bin:/bin"), ("LC_ALL", "C")],
        })
    }
    fn availability_result(
        &self,
        code: Option<i32>,
        output: &str,
        stderr: &str,
        names: &[&str],
    ) -> Result<BTreeMap<String, String>> {
        // repoquery prints one row per offered package and architecture and
        // nothing for a name no configured repository offers.
        ensure!(
            code == Some(0),
            "dnf could not say which packages this machine's repositories offer (exit status {code:?}): {stderr}"
        );
        let mut offered = BTreeMap::new();
        for line in output.lines().filter(|line| !line.trim().is_empty()) {
            let Some((name, version)) = line.split_once('\t') else {
                anyhow::bail!("dnf returned an unrecognized package row: {line:?}");
            };
            ensure!(
                self.valid_name(name) && self.valid_version(version),
                "dnf returned an unrecognized package row: {line:?}"
            );
            if !names.contains(&name) {
                continue;
            }
            if let Some(previous) = offered.insert(name.to_owned(), version.to_owned()) {
                ensure!(
                    previous == version,
                    "dnf offered {name} at two different versions"
                );
            }
        }
        Ok(offered)
    }
    fn refresh_advice(&self) -> &'static str {
        // Availability checks read the system metadata cache (directly as root, or via dnf's copy
        // for an account); ~/.cache/libdnf5 from plain `dnf makecache` is never read.
        "If this machine's package lists may be out of date, refresh them with sudo dnf makecache and try again."
    }
    fn install_prefix(&self) -> &'static str {
        "sudo dnf install"
    }
    fn reinstall_prefix(&self) -> &'static str {
        "sudo dnf reinstall"
    }
    fn verify_prefix(&self) -> &'static str {
        "rpm -q"
    }
    fn native_commands(&self) -> (&'static str, &'static str, &'static str) {
        // dnf takes no "--"; validated names and ./ paths never read as options.
        (".rpm", "sudo dnf install", "sudo dnf remove")
    }
    fn repair_hint(&self, names: &[&str]) -> String {
        Backend::Dnf.install_command(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_out(stdout: impl Into<String>) -> Result<ProbeResult> {
        Ok((Some(0), stdout.into(), String::new()))
    }

    fn probe(code: Option<i32>, stdout: &str, stderr: &str) -> Result<ProbeResult> {
        Ok((code, stdout.to_owned(), stderr.to_owned()))
    }

    #[track_caller]
    fn is_pacman_refresh(command: &UpdateCommand<'_>) -> bool {
        command.program == Pacman.update_scan().refresh_program.unwrap()
    }

    #[track_caller]
    fn lock_cache(path: &Path) -> crate::lock_diagnostics::HeldFlock {
        crate::lock_diagnostics::HeldFlock::acquire(
            File::open(path.join(".seeddesk.lock")).unwrap(),
            crate::lock_diagnostics::LockMode::Exclusive,
            false,
            crate::lock_diagnostics::CrossProcessLockPurpose::PackageUpdateCache,
        )
        .unwrap()
        .unwrap()
    }

    /// Holds still the time a scan adds to its `now` for how long it took, so a
    /// refresh is due at exactly the second a test names however slowly the
    /// machine runs it. The clock is the whole process's: seal the test first.
    fn update_clock(root: &Path) -> &'static crate::clock::harness::HarnessClock {
        let clock = crate::clock::harness::HarnessClock::install(root);
        clock.opt_in_watchdog(UPDATE_COMMAND_WAIT);
        clock.opt_in_watchdog(UPDATE_CLEANUP_WAIT);
        clock
    }

    #[test]
    fn fallback_diagnostics_keep_native_failure_context_without_repository_content() {
        let mut diagnostic = UpdateFailureDiagnostic::new("validate_refresh", "checkupdates");
        let stderr =
            "private-repo https://private.example/account/path\n==> ERROR: Cannot fetch updates\n";
        let reply = (
            Some(1),
            "private-package 1 -> 2\n".to_owned(),
            stderr.to_owned(),
        );
        diagnostic.reply(&reply);
        let error = Pacman
            .refresh_result(reply.0, &reply.1, &reply.2)
            .unwrap_err();
        let record = diagnostic.record(&error);
        assert!(record.contains("\"exit_status\":1"));
        assert!(record.contains("Cannot fetch updates"));
        assert!(record.contains("validate_refresh"));
        for private in [
            "private-repo",
            "private.example",
            "/account/path",
            "private-package",
        ] {
            assert!(!record.contains(private));
        }
        assert!(update_stderr_tail(&("arbitrary user content\n".repeat(100_000))).len() < 512);
        let refusal = anyhow::Error::new(std::io::Error::from_raw_os_error(libc::EPERM))
            .context(UpdateStep::DownloadWatch);
        let record = UpdateFailureDiagnostic::new("run_refresh", "checkupdates").record(&refusal);
        assert!(record.contains("\"command_step\":\"download_watch\""));
        assert!(record.contains(&format!("\"errno\":{}", libc::EPERM)));
        assert!(record.contains("\"exit_status\":null"));
        for step in [
            UpdateStep::TrustedExecutable,
            UpdateStep::OutputCapture,
            UpdateStep::DownloadMeasure,
            UpdateStep::DownloadWatch,
            UpdateStep::Spawn,
            UpdateStep::ChildMonitor,
            UpdateStep::ChildWait,
            UpdateStep::ProgressWait,
            UpdateStep::ReadReply,
            UpdateStep::DecodeReply,
            UpdateStep::DownloadStalled,
            UpdateStep::TotalLimit,
            UpdateStep::QueryTimeout,
        ] {
            let error =
                anyhow::Error::new(std::io::Error::from_raw_os_error(libc::EIO)).context(step);
            let record = diagnostic.record(&error);
            assert!(record.contains(&format!("\"command_step\":\"{}\"", step.code())));
        }
    }

    #[test]
    fn private_download_progress_tracks_native_directories_and_refuses_symlinks() {
        let home = tempfile::tempdir().unwrap();
        let sync = home.path().join("sync");
        let download = sync.join("download-fixture");
        std::fs::create_dir_all(&download).unwrap();
        let part = download.join("core.db.part");
        seeddesk_atomic_file::write(&part, b"first").unwrap();
        let changes = seeddesk_wait::Changes::of(&sync).unwrap();
        let first = download_sizes(&sync, Some(&changes)).unwrap();
        assert_eq!(
            first,
            BTreeMap::from([(PathBuf::from("download-fixture/core.db.part"), 5)])
        );
        changes.forget().unwrap();
        seeddesk_atomic_file::write(&part, b"first second").unwrap();
        // The nested file itself wakes the monitor; no flat entry changed.
        assert!(changes.wait(&seeddesk_wait::Now).unwrap());
        let grown = download_sizes(&sync, Some(&changes)).unwrap();
        assert_eq!(grown[Path::new("download-fixture/core.db.part")], 12);
        std::fs::rename(&part, sync.join("core.db")).unwrap();
        std::fs::remove_dir(&download).unwrap();
        assert_eq!(
            download_sizes(&sync, None).unwrap(),
            BTreeMap::from([(PathBuf::from("core.db"), 12)])
        );

        let outside = home.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        seeddesk_atomic_file::write(outside.join("foreign.db"), b"not a private download").unwrap();
        for target in [&outside, &outside.join("foreign.db")] {
            let link = sync.join("foreign");
            std::os::unix::fs::symlink(target, &link).unwrap();
            let error = download_sizes(&sync, None).unwrap_err();
            assert!(matches!(
                error.downcast_ref::<UpdateStep>(),
                Some(UpdateStep::DownloadMeasure)
            ));
            std::fs::remove_file(link).unwrap();
        }
        std::fs::create_dir(&download).unwrap();
        std::os::unix::fs::symlink(outside.join("foreign.db"), download.join("foreign")).unwrap();
        assert!(download_sizes(&sync, None).is_err());
        std::fs::remove_file(download.join("foreign")).unwrap();
        std::fs::create_dir(download.join("deeper")).unwrap();
        assert!(download_sizes(&sync, None).is_err());
    }

    #[test]
    fn held_installed_dependencies_are_present_and_still_version_checked() {
        for status in ["ii ", "hi ", "iiR", "hiR"] {
            for (comparison, present) in [(Some(0), true), (Some(1), false)] {
                let mut compared = false;
                let found = Backend::Dpkg
                    .satisfied_dependencies_by(&[("pam", Some("1.4"))], |tool, args| {
                        if tool == "/usr/bin/dpkg-query" {
                            ok_out(format!("pam:amd64\t{status}\t1.7\n"))
                        } else {
                            assert_eq!(tool, "/usr/bin/dpkg");
                            assert_eq!(args, ["--compare-versions", "1.7", "ge", "1.4"]);
                            compared = true;
                            probe(comparison, "", "")
                        }
                    })
                    .unwrap();
                assert!(compared);
                assert_eq!(found.contains("pam"), present);
            }
        }
        for status in ["rc ", "hu ", "iU "] {
            assert!(Dpkg.versions(&format!("pam\t{status}\t1.7\n")).is_empty());
        }
    }

    #[test]
    fn repository_availability_reads_apt_cache_candidates_and_checks_minima() {
        let policy = "gcc:\n  Installed: (none)\n  Candidate: 4:14.2.0-1ubuntu1\n  Version table:\n     4:14.2.0-1ubuntu1 500\n        500 http://archive.ubuntu.com/ubuntu resolute/main amd64 Packages\nmail-transport-agent:\n  Installed: (none)\n  Candidate: (none)\n  Version table:\nlibzxing-dev:\n  Installed: (none)\n  Candidate: 2.1.0-1\n  Version table:\ngcc:i386:\n  Candidate: 9\n";
        for (comparison, zxing) in [(Some(0), true), (Some(1), false)] {
            let mut asked = Vec::new();
            let offered = Backend::Dpkg
                .available_dependencies_by(
                    &[
                        ("gcc", None),
                        ("mail-transport-agent", None),
                        ("libzxing-dev", Some("2.2.1")),
                        ("missing", None),
                        ("gcc", None),
                    ],
                    |tool, args| {
                        asked.push((tool.to_owned(), args.join(" ")));
                        if tool == "/usr/bin/apt-cache" {
                            probe(
                                Some(0),
                                policy,
                                "W: Target Packages is configured multiple times\n",
                            )
                        } else {
                            assert_eq!(tool, "/usr/bin/dpkg");
                            assert_eq!(args, ["--compare-versions", "2.1.0-1", "ge", "2.2.1"]);
                            probe(comparison, "", "")
                        }
                    },
                )
                .unwrap();
            assert_eq!(
                asked[0],
                (
                    "/usr/bin/apt-cache".to_owned(),
                    "policy gcc mail-transport-agent libzxing-dev missing".to_owned()
                )
            );
            let mut expected = BTreeSet::from(["gcc".to_owned()]);
            if zxing {
                expected.insert("libzxing-dev".to_owned());
            }
            assert_eq!(offered, expected);
        }
        let failed = Backend::Dpkg.available_dependencies_by(&[("gcc", None)], |_, _| {
            probe(Some(100), "", "E: lists are locked")
        });
        assert!(format!("{:#}", failed.unwrap_err()).contains("lists are locked"));
        assert!(Backend::Dpkg
            .available_dependencies_by(&[("-o", None)], |_, _| unreachable!())
            .is_err());
        let rolling = Backend::Pacman.available_dependencies_by(&[("gcc", None)], |_, _| {
            unreachable!("Arch has no unvalidated release to ask about")
        });
        assert!(format!("{:#}", rolling.unwrap_err()).contains("rolling release"));
        assert!(Backend::Dpkg
            .repository_refresh_advice()
            .contains("sudo apt update"));
    }

    #[test]
    fn dependency_tests_accept_versioned_providers_and_only_exact_missing_replies() {
        let deps = [("ffmpeg", Some("8")), ("mesa", None)];
        let warning = "warning: config file /etc/pacman.conf, line 9: directive 'OldOption' in section 'options' not recognized.\n";
        for (code, output, stderr, present) in [
            (Some(0), "", "", vec!["ffmpeg", "mesa"]),
            (Some(0), "", warning, vec!["ffmpeg", "mesa"]),
            (Some(127), "ffmpeg>=8\n", warning, vec!["mesa"]),
            (Some(127), "ffmpeg>=8\nmesa\n", "", vec![]),
        ] {
            let found = Backend::Pacman
                .satisfied_dependencies_by(&deps, |tool, args| {
                    assert_eq!(tool, "/usr/bin/pacman");
                    assert_eq!(args, ["-T", "--", "ffmpeg>=8", "mesa"]);
                    probe(code, output, stderr)
                })
                .unwrap();
            assert_eq!(found, present.into_iter().map(str::to_owned).collect());
        }
        for (code, output, stderr) in [
            (Some(1), "", ""),
            (Some(127), "", ""),
            (Some(0), "mesa\n", ""),
            (Some(127), "foreign\n", ""),
            (Some(0), "", "warning: unknown problem\n"),
            (Some(127), "mesa\nmesa\n", ""),
        ] {
            assert!(Backend::Pacman
                .satisfied_dependencies_by(&deps, |_, _| probe(code, output, stderr))
                .is_err());
        }
    }

    /// An upgrade apt defers while its release is phased in is not listed; an
    /// apt that does not know how to say so lists every upgrade instead.
    #[test]
    fn apt_update_scans_leave_out_upgrades_deferred_by_phasing() {
        const FULL: &str = "Listing...\n\
            curl/noble-updates 2.0 amd64 [upgradable from: 1.0]\n\
            openssl/noble-updates 2.0 amd64 [upgradable from: 1.0]\n";
        let scan = |knows_pattern: bool, working: bool| {
            let mut asked = Vec::new();
            let names = Backend::Dpkg
                .scan_updates_by(|tool, arguments| {
                    assert_eq!(tool, "/usr/bin/apt");
                    let filtered = arguments.last() == Some(&"?not(?phasing)");
                    assert!(arguments.contains(&"--upgradable"));
                    asked.push(filtered);
                    let output = if filtered { "Listing...\n" } else { FULL };
                    let success = working && (knows_pattern || !filtered);
                    probe(Some(if success { 0 } else { 100 }), output, "")
                })
                .map(|updates| {
                    updates
                        .into_iter()
                        .map(|update| update.package)
                        .collect::<Vec<_>>()
                });
            (asked, names)
        };
        let (asked, names) = scan(true, true);
        assert_eq!(asked, [true]);
        assert!(names.unwrap().is_empty());
        let (asked, names) = scan(false, true);
        assert_eq!(asked, [true, false]);
        assert_eq!(names.unwrap(), ["curl", "openssl"]);
        assert!(scan(true, false).1.is_err());
    }

    fn apt_lists_option(command: &UpdateCommand<'_>) -> Option<PathBuf> {
        command
            .arguments
            .iter()
            .find_map(|arg| arg.strip_prefix("Dir::State::Lists="))
            .map(PathBuf::from)
    }

    fn set_dir_mtime(path: &Path, seconds_since_epoch: i64) {
        use std::os::unix::ffi::OsStrExt;
        let cpath = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let ts = libc::timespec {
            tv_sec: seconds_since_epoch,
            tv_nsec: 0,
        };
        let times = [ts, ts];
        // SAFETY: NUL-terminated path and two valid timespec entries.
        assert_eq!(
            unsafe { libc::utimensat(libc::AT_FDCWD, cpath.as_ptr(), times.as_ptr(), 0) },
            0,
            "utimensat failed: {}",
            std::io::Error::last_os_error()
        );
    }

    #[test]
    fn apt_private_updates_reuse_lists_and_refresh_only_on_the_hour() {
        use std::os::unix::fs::PermissionsExt;
        seeddesk_test_seal::seal_test!();
        let scan = Backend::Dpkg.update_scan();
        assert!(scan.background);
        assert_eq!(scan.refresh_program, Some("/usr/bin/apt-get"));
        assert!(Dpkg.refresh_result(Some(0), "", "W: harmless\n").is_ok());
        assert!(Dpkg
            .refresh_result(
                Some(0),
                "",
                "W: Target Packages (main/binary-amd64/Packages) is configured multiple times in a.list:1 and b.list:4\n",
            )
            .is_ok());
        assert!(Dpkg
            .refresh_result(
                Some(0),
                "",
                "W: Failed to fetch https://mirror.example/InRelease  Could not resolve 'mirror.example'\n\
                 W: Some index files failed to download. They have been ignored, or old ones used instead.\n",
            )
            .is_err());
        assert!(Dpkg
            .refresh_result(
                Some(0),
                "",
                "W: Some index files failed to download. They have been ignored, or old ones used instead.\n",
            )
            .is_err());
        assert!(Dpkg
            .refresh_result(Some(0), "", "E: Repository is not signed.\n")
            .is_err());
        assert!(Dpkg
            .refresh_result(Some(100), "", "E: Failed to fetch\n")
            .is_err());

        let home = tempfile::tempdir().unwrap();
        update_clock(home.path());
        let cache = home.path().join("cache");
        let live = cache.join("seeddesk/package-updates/apt");
        let preserved_mtime = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let mut refreshed = Vec::new();
        let mut queried = Vec::new();
        for now in [10_000, 10_003, 10_300, 13_599, 13_600] {
            let updates = Dpkg
                .scan_updates_with_host_lists(Some(&cache), None, now, true, &mut |command| {
                    if command.program == "/usr/bin/apt-get" {
                        assert_eq!(command.arguments.first().map(String::as_str), Some("-qq"));
                        assert_eq!(command.arguments.last().map(String::as_str), Some("update"));
                        assert_eq!(command.timeout, Some(REFRESH_TOTAL_TIMEOUT));
                        assert!(command.lease.is_some());
                        assert!(command.optional_tools.is_empty());
                        let config = command
                            .arguments
                            .windows(2)
                            .find_map(|pair| (pair[0] == "-c").then_some(&pair[1]))
                            .unwrap();
                        let config_text = std::fs::read_to_string(config).unwrap();
                        assert!(config_text.contains("#clear APT::Update::Post-Invoke-Success;"));
                        assert!(config_text.contains("Acquire::Languages \"none\";"));
                        assert!(config_text.contains("APT::Update::Error-Mode \"any\";"));
                        let lists = apt_lists_option(command).unwrap();
                        assert_eq!(command.progress.as_deref(), Some(lists.as_path()));
                        refreshed.push(now);
                        let index = lists.join("fixture_Packages");
                        if refreshed.len() == 1 {
                            seeddesk_atomic_file::write(&index, "downloaded once").unwrap();
                            File::open(&index)
                                .unwrap()
                                .set_times(std::fs::FileTimes::new().set_modified(preserved_mtime))
                                .unwrap();
                            // Simulate apt-get leaving a lock and a relaxed auxfiles dir.
                            seeddesk_atomic_file::write(lists.join("lock"), "").unwrap();
                            std::fs::set_permissions(
                                lists.join("auxfiles"),
                                std::fs::Permissions::from_mode(0o755),
                            )
                            .unwrap();
                        } else {
                            assert_eq!(std::fs::read_to_string(&index).unwrap(), "downloaded once");
                            assert_eq!(
                                std::fs::metadata(&index).unwrap().modified().unwrap(),
                                preserved_mtime
                            );
                            assert!(!lists.join("lock").exists());
                        }
                        ok_out("")
                    } else {
                        assert_eq!(command.program, "/usr/bin/apt");
                        assert_eq!(command.timeout, Some(APT_QUERY_TIMEOUT));
                        assert!(command.lease.is_none());
                        let lists = apt_lists_option(command).unwrap();
                        assert!(lists.starts_with(&live));
                        assert!(command
                            .arguments
                            .windows(2)
                            .any(|pair| pair == ["-o", "Dir::Cache::pkgcache="]));
                        assert!(command
                            .arguments
                            .windows(2)
                            .any(|pair| pair == ["-o", "Dir::Cache::srcpkgcache="]));
                        assert_eq!(
                            command.arguments.last().map(String::as_str),
                            Some("?not(?phasing)")
                        );
                        queried.push(lists);
                        ok_out("curl/noble-updates 2.0 amd64 [upgradable from: 1.0]\n")
                    }
                })
                .unwrap();
            assert!(updates.resolves_absence);
            assert_eq!(updates.len(), 1);
            assert_eq!(updates[0].notice_source, "");
            assert!(
                !live.join("refresh").exists(),
                "staging copy was cleaned up"
            );
            assert!(!live.join("lists/lock").exists());
            assert_eq!(
                std::fs::metadata(live.join("lists/auxfiles"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        assert_eq!(refreshed, [10_000, 13_600]);
        assert_eq!(queried.len(), 7);
    }

    #[test]
    fn apt_first_answer_never_downloads_and_failed_refreshes_keep_good_lists_and_back_off() {
        seeddesk_test_seal::seal_test!();
        let home = tempfile::tempdir().unwrap();
        update_clock(home.path());
        let live = home.path().join("seeddesk/package-updates/apt");
        let first = Dpkg
            .scan_updates_with_host_lists(Some(home.path()), None, 10_000, false, &mut |command| {
                assert_eq!(command.program, "/usr/bin/apt");
                assert!(apt_lists_option(command).is_none());
                ok_out("curl/noble-updates 2.0 amd64 [upgradable from: 1.0]\n")
            })
            .unwrap();
        assert!(!first.resolves_absence);
        assert_eq!(
            first[0].notice_source,
            "downloaded system package lists; updates may be missing"
        );

        let mut attempts = Vec::new();
        for (now, allow_refresh, fail_refresh) in [
            (10_000, true, false),
            (10_001, false, false),
            (13_600, false, false),
            (13_600, true, true),
            (13_601, true, true),
            (14_499, true, true),
            (14_500, true, true),
        ] {
            let answer = Dpkg
                .scan_updates_with_host_lists(
                    Some(home.path()),
                    None,
                    now,
                    allow_refresh,
                    &mut |command| {
                        if command.program == "/usr/bin/apt-get" {
                            attempts.push(now);
                            let lists = apt_lists_option(command).unwrap();
                            seeddesk_atomic_file::write(
                                lists.join("fixture_Packages"),
                                if fail_refresh { "partial" } else { "good" },
                            )
                            .unwrap();
                            if fail_refresh {
                                return probe(
                                    Some(100),
                                    "",
                                    "E: Failed to fetch https://private.example/Packages\n\
                                     E: Some index files failed to download.\n",
                                );
                            }
                            return ok_out("");
                        }
                        let lists = apt_lists_option(command).unwrap();
                        if now >= 13_600 {
                            assert_eq!(lists, live.join("lists"));
                            assert_eq!(
                                std::fs::read_to_string(lists.join("fixture_Packages")).unwrap(),
                                "good"
                            );
                        }
                        ok_out("curl/noble-updates 2.0 amd64 [upgradable from: 1.0]\n")
                    },
                )
                .unwrap();
            assert!(!live.join("refresh").exists());
            let expected_fresh = now < 13_600;
            assert_eq!(answer.resolves_absence, expected_fresh, "now={now}");
            let expected_source = if expected_fresh {
                ""
            } else if fail_refresh {
                "saved package lists; the latest download failed"
            } else {
                "saved package lists; may be out of date"
            };
            assert_eq!(answer[0].notice_source, expected_source, "now={now}");
        }
        assert_eq!(attempts, [10_000, 13_600, 14_500]);

        // An initial failure with no prior saved lists falls back to host lists and backs off,
        // including an exit-0 warning-only fetch failure from older apt releases.
        let empty = tempfile::tempdir().unwrap();
        let mut initial_attempts = Vec::new();
        for (now, reply) in [
            (
                10_000,
                (
                    Some(0),
                    "",
                    "W: Failed to fetch https://mirror.example/InRelease  Could not resolve 'mirror.example'\n\
                     W: Some index files failed to download. They have been ignored, or old ones used instead.\n",
                ),
            ),
            (10_005, (Some(100), "", "E: unused during backoff\n")),
            (10_899, (Some(100), "", "E: unused during backoff\n")),
            (
                10_900,
                (Some(100), "", "E: Temporary failure resolving 'mirror'\n"),
            ),
        ] {
            let answer = Dpkg
                .scan_updates_with_host_lists(Some(empty.path()), None, now, true, &mut |command| {
                    if command.program == "/usr/bin/apt-get" {
                        initial_attempts.push(now);
                        let lists = apt_lists_option(command).unwrap();
                        seeddesk_atomic_file::write(lists.join("stale_Packages"), "partial")
                            .unwrap();
                        return probe(reply.0, reply.1, reply.2);
                    }
                    assert!(apt_lists_option(command).is_none());
                    ok_out("curl/noble-updates 2.0 amd64 [upgradable from: 1.0]\n")
                })
                .unwrap();
            assert!(!answer.resolves_absence);
            assert!(!empty
                .path()
                .join("seeddesk/package-updates/apt/lists/stale_Packages")
                .exists());
            assert_eq!(
                answer[0].notice_source,
                "downloaded system package lists; the latest download failed"
            );
        }
        assert_eq!(initial_attempts, [10_000, 10_900]);
    }

    #[test]
    fn apt_private_contention_unsafe_caches_and_diagnostics_stay_safe() {
        let home = tempfile::tempdir().unwrap();
        let cache = home.path().join("cache");
        let private = private_apt_database(&cache).unwrap().unwrap();
        let database = private.path.clone();
        drop(private);

        let held = lock_cache(&database);
        let contended = Dpkg
            .scan_updates_with_host_lists(Some(&cache), None, 10_000, true, &mut |command| {
                assert_eq!(command.program, "/usr/bin/apt");
                assert!(apt_lists_option(command).is_none());
                ok_out("curl/noble-updates 2.0 amd64 [upgradable from: 1.0]\n")
            })
            .unwrap();
        assert!(!contended.resolves_absence);
        assert_eq!(
            contended[0].notice_source,
            "downloaded system package lists; a newer list is still downloading"
        );
        drop(held);

        let outside = home.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        seeddesk_atomic_file::write(outside.join("secret"), "private").unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), database.join("lists/link")).unwrap();
        let refused = Dpkg
            .scan_updates_with_host_lists(Some(&cache), None, 10_000, true, &mut |command| {
                assert_eq!(command.program, "/usr/bin/apt");
                assert!(apt_lists_option(command).is_none());
                ok_out("curl/noble-updates 2.0 amd64 [upgradable from: 1.0]\n")
            })
            .unwrap();
        assert!(!refused.resolves_absence);
        assert_eq!(
            refused[0].notice_source,
            "downloaded system package lists; SeedDesk could not use its saved list"
        );
        std::fs::remove_file(database.join("lists/link")).unwrap();

        std::fs::create_dir(database.join("lists/unexpected")).unwrap();
        assert!(private_apt_database(&cache).is_err());
        std::fs::remove_dir(database.join("lists/unexpected")).unwrap();

        let mut diagnostic = UpdateFailureDiagnostic::new("validate_refresh", "apt-get");
        let reply = (
            Some(100),
            String::new(),
            "E: Failed to fetch https://private.example/secret-repo/Packages  Temporary failure resolving 'private.example'\n\
             E: Some index files failed to download.\n"
                .to_owned(),
        );
        diagnostic.reply(&reply);
        let error = Dpkg
            .refresh_result(reply.0, &reply.1, &reply.2)
            .unwrap_err();
        let record = diagnostic.record(&error);
        assert!(record.contains("Some index files failed to download"));
        assert!(!record.contains("private.example"));
        assert!(!record.contains("secret-repo"));
    }

    #[test]
    fn apt_scans_use_newer_nonempty_host_lists_without_hiding_updates() {
        let home = tempfile::tempdir().unwrap();
        let cache = home.path().join("cache");
        let host_lists = home.path().join("host-lists");
        std::fs::create_dir(&host_lists).unwrap();

        let now = crate::clock::wall_since_epoch().as_secs();
        let _ = Dpkg
            .scan_updates_with_host_lists(Some(&cache), None, now, true, &mut |command| {
                if command.program == "/usr/bin/apt-get" {
                    let lists = apt_lists_option(command).unwrap();
                    seeddesk_atomic_file::write(lists.join("fixture_Packages"), "old").unwrap();
                    return ok_out("");
                }
                ok_out("curl/noble-updates 2.0 amd64 [upgradable from: 1.0]\n")
            })
            .unwrap();
        let live_lists = cache.join("seeddesk/package-updates/apt/lists");
        let real_now = now as i64;
        set_dir_mtime(&live_lists, real_now - 120);

        seeddesk_atomic_file::write(host_lists.join("lock"), "").unwrap();
        set_dir_mtime(&host_lists, real_now - 30);
        let empty_host = Dpkg
            .scan_updates_with_host_lists(
                Some(&cache),
                Some(&host_lists),
                now + 10,
                false,
                &mut |command| {
                    assert_eq!(apt_lists_option(command), Some(live_lists.clone()));
                    ok_out("curl/noble-updates 2.0 amd64 [upgradable from: 1.0]\n")
                },
            )
            .unwrap();
        assert!(empty_host.resolves_absence);
        assert_eq!(empty_host[0].package, "curl");

        seeddesk_atomic_file::write(host_lists.join("archive_Packages"), "newer").unwrap();
        set_dir_mtime(&host_lists, real_now + 3600);
        let skewed_host = Dpkg
            .scan_updates_with_host_lists(
                Some(&cache),
                Some(&host_lists),
                now + 10,
                false,
                &mut |command| {
                    assert_eq!(apt_lists_option(command), Some(live_lists.clone()));
                    ok_out("curl/noble-updates 2.0 amd64 [upgradable from: 1.0]\n")
                },
            )
            .unwrap();
        assert!(skewed_host.resolves_absence);

        set_dir_mtime(&host_lists, real_now - 30);
        let newer_host = Dpkg
            .scan_updates_with_host_lists(
                Some(&cache),
                Some(&host_lists),
                now + 10,
                false,
                &mut |command| {
                    assert!(apt_lists_option(command).is_none());
                    ok_out("openssl/noble-updates 3.0 amd64 [upgradable from: 2.0]\n")
                },
            )
            .unwrap();
        assert!(newer_host.resolves_absence);
        assert_eq!(newer_host[0].package, "openssl");
        assert_eq!(newer_host[0].notice_source, "");

        set_dir_mtime(&host_lists, real_now - 240);
        let older_host = Dpkg
            .scan_updates_with_host_lists(
                Some(&cache),
                Some(&host_lists),
                now + 10,
                false,
                &mut |command| {
                    assert_eq!(apt_lists_option(command), Some(live_lists.clone()));
                    ok_out("curl/noble-updates 2.0 amd64 [upgradable from: 1.0]\n")
                },
            )
            .unwrap();
        assert!(older_host.resolves_absence);
        assert_eq!(older_host[0].package, "curl");
    }

    #[test]
    fn update_parser_keeps_ignored_packages_and_refuses_unknown_diagnostics() {
        let rows = Backend::Pacman
            .parse_updates(Some(0), "mesa 25.0-1 -> 25.1-1 [ignored]\n", "")
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].held);
        assert_eq!(rows[0].available, "25.1-1");
        assert!(Backend::Pacman
            .parse_updates(Some(1), "", "")
            .unwrap()
            .is_empty());
        assert!(Backend::Pacman
            .parse_updates(Some(0), "mesa 1 -> 2 [unknown]", "")
            .is_err());
        assert!(Backend::Pacman
            .parse_updates(Some(0), "", "warning: unknown problem")
            .is_err());
        let scan = Backend::Pacman.update_scan();
        assert_eq!(scan.refresh_program, Some("/usr/bin/checkupdates"));
        assert!(Pacman.refresh_result(Some(2), "", "").is_ok());
        assert!(Pacman.refresh_result(Some(1), "", "").is_err());
        assert!(Pacman.refresh_result(Some(2), "unexpected", "").is_err());
        assert!(Pacman
            .refresh_result(Some(0), "", "warning: unknown problem")
            .is_err());
        assert!(!scan.arguments.contains(&"-Sy"));
    }

    #[test]
    fn private_updates_reuse_databases_and_refresh_only_on_the_hour() {
        seeddesk_test_seal::seal_test!();
        let home = tempfile::tempdir().unwrap();
        update_clock(home.path());
        let cache = home.path().join("cache");
        let mut refreshed = Vec::new();
        let mut queried = Vec::new();
        for now in [10_000, 10_003, 10_300, 13_599, 13_600] {
            let updates = Pacman
                .scan_updates(Some(&cache), now, true, &mut |command| {
                    assert!(!command.arguments.iter().any(|arg| arg.contains("-Sy")));
                    if is_pacman_refresh(command) {
                        assert_eq!(command.arguments, ["--nocolor"]);
                        assert_eq!(command.timeout, Some(REFRESH_TOTAL_TIMEOUT));
                        let database = command.database.as_ref().unwrap();
                        refreshed.push((now, database.clone()));
                        // A cached sync database survives every query and refresh.
                        let index = database.join("sync/fixture.db");
                        if refreshed.len() == 1 {
                            seeddesk_atomic_file::write(index, "downloaded once").unwrap();
                        } else {
                            assert_eq!(std::fs::read_to_string(index).unwrap(), "downloaded once");
                        }
                        probe(Some(2), "", "")
                    } else {
                        assert_eq!(command.timeout, Some(QUERY_TIMEOUT));
                        let database = command.database.as_ref().unwrap();
                        assert!(command
                            .arguments
                            .ends_with(&["--dbpath".to_owned(), database.display().to_string()]));
                        assert_eq!(
                            std::fs::read_link(database.join("local")).unwrap(),
                            Path::new(Backend::Pacman.database().path)
                        );
                        queried.push(database.clone());
                        ok_out("mesa 1-1 -> 2-1 [ignored]\n")
                    }
                })
                .unwrap();
            assert!(updates[0].held);
            assert_eq!(
                updates[0].notice_source,
                "package lists checked within the last hour"
            );
        }
        assert_eq!(
            refreshed.iter().map(|(now, _)| *now).collect::<Vec<_>>(),
            [10_000, 13_600]
        );
        assert_eq!(queried.len(), 7);
        let live = refreshed[0].1.parent().unwrap();
        assert!(queried
            .iter()
            .all(|path| path == live || path == &refreshed[0].1));
    }

    #[test]
    fn private_refresh_contention_never_writes_and_a_killed_holder_is_recovered() {
        seeddesk_test_seal::seal_test!();
        use crate::lock_diagnostics::{read_lock_context, CrossProcessLockPurpose};
        let home = tempfile::tempdir().unwrap();
        let cache = home.path().join("cache");
        let private = private_update_database(&cache).unwrap().unwrap();
        let database = private.path.clone();
        let record = read_lock_context(private.lock.as_ref().unwrap().file())
            .unwrap()
            .unwrap();
        assert_eq!(record.purpose, CrossProcessLockPurpose::PackageUpdateCache);
        drop(private);

        // A fixture holder takes the lock blocking, so seeded contention never
        // turns the fixture itself into the fallback we are trying to test.
        let held = lock_cache(&database);
        let stale = database.join("db.lck");
        seeddesk_atomic_file::write(&stale, "live private refresh").unwrap();
        let mut host_queries = 0;
        let mut fallback = |command: &UpdateCommand<'_>| {
            assert_eq!(command.program, Pacman.update_scan().program);
            assert!(command.database.is_none());
            assert_eq!(
                std::fs::read_to_string(&stale).unwrap(),
                "live private refresh"
            );
            assert!(!database.join(".refresh.json").exists());
            host_queries += 1;
            ok_out("mesa 1 -> 2\n")
        };
        let updates = Pacman
            .scan_updates(Some(&cache), 10_000, true, &mut fallback)
            .unwrap();
        assert_eq!(
            updates[0].notice_source,
            "downloaded system package lists; a newer list is still downloading"
        );
        drop(held);

        // Exercise the production descriptor handoff, rather than having
        // flock(1) stand in for a helper which never inherited it in production.
        let mut private = private_update_database(&cache).unwrap().unwrap();
        seeddesk_atomic_file::write(&stale, "live private refresh").unwrap();
        let ready = home.path().join("ready");
        let changes = seeddesk_wait::Changes::of(home.path()).unwrap();
        let mut generation = Command::new("/bin/sh");
        generation.args(["-c",
            "/usr/bin/setsid /bin/sh -c 'echo $$ > \"$1.new\"; mv \"$1.new\" \"$1\"; exec sleep infinity' fixture \"$1\" & wait",
            "generation"]).arg(&ready).stdin(Stdio::null()).process_group(0);
        inherit_update_lease(&mut generation, private.lease());
        let mut generation = UpdateChild(generation.spawn().unwrap());
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
        let guard = || seeddesk_test_seal::hang_guard::remaining(deadline);
        assert!(changes.wait_until(&guard, || ready.is_file()).unwrap());
        let pid: u32 = std::fs::read_to_string(&ready)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let helper = seeddesk_wait::Process::pin(pid).unwrap().unwrap();
        struct HelperCleanup(u32);
        impl Drop for HelperCleanup {
            fn drop(&mut self) {
                // SAFETY: this is the separate fixture helper's group.
                unsafe {
                    libc::kill(-(self.0 as i32), libc::SIGKILL);
                }
            }
        }
        let cleanup = HelperCleanup(pid);
        // Kill the generation alone while its independently grouped helper
        // still downloads. Closing our copy models the dead generation's fd.
        generation.0.kill().unwrap();
        generation.0.wait().unwrap();
        drop(private);
        assert!(!helper.ended().unwrap());
        let updates = Pacman
            .scan_updates(Some(&cache), 10_000, true, &mut fallback)
            .unwrap();
        assert!(!updates.resolves_absence);
        assert_eq!(host_queries, 2);
        assert_eq!(
            std::fs::read_to_string(&stale).unwrap(),
            "live private refresh"
        );
        drop(cleanup);
        assert!(helper.wait(&guard).unwrap());
        drop(generation);
        assert!(
            seeddesk_wait::lock_free(&database.join(".seeddesk.lock"), &guard).unwrap(),
            "the refresh helper kept its cache lease after exiting"
        );

        let updates = Pacman
            .scan_updates(Some(&cache), 10_000, true, &mut |command| {
                assert!(
                    !stale.exists(),
                    "a killed private refresh left its lock behind"
                );
                assert!(command
                    .database
                    .as_ref()
                    .is_some_and(|path| path == &database || path == &database.join("refresh")));
                if is_pacman_refresh(command) {
                    probe(Some(2), "", "")
                } else {
                    ok_out("mesa 1 -> 2\n")
                }
            })
            .unwrap();
        assert_eq!(
            updates[0].notice_source,
            "package lists checked within the last hour"
        );
    }

    #[test]
    fn failed_refreshes_fall_back_and_back_off_across_restarts() {
        seeddesk_test_seal::seal_test!();
        let home = tempfile::tempdir().unwrap();
        update_clock(home.path());
        let mut attempts = Vec::new();
        for now in [10_000, 10_003, 10_899, 10_900, 12_699, 12_700] {
            let updates = Pacman
                .scan_updates(Some(home.path()), now, true, &mut |command| {
                    if is_pacman_refresh(command) {
                        attempts.push(now);
                        // Offline, missing fakeroot and watchdog failure share the
                        // same fallback; another invocation reloads the schedule.
                        anyhow::bail!("fixture refresh unavailable")
                    }
                    assert_eq!(command.database, None);
                    assert_eq!(command.arguments, ["-Qu", "--color", "never"]);
                    ok_out("mesa 1-1 -> 2-1\n")
                })
                .unwrap();
            assert_eq!(
                updates[0].notice_source,
                "downloaded system package lists; the latest download failed"
            );
        }
        assert_eq!(attempts, [10_000, 10_900, 12_700]);
        let mut schedule = RefreshSchedule::default();
        for _ in 0..20 {
            schedule.completed(10_000, false);
        }
        assert_eq!(schedule.next_refresh, 10_000 + MAX_FAILURE_BACKOFF);
        schedule.completed(10_000, true);
        assert_eq!(schedule.failures, 0);
        assert_eq!(schedule.next_refresh, 10_000 + REFRESH_INTERVAL);
    }

    #[test]
    fn private_query_failures_and_unsafe_caches_use_host_indexes() {
        let home = tempfile::tempdir().unwrap();
        for reply in [
            (Some(1), "", "offline"),
            (Some(0), "bad row", ""),
            (Some(2), "", ""),
        ] {
            let cache = tempfile::tempdir_in(home.path()).unwrap();
            let updates = Pacman
                .scan_updates(Some(cache.path()), 10_000, true, &mut |command| {
                    if is_pacman_refresh(command) {
                        return probe(reply.0, reply.1, reply.2);
                    }
                    if command.database.is_some() {
                        anyhow::bail!("fixture private query failed");
                    }
                    ok_out("mesa 1-1 -> 2-1\n")
                })
                .unwrap();
            assert!(updates[0]
                .notice_source
                .contains("downloaded system package lists"));
        }
        let system = home.path().join("system");
        std::fs::create_dir(&system).unwrap();
        let cache = home.path().join("unsafe");
        std::fs::create_dir(&cache).unwrap();
        std::os::unix::fs::symlink(&system, cache.join("seeddesk")).unwrap();
        for cache in [&cache, &cache.join("")] {
            let updates = Pacman
                .scan_updates(Some(cache), 10_000, true, &mut |command| {
                    assert_eq!(
                        command.database, None,
                        "no refresh may follow a cache symlink"
                    );
                    ok_out("mesa 1-1 -> 2-1\n")
                })
                .unwrap();
            assert!(updates[0]
                .notice_source
                .contains("could not use its saved list"));
        }
        assert_eq!(std::fs::read_dir(system).unwrap().count(), 0);
    }

    #[test]
    fn stalled_update_helpers_are_retired_on_the_manual_clock() {
        seeddesk_test_seal::seal_test!();
        let home = tempfile::tempdir().unwrap();
        let clock = update_clock(home.path());
        let ready = home.path().join("ready");
        let changes = seeddesk_wait::Changes::of(home.path()).unwrap();
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "trap 'echo cleaned > \"$2.new\"; mv \"$2.new\" \"$2\"; exit 0' TERM; sleep infinity & echo $! > \"$1.new\"; mv \"$1.new\" \"$1\"; wait",
                "fixture",
            ])
            .arg(&ready)
            .stdin(Stdio::null());
        command.arg(home.path().join("cleaned"));
        let (finished, result) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = finished.send(capture_update_output(command, QUERY_TIMEOUT, None, None));
        });
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
        let guard = || seeddesk_test_seal::hang_guard::remaining(deadline);
        assert!(changes.wait_until(&guard, || ready.is_file()).unwrap());
        let helper: u32 = std::fs::read_to_string(&ready)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let process = seeddesk_wait::Process::pin(helper).unwrap().unwrap();
        assert!(clock.still_waiting(UPDATE_COMMAND_WAIT, &guard));
        clock.advance(QUERY_TIMEOUT - Duration::from_secs(1));
        assert!(clock.still_waiting(UPDATE_COMMAND_WAIT, &guard));
        clock.advance(Duration::from_secs(1));
        assert!(
            changes
                .wait_until(&guard, || home.path().join("cleaned").is_file())
                .unwrap(),
            "the TERM trap did not run its cleanup"
        );
        // The shell may already have exited; advancing the grace also releases
        // the group cleanup when a killed descendant has not yet been reaped.
        clock.advance(CLEANUP_GRACE * 2);
        let outcome = result.recv_timeout(guard().unwrap()).unwrap();
        assert!(outcome.unwrap_err().to_string().contains("timed out"));
        assert!(
            process.wait(&guard).unwrap(),
            "a timed-out download left its helper alive"
        );
        worker.join().unwrap();
    }

    #[test]
    fn first_cached_answers_never_download_and_failed_refreshes_keep_good_lists() {
        seeddesk_test_seal::seal_test!();
        let home = tempfile::tempdir().unwrap();
        update_clock(home.path());
        let live = home.path().join("seeddesk/package-updates/pacman");
        let first = Pacman
            .scan_updates(Some(home.path()), 10_000, false, &mut |command| {
                assert_eq!(command.program, Pacman.update_scan().program);
                assert!(command.database.is_none());
                probe(Some(1), "", "")
            })
            .unwrap();
        assert!(!first.resolves_absence);
        let mut attempts = 0;
        for now in [10_000, 10_001, 13_600, 13_601] {
            let answer = Pacman
                .scan_updates(Some(home.path()), now, now != 10_001, &mut |command| {
                    if is_pacman_refresh(command) {
                        attempts += 1;
                        assert!(
                            command.lease.is_some(),
                            "the download must inherit the cache lease"
                        );
                        let staged = command.database.as_ref().unwrap().join("sync/fixture.db");
                        seeddesk_atomic_file::write(
                            staged,
                            if attempts == 1 { "good" } else { "partial" },
                        )
                        .unwrap();
                        if attempts == 2 {
                            anyhow::bail!("offline halfway through the download");
                        }
                        return probe(Some(2), "", "");
                    }
                    assert!(command.database.is_some());
                    if now >= 13_600 {
                        assert_eq!(command.database.as_ref(), Some(&live));
                        assert_eq!(
                            std::fs::read_to_string(live.join("sync/fixture.db")).unwrap(),
                            "good"
                        );
                    }
                    ok_out("mesa 1 -> 2\n")
                })
                .unwrap();
            assert_eq!(answer.resolves_absence, now < 13_600);
            assert_eq!(
                answer[0].notice_source,
                if now < 13_600 {
                    "package lists checked within the last hour"
                } else {
                    "saved package lists; may be out of date"
                }
            );
        }
        assert_eq!(attempts, 2);
    }

    #[test]
    fn missing_optional_refresh_tools_name_the_package_through_backoff() {
        for (missing, package) in [
            (RefreshFailure::Checkupdates, "pacman-contrib"),
            (RefreshFailure::Fakeroot, "fakeroot"),
        ] {
            let home = tempfile::tempdir().unwrap();
            let mut attempts = 0;
            for now in [10_000, 10_003] {
                let updates = Pacman
                    .scan_updates(Some(home.path()), now, true, &mut |command| {
                        if command.progress.is_some() {
                            attempts += 1;
                            return Err(MissingRefreshTool(missing).into());
                        }
                        assert!(command.database.is_none());
                        ok_out("mesa 1 -> 2\n")
                    })
                    .unwrap();
                assert!(updates[0]
                    .notice_source
                    .contains(&format!("install {package}")));
                assert!(!updates.resolves_absence);
            }
            assert_eq!(attempts, 1);
        }
    }

    #[test]
    fn user_cache_roots_and_seeddesk_ancestor_allow_group_write_but_package_update_dirs_do_not() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let cache = home.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o770)).unwrap();
        let seeddesk = cache.join("seeddesk");
        std::fs::create_dir(&seeddesk).unwrap();
        // Existing accounts created under UPG `umask 0002` often have `0775`
        // on `~/.cache/seeddesk`; both Pacman and Dpkg must accept it while
        // keeping `package-updates` and backend directories `0700`.
        std::fs::set_permissions(&seeddesk, std::fs::Permissions::from_mode(0o775)).unwrap();
        let alias = home.path().join("alias");
        std::os::unix::fs::symlink(&cache, &alias).unwrap();
        for root in [&cache, &alias, &alias.join("")] {
            assert!(private_update_database(root).unwrap().is_some());
            assert!(private_apt_database(root).unwrap().is_some());
        }
        let updates_dir = seeddesk.join("package-updates");
        for private_dir in [
            updates_dir.clone(),
            updates_dir.join("pacman"),
            updates_dir.join("apt"),
        ] {
            assert_eq!(
                std::fs::symlink_metadata(&private_dir)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700,
                "{private_dir:?}"
            );
        }
        // Full Dpkg scan succeeds through a `0775` `~/.cache/seeddesk`.
        let refreshed = Dpkg
            .scan_updates_with_host_lists(Some(&cache), None, 10_000, true, &mut |command| {
                if command.program == "/usr/bin/apt-get" {
                    let lists = apt_lists_option(command).unwrap();
                    seeddesk_atomic_file::write(lists.join("fixture_Packages"), "good").unwrap();
                    return ok_out("");
                }
                assert!(apt_lists_option(command).is_some());
                ok_out("curl/noble-updates 2.0 amd64 [upgradable from: 1.0]\n")
            })
            .unwrap();
        assert!(refreshed.resolves_absence);
        assert_eq!(refreshed[0].notice_source, "");

        // Group-writable `0770` on `~/.cache/seeddesk` is allowed, world-writable `0777` is refused.
        std::fs::set_permissions(&seeddesk, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(private_update_database(&alias).unwrap().is_some());
        assert!(private_apt_database(&alias).unwrap().is_some());
        std::fs::set_permissions(&seeddesk, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(private_update_database(&alias).is_err());
        assert!(private_apt_database(&alias).is_err());
        std::fs::set_permissions(&seeddesk, std::fs::Permissions::from_mode(0o775)).unwrap();

        // Group-writable `package-updates` or backend directories remain refused.
        std::fs::set_permissions(&updates_dir, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(private_update_database(&alias).is_err());
        assert!(private_apt_database(&alias).is_err());
        std::fs::set_permissions(&updates_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        std::fs::set_permissions(
            updates_dir.join("apt"),
            std::fs::Permissions::from_mode(0o770),
        )
        .unwrap();
        assert!(private_apt_database(&alias).is_err());
        std::fs::set_permissions(
            updates_dir.join("pacman"),
            std::fs::Permissions::from_mode(0o770),
        )
        .unwrap();
        assert!(private_update_database(&alias).is_err());
    }

    fn fixture_download(total_cap: bool) {
        use std::io::Write;
        use std::os::fd::OwnedFd;
        let home = tempfile::tempdir().unwrap();
        let clock = update_clock(home.path());
        let sync = home.path().join("sync");
        std::fs::create_dir(&sync).unwrap();
        std::fs::create_dir(sync.join("download-fixture")).unwrap();
        let ready = home.path().join("ready");
        let ack = home.path().join("ack");
        let cleaned = home.path().join("cleaned");
        let changes = seeddesk_wait::Changes::of(home.path()).unwrap();
        let (mut input, read) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut command = Command::new("/bin/sh");
        // Wait on child 'sleep infinity' instead of looping into dash's read: dash checks
        // pendingsig before read(0), so SIGTERM in that window can block read forever.
        command.args(["-c",
            "trap 'echo cleaned > \"$4.new\"; mv \"$4.new\" \"$4\"; exit 0' TERM; sleep infinity </dev/null & echo ready > \"$2.new\"; mv \"$2.new\" \"$2\"; for n in 1 2 3; do read chunk || exit 1; printf '%s' \"$chunk\" >> \"$1/download-fixture/fixture.db.part\"; echo $n > \"$3.new\"; mv \"$3.new\" \"$3\"; done; wait", // atomic-write: exempt models an incremental download; the watcher reads only its growing file length.
            "fixture"]).arg(&sync).arg(&ready).arg(&ack).arg(&cleaned)
            .stdin(Stdio::from(OwnedFd::from(read)));
        let (finished, result) = std::sync::mpsc::channel();
        let worker = seeddesk_wait::spawn(
            std::thread::Builder::new().name("fixture-download".to_owned()),
            move || {
                let _ = finished.send(capture_update_output(
                    command,
                    REFRESH_TOTAL_TIMEOUT,
                    Some(&sync),
                    None,
                ));
            },
        )
        .unwrap();
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
        let guard = || seeddesk_test_seal::hang_guard::remaining(deadline);
        assert!(changes.wait_until(&guard, || ready.is_file()).unwrap());
        for chunk in 1..=3 {
            assert!(clock.still_waiting(UPDATE_COMMAND_WAIT, &guard));
            clock.advance(Duration::from_secs(60));
            input.write_all(b"download progress\n").unwrap();
            assert!(changes
                .wait_until(&guard, || std::fs::read_to_string(&ack)
                    .ok()
                    .is_some_and(|s| s.trim() == chunk.to_string()))
                .unwrap());
            // The worker must have observed the file growth before moving
            // time again; the nudge wakes it even if the file event is pending.
            assert!(clock.still_waiting(UPDATE_COMMAND_WAIT, &guard));
        }
        clock.advance(if total_cap {
            REFRESH_TOTAL_TIMEOUT
        } else {
            REFRESH_STALL_TIMEOUT
        });
        assert!(changes.wait_until(&guard, || cleaned.is_file()).unwrap());
        clock.advance(CLEANUP_GRACE * 2);
        let error = result.recv_timeout(guard().unwrap()).unwrap().unwrap_err();
        assert!(error.to_string().contains(if total_cap {
            "total time limit"
        } else {
            "stalled"
        }));
        worker.join().unwrap();
    }

    #[test]
    fn slow_downloads_keep_running_while_files_grow_then_stop_on_a_stall() {
        seeddesk_test_seal::seal_test!();
        fixture_download(false);
    }

    #[test]
    fn progressing_downloads_still_have_a_generous_total_cap() {
        seeddesk_test_seal::seal_test!();
        fixture_download(true);
    }

    #[test]
    fn actual_provider_versions_survive_configuration_warnings() {
        let found = Backend::Pacman.installed_versions_by(&["ffmpeg"], |_, _| Ok((Some(0),
            "ffmpeg-full 8.0-2\n".to_owned(),
            "warning: config file /etc/pacman.conf, line 9: directive 'OldOption' in section 'options' not recognized.\n".to_owned()))).unwrap();
        assert_eq!(found.get("ffmpeg-full").map(String::as_str), Some("8.0-2"));
        assert!(!found.contains_key("ffmpeg"));
    }

    #[test]
    fn rpm_grammar_admits_fedora_names_and_epoch_version_release() {
        for name in [
            "gcc-c++",
            "libX11-devel",
            "7zip",
            "python3.14",
            "_fixture",
            "zlib-ng-compat-devel",
        ] {
            assert!(Backend::Dnf.valid_name(name), "{name}");
        }
        for name in ["", "-o", ".hidden", "a b", "a/b", "a;b", "name\n"] {
            assert!(!Backend::Dnf.valid_name(name), "{name:?}");
        }
        for version in [
            "2.2.1",
            "1.4",
            "2:10.2.2-1.fc44",
            "0.9~rc2-8.fc44",
            "1.0^git1-1",
            "2.0-sha256.abc",
        ] {
            assert!(Backend::Dnf.valid_version(version), "{version}");
        }
        for version in [
            "", ":1", "a:1", "1-", "1-2-3", "-1", "1:", "1.0-\"", "1 0", "1.0%{x}",
        ] {
            assert!(!Backend::Dnf.valid_version(version), "{version:?}");
        }
    }

    #[test]
    fn rpm_queries_report_installed_versions_and_only_exact_absences() {
        let names = ["pam-libs", "missing", "zxing-cpp"];
        let mut asked = Vec::new();
        let found = Backend::Dnf
            .installed_versions_by(&names, |tool, args| {
                asked.push((tool.to_owned(), args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>()));
                Ok((
                    Some(1),
                    "pam-libs\t1.7.2-1.fc44\npackage missing is not installed\nzxing-cpp\t2.2.1-6.fc44\nzxing-cpp\t2.2.1-6.fc44\n".to_owned(),
                    String::new(),
                ))
            })
            .unwrap();
        assert_eq!(asked[0].0, "/usr/bin/rpm");
        assert_eq!(
            asked[0].1,
            [
                "-q",
                "--queryformat=%{NAME}\t%|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}\n",
                "pam-libs",
                "missing",
                "zxing-cpp"
            ]
        );
        assert_eq!(
            found.get("pam-libs").map(String::as_str),
            Some("1.7.2-1.fc44")
        );
        assert!(!found.contains_key("missing"));
        for (code, output, stderr) in [
            // The status counts the absent names.
            (Some(0), "package missing is not installed\n", ""),
            (Some(2), "package missing is not installed\n", ""),
            (Some(1), "", ""),
            (None, "", ""),
            (Some(1), "package foreign is not installed\n", ""),
            (Some(0), "pam-libs 1.7\n", ""),
            (Some(0), "pam-libs\t1.7\n", "error: rpmdb open failed\n"),
            (Some(0), "pam-libs\t1.7\npam-libs\t1.8\n", ""),
        ] {
            assert!(
                Backend::Dnf
                    .installed_versions_by(&names, |_, _| probe(code, output, stderr))
                    .is_err(),
                "{code:?} {output:?} {stderr:?}"
            );
        }
        // rpm caps its failure count at 254.
        let many: Vec<String> = (0..300).map(|n| format!("missing{n}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let absent: String = many
            .iter()
            .map(|name| format!("package {name} is not installed\n"))
            .collect();
        assert!(Backend::Dnf
            .installed_versions_by(&many, |_, _| Ok((Some(254), absent.clone(), String::new())))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn rpm_minimum_versions_use_rpms_own_epoch_version_release_ordering() {
        for (ordering, sufficient) in [
            ("1", Some(true)),
            ("0", Some(true)),
            ("-1", Some(false)),
            ("2", None),
            ("", None),
        ] {
            let mut compared = false;
            let found = Backend::Dnf.satisfied_dependencies_by(
                &[("zxing-cpp", Some("2.2.1")), ("gcc", None)],
                |tool, args| {
                    assert_eq!(tool, "/usr/bin/rpm");
                    if args[0] == "-q" {
                        return ok_out("zxing-cpp\t2.2.1-6.fc44\ngcc\t16.0.1-0.10.fc44\n");
                    }
                    assert_eq!(
                        args,
                        [
                            "--eval",
                            "%{lua:print(rpm.vercmp(\"2.2.1-6.fc44\", \"2.2.1\"))}"
                        ]
                    );
                    compared = true;
                    ok_out(format!("{ordering}\n\n"))
                },
            );
            assert!(compared);
            match sufficient {
                Some(sufficient) => {
                    let found = found.unwrap();
                    assert!(found.contains("gcc"));
                    assert_eq!(found.contains("zxing-cpp"), sufficient);
                }
                None => assert!(found.is_err()),
            }
        }
        assert!(Dnf.comparison_result(Some(1), "1", "").is_err());
        assert!(Dnf.comparison_result(Some(0), "1", "error: lua").is_err());
        assert!(Backend::Dnf
            .version_at_least_by("2.2.1\"))", "1", |_, _| unreachable!())
            .is_err());
    }

    #[test]
    fn dnf_scans_only_seeddesks_own_cache_and_log_under_the_cache_lock() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let private = home.path().join("seeddesk/package-updates/dnf");
        let mut asked = Vec::new();
        let mut fixture = dnf_fixture(Err(anyhow::anyhow!("fixture offline")));
        let answer = Dnf
            .scan_updates(Some(home.path()), 10_000, true, &mut |command| {
                if command.program == "/usr/bin/dnf" {
                    asked.push(command.arguments.clone());
                }
                fixture(command)
            })
            .unwrap();
        assert_eq!(answer.len(), 2);
        let options = [
            format!("--setopt=cachedir={}", private.join("cache").display()),
            format!("--setopt=logdir={}", private.join("log").display()),
        ];
        assert_eq!(asked.len(), 2);
        for arguments in &asked {
            assert_eq!(arguments[..2], options);
        }
        for name in ["cache", "log"] {
            let mode = std::fs::metadata(private.join(name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // Another SeedDesk process refreshing the cache leaves this answer
        // pending; nothing runs dnf, so nothing writes any dnf cache.
        let lock = lock_cache(&private);
        let pending = Dnf
            .scan_updates(Some(home.path()), 10_000, true, &mut |_| {
                panic!("a contended scan ran a native command")
            })
            .unwrap();
        assert!(pending.is_empty() && !pending.resolves_absence);
        assert!(Backend::Dnf
            .available_dependencies_cached_by(&[("gcc", None)], home.path(), |_, _| {
                panic!("a contended availability check ran a native command")
            })
            .unwrap_err()
            .to_string()
            .contains("refreshing its package lists"));
        drop(lock);
        // The availability check asks dnf with an empty cache of its own, so
        // dnf fills it from the system's lists; the scan's copy is untouched
        // and a copy an interrupted check left behind is not reused.
        let availability = private.join("availability");
        std::fs::create_dir_all(availability.join("cache/stale")).unwrap();
        let mut checked = Vec::new();
        let offered = Backend::Dnf
            .available_dependencies_cached_by(&[("gcc", None)], home.path(), |tool, args| {
                checked.push((
                    tool.to_owned(),
                    args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>(),
                ));
                assert_eq!(
                    std::fs::read_dir(availability.join("cache"))
                        .unwrap()
                        .count(),
                    0,
                    "the availability check reused an earlier cache"
                );
                ok_out("gcc\t16.0.1-0.10.fc44\n")
            })
            .unwrap();
        assert_eq!(offered, BTreeSet::from(["gcc".to_owned()]));
        assert_eq!(checked[0].0, "/usr/bin/dnf");
        assert_eq!(
            checked[0].1[..2],
            [
                format!("--setopt=cachedir={}", availability.join("cache").display()),
                format!("--setopt=logdir={}", availability.join("log").display()),
            ]
        );
        assert_eq!(checked[0].1[2..4], ["--cacheonly", "--quiet"]);
        assert!(!availability.exists(), "the disposable copy is removed");
        assert!(private.join("cache").is_dir(), "the scan's cache stays");
        // Other backends have no private dnf cache to name.
        let pacman = tempfile::tempdir().unwrap();
        Backend::Pacman
            .available_dependencies_cached_by(&[("gcc", None)], pacman.path(), |_, args| {
                assert!(!args.iter().any(|arg| arg.starts_with("--setopt=")));
                ok_out("gcc 16-1\n")
            })
            .ok();
        assert!(!pacman.path().join("seeddesk").exists());
    }

    #[test]
    fn dnf_repository_availability_reads_offered_versions_and_checks_minima() {
        let rows = "gcc\t16.0.1-0.10.fc44\nzxing-cpp-devel\t2.2.0-1.fc45\nzxing-cpp-devel\t2.2.0-1.fc45\nunrequested\t1-1\n\n";
        for (comparison, zxing) in [("1", true), ("-1", false)] {
            let mut asked = Vec::new();
            let offered = Backend::Dnf
                .available_dependencies_by(
                    &[
                        ("gcc", None),
                        ("zxing-cpp-devel", Some("2.2.1")),
                        ("missing", None),
                        ("gcc", None),
                    ],
                    |tool, args| {
                        asked.push((tool.to_owned(), args.join(" ")));
                        if tool == "/usr/bin/dnf" {
                            ok_out(rows)
                        } else {
                            assert_eq!(tool, "/usr/bin/rpm");
                            ok_out(comparison)
                        }
                    },
                )
                .unwrap();
            assert_eq!(
                asked[0],
                (
                    "/usr/bin/dnf".to_owned(),
                    "--cacheonly --quiet repoquery --available --latest-limit=1 --queryformat=%{name}\t%{evr}\n gcc zxing-cpp-devel missing".to_owned()
                )
            );
            let mut expected = BTreeSet::from(["gcc".to_owned()]);
            if zxing {
                expected.insert("zxing-cpp-devel".to_owned());
            }
            assert_eq!(offered, expected);
        }
        for (code, rows) in [
            (Some(1), ""),
            (Some(0), "gcc 16\n"),
            (Some(0), "gcc\t16-1\ngcc\t17-1\n"),
        ] {
            assert!(Backend::Dnf
                .available_dependencies_by(&[("gcc", None)], |_, _| probe(
                    code,
                    rows,
                    "Cache-only enabled but no cache for repository \"fedora\""
                ))
                .is_err());
        }
        assert!(Backend::Dnf
            .repository_refresh_advice()
            .contains("sudo dnf makecache"));
    }

    #[test]
    fn dnf_hints_name_dnf_and_rpm_without_an_option_terminator() {
        assert_eq!(
            Backend::Dnf.install_command(&["gcc", "gcc", "rpm"]),
            "sudo dnf install gcc rpm"
        );
        assert_eq!(
            Backend::Dnf.reinstall_command(&["gcc"]),
            "sudo dnf reinstall gcc"
        );
        assert_eq!(Backend::Dnf.verify_command(&["gcc"]), "rpm -q gcc");
        assert_eq!(Backend::Dnf.install_command(&["-y"]), "");
        assert_eq!(Backend::Dnf.repair_hint(&["gcc"]), "sudo dnf install gcc");
        assert_eq!(
            Backend::Dnf.native_commands(),
            (".rpm", "sudo dnf install", "sudo dnf remove")
        );
        assert_eq!(Backend::Dnf.update_command(), "sudo dnf upgrade");
        assert_eq!(Backend::Dnf.update_source(), "dnf");
        assert!(Backend::is_update_source("dnf"));
    }

    #[test]
    fn dnf_upgrade_scans_read_status_100_rows_and_stop_at_obsoletes() {
        let listing = "Upgrades\nmesa-dri-drivers.x86_64   26.0.4-1.fc44   updates\nkernel-core.x86_64   7.1.0-1.fc44 updates\n\nObsoleting packages\nnew.x86_64 1-1 updates\n    old.x86_64 0-1 @System\n";
        let rows = Backend::Dnf.parse_updates(Some(100), listing, "").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key, "mesa-dri-drivers.x86_64");
        assert_eq!(rows[0].package, "mesa-dri-drivers");
        assert_eq!(rows[0].available, "26.0.4-1.fc44");
        assert!(!rows[0].held);
        assert!(Backend::Dnf
            .parse_updates(Some(0), "", "")
            .unwrap()
            .is_empty());
        for (code, listing) in [
            (Some(1), ""),
            (None, ""),
            (Some(100), "mesa 1 -> 2\n"),
            (Some(100), "Unknown heading\n"),
            (Some(100), "mesa.x86_64 1\"2 updates\n"),
        ] {
            assert!(
                Backend::Dnf.parse_updates(code, listing, "").is_err(),
                "{listing:?}"
            );
        }
        let scan = Backend::Dnf.update_scan();
        assert_eq!(scan.program, "/usr/bin/dnf");
        assert!(scan.background && scan.refresh_program.is_none());
        assert!(Dnf.refresh_result(Some(0), "", "").is_err());
    }

    fn dnf_fixture(
        refresh_reply: Result<ProbeResult>,
    ) -> impl FnMut(&UpdateCommand<'_>) -> Result<ProbeResult> {
        let mut refresh_reply = Some(refresh_reply);
        move |command| {
            if command.program == "/usr/bin/rpm" {
                assert_eq!(command.arguments[0], "-q");
                let names = &command.arguments[2..];
                assert!(!names.is_empty() && names.windows(2).all(|pair| pair[0] < pair[1]));
                assert_eq!(command.timeout, Some(QUERY_TIMEOUT));
                return ok_out("mesa-dri-drivers.x86_64\t26.0.3-4.fc44\nmesa-dri-drivers.i686\t26.0.3-4.fc44\nkernel-core.x86_64\t7.0.0-1.fc44\n");
            }
            assert_eq!(command.program, "/usr/bin/dnf");
            assert!(command.database.is_none() && command.progress.is_none());
            let private = command
                .arguments
                .iter()
                .take_while(|argument| argument.starts_with("--setopt="))
                .count();
            assert!(private == 0 || private == 2, "{:?}", command.arguments);
            let arguments = &command.arguments[private..];
            assert_eq!(arguments[..2], ["--quiet", "check-upgrade"]);
            if arguments.len() == 2 {
                assert_eq!(command.timeout, Some(DNF_REFRESH_TIMEOUT));
                assert!(
                    private == 2 && command.lease.is_some(),
                    "a refresh downloads only into SeedDesk's leased cache"
                );
                return refresh_reply.take().expect("one refresh per scan");
            }
            assert_eq!(arguments[2..], ["--cacheonly"]);
            assert!(command.lease.is_none());
            assert_eq!(command.timeout, Some(DNF_QUERY_TIMEOUT));
            probe(
                Some(100),
                "Upgrades\nmesa-dri-drivers.x86_64 26.0.4-1.fc44 updates\nkernel-core.x86_64 7.1.0-1.fc44 updates\nmissing.noarch 2-1 updates\n",
                "",
            )
        }
    }

    #[test]
    fn dnf_update_scans_name_installed_versions_and_refresh_only_on_request() {
        let home = tempfile::tempdir().unwrap();
        let cached = Dnf
            .scan_updates(
                Some(home.path()),
                10_000,
                false,
                &mut dnf_fixture(Err(anyhow::anyhow!("unused"))),
            )
            .unwrap();
        assert!(cached.resolves_absence);
        assert_eq!(
            cached
                .iter()
                .map(|update| (
                    update.key.as_str(),
                    update.installed.as_str(),
                    update.available.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                ("mesa-dri-drivers.x86_64", "26.0.3-4.fc44", "26.0.4-1.fc44"),
                ("kernel-core.x86_64", "7.0.0-1.fc44", "7.1.0-1.fc44"),
            ]
        );
        let refreshed = Dnf
            .scan_updates(
                Some(home.path()),
                10_000,
                true,
                &mut dnf_fixture(probe(
                    Some(100),
                    "Upgrades\nmesa-dri-drivers.x86_64 26.0.5-1.fc44 updates\n",
                    "",
                )),
            )
            .unwrap();
        assert!(refreshed.resolves_absence);
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].available, "26.0.5-1.fc44");
        assert_eq!(refreshed[0].notice_source, "");
        for failure in [
            Err(anyhow::anyhow!("fixture offline")),
            probe(Some(1), "", "Curl error (6): Could not resolve host"),
        ] {
            let fallback = Dnf
                .scan_updates(Some(home.path()), 10_000, true, &mut dnf_fixture(failure))
                .unwrap();
            assert!(!fallback.resolves_absence);
            assert_eq!(fallback.len(), 2);
            assert!(fallback
                .iter()
                .all(|update| update.notice_source
                    == "saved package lists; the latest download failed"));
        }
        // No upgrades need no rpm query.
        let none = Backend::Dnf
            .scan_updates_by(|tool, args| {
                assert_eq!(tool, "/usr/bin/dnf");
                assert_eq!(args, ["--quiet", "check-upgrade", "--cacheonly"]);
                ok_out("")
            })
            .unwrap();
        assert!(none.is_empty());
    }

    #[test]
    fn native_databases_are_discovered_without_a_distribution_identity() {
        let root = tempfile::tempdir().unwrap();
        for backend in Backend::all() {
            let database = backend.database();
            assert!(!database.present_at(root.path()));
            let path = root.path().join(database.path.trim_start_matches('/'));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if database.directory {
                std::fs::create_dir(&path).unwrap();
            } else {
                seeddesk_atomic_file::write(&path, "fixture package database").unwrap();
            }
            assert!(database.present_at(root.path()));
        }
        let native: BTreeSet<_> = Backend::all()
            .iter()
            .map(|backend| {
                let paths = backend.implementation().paths();
                assert!(paths.registered);
                paths.id
            })
            .collect();
        let declared: BTreeSet<_> = package_paths::all()
            .iter()
            .filter(|paths| paths.registered)
            .map(|paths| paths.id)
            .collect();
        assert_eq!(native, declared);
    }
}

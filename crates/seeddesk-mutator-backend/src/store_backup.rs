//! Backs up chat transcripts, gate logs, attachments, and Merge Manager decision records (omitting
//! draft attachments and gate output) via a staging copy bounded to each file's opened length so
//! live transcripts stay single-linked.
//! Unfinished zips and staging dirs include process PID and start time to distinguish crashed runs
//! from active ones before atomic publish via /usr/bin/7z.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::{bail, ensure, Context, Result};

use crate::attachments::CHAT_ATTACHMENT_DIRECTORY_NAME;
use crate::gate::GATE_LOG_DIRECTORY_NAME;
use crate::store::CHAT_STORE_DIRECTORY_NAME;
use crate::workspace::MERGE_MANAGER_DIRECTORY_NAME;

pub const SEVEN_ZIP_PATH: &str = "/usr/bin/7z";

const STAGING_DIRECTORY_NAME: &str = "mutator-backup-staging";

/// Must stay in sync with Merge Manager decision record filenames in
/// crates/seeddesk-merge-manager/src/model.rs; gate output and repair patches are intentionally
/// excluded.
const MERGE_MANAGER_RECORDS: [&str; 3] = ["events.jsonl", "state.json", "record-archive.jsonl"];

const BACKUP_NAME_PREFIX: &str = "seeddesk-mutator-backup-";
const PARTIAL_NAME_PREFIX: &str = ".seeddesk-mutator-backup-";
const PARTIAL_NAME_SUFFIX: &str = ".partial";

const MAXIMUM_ERROR_BYTES: u64 = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupStep {
    Copying,
    Compressing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupProgress {
    pub step: BackupStep,
    pub percent: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    pub path: PathBuf,
    pub bytes: u64,
    pub files: usize,
}

pub struct BackupRequest<'a> {
    /// `<git common dir>/seeddesk`, where the chat store, the gate logs, the
    /// attachment store and the Merge Manager's directory stand side by side.
    pub shared_state: &'a Path,
    pub destination: &'a Path,
    pub replace: bool,
    pub seven_zip: &'a Path,
}

pub fn back_up(
    request: &BackupRequest<'_>,
    progress: &mut dyn FnMut(BackupProgress),
) -> Result<Backup> {
    let destination = request.destination;
    let Some(folder) = destination
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty() && destination.file_name().is_some())
    else {
        bail!(
            "{} is not a file the backup can be saved as.",
            destination.display()
        );
    };
    let metadata = fs::metadata(folder)
        .with_context(|| format!("Could not open the folder {}", folder.display()))?;
    ensure!(metadata.is_dir(), "{} is not a folder.", folder.display());
    // Refused before the store is copied rather than after, which can take
    // minutes.
    check_destination(destination, request.replace)?;
    let run = RunName::of_this_process()?;
    let staging_parent = request.shared_state.join(STAGING_DIRECTORY_NAME);
    fs::create_dir_all(&staging_parent)
        .with_context(|| format!("Could not prepare {}", staging_parent.display()))?;
    fs::set_permissions(&staging_parent, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("Could not protect {}", staging_parent.display()))?;
    remove_abandoned(&staging_parent, "", "");
    remove_abandoned(folder, PARTIAL_NAME_PREFIX, PARTIAL_NAME_SUFFIX);

    let sources = list_sources(request.shared_state)?;
    let staging = Scratch::create(staging_parent.join(run.name("", "")))?;
    let (files, top_level) = copy_sources(&sources, &staging.path, progress)?;
    ensure!(files > 0, "There is nothing to back up yet.");

    // A destination folder's default ACL can override umask for a new file.
    // Keep the entire output private from creation, then restrict the inode
    // before its completed archive leaves this directory.
    let output = Scratch::create(folder.join(run.name(PARTIAL_NAME_PREFIX, PARTIAL_NAME_SUFFIX)))?;
    let partial = Unfinished {
        path: output.path.join("backup.zip"),
        published: false,
    };
    compress(
        request.seven_zip,
        &staging.path,
        &top_level,
        &partial.path,
        progress,
    )?;
    let written = fs::File::open(&partial.path)
        .with_context(|| format!("Could not read back {}", partial.path.display()))?;
    written
        .set_permissions(fs::Permissions::from_mode(0o600))
        .context("Could not protect the completed backup")?;
    written
        .sync_all()
        .with_context(|| format!("Could not finish writing {}", partial.path.display()))?;
    let bytes = written.metadata()?.len();
    drop(written);
    let path = publish(partial, destination, request.replace)?;
    // A folder on a file system without directory syncs is still written;
    // the zip itself was synced above.
    if let Ok(directory) = fs::File::open(folder) {
        let _ = directory.sync_all();
    }
    Ok(Backup { path, bytes, files })
}

pub fn suggested_backup_name(now: libc::time_t) -> Result<String> {
    let time = seeddesk_core::clock::local_time(now).context("Could not read the local time")?;
    let stamp = format!(
        "{:04}-{:02}-{:02}-{:02}{:02}",
        i64::from(time.tm_year) + 1900,
        time.tm_mon + 1,
        time.tm_mday,
        time.tm_hour,
        time.tm_min
    );
    Ok(format!("{BACKUP_NAME_PREFIX}{stamp}.zip"))
}

struct Source {
    /// Where it stands inside the zip, which is where it stands below the
    /// shared state directory.
    archive: PathBuf,
    path: PathBuf,
    size: u64,
}

fn list_sources(shared_state: &Path) -> Result<Vec<Source>> {
    let mut sources = Vec::new();
    for directory in [
        CHAT_STORE_DIRECTORY_NAME,
        CHAT_ATTACHMENT_DIRECTORY_NAME,
        GATE_LOG_DIRECTORY_NAME,
    ] {
        list_directory(
            &shared_state.join(directory),
            Path::new(directory),
            &mut sources,
        )?;
    }
    for record in MERGE_MANAGER_RECORDS {
        let archive = Path::new(MERGE_MANAGER_DIRECTORY_NAME).join(record);
        let path = shared_state.join(&archive);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => sources.push(Source {
                archive,
                path,
                size: metadata.len(),
            }),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Could not read {}", path.display()))
            }
        }
    }
    sources.sort_by(|left, right| left.archive.cmp(&right.archive));
    Ok(sources)
}

/// Collects regular files under directory, skipping dot-directories (store staging for unsent draft
/// attachments and in-progress bundles) as well as symlinks, sockets, and special files.
fn list_directory(directory: &Path, archive: &Path, sources: &mut Vec<Source>) -> Result<()> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("Could not list {}", directory.display()))
        }
    };
    for entry in entries {
        let entry = entry.with_context(|| format!("Could not list {}", directory.display()))?;
        let name = entry.file_name();
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Could not read {}", entry.path().display()))
            }
        };
        if kind.is_dir() {
            if !name.as_bytes().starts_with(b".") {
                list_directory(&entry.path(), &archive.join(&name), sources)?;
            }
        } else if kind.is_file() {
            let size = match entry.metadata() {
                Ok(metadata) => metadata.len(),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("Could not read {}", entry.path().display()))
                }
            };
            sources.push(Source {
                archive: archive.join(&name),
                path: entry.path(),
                size,
            });
        }
    }
    Ok(())
}

fn copy_sources(
    sources: &[Source],
    staging: &Path,
    progress: &mut dyn FnMut(BackupProgress),
) -> Result<(usize, Vec<OsString>)> {
    let total = sources.iter().map(|source| source.size).sum::<u64>().max(1);
    let mut done = 0_u64;
    let mut files = 0;
    let mut top_level = Vec::<OsString>::new();
    let mut said = Said::new(BackupStep::Copying, progress);
    for source in sources {
        done = done.saturating_add(source.size);
        let opened = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&source.path);
        let file = match opened {
            Ok(file) => file,
            // Deleted since it was listed: a chat that went while the backup
            // was being made is not in it.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Could not read {}", source.path.display()))
            }
        };
        let metadata = file
            .metadata()
            .with_context(|| format!("Could not read {}", source.path.display()))?;
        if !metadata.is_file() {
            continue;
        }
        let target = staging.join(&source.archive);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Could not prepare {}", parent.display()))?;
        }
        let mut copy = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&target)
            .with_context(|| format!("Could not copy {}", source.archive.display()))?;
        io::copy(&mut (&file).take(metadata.len()), &mut copy)
            .with_context(|| format!("Could not copy {}", source.archive.display()))?;
        // The zip says when each record was last written, not when it was
        // backed up.
        if let Ok(modified) = metadata.modified() {
            let _ = copy.set_modified(modified);
        }
        files += 1;
        if let Some(first) = source.archive.components().next() {
            let first = first.as_os_str().to_owned();
            if !top_level.contains(&first) {
                top_level.push(first);
            }
        }
        said.say(percent_of(done, total));
    }
    said.say(100);
    Ok((files, top_level))
}

fn percent_of(done: u64, total: u64) -> u8 {
    u8::try_from(done.saturating_mul(100) / total.max(1))
        .unwrap_or(100)
        .min(100)
}

fn compress(
    seven_zip: &Path,
    staging: &Path,
    top_level: &[OsString],
    output: &Path,
    progress: &mut dyn FnMut(BackupProgress),
) -> Result<()> {
    let threads = std::thread::available_parallelism()
        .map(|count| (count.get() / 2).clamp(1, 4))
        .unwrap_or(2);
    let mut command = Command::new(seven_zip);
    command
        .current_dir(staging)
        .env_clear()
        .env("LANG", "C.UTF-8")
        .env("HOME", staging)
        // Its own progress on standard output and its refusals on standard
        // error, so the stream percentages are read from never carries a
        // word a failure is explained by.
        .args([
            "a", "-tzip", "-mx=5", "-bb0", "-bso0", "-bsp1", "-bse2", "-y", "-sse", "-spd",
        ])
        .arg(format!("-mmt={threads}"))
        .arg(output)
        .arg("--")
        .args(top_level)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: only async-signal-safe system calls run between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::umask(0o077);
            // A Mutator that goes away takes its backup with it rather than
            // leaving 7-Zip writing into somebody's folder.
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            // The person's desktop comes before a backup.
            libc::setpriority(libc::PRIO_PROCESS, 0, 10);
            Ok(())
        });
    }
    let child = command
        .spawn()
        .with_context(|| format!("Could not start 7-Zip ({})", seven_zip.display()))?;
    let mut child = Reaped(child);
    let stdout = child.0.stdout.take();
    let stderr = child.0.stderr.take();
    let (status, errors) = std::thread::scope(|scope| -> Result<_> {
        let errors = scope.spawn(move || {
            let mut kept = Vec::new();
            if let Some(stderr) = stderr {
                let mut stderr = stderr.take(MAXIMUM_ERROR_BYTES);
                let _ = stderr.read_to_end(&mut kept);
                // Whatever is past the bound is read and dropped, so 7-Zip
                // never stops waiting for somebody to read its complaint.
                let _ = io::copy(&mut stderr.into_inner(), &mut io::sink());
            }
            kept
        });
        let mut said = Said::new(BackupStep::Compressing, progress);
        if let Some(mut stdout) = stdout {
            let mut percentages = Percentages::default();
            let mut bytes = [0_u8; 4096];
            loop {
                match stdout.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(count) => {
                        percentages.read(&bytes[..count], &mut |percent| said.say(percent))
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        }
        let status = child.0.wait().context("Could not wait for 7-Zip")?;
        let errors = errors.join().unwrap_or_default();
        if status.success() {
            said.say(100);
        }
        Ok((status, errors))
    })?;
    if !status.success() {
        let detail = String::from_utf8_lossy(&errors);
        let detail = detail
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("it gave no reason");
        bail!("7-Zip could not write the backup: {detail}");
    }
    Ok(())
}

struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Parse 7-Zip's redrawn stdout progress only at line/backspace start so filenames like "50%
/// off.png" are ignored.
struct Percentages {
    value: Option<u32>,
    fresh: bool,
}

impl Default for Percentages {
    fn default() -> Self {
        Self {
            value: None,
            fresh: true,
        }
    }
}

impl Percentages {
    fn read(&mut self, bytes: &[u8], found: &mut dyn FnMut(u8)) {
        for byte in bytes {
            match byte {
                b'\r' | b'\n' | 0x08 => {
                    self.value = None;
                    self.fresh = true;
                }
                b' ' | b'\t' if self.value.is_none() => {}
                b'0'..=b'9' if self.fresh => {
                    let digit = u32::from(byte - b'0');
                    // Bounded rather than exact: past three digits it is no
                    // percentage whatever it adds up to.
                    self.value = Some((self.value.unwrap_or(0) * 10 + digit).min(1000));
                }
                b'%' => {
                    if let Some(percent) = self.value.take().and_then(|v| u8::try_from(v).ok()) {
                        if percent <= 100 {
                            found(percent);
                        }
                    }
                    self.fresh = false;
                }
                _ => {
                    self.value = None;
                    self.fresh = false;
                }
            }
        }
    }
}

/// One step's percentages, each said once and never going backwards.
struct Said<'a> {
    step: BackupStep,
    last: Option<u8>,
    to: &'a mut dyn FnMut(BackupProgress),
}

impl<'a> Said<'a> {
    fn new(step: BackupStep, to: &'a mut dyn FnMut(BackupProgress)) -> Self {
        Self {
            step,
            last: None,
            to,
        }
    }

    fn say(&mut self, percent: u8) {
        let percent = percent.min(100);
        if self.last.is_some_and(|last| last >= percent) {
            return;
        }
        self.last = Some(percent);
        (self.to)(BackupProgress {
            step: self.step,
            percent,
        });
    }
}

fn already_there(destination: &Path) -> String {
    format!(
        "{} already exists, and nothing was replaced. Export again and choose another name, or agree to replace it.",
        destination.display()
    )
}

fn check_destination(destination: &Path, replace: bool) -> Result<()> {
    match fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.is_dir() => bail!(
            "{} is a folder. Export again and choose a file name.",
            destination.display()
        ),
        Ok(_) if !replace => bail!(already_there(destination)),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("Could not look at {}", destination.display()))
        }
    }
}

/// Give the finished zip the name the person chose. A file already there is
/// replaced only when they agreed to; one that appeared there since they
/// chose otherwise stays, and the backup is not saved.
fn publish(mut partial: Unfinished, destination: &Path, replace: bool) -> Result<PathBuf> {
    let renamed = if replace {
        fs::rename(&partial.path, destination)
    } else {
        rename_without_replacing(&partial.path, destination)
    };
    match renamed {
        Ok(()) => {
            partial.published = true;
            Ok(destination.to_owned())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            bail!(already_there(destination))
        }
        Err(error) => Err(error)
            .with_context(|| format!("Could not save the backup as {}", destination.display())),
    }
}

fn rename_without_replacing(from: &Path, to: &Path) -> io::Result<()> {
    let from_c = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let to_c = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both names are NUL-terminated paths that outlive the call.
    let renamed = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from_c.as_ptr(),
            libc::AT_FDCWD,
            to_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if renamed == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(libc::EINVAL) {
        return Err(error);
    }
    // A USB stick's FAT file system, among others, cannot rename without
    // replacing. Looking first is the best that can be done there.
    match fs::symlink_metadata(to) {
        Ok(_) => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
        Err(missing) if missing.kind() == io::ErrorKind::NotFound => fs::rename(from, to),
        Err(error) => Err(error),
    }
}

struct RunName {
    pid: u32,
    start_ticks: u64,
    random: String,
}

impl RunName {
    fn of_this_process() -> Result<Self> {
        let pid = std::process::id();
        let start_ticks = crate::vm_controller::process_start_ticks(pid)
            .context("Could not read this Mutator's own start time")?;
        let random = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
        Ok(Self {
            pid,
            start_ticks,
            random,
        })
    }

    fn name(&self, prefix: &str, suffix: &str) -> String {
        format!(
            "{prefix}{}-{}-{}{suffix}",
            self.pid, self.start_ticks, self.random
        )
    }
}

/// Whether `name` is something a run named `prefix…suffix` left behind, and
/// that run's process is gone.
fn abandoned(name: &OsStr, prefix: &str, suffix: &str) -> bool {
    let Some(middle) = name
        .to_str()
        .and_then(|name| name.strip_prefix(prefix))
        .and_then(|name| name.strip_suffix(suffix))
    else {
        return false;
    };
    let mut parts = middle.splitn(3, '-');
    let (Some(pid), Some(start_ticks), Some(random)) = (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let (Ok(pid), Ok(start_ticks)) = (pid.parse::<u32>(), start_ticks.parse::<u64>()) else {
        return false;
    };
    !random.is_empty()
        && random.bytes().all(|byte| byte.is_ascii_hexdigit())
        && crate::vm_controller::process_start_ticks(pid) != Some(start_ticks)
}

/// Remove what earlier runs that are no longer running left in `directory`:
/// scratch directories below the staging directory, unfinished zips in a
/// chosen folder. Anything else there is somebody's and stays.
fn remove_abandoned(directory: &Path, prefix: &str, suffix: &str) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        if !abandoned(&entry.file_name(), prefix, suffix) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            let _ = fs::remove_dir_all(entry.path());
        } else if !prefix.is_empty() && kind.is_file() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn create(path: PathBuf) -> Result<Self> {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .with_context(|| format!("Could not prepare {}", path.display()))?;
        let scratch = Self { path };
        let directory = fs::File::open(&scratch.path)?;
        // mkdir(0700) masks any inherited access ACL from the first instant.
        // Remove the inherited *default* ACL before 7-Zip creates its files:
        // a default ACL takes precedence over the child's restrictive umask.
        // SAFETY: the descriptor and NUL-terminated attribute name are valid.
        let removed = unsafe {
            libc::fremovexattr(directory.as_raw_fd(), c"system.posix_acl_default".as_ptr())
        };
        if removed != 0 {
            let error = io::Error::last_os_error();
            if !matches!(error.raw_os_error(), Some(libc::ENODATA | libc::ENOTSUP)) {
                return Err(error).context("Could not protect the backup's private folder");
            }
        }
        Ok(scratch)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct Unfinished {
    path: PathBuf,
    published: bool,
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// Mock 7z script emitting a sorted file/content manifest and 7-Zip-style progress (including a
    /// filename resembling a percentage), or failing with <text> when a FAIL=<text> file is
    /// present.
    fn stand_in_7zip(directory: &Path) -> PathBuf {
        let program = directory.join("7z");
        let script = r#"#!/bin/sh
for argument; do
    case "$argument" in
        --) break ;;
        -*) ;;
        *) output="$argument" ;;
    esac
done
if [ -e "$(dirname "$0")/FAIL" ]; then
    echo "" >&2
    echo "ERROR: there is no room left on the device" >&2
    exit 2
fi
printf '  0%%\b\b\b\b  7%% 2 + 50%% off.png\b\b\b\b\b\b\b\b 64%% 9\r100%%\n'
: > "$output.new"
[ "$(stat -c %a "$output.new")" = 600 ] || exit 3
find . -type f | LC_ALL=C sort | while read -r file; do
    printf '%s=' "$file"
    cat "$file"
    printf '\n'
done >> "$output.new" && mv -- "$output.new" "$output"
"#;
        seeddesk_test_seal::descriptors::write_executable(&program, script.as_bytes()).unwrap();
        program
    }

    fn write(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, contents).unwrap();
    }

    /// A shared state directory holding one of everything the store holds,
    /// what a backup keeps and what it leaves out.
    fn shared_state(root: &Path) -> (PathBuf, UnixListener) {
        let shared = root.join("seeddesk");
        let chats = shared.join(CHAT_STORE_DIRECTORY_NAME);
        let chat = "0123456789abcdef0123456789abcdef";
        write(&chats.join(format!("{chat}.jsonl")), "transcript");
        write(&chats.join(format!("{chat}.activity.jsonl")), "activity");
        write(
            &shared
                .join(GATE_LOG_DIRECTORY_NAME)
                .join(format!("{chat}.gate-0a1b.log")),
            "gate log",
        );
        write(&chats.join(format!("{chat}.archived")), "");
        write(&chats.join(".stage-1/half.jsonl"), "half-written");
        let socket = UnixListener::bind(chats.join(format!("{chat}.sock"))).unwrap();
        std::os::unix::fs::symlink(
            chats.join(format!("{chat}.jsonl")),
            chats.join("pointing.jsonl"),
        )
        .unwrap();
        let attachments = shared.join(CHAT_ATTACHMENT_DIRECTORY_NAME);
        write(&attachments.join(chat).join("50% off.png"), "picture");
        write(&attachments.join(".bundle-stages-v1/draft.png"), "draft");
        let manager = shared.join(MERGE_MANAGER_DIRECTORY_NAME);
        for record in MERGE_MANAGER_RECORDS {
            write(&manager.join(record), record);
        }
        write(&manager.join("validation/gate.log"), "gate output");
        write(&manager.join("integration-worktree/README.md"), "checkout");
        write(&shared.join("proofs/key"), "proof");
        (shared, socket)
    }

    fn now() -> libc::time_t {
        1_791_500_000
    }

    #[test]
    fn a_backup_is_owner_only_from_creation_despite_the_destination_default_acl() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let (shared, _socket) = shared_state(root.path());
        let folder = root.path().join("backups");
        fs::create_dir(&folder).unwrap();
        let directory = fs::File::open(&folder).unwrap();
        // Linux POSIX default ACL xattr v2 (no named IDs so it works in user namespaces).
        let mut acl = 2_u32.to_le_bytes().to_vec();
        for (tag, permissions, id) in [
            (1_u16, 7_u16, u32::MAX),
            (4, 7, u32::MAX),
            (32, 7, u32::MAX),
        ] {
            acl.extend(tag.to_le_bytes());
            acl.extend(permissions.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }
        // SAFETY: the descriptor, attribute name and ACL bytes remain valid.
        assert_eq!(
            unsafe {
                libc::fsetxattr(
                    directory.as_raw_fd(),
                    c"system.posix_acl_default".as_ptr(),
                    acl.as_ptr().cast(),
                    acl.len(),
                    0,
                )
            },
            0,
            "{}",
            io::Error::last_os_error()
        );
        let destination = folder.join("private.zip");
        seeddesk_atomic_file::write(&destination, b"old backup").unwrap();
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o666)).unwrap();
        let seven_zip = stand_in_7zip(root.path());
        let mut saw_private_output = false;
        back_up(
            &BackupRequest {
                shared_state: &shared,
                destination: &destination,
                replace: true,
                seven_zip: &seven_zip,
            },
            &mut |progress| {
                if progress.step == BackupStep::Compressing {
                    for entry in fs::read_dir(&folder).unwrap().flatten() {
                        if entry
                            .file_name()
                            .as_bytes()
                            .starts_with(PARTIAL_NAME_PREFIX.as_bytes())
                        {
                            assert_eq!(
                                entry.metadata().unwrap().permissions().mode() & 0o777,
                                0o700
                            );
                            saw_private_output = true;
                        }
                    }
                }
            },
        )
        .unwrap();
        assert!(saw_private_output);
        assert_eq!(
            fs::metadata(&destination).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    }

    #[test]
    fn a_backup_keeps_the_conversations_their_attachments_and_the_decisions_and_nothing_else() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let (shared, _socket) = shared_state(root.path());
        let folder = root.path().join("backups");
        fs::create_dir(&folder).unwrap();
        let destination = folder.join("before the move.zip");
        let seven_zip = stand_in_7zip(root.path());
        let mut heard = Vec::new();
        let backup = back_up(
            &BackupRequest {
                shared_state: &shared,
                destination: &destination,
                replace: false,
                seven_zip: &seven_zip,
            },
            &mut |progress| heard.push(progress),
        )
        .unwrap();

        assert_eq!(backup.path, destination);
        assert_eq!(backup.files, 8);
        let listing = fs::read_to_string(&backup.path).unwrap();
        assert_eq!(backup.bytes, listing.len() as u64);
        let chat = "0123456789abcdef0123456789abcdef";
        let mut expected = [
            format!("./{CHAT_ATTACHMENT_DIRECTORY_NAME}/{chat}/50% off.png=picture"),
            format!("./{CHAT_STORE_DIRECTORY_NAME}/{chat}.activity.jsonl=activity"),
            format!("./{CHAT_STORE_DIRECTORY_NAME}/{chat}.archived="),
            format!("./{GATE_LOG_DIRECTORY_NAME}/{chat}.gate-0a1b.log=gate log"),
            format!("./{CHAT_STORE_DIRECTORY_NAME}/{chat}.jsonl=transcript"),
            format!("./{MERGE_MANAGER_DIRECTORY_NAME}/events.jsonl=events.jsonl"),
            format!("./{MERGE_MANAGER_DIRECTORY_NAME}/record-archive.jsonl=record-archive.jsonl"),
            format!("./{MERGE_MANAGER_DIRECTORY_NAME}/state.json=state.json"),
        ];
        expected.sort();
        assert_eq!(listing.lines().collect::<Vec<_>>(), expected);

        // Each step is heard in order, ends at a hundred, and a file named
        // like a percentage is not mistaken for one.
        let compressing = heard
            .iter()
            .filter(|progress| progress.step == BackupStep::Compressing)
            .map(|progress| progress.percent)
            .collect::<Vec<_>>();
        assert_eq!(compressing, [0, 7, 64, 100]);
        assert_eq!(heard.last().unwrap().step, BackupStep::Compressing);
        let copying = heard
            .iter()
            .take_while(|progress| progress.step == BackupStep::Copying)
            .map(|progress| progress.percent)
            .collect::<Vec<_>>();
        assert_eq!(copying.last(), Some(&100));
        assert!(copying.windows(2).all(|pair| pair[0] < pair[1]));

        assert_eq!(
            fs::read_dir(&folder).unwrap().count(),
            1,
            "the chosen folder holds the backup and nothing else"
        );
        assert_eq!(
            fs::read_dir(shared.join(STAGING_DIRECTORY_NAME))
                .unwrap()
                .count(),
            0,
            "the scratch copy is gone"
        );
        // And the store is untouched, its files still singly linked.
        let transcript = fs::metadata(
            shared
                .join(CHAT_STORE_DIRECTORY_NAME)
                .join(format!("{chat}.jsonl")),
        )
        .unwrap();
        assert_eq!(std::os::unix::fs::MetadataExt::nlink(&transcript), 1);
    }

    #[test]
    fn a_backup_replaces_a_file_only_when_the_person_agreed_to() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let (shared, _socket) = shared_state(root.path());
        let folder = root.path().join("backups");
        fs::create_dir(&folder).unwrap();
        let seven_zip = stand_in_7zip(root.path());
        let destination = folder.join(suggested_backup_name(now()).unwrap());
        seeddesk_atomic_file::write(&destination, "somebody's own file").unwrap();
        let request = |replace| BackupRequest {
            shared_state: &shared,
            destination: &destination,
            replace,
            seven_zip: &seven_zip,
        };
        let refused = back_up(&request(false), &mut |_| {}).unwrap_err();
        assert_eq!(format!("{refused:#}"), already_there(&destination));
        assert_eq!(
            fs::read_to_string(&destination).unwrap(),
            "somebody's own file"
        );
        assert_eq!(
            fs::read_dir(&folder).unwrap().count(),
            1,
            "a refused backup leaves nothing beside the file it would not replace"
        );

        let replaced = back_up(&request(true), &mut |_| {}).unwrap();
        assert_eq!(replaced.path, destination);
        assert!(fs::read_to_string(&destination)
            .unwrap()
            .contains("=transcript"));
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);

        // A file that appears at the chosen name while the backup is made is
        // not replaced either.
        let raced = folder.join("raced.zip");
        let unfinished = folder.join(".seeddesk-mutator-backup-raced.partial");
        seeddesk_atomic_file::write(&unfinished, "zip").unwrap();
        seeddesk_atomic_file::write(&raced, "arrived meanwhile").unwrap();
        let partial = Unfinished {
            path: unfinished.clone(),
            published: false,
        };
        let error = publish(partial, &raced, false).unwrap_err();
        assert_eq!(format!("{error:#}"), already_there(&raced));
        assert_eq!(fs::read_to_string(&raced).unwrap(), "arrived meanwhile");
        assert!(
            !unfinished.exists(),
            "the unfinished zip goes with the refusal"
        );

        // A folder is never a file to save as, agreed or not.
        let error = back_up(
            &BackupRequest {
                destination: &folder,
                ..request(true)
            },
            &mut |_| {},
        )
        .unwrap_err();
        assert!(format!("{error:#}").ends_with("is a folder. Export again and choose a file name."));
    }

    #[test]
    fn a_failed_backup_says_why_and_leaves_nothing_behind() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let (shared, _socket) = shared_state(root.path());
        let folder = root.path().join("backups");
        fs::create_dir(&folder).unwrap();
        let seven_zip = stand_in_7zip(root.path());
        seeddesk_atomic_file::write(root.path().join("FAIL"), "").unwrap();
        let error = back_up(
            &BackupRequest {
                shared_state: &shared,
                destination: &folder.join("backup.zip"),
                replace: false,
                seven_zip: &seven_zip,
            },
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "7-Zip could not write the backup: ERROR: there is no room left on the device"
        );
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        assert_eq!(
            fs::read_dir(shared.join(STAGING_DIRECTORY_NAME))
                .unwrap()
                .count(),
            0
        );

        let missing = back_up(
            &BackupRequest {
                shared_state: &shared,
                destination: &root.path().join("gone/backup.zip"),
                replace: false,
                seven_zip: &seven_zip,
            },
            &mut |_| {},
        )
        .unwrap_err();
        assert!(format!("{missing:#}").starts_with("Could not open the folder "));
    }

    #[test]
    fn only_what_a_finished_run_left_behind_is_removed() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let this = RunName::of_this_process().unwrap();
        let living = this.name(PARTIAL_NAME_PREFIX, PARTIAL_NAME_SUFFIX);
        let gone = RunName {
            start_ticks: this.start_ticks + 1,
            ..RunName::of_this_process().unwrap()
        }
        .name(PARTIAL_NAME_PREFIX, PARTIAL_NAME_SUFFIX);
        for name in [
            living.as_str(),
            gone.as_str(),
            ".seeddesk-mutator-backup-notes.partial",
            "seeddesk-mutator-backup-2026-10-09-0241.zip",
        ] {
            seeddesk_atomic_file::write(root.path().join(name), "").unwrap();
        }
        remove_abandoned(root.path(), PARTIAL_NAME_PREFIX, PARTIAL_NAME_SUFFIX);
        let mut left = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        left.sort();
        let mut expected = vec![
            ".seeddesk-mutator-backup-notes.partial".to_owned(),
            living,
            "seeddesk-mutator-backup-2026-10-09-0241.zip".to_owned(),
        ];
        expected.sort();
        assert_eq!(left, expected);
    }

    #[test]
    fn a_percentage_is_believed_only_where_one_can_stand() {
        let mut heard = Vec::new();
        let mut percentages = Percentages::default();
        for chunk in [
            &b"  3% 1 + 50% off.png\x08\x08"[..],
            b" 4",
            b"2% 9 + 7%\r100%",
            b"\rx7%\r101%\r 9 9%",
        ] {
            percentages.read(chunk, &mut |percent| heard.push(percent));
        }
        assert_eq!(heard, [3, 42, 100]);
    }
}

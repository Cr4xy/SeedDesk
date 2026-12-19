//! Descriptor-relative, incremental workspace traversal and duplication.

use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::{CString, OsStr},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    mem,
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
};

use super::paths::require_owned_real_directory;

/// Files Claude Code writes into a project for one person or one machine, as
/// the repository's `.gitignore` and `scripts/source-fingerprint.sh` list them.
const CLAUDE_CODE_LOCAL_FILES: [&str; 4] = [
    ".claude/settings.local.json",
    ".claude/scheduled_tasks.lock",
    ".claude/scheduled_tasks.json",
    "CLAUDE.local.md",
];

/// Directories Claude Code keeps inside a project for one session or machine:
/// its checkpoints, local subagent memory and nested agent worktrees.
const CLAUDE_CODE_LOCAL_DIRECTORIES: [&str; 3] = [
    ".claude/checkpoints",
    ".claude/agent-memory-local",
    ".claude/worktrees",
];

/// Omits only generated or machine-local state (build output, caches, per-checkout tool state).
/// Untracked and other ignored files are still copied because they may be duplicated user work.
pub(super) fn duplicate_workspace_omits(relative: &Path) -> bool {
    if relative == Path::new(".git")
        || relative == Path::new("target")
        || relative.starts_with("target/")
        || relative == Path::new(".artifacts")
        || relative.starts_with(".artifacts/")
        || relative == Path::new("tests/vm/cache")
        || relative.starts_with("tests/vm/cache/")
        || relative == Path::new("tests/vm/artifacts")
        || relative.starts_with("tests/vm/artifacts/")
        || CLAUDE_CODE_LOCAL_FILES
            .iter()
            .any(|local| relative == Path::new(local))
        || CLAUDE_CODE_LOCAL_DIRECTORIES
            .iter()
            .any(|local| relative.starts_with(local))
        || relative.extension() == Some(OsStr::new("pyc"))
    {
        return true;
    }
    relative
        .components()
        .any(|component| component.as_os_str() == OsStr::new("__pycache__"))
}

pub fn remove_workspace_entry(path: &Path) -> Result<()> {
    enum RemoveWork {
        Visit(PathBuf),
        FinishDirectory(PathBuf),
    }

    // Iterative walk avoids stack overflow on deep trees (unlike std::fs::remove_dir_all);
    // symlink_metadata avoids following links.
    let mut work = vec![RemoveWork::Visit(path.to_path_buf())];
    let mut scheduled = 1_usize;
    while let Some(next) = work.pop() {
        match next {
            RemoveWork::FinishDirectory(path) => {
                fs::remove_dir(&path)
                    .with_context(|| format!("clear new duplicate directory {}", path.display()))?;
            }
            RemoveWork::Visit(path) => {
                let metadata = fs::symlink_metadata(&path)
                    .with_context(|| format!("inspect new duplicate entry {}", path.display()))?;
                if metadata.file_type().is_dir() {
                    work.try_reserve(1).context("reserve workspace cleanup")?;
                    work.push(RemoveWork::FinishDirectory(path.clone()));
                    for child in fs::read_dir(&path).with_context(|| {
                        format!("list new duplicate directory {}", path.display())
                    })? {
                        let child = child.with_context(|| {
                            format!("list new duplicate directory {}", path.display())
                        })?;
                        admit_duplicated_workspace_entry(&mut scheduled, "new duplicate cleanup")?;
                        work.try_reserve(1).context("reserve workspace cleanup")?;
                        work.push(RemoveWork::Visit(child.path()));
                    }
                } else {
                    fs::remove_file(&path)
                        .with_context(|| format!("clear new duplicate entry {}", path.display()))?;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn admit_duplicated_workspace_entry(
    scheduled: &mut usize,
    description: &str,
) -> Result<()> {
    *scheduled = scheduled
        .checked_add(1)
        .with_context(|| format!("{description} entry count overflowed"))?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceEntrySnapshot {
    device: u64,
    inode: u64,
    mode: u32,
    bytes: u64,
    modified_seconds: i64,
    modified_nanoseconds: i64,
    changed_seconds: i64,
    changed_nanoseconds: i64,
}

impl WorkspaceEntrySnapshot {
    pub fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            mode: metadata.mode(),
            bytes: metadata.len(),
            modified_seconds: metadata.mtime(),
            modified_nanoseconds: metadata.mtime_nsec(),
            changed_seconds: metadata.ctime(),
            changed_nanoseconds: metadata.ctime_nsec(),
        }
    }

    fn from_stat(stat: &libc::stat) -> Self {
        Self {
            device: stat.st_dev,
            inode: stat.st_ino,
            mode: stat.st_mode,
            bytes: stat.st_size.max(0) as u64,
            modified_seconds: stat.st_mtime,
            modified_nanoseconds: stat.st_mtime_nsec,
            changed_seconds: stat.st_ctime,
            changed_nanoseconds: stat.st_ctime_nsec,
        }
    }

    fn file_type(self) -> u32 {
        self.mode & libc::S_IFMT
    }
}

pub fn workspace_entry_name(name: &OsStr, description: &str) -> Result<CString> {
    CString::new(name.as_bytes()).with_context(|| format!("{description} contains a NUL byte"))
}

pub(super) fn workspace_entry_snapshot_at(
    directory: RawFd,
    name: &OsStr,
) -> Result<WorkspaceEntrySnapshot> {
    let name = workspace_entry_name(name, "workspace entry name")?;
    let mut stat = mem::MaybeUninit::<libc::stat>::uninit();
    let result = unsafe {
        libc::fstatat(
            directory,
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error()).context("inspect workspace entry");
    }
    Ok(WorkspaceEntrySnapshot::from_stat(unsafe {
        &stat.assume_init()
    }))
}

pub(super) fn open_workspace_entry_at(
    directory: RawFd,
    name: &OsStr,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> Result<File> {
    let name = workspace_entry_name(name, "workspace entry name")?;
    let descriptor = unsafe {
        libc::openat(
            directory,
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error()).context("open workspace entry");
    }
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

pub fn open_pinned_workspace_directory(path: &Path, description: &str) -> Result<File> {
    let inspected = fs::symlink_metadata(path)
        .with_context(|| format!("inspect {description} {}", path.display()))?;
    ensure!(
        inspected.is_dir() && inspected.uid() == unsafe { libc::geteuid() },
        "{description} {} must be a real directory owned by the desktop user",
        path.display()
    );
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("open {description} {}", path.display()))?;
    let opened = directory
        .metadata()
        .with_context(|| format!("inspect opened {description} {}", path.display()))?;
    ensure!(
        opened.is_dir()
            && opened.uid() == unsafe { libc::geteuid() }
            && WorkspaceEntrySnapshot::from_metadata(&opened)
                == WorkspaceEntrySnapshot::from_metadata(&inspected),
        "{description} {} changed while it was opened",
        path.display()
    );
    Ok(directory)
}

pub fn read_pinned_workspace_directory(directory: &File, description: &str) -> Result<fs::ReadDir> {
    // descriptor-path: in-process this process lists a directory it holds open
    fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))
        .with_context(|| format!("list {description}"))
}

pub(super) fn create_workspace_directory_at(directory: RawFd, name: &OsStr) -> Result<()> {
    let name = workspace_entry_name(name, "workspace directory name")?;
    if unsafe { libc::mkdirat(directory, name.as_ptr(), 0o700) } != 0 {
        return Err(io::Error::last_os_error()).context("create workspace directory");
    }
    Ok(())
}

pub(super) fn set_workspace_directory_mode(directory: &File, mode: u32) -> Result<()> {
    if unsafe { libc::fchmod(directory.as_raw_fd(), mode & 0o7777) } != 0 {
        return Err(io::Error::last_os_error()).context("preserve workspace directory mode");
    }
    Ok(())
}

pub(super) fn create_workspace_symlink_at(
    directory: RawFd,
    name: &OsStr,
    target: &Path,
) -> Result<()> {
    let name = workspace_entry_name(name, "workspace symbolic-link name")?;
    let target = CString::new(target.as_os_str().as_bytes())
        .context("workspace symbolic-link target contains a NUL byte")?;
    if unsafe { libc::symlinkat(target.as_ptr(), directory, name.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error()).context("create workspace symbolic link");
    }
    Ok(())
}

pub(super) fn read_pinned_workspace_symlink(link: &File) -> Result<PathBuf> {
    let empty = c"";
    let mut target = vec![0_u8; 256];
    loop {
        let bytes = unsafe {
            libc::readlinkat(
                link.as_raw_fd(),
                empty.as_ptr(),
                target.as_mut_ptr().cast(),
                target.len(),
            )
        };
        if bytes < 0 {
            return Err(io::Error::last_os_error()).context("read pinned workspace symbolic link");
        }
        let bytes = bytes as usize;
        if bytes < target.len() {
            target.truncate(bytes);
            return Ok(PathBuf::from(OsStr::from_bytes(&target)));
        }
        let capacity = target
            .len()
            .checked_mul(2)
            .context("symbolic-link length overflowed")?;
        target
            .try_reserve(capacity - target.len())
            .context("reserve symbolic-link target")?;
        target.resize(capacity, 0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkspaceCopyObservation {
    Inspected,
    FileCopied,
}

/// Copy only data extents when the filesystem reports holes. Filesystems
/// without extent seeking use bounded reads and leave all-zero blocks unwritten.
/// Neither path allocates storage proportional to a sparse file's logical size.
fn copy_sparse_file(source: &mut File, destination: &mut File, length: u64) -> Result<u64> {
    let mut offset = 0;
    while offset < length {
        let data =
            unsafe { libc::lseek(source.as_raw_fd(), offset as libc::off_t, libc::SEEK_DATA) };
        if data < 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::ENXIO) => break, // Only a trailing hole remains.
                Some(libc::EINVAL | libc::EOPNOTSUPP) => {
                    return copy_sparse_file_scanned(source, destination, length);
                }
                _ => return Err(error).context("seek duplicate source data"),
            }
        }
        let data = data as u64;
        ensure!(data >= offset, "source data extent moved backwards");
        if data >= length {
            break;
        }
        let hole = unsafe { libc::lseek(source.as_raw_fd(), data as libc::off_t, libc::SEEK_HOLE) };
        if hole < 0 {
            let error = io::Error::last_os_error();
            if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::EOPNOTSUPP)) {
                return copy_sparse_file_scanned(source, destination, length);
            }
            return Err(error).context("seek duplicate source hole");
        }
        let end = (hole as u64).min(length);
        ensure!(end > data, "source data extent did not advance");
        source.seek(SeekFrom::Start(data))?;
        destination.seek(SeekFrom::Start(data))?;
        let count = io::copy(&mut (&mut *source).take(end - data), destination)?;
        ensure!(
            count == end - data,
            "source file shortened during duplication"
        );
        offset = end;
    }
    destination.set_len(length)?;
    Ok(length)
}

pub(super) fn copy_sparse_file_scanned(
    source: &mut File,
    destination: &mut File,
    length: u64,
) -> Result<u64> {
    source.rewind()?;
    destination.rewind()?;
    destination.set_len(0)?;
    let mut buffer = [0_u8; 64 * 1024];
    let mut copied = 0;
    while copied < length {
        let wanted = (length - copied).min(buffer.len() as u64) as usize;
        let count = source.read(&mut buffer[..wanted])?;
        ensure!(count != 0, "source file shortened during duplication");
        // Zero runs use filesystem-block-sized pieces even when adjacent
        // data shares the read buffer, preserving interior and trailing holes.
        for block in buffer[..count].chunks(4096) {
            if block.iter().all(|byte| *byte == 0) {
                destination.seek(SeekFrom::Current(block.len() as i64))?;
            } else {
                destination.write_all(block)?;
            }
        }
        copied += count as u64;
    }
    destination.set_len(length)?;
    Ok(copied)
}

/// Replaces a new linked worktree's checkout with the source chat's exact non-generated state
/// (committed, modified, deleted, and untracked) without mutating the source.
/// Preserves only the destination's `.git` pointer, which belongs to the new linked worktree.
pub(super) fn copy_workspace_contents(source: &Path, destination: &Path) -> Result<()> {
    copy_workspace_contents_observed(source, destination, |_, _| {})
}

pub(super) fn copy_workspace_contents_observed(
    source: &Path,
    destination: &Path,
    mut observe: impl FnMut(&Path, WorkspaceCopyObservation),
) -> Result<()> {
    require_owned_real_directory(source, "source Mutator worktree")?;
    require_owned_real_directory(destination, "new duplicate worktree")?;
    for entry in fs::read_dir(destination)
        .with_context(|| format!("list new duplicate worktree {}", destination.display()))?
    {
        let entry = entry
            .with_context(|| format!("list new duplicate worktree {}", destination.display()))?;
        if entry.file_name() != OsStr::new(".git") {
            remove_workspace_entry(&entry.path())?;
        }
    }

    struct CopyDirectory {
        source: File,
        destination: File,
        relative: PathBuf,
        entries: fs::ReadDir,
        snapshot: WorkspaceEntrySnapshot,
        preserve_mode: bool,
    }

    let source_root = open_pinned_workspace_directory(source, "source Mutator worktree")?;
    let destination_root = open_pinned_workspace_directory(destination, "new duplicate worktree")?;
    let source_snapshot = WorkspaceEntrySnapshot::from_metadata(&source_root.metadata()?);
    let source_entries = read_pinned_workspace_directory(&source_root, "source worktree root")?;
    let mut work = vec![CopyDirectory {
        source: source_root,
        destination: destination_root,
        relative: PathBuf::new(),
        entries: source_entries,
        snapshot: source_snapshot,
        preserve_mode: false,
    }];
    let mut scheduled = 0_usize;
    while !work.is_empty() {
        let next = {
            let current = work.last_mut().expect("copy stack is nonempty");
            current.entries.next()
        };
        let Some(next) = next else {
            let finished = work.pop().expect("copy stack is nonempty");
            let after = WorkspaceEntrySnapshot::from_metadata(&finished.source.metadata()?);
            ensure!(
                after == finished.snapshot,
                "source worktree directory {} changed during duplication",
                source.join(&finished.relative).display()
            );
            if finished.preserve_mode {
                set_workspace_directory_mode(&finished.destination, finished.snapshot.mode)
                    .with_context(|| {
                        format!(
                            "preserve duplicate directory mode {}",
                            destination.join(&finished.relative).display()
                        )
                    })?;
            }
            finished.destination.sync_all().with_context(|| {
                format!(
                    "sync duplicate directory {}",
                    destination.join(&finished.relative).display()
                )
            })?;
            continue;
        };
        let next = next.with_context(|| {
            let current = work.last().expect("copy stack is nonempty");
            format!(
                "list duplicate source {}",
                source.join(&current.relative).display()
            )
        })?;
        admit_duplicated_workspace_entry(&mut scheduled, "source worktree")?;
        let name = next.file_name();
        let current = work.last().expect("copy stack is nonempty");
        let relative = current.relative.join(&name);
        if duplicate_workspace_omits(&relative) {
            continue;
        }
        let source_path = source.join(&relative);
        let destination_path = destination.join(&relative);
        let inspected = workspace_entry_snapshot_at(current.source.as_raw_fd(), &name)
            .with_context(|| format!("inspect duplicate source {}", source_path.display()))?;
        observe(&relative, WorkspaceCopyObservation::Inspected);
        if inspected.file_type() == libc::S_IFDIR {
            let source_directory = open_workspace_entry_at(
                current.source.as_raw_fd(),
                &name,
                libc::O_RDONLY | libc::O_DIRECTORY,
                0,
            )
            .with_context(|| format!("open duplicate source {}", source_path.display()))?;
            ensure!(
                WorkspaceEntrySnapshot::from_metadata(&source_directory.metadata()?) == inspected,
                "source worktree directory {} changed identity during duplication",
                source_path.display()
            );
            create_workspace_directory_at(current.destination.as_raw_fd(), &name).with_context(
                || format!("create duplicate directory {}", destination_path.display()),
            )?;
            let destination_directory = open_workspace_entry_at(
                current.destination.as_raw_fd(),
                &name,
                libc::O_RDONLY | libc::O_DIRECTORY,
                0,
            )
            .with_context(|| format!("open duplicate directory {}", destination_path.display()))?;
            let child_entries = read_pinned_workspace_directory(
                &source_directory,
                &source_path.display().to_string(),
            )?;
            work.try_reserve(1)
                .context("reserve workspace copy traversal")?;
            work.push(CopyDirectory {
                source: source_directory,
                destination: destination_directory,
                relative,
                entries: child_entries,
                snapshot: inspected,
                preserve_mode: true,
            });
        } else if inspected.file_type() == libc::S_IFREG {
            let mut source_file = open_workspace_entry_at(
                current.source.as_raw_fd(),
                &name,
                libc::O_RDONLY | libc::O_NONBLOCK,
                0,
            )
            .with_context(|| format!("open duplicate source {}", source_path.display()))?;
            ensure!(
                WorkspaceEntrySnapshot::from_metadata(&source_file.metadata()?) == inspected,
                "source worktree file {} changed identity during duplication",
                source_path.display()
            );
            let mut destination_file = open_workspace_entry_at(
                current.destination.as_raw_fd(),
                &name,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                inspected.mode & 0o7777,
            )
            .with_context(|| format!("create duplicate file {}", destination_path.display()))?;
            let copied = copy_sparse_file(&mut source_file, &mut destination_file, inspected.bytes)
                .with_context(|| {
                    format!(
                        "copy duplicate file {} to {}",
                        source_path.display(),
                        destination_path.display()
                    )
                })?;
            ensure!(
                copied == inspected.bytes,
                "source worktree file {} changed length during duplication",
                source_path.display()
            );
            observe(&relative, WorkspaceCopyObservation::FileCopied);
            ensure!(
                WorkspaceEntrySnapshot::from_metadata(&source_file.metadata()?) == inspected,
                "source worktree file {} changed during duplication",
                source_path.display()
            );
            if unsafe { libc::fchmod(destination_file.as_raw_fd(), inspected.mode & 0o7777) } != 0 {
                return Err(io::Error::last_os_error()).with_context(|| {
                    format!(
                        "preserve duplicate file mode {}",
                        destination_path.display()
                    )
                });
            }
            destination_file
                .sync_all()
                .with_context(|| format!("sync duplicate file {}", destination_path.display()))?;
        } else if inspected.file_type() == libc::S_IFLNK {
            let source_link =
                open_workspace_entry_at(current.source.as_raw_fd(), &name, libc::O_PATH, 0)
                    .with_context(|| format!("open duplicate link {}", source_path.display()))?;
            ensure!(
                WorkspaceEntrySnapshot::from_metadata(&source_link.metadata()?) == inspected,
                "source worktree symbolic link {} changed identity during duplication",
                source_path.display()
            );
            let target = read_pinned_workspace_symlink(&source_link)
                .with_context(|| format!("read duplicate link {}", source_path.display()))?;
            create_workspace_symlink_at(current.destination.as_raw_fd(), &name, &target)
                .with_context(|| format!("copy duplicate link {}", destination_path.display()))?;
        } else {
            bail!(
                "source worktree entry {} is neither a regular file, directory, nor symbolic link",
                source_path.display()
            );
        }
    }
    Ok(())
}

//! Owned-directory, pinned-anchor, and hard-link path primitives.

use crate::sync_directory;
use crate::ChatStartupRefusalReason;
use anyhow::{bail, Context, Result};
use seeddesk_core::system::owner_is_immutable_root;
use std::{
    ffi::{CString, OsStr},
    fs::{self, File},
    io,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum DirectoryFence {
    NameInParent,
    /// The directory's own inode metadata, such as its mode.
    OwnMetadata,
}

/// Include birth time to distinguish recreated directories if the filesystem reuses an inode.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct FencedDirectory {
    fence: DirectoryFence,
    path: PathBuf,
    device: u64,
    inode: u64,
    born: Option<SystemTime>,
}

/// Cache completed directory fsyncs per inode; repeated ext4 directory fsyncs force
/// whole-filesystem journal flushes.
static FENCED_DIRECTORIES: Mutex<std::collections::BTreeSet<FencedDirectory>> =
    Mutex::new(std::collections::BTreeSet::new());

impl FencedDirectory {
    fn observe(fence: DirectoryFence, path: &Path, label: &str) -> Result<Self> {
        let metadata = fs::symlink_metadata(path)
            .with_context(|| format!("inspect {label} {}", path.display()))?;
        Ok(Self {
            fence,
            path: path.to_path_buf(),
            device: metadata.dev(),
            inode: metadata.ino(),
            born: metadata.created().ok(),
        })
    }

    fn completed(&self) -> bool {
        FENCED_DIRECTORIES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(self)
    }

    fn record(self) {
        FENCED_DIRECTORIES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(self);
    }
}

pub fn require_real_directory(path: &Path, label: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect {label} {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!("{label} {} must be a real directory", path.display());
    }
    Ok(())
}

pub(super) fn create_or_verify_real_directory(path: &Path, label: &str) -> Result<()> {
    create_or_verify_real_directory_observed(path, label, |parent| {
        sync_directory(parent, &format!("parent of {label}"))
    })
}

pub fn create_or_verify_real_directory_observed(
    path: &Path,
    label: &str,
    sync_parent: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    create_or_verify_real_directory_with_mode(path, None, label, sync_parent)
}

fn create_or_verify_real_directory_with_mode(
    path: &Path,
    mode: Option<u32>,
    label: &str,
    sync_parent: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let created = {
        let mut builder = fs::DirBuilder::new();
        if let Some(mode) = mode {
            builder.mode(mode);
        }
        match builder.create(path) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
            Err(error) => {
                return Err(error).with_context(|| format!("create {label} {}", path.display()))
            }
        }
    };
    require_real_directory(path, label)?;
    // Fence the parent even on EEXIST in case another Mutator created the directory without
    // fsyncing its parent.
    let fenced = FencedDirectory::observe(DirectoryFence::NameInParent, path, label)?;
    if !created && fenced.completed() {
        return Ok(());
    }
    let parent = path
        .parent()
        .with_context(|| format!("{label} {} has no parent directory", path.display()))?;
    sync_parent(parent)?;
    fenced.record();
    Ok(())
}

/// Skip chmod when the mode already matches to avoid updating ctime and dirtying the inode.
pub fn restrict_directory_mode(path: &Path, mode: u32, label: &str) -> Result<bool> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect {label} {}", path.display()))?;
    if metadata.permissions().mode() & 0o7777 == mode {
        return Ok(false);
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .with_context(|| format!("restrict {label} {}", path.display()))?;
    Ok(true)
}

/// Restricts mode and fsyncs directory inode metadata; pays the fence on first per-process
/// observation (in case another process skipped fencing) and whenever mode changed.
pub fn restrict_directory_durably(path: &Path, mode: u32, label: &str) -> Result<()> {
    let changed = restrict_directory_mode(path, mode, label)?;
    let fenced = FencedDirectory::observe(DirectoryFence::OwnMetadata, path, label)?;
    if !changed && fenced.completed() {
        return Ok(());
    }
    sync_directory(path, &format!("{label} metadata"))?;
    fenced.record();
    Ok(())
}

/// Only for directories no sandbox can write. Below a chat's directory,
/// worktree, gate checkout or Quarantine cell use `HeldDirectory`.
pub fn require_real_subdirectory(root: &Path, relative: &Path, label: &str) -> Result<PathBuf> {
    require_real_directory(root, "trusted directory root")?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(component) = component else {
            bail!("{label} relative path must contain only normal components");
        };
        current.push(component);
        require_real_directory(&current, label)?;
    }
    Ok(current)
}

/// Only for directories no sandbox can write. Below a chat's directory,
/// worktree, gate checkout or Quarantine cell use `HeldDirectory`.
pub fn create_or_verify_real_subdirectory(
    root: &Path,
    relative: &Path,
    label: &str,
) -> Result<PathBuf> {
    require_real_directory(root, "trusted directory root")?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(component) = component else {
            bail!("{label} relative path must contain only normal components");
        };
        current.push(component);
        create_or_verify_real_directory(&current, label)?;
    }
    Ok(current)
}

/// Create or verify every normal directory component under `root` as an owned
/// real directory with owner-only `0700` permissions, never inheriting a
/// permissive umask at creation and durably restricting existing directories.
pub fn create_or_verify_private_subdirectory(
    root: &Path,
    relative: &Path,
    label: &str,
) -> Result<PathBuf> {
    require_real_directory(root, "trusted directory root")?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(component) = component else {
            bail!("{label} relative path must contain only normal components");
        };
        current.push(component);
        create_or_verify_real_directory_with_mode(&current, Some(0o700), label, |parent| {
            sync_directory(parent, &format!("parent of {label}"))
        })?;
        require_owned_real_directory(&current, label)?;
        restrict_directory_durably(&current, 0o700, label)?;
    }
    Ok(current)
}

pub use seeddesk_workflow::sandbox_bind_anchor::anchor_sandbox_bind_directory;
#[cfg(test)]
pub(super) use seeddesk_workflow::sandbox_bind_anchor::SANDBOX_BIND_ANCHOR_NAME;

pub fn require_owned_real_directory(path: &Path, label: &str) -> Result<()> {
    require_real_directory(path, label)?;
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect {label} ownership at {}", path.display()))?;
    let effective_uid = unsafe { libc::geteuid() };
    if metadata.uid() != effective_uid {
        bail!(
            "{label} {} must be owned by uid {effective_uid}",
            path.display()
        );
    }
    Ok(())
}

/// Refuse a worktree storage base another account could change. A refusal
/// carries its [`seeddesk_core::storage_base::BasePermissionProblem`].
pub(super) fn require_trusted_worktree_storage_base(path: &Path) -> Result<()> {
    require_real_directory(path, "Mutator worktree storage base")?;
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect worktree storage base {}", path.display()))?;
    let effective_uid = unsafe { libc::geteuid() };
    let owner = if owner_is_immutable_root(metadata.uid()) {
        0
    } else {
        metadata.uid()
    };
    if let Some(problem) = seeddesk_core::storage_base::permission_problem(
        owner,
        metadata.mode(),
        effective_uid,
        || seeddesk_core::storage_base::group_write_is_private(path, metadata.gid(), effective_uid),
    ) {
        return Err(anyhow::Error::new(problem).context(format!(
            "Mutator worktree storage base {} is not safe to use",
            path.display()
        )));
    }
    Ok(())
}

/// Pre-mutation guard on chat storage bases: wraps BasePermissionProblem as non-retriable
/// ChatStartupRefusalReason::StorageNotPrivate (reported once) and passes other errors through.
pub(super) fn refuse_shared_worktree_storage_base(base: &Path) -> Result<()> {
    require_trusted_worktree_storage_base(base).map_err(|error| {
        if error.is::<seeddesk_core::storage_base::BasePermissionProblem>() {
            anyhow::Error::new(ChatStartupRefusalReason::StorageNotPrivate)
                .context(format!("{error:#}"))
        } else {
            error
        }
    })
}

pub use seeddesk_workflow::credential_mirror::open_owned_real_directory;

/// Link via /proc/self/fd with AT_SYMLINK_FOLLOW to keep the source inode pinned instead of
/// re-resolving its path.
pub fn hard_link_open_file_at(file: &File, directory: &File, name: &OsStr) -> io::Result<()> {
    // descriptor-path: in-process linkat of this process's own open file
    let source = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd()))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid descriptor path"))?;
    let name = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "link name contains NUL"))?;
    let result = unsafe {
        libc::linkat(
            libc::AT_FDCWD,
            source.as_ptr(),
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::AT_SYMLINK_FOLLOW,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub fn hard_link_open_file(file: &File, destination: &Path, label: &str) -> Result<()> {
    let parent = destination
        .parent()
        .with_context(|| format!("{label} {} has no parent", destination.display()))?;
    let name = destination
        .file_name()
        .with_context(|| format!("{label} {} has no file name", destination.display()))?;
    let directory = open_owned_real_directory(parent, label)?;
    hard_link_open_file_at(file, &directory, name)
        .with_context(|| format!("link {label} {}", destination.display()))
}

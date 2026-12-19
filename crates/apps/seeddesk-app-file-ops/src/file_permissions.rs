//! Inspect and change access bits via a held fd (identity only, not file contents), released when
//! the dialog closes.
//! Calls must run on the file worker because even metadata opens can block on a filesystem.

use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The access facts observed for the selected object, without resolving names
/// through a potentially remote account database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Details {
    pub owner: u32,
    pub group: u32,
    /// Basic read/write/execute bits plus existing special bits.
    pub mode: u32,
    pub directory: bool,
    /// Only owned regular files and directories can be changed here.
    pub editable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Observation {
    device: u64,
    inode: u64,
    mode: u32,
    owner: u32,
    group: u32,
}

impl Observation {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            mode: metadata.mode(),
            owner: metadata.uid(),
            group: metadata.gid(),
        }
    }
}

/// One immutable inspection. Clones share its exact object descriptor; they
/// never reopen a pathname to grant mutation authority to a replacement.
#[derive(Clone, Debug)]
pub struct Selection {
    path: PathBuf,
    held: Arc<File>,
    observed: Observation,
    details: Details,
}

impl PartialEq for Selection {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
            && self.observed == other.observed
            && Arc::ptr_eq(&self.held, &other.held)
    }
}
impl Eq for Selection {}

impl Selection {
    /// Inspect a single selected entry without reading it or following its
    /// final symlink. Parent aliases are permitted and retain their label.
    pub fn inspect(path: &Path) -> Result<Self, String> {
        let held: File = rustix::fs::open(
            path,
            rustix::fs::OFlags::PATH | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(|error| format!("Could not inspect {}: {error}", path.display()))?
        .into();
        Self::from_held(path.to_path_buf(), Arc::new(held))
    }

    fn from_held(path: PathBuf, held: Arc<File>) -> Result<Self, String> {
        let metadata = held.metadata().map_err(|error| error.to_string())?;
        Ok(Self {
            path,
            held,
            observed: Observation::of(&metadata),
            details: Details {
                owner: metadata.uid(),
                group: metadata.gid(),
                mode: metadata.mode() & 0o7777,
                directory: metadata.is_dir(),
                editable: (metadata.is_file() || metadata.is_dir())
                    && metadata.uid() == rustix::process::geteuid().as_raw(),
            },
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub const fn details(&self) -> Details {
        self.details
    }

    /// Apply only the nine basic access bits, preserving existing special
    /// bits. Refuse changed identity, ownership or modes so stale dialogs do
    /// not overwrite another window's permission edit. Return fresh facts.
    pub fn apply(&self, mode: u32) -> Result<Self, String> {
        if mode & !0o777 != 0 {
            return Err("Choose only read, write and execute permissions.".into());
        }
        if !self.details.editable {
            return Err("Only files and folders you own can be changed here.".into());
        }
        let current = self.held.metadata().map_err(|error| error.to_string())?;
        let named = fs::symlink_metadata(&self.path)
            .map_err(|error| format!("Could not check {}: {error}", self.path.display()))?;
        if Observation::of(&current) != self.observed
            || Observation::of(&named) != self.observed
            || current.uid() != rustix::process::geteuid().as_raw()
        {
            return Err("The selected item or its permissions changed. Inspect it again before applying permissions.".into());
        }
        let requested = (self.details.mode & 0o7000) | mode;
        // O_PATH also opens an owned mode-000 file without reading it. Linux's
        // proc descriptor link names that held inode through rename/unlink;
        // chmod never follows a replacement at the selected pathname.
        rustix::fs::chmod(
            // descriptor-path: in-process chmod of this process's own held inode
            format!("/proc/self/fd/{}", self.held.as_raw_fd()),
            rustix::fs::Mode::from_bits_retain(requested),
        )
        .map_err(|error| format!("Could not change permissions: {error}"))?;
        let result = Self::from_held(self.path.clone(), self.held.clone())?;
        if result.details.mode != requested {
            return Err("The filesystem applied different permissions. Inspect the item again to see its current access.".into());
        }
        Ok(result)
    }
}

#[cfg(test)]
#[path = "file_permissions_tests.rs"]
mod tests;

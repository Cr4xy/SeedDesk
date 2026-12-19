//! Inspects mount boundaries without touching underlying storage so recursive reads detect
//! automounts and remote bridges before asking for metadata.
//! Device numbers alone cannot identify bind mounts, and inspecting a mountpoint can start a
//! network connection.

use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub id: u64,
    pub parent: u64,
    pub point: PathBuf,
    /// Empty when a fixture or damaged record names no filesystem type.
    pub kind: Vec<u8>,
}

impl Mount {
    /// Storage the local filename search and recoverable transfer support.
    /// This identifies the filesystem kind, never promises write access or
    /// durability: the requested operation must still confirm those itself.
    #[must_use]
    pub fn local_files(&self) -> bool {
        matches!(
            self.kind.as_slice(),
            b"ext2"
                | b"ext3"
                | b"ext4"
                | b"btrfs"
                | b"xfs"
                | b"f2fs"
                | b"bcachefs"
                | b"zfs"
                | b"jfs"
                | b"reiserfs"
                | b"nilfs2"
                | b"tmpfs"
                | b"ramfs"
                | b"overlay"
                | b"vfat"
                | b"msdos"
                | b"exfat"
                | b"ntfs"
                | b"ntfs3"
                | b"fuseblk"
                | b"udf"
                | b"iso9660"
                | b"squashfs"
                | b"erofs"
        )
    }
}

#[derive(Clone, Debug)]
pub struct MountTable {
    mounts: Vec<Mount>,
}

impl MountTable {
    pub fn read() -> Result<Self, String> {
        let bytes = std::fs::read("/proc/self/mountinfo")
            .map_err(|error| format!("Could not inspect mounted storage: {error}"))?;
        Self::from_bytes(&bytes)
    }

    /// Parse a complete table. Unknown filesystem types remain visible but
    /// unsupported, so absence of a type never grants permission to traverse.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let mounts = crate::mounts::parse_rows(bytes, false)
            .map_err(|error| match error {
                crate::mounts::MountError::Empty => {
                    "The mounted-storage table contains no mounts.".to_owned()
                }
                crate::mounts::MountError::Cycle => {
                    "The mounted-storage table contains a mount loop.".to_owned()
                }
                _ => "The mounted-storage table could not be read safely.".to_owned(),
            })?
            .into_iter()
            .map(|mount| Mount {
                id: mount.id,
                parent: mount.parent_id,
                point: mount.mount_point,
                kind: mount.fs_type,
            })
            .collect();
        Ok(Self { mounts })
    }

    #[must_use]
    pub fn mounts(&self) -> &[Mount] {
        &self.mounts
    }

    /// Select the visible mount containing an absolute, lexically normalized
    /// path. This never resolves symlinks or triggers an automount.
    #[must_use]
    pub fn mount_for(&self, path: &Path) -> Option<&Mount> {
        if !path.is_absolute()
            || path
                .components()
                .any(|part| matches!(part, Component::ParentDir))
        {
            return None;
        }
        self.mounts
            .iter()
            .filter(|mount| path.starts_with(&mount.point))
            .max_by_key(|mount| mount.point.as_os_str().len())
    }

    /// Every different mount is a boundary, even when it shares a device.
    /// An unclassifiable path is a boundary too.
    #[must_use]
    pub fn is_boundary(&self, path: &Path, root_mount_id: u64) -> bool {
        self.mount_for(path)
            .is_none_or(|mount| mount.id != root_mount_id)
    }
}

pub use crate::mounts::unescape_mount;

#[cfg(test)]
#[path = "scope_tests.rs"]
mod tests;

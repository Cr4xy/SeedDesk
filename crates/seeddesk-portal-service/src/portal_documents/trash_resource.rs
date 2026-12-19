//! Trash-specific incoming descriptor mediation on the bounded portal worker.
//!
//! The private bus supplies the authenticated PID; the application's arguments
//! supply no identity or path authority. Only an ordinary mapping in the same
//! root and mount namespace can qualify. Document, FUSE and private temporary
//! mappings are refused, rather than treating an exported name as its host source.

use std::{
    fs::{self, File},
    io,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::Path,
};

use seeddesk_filesystem::{
    entry::{descriptor_mount_id, open_checked_view, CheckedEntry, EntryError, FileIdentity},
    mounts::MountTable,
};

use super::{classify_caller, open_resource, CallerAccess};

#[derive(Debug)]
pub enum TrashResourceError {
    CallerIdentity,
    CallerGone,
    UnsupportedMapping,
    Entry(EntryError),
    Io(io::Error),
}

impl std::fmt::Display for TrashResourceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CallerIdentity => {
                formatter.write_str("The requesting application could not be identified.")
            }
            Self::CallerGone => formatter
                .write_str("The requesting application ended or changed its filesystem view."),
            Self::UnsupportedMapping => formatter.write_str(
                "This file cannot be moved to Trash from the application's filesystem view.",
            ),
            Self::Entry(error) => error.fmt(formatter),
            Self::Io(_) => formatter.write_str("The file's filesystem view could not be checked."),
        }
    }
}

impl std::error::Error for TrashResourceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Entry(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for TrashResourceError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<EntryError> for TrashResourceError {
    fn from(error: EntryError) -> Self {
        Self::Entry(error)
    }
}

pub struct TrashResource {
    entry: CheckedEntry,
    // Exact export/origin object only. Parent/name and rename observations
    // remain CheckedEntry's independent responsibility.
    origin: open_resource::OpenResource,
    caller: CallerAccess,
    caller_root: File,
    root_identity: FileIdentity,
}

impl TrashResource {
    pub fn entry(&self) -> &CheckedEntry {
        &self.entry
    }

    /// Check immediately before the backend's own pre-rename check. The backend
    /// must still verify the destination and report any move/restoration side effect.
    pub fn revalidate(&self) -> Result<(), TrashResourceError> {
        let mounts =
            MountTable::read_current().map_err(|_| TrashResourceError::UnsupportedMapping)?;
        // Refuse changed/unsupported storage before inspecting the source again.
        require_source_mount(
            &mounts,
            self.entry.logical_path(),
            descriptor_mount_id(self.entry.file())?,
        )?;
        self.revalidate_view(&mounts)
    }

    /// Exact caller/object observation, separate from Desktop's source-storage
    /// policy so disposable temporary fixtures can exercise this mapping too.
    fn revalidate_view(&self, mounts: &MountTable) -> Result<(), TrashResourceError> {
        let pid = native_pid(&self.caller)?;
        if !self.caller.still_alive() {
            return Err(TrashResourceError::CallerGone);
        }
        let current_root =
            open_caller_root(pid, mounts).map_err(|_| TrashResourceError::CallerGone)?;
        if FileIdentity::read_fd(&current_root)? != self.root_identity
            || descriptor_mount_id(&self.caller_root)? != self.root_identity.mount_id
            || FileIdentity::read_fd(&self.caller_root)? != self.root_identity
            || classify_caller(pid).ok().as_ref() != Some(&self.caller)
        {
            return Err(TrashResourceError::CallerGone);
        }
        if !self.origin.writable
            || self.origin.directory()
            || self.origin.path != self.entry.logical_path()
        {
            return Err(TrashResourceError::UnsupportedMapping);
        }
        self.origin
            .revalidate()
            .map_err(|_| TrashResourceError::UnsupportedMapping)?;
        self.entry.revalidate(mounts)?;
        verify_caller_view(
            &current_root,
            self.entry.logical_path(),
            self.entry.identity(),
            mounts,
        )?;
        if !self.caller.still_alive() || classify_caller(pid).ok().as_ref() != Some(&self.caller) {
            return Err(TrashResourceError::CallerGone);
        }
        Ok(())
    }
}

/// The descriptor is consumed once and remains held through the final outcome.
pub fn resolve(pid: u32, descriptor: OwnedFd) -> Result<TrashResource, TrashResourceError> {
    if pid == 0 {
        return Err(TrashResourceError::CallerIdentity);
    }
    let mounts = MountTable::read_current().map_err(|_| TrashResourceError::UnsupportedMapping)?;
    // Reject known foreign roots/namespaces before the shared classifier reads
    // sandbox identity. Root pins are inspected only after fdinfo admission.
    let caller_root = open_caller_root(pid, &mounts)?;
    let caller = classify_caller(pid).map_err(|_| TrashResourceError::CallerIdentity)?;
    native_pid(&caller)?;
    let file = File::from(descriptor);
    // readlink describes the pinned kernel object; never trim a '(deleted)'
    // suffix, which can be literal. The entry check proves the current named
    // inode with nlink1, not the descriptor's historical original directory entry.
    // descriptor-path: in-process this process reads the name of the descriptor it received
    let path = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    if !persistent_path(&path) {
        return Err(TrashResourceError::UnsupportedMapping);
    }
    require_source_mount(&mounts, &path, descriptor_mount_id(&file)?)?;
    // Check the source before the separately pinned caller view. Both walks
    // admit each actual component mount before metadata or further lookup.
    let entry = CheckedEntry::from_file(file, &path, &mounts)?;
    // The general export resolver runs only after Trash's strict native,
    // persistent-path, mount and entry admission. It adds exact object proof,
    // never authority to use the parent directory or to rename the source.
    let origin = open_resource::resolve(None, pid, entry.file().try_clone()?.into(), true)
        .map_err(|_| TrashResourceError::UnsupportedMapping)?;
    if !origin.writable || origin.directory() || origin.path != path {
        return Err(TrashResourceError::UnsupportedMapping);
    }
    let root_identity = FileIdentity::read_fd(&caller_root)?;
    verify_caller_view(&caller_root, &path, entry.identity(), &mounts)?;
    let resource = TrashResource {
        entry,
        origin,
        caller,
        caller_root,
        root_identity,
    };
    resource.revalidate()?;
    Ok(resource)
}

fn native_pid(caller: &CallerAccess) -> Result<u32, TrashResourceError> {
    match caller {
        CallerAccess::Native { pid, .. } => Ok(*pid),
        CallerAccess::Flatpak { .. } => Err(TrashResourceError::UnsupportedMapping),
    }
}

/// Desktop Trash promises a persistent host recovery name. Generic local
/// traversal also permits temporary and overlay mounts, but neither establishes
/// that promise for a source, regardless of the mount point's spelling.
fn require_source_mount(
    mounts: &MountTable,
    path: &Path,
    mount_id: u64,
) -> Result<(), TrashResourceError> {
    let mount = mounts
        .select_checked(path, mount_id)
        .map_err(|_| TrashResourceError::UnsupportedMapping)?;
    if matches!(mount.fs_type.as_slice(), b"tmpfs" | b"ramfs" | b"overlay") {
        return Err(TrashResourceError::UnsupportedMapping);
    }
    Ok(())
}

fn persistent_path(path: &Path) -> bool {
    let bytes = path.as_os_str().as_bytes();
    if !bytes.starts_with(b"/") || bytes.contains(&0) {
        return false;
    }
    let parts = bytes[1..].split(|byte| *byte == b'/');
    if parts
        .into_iter()
        .any(|part| part.is_empty() || part == b"." || part == b"..")
    {
        return false;
    }
    // The helper and application can share a launch-private /tmp while neither
    // sees the host's persistent recovery name. Namespace equality alone does
    // not establish that name; no document/private mapping is translated here.
    !["/tmp", "/var/tmp", "/run", "/proc", "/sys", "/dev"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
}

fn open_caller_root(pid: u32, mounts: &MountTable) -> Result<File, TrashResourceError> {
    let caller_mount = fs::metadata(format!("/proc/{pid}/ns/mnt"))?;
    let helper_mount = fs::metadata("/proc/self/ns/mnt")?;
    if (caller_mount.dev(), caller_mount.ino()) != (helper_mount.dev(), helper_mount.ino()) {
        return Err(TrashResourceError::UnsupportedMapping);
    }
    // This is the one deliberate proc magic-link traversal. The authenticated
    // caller's PID/start ticks and root/namespace reclassification fence it.
    let root = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(format!("/proc/{pid}/root"))?;
    let helper = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open("/")?;
    let selected = mounts
        .mount_for(Path::new("/"))
        .map_err(|_| TrashResourceError::UnsupportedMapping)?;
    if !selected.supports_local_files()
        || descriptor_mount_id(&root)? != selected.id
        || descriptor_mount_id(&helper)? != selected.id
    {
        return Err(TrashResourceError::UnsupportedMapping);
    }
    // Both are now pinned on the expected supported local mount. No foreign
    // root is inspected with statx just to discover that it is unsupported.
    if FileIdentity::read_fd(&root)? != FileIdentity::read_fd(&helper)? {
        return Err(TrashResourceError::UnsupportedMapping);
    }
    Ok(root)
}

fn verify_caller_view(
    root: &File,
    path: &Path,
    expected: FileIdentity,
    mounts: &MountTable,
) -> Result<(), TrashResourceError> {
    let reached = open_checked_view(root, path, mounts)
        .map_err(|_| TrashResourceError::UnsupportedMapping)?;
    if descriptor_mount_id(&reached)? != expected.mount_id {
        return Err(TrashResourceError::UnsupportedMapping);
    }
    if FileIdentity::read_fd(&reached)? != expected {
        return Err(TrashResourceError::UnsupportedMapping);
    }
    Ok(())
}

#[cfg(test)]
#[path = "trash_resource/tests.rs"]
mod tests;

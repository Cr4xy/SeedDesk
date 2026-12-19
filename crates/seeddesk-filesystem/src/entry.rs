//! Observation capability bound to a live fd, not an atomic rename predicate: Linux rename cannot
//! compare source inodes, and a surviving hard link can acquire the observed name between checks.
//! Recheck immediately before rename, check the destination after, and preserve or restore
//! unexpected moves without replacing another entry.

use std::{
    ffi::{CString, OsStr, OsString},
    fs::File,
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::{OsStrExt, OsStringExt},
    },
    path::{Path, PathBuf},
};

use crate::mounts::{MountIdentity, MountTable};

/// The mount ID distinguishes bind mounts that share device/inode numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
    pub mount_id: u64,
}

/// Read mount ID from /proc/self/fdinfo without invoking FUSE/remote backend getattr (unlike
/// statx).
pub fn descriptor_mount_id(file: &File) -> io::Result<u64> {
    let mut bytes = Vec::new();
    File::open(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 64 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The descriptor information is too large.",
        ));
    }
    let mut found = None;
    for line in bytes.split(|byte| *byte == b'\n') {
        if let Some(value) = line.strip_prefix(b"mnt_id:") {
            let value = std::str::from_utf8(value)
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|value| *value != 0)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::Unsupported,
                        "The descriptor has no usable mount identity.",
                    )
                })?;
            if found.replace(value).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "The descriptor has ambiguous mount information.",
                ));
            }
        }
    }
    found.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "The descriptor has no mount identity.",
        )
    })
}

impl FileIdentity {
    pub fn read_fd(file: &File) -> io::Result<Self> {
        Ok(identity(&stat_fd(file)?))
    }

    /// Inspect the one entry in an already-admitted local parent. Pin it without
    /// following symlinks or crossing any mount before asking for metadata.
    pub fn read_at(parent: &File, name: &OsStr) -> io::Result<Self> {
        Ok(identity(&stat_at(parent, name)?))
    }
}

#[derive(Debug)]
pub enum EntryError {
    Io(io::Error),
    InvalidPath,
    AccessMode,
    NotRegular,
    Unlinked,
    AmbiguousLinks,
    PrivatePath,
    UnsupportedMount,
    IdentityChanged,
    ParentChanged,
    MountChanged,
    PermissionDenied,
}

impl std::fmt::Display for EntryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // These errors can cross a portal boundary: never include source names.
        formatter.write_str(match self {
            Self::Io(_) => "The file could not be checked.",
            Self::InvalidPath => "The file has no supported local name.",
            Self::AccessMode => "The file descriptor must grant read and write access.",
            Self::NotRegular => "Only regular files can be moved to Trash this way.",
            Self::Unlinked => "The file has already been deleted.",
            Self::AmbiguousLinks => "This file has more than one name.",
            Self::PrivatePath => "Files in this system or private location are not supported.",
            Self::UnsupportedMount => "This storage does not support this Trash operation.",
            Self::IdentityChanged => "The file changed while it was being checked.",
            Self::ParentChanged => "The containing folder changed while it was being checked.",
            Self::MountChanged => "The file's storage changed while it was being checked.",
            Self::PermissionDenied => {
                "The file or its containing folder no longer permits this operation."
            }
        })
    }
}

impl std::error::Error for EntryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for EntryError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Owns the original descriptor for the entire operation, preventing inode reuse.
/// It never reacquires authority by reopening the source file.
#[derive(Debug)]
pub struct CheckedEntry {
    file: File,
    parent: File,
    basename: OsString,
    logical_path: PathBuf,
    identity: FileIdentity,
    parent_identity: FileIdentity,
    mount: MountIdentity,
    access_flags: i32,
}

impl CheckedEntry {
    /// logical_path must be the host name verified by the caller's adapter; both that name and the
    /// held descriptor are rechecked here.
    /// Temporary namespace policy belongs to that adapter—named local temp files are not inherently
    /// anonymous objects.
    pub fn from_file(
        file: File,
        logical_path: &Path,
        mounts: &MountTable,
    ) -> Result<Self, EntryError> {
        let components = path_components(logical_path)?;
        if system_path(logical_path) {
            return Err(EntryError::PrivatePath);
        }
        let access_flags = read_access_flags(&file)?;
        require_read_write(access_flags)?;
        // Classify via fdinfo before walking/statx so unsupported ancestors cannot trigger
        // automounts or FUSE getattr.
        let mount_id = descriptor_mount_id(&file)?;
        let mount = mounts
            .select_checked(logical_path, mount_id)
            .map_err(|_| EntryError::UnsupportedMount)?
            .clone();
        let original = stat_on_mount(&file, mount_id)?;
        require_regular(&original)?;
        let identity = identity(&original);
        if identity.mount_id != mount_id {
            return Err(EntryError::MountChanged);
        }
        let parent = open_parent(&components, mounts)?;
        let parent_identity = FileIdentity::read_fd(&parent)?;
        if parent_identity.mount_id != identity.mount_id {
            return Err(EntryError::MountChanged);
        }
        let entry = Self {
            file,
            parent,
            basename: OsString::from_vec(components.last().unwrap().to_vec()),
            logical_path: logical_path.to_owned(),
            identity,
            parent_identity,
            mount,
            access_flags,
        };
        entry.revalidate(mounts)?;
        Ok(entry)
    }

    pub fn file(&self) -> &File {
        &self.file
    }
    pub fn parent(&self) -> &File {
        &self.parent
    }
    pub fn basename(&self) -> &OsStr {
        &self.basename
    }
    pub fn logical_path(&self) -> &Path {
        &self.logical_path
    }
    pub fn identity(&self) -> FileIdentity {
        self.identity
    }
    pub fn mount(&self) -> &MountIdentity {
        &self.mount
    }
    pub fn access_flags(&self) -> i32 {
        self.access_flags
    }

    /// Immediately-before-move checks; a successful check cannot close the
    /// subsequent rename race. Supply a newly read kernel mount table.
    pub fn revalidate(&self, mounts: &MountTable) -> Result<(), EntryError> {
        self.verify_source_parent(mounts)?;
        self.verify_at(&self.parent, &self.basename)?;
        let original = stat_fd(&self.file)?;
        require_read_write(read_access_flags(&self.file)?)?;
        writable_filesystem(&self.file)?;
        effective_access(&self.file, libc::W_OK)?;
        let parent = stat_fd(&self.parent)?;
        // SAFETY: geteuid has no arguments and cannot fail.
        let uid = unsafe { libc::geteuid() };
        if !sticky_allows(&parent, &original, uid) {
            return Err(EntryError::PermissionDenied);
        }
        effective_access(&self.parent, libc::W_OK | libc::X_OK)?;
        Ok(())
    }

    /// Verify the original containing folder and mount without requiring the
    /// source name to exist. Use this after a move and before a restoration.
    pub fn verify_source_parent(&self, mounts: &MountTable) -> Result<(), EntryError> {
        let selected = mounts
            .select_checked(&self.logical_path, self.identity.mount_id)
            .map_err(|_| EntryError::MountChanged)?;
        if selected != &self.mount {
            return Err(EntryError::MountChanged);
        }
        if FileIdentity::read_fd(&self.parent)? != self.parent_identity {
            return Err(EntryError::ParentChanged);
        }
        let components = path_components(&self.logical_path)?;
        let reached = open_parent(&components, mounts).map_err(|_| EntryError::ParentChanged)?;
        if FileIdentity::read_fd(&reached)? != self.parent_identity {
            return Err(EntryError::ParentChanged);
        }
        writable_filesystem(&self.parent)?;
        Ok(())
    }

    /// Check the requested original object at the destination or restored name.
    /// This is an observation, never authorization to overwrite or unlink it.
    pub fn verify_at(&self, parent: &File, name: &OsStr) -> Result<(), EntryError> {
        let original = stat_fd(&self.file)?;
        require_regular(&original)?;
        if identity(&original) != self.identity {
            return Err(EntryError::IdentityChanged);
        }
        let named = stat_at(parent, name)?;
        require_regular(&named)?;
        if identity(&named) != self.identity {
            return Err(EntryError::IdentityChanged);
        }
        Ok(())
    }
}

fn path_components(path: &Path) -> Result<Vec<&[u8]>, EntryError> {
    let bytes = path.as_os_str().as_bytes();
    if !bytes.starts_with(b"/") || bytes.contains(&0) {
        return Err(EntryError::InvalidPath);
    }
    let components: Vec<_> = bytes[1..].split(|byte| *byte == b'/').collect();
    if components
        .iter()
        .any(|component| component.is_empty() || *component == b"." || *component == b"..")
    {
        return Err(EntryError::InvalidPath);
    }
    Ok(components)
}

fn system_path(path: &Path) -> bool {
    ["/proc", "/sys", "/dev", "/run"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
}

fn open_parent(components: &[&[u8]], mounts: &MountTable) -> Result<File, EntryError> {
    open_directory_components(&components[..components.len() - 1], mounts)
}

/// Shared source/destination directory observation; never creates a directory.
/// All traversed mounts are classified before opening their paths.
pub(crate) fn open_checked_directory(path: &Path, mounts: &MountTable) -> Result<File, EntryError> {
    if system_path(path) {
        return Err(EntryError::PrivatePath);
    }
    let components = if path.as_os_str().as_bytes() == b"/" {
        Vec::new()
    } else {
        path_components(path)?
    };
    open_directory_components(&components, mounts)
}

fn open_directory_components(
    components: &[&[u8]],
    mounts: &MountTable,
) -> Result<File, EntryError> {
    require_local_ancestor(mounts, Path::new("/"))?;
    // SAFETY: constant terminated path, flags return a new owned descriptor.
    let root = unsafe {
        libc::open(
            c"/".as_ptr(),
            libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_PATH,
        )
    };
    if root < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: the successful open produced an exclusively owned descriptor.
    let root = unsafe { File::from_raw_fd(root) };
    let pinned = walk_from_root(&root, components, mounts, true)?;
    reopen_directory(&pinned)
}

/// Walks components like source/destination admission, allowing explicit local child mounts while
/// refusing unexpected or unsupported mounts before metadata or next lookup.
/// Returns an O_PATH descriptor that cannot grant file write access.
pub fn open_checked_view(
    root: &File,
    path: &Path,
    mounts: &MountTable,
) -> Result<File, EntryError> {
    if system_path(path) {
        return Err(EntryError::PrivatePath);
    }
    let components = path_components(path)?;
    walk_from_root(root, &components, mounts, false)
}

fn walk_from_root(
    root: &File,
    components: &[&[u8]],
    mounts: &MountTable,
    final_directory: bool,
) -> Result<File, EntryError> {
    let mut path = PathBuf::from("/");
    require_local_ancestor(mounts, &path)?;
    let root_mount = mounts
        .mount_for(&path)
        .map_err(|_| EntryError::UnsupportedMount)?;
    let root_stat = stat_on_mount(root, root_mount.id).map_err(|_| EntryError::MountChanged)?;
    if u32::from(root_stat.stx_mode) & libc::S_IFMT != libc::S_IFDIR {
        return Err(EntryError::ParentChanged);
    }
    let mut parent = root.try_clone()?;
    for (index, component) in components.iter().enumerate() {
        path.push(OsStr::from_bytes(component));
        require_local_ancestor(mounts, &path)?;
        let name = CString::new(*component).map_err(|_| EntryError::InvalidPath)?;
        let directory_flag = if final_directory || index + 1 != components.len() {
            libc::O_DIRECTORY
        } else {
            0
        };
        // SAFETY: live directory descriptor and a terminated single basename.
        // O_PATH never invokes the candidate's filesystem open callback. The
        // lookup belongs to the previous, already-proven local directory.
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_PATH | directory_flag | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: openat returned a new exclusively owned descriptor.
        parent = unsafe { File::from_raw_fd(fd) };
        let selected = mounts
            .mount_for(&path)
            .map_err(|_| EntryError::UnsupportedMount)?;
        // No statx on a candidate whose mount does not match the admitted row.
        stat_on_mount(&parent, selected.id).map_err(|_| EntryError::MountChanged)?;
    }
    Ok(parent)
}

fn reopen_directory(pinned: &File) -> Result<File, EntryError> {
    let mount_id = descriptor_mount_id(pinned)?;
    let original = stat_on_mount(pinned, mount_id)?;
    // descriptor-path: in-process this process reopens its own pinned directory
    let name = CString::new(format!("/proc/self/fd/{}", pinned.as_raw_fd())).unwrap();
    // SAFETY: this deliberate proc magic-link traversal reopens the pinned,
    // already-classified local object, never its possibly-replaced host name.
    let fd = unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: the successful open returned a newly owned descriptor.
    let readable = unsafe { File::from_raw_fd(fd) };
    if identity(&stat_on_mount(&readable, mount_id)?) != identity(&original) {
        return Err(EntryError::ParentChanged);
    }
    Ok(readable)
}

fn require_local_ancestor(mounts: &MountTable, path: &Path) -> Result<(), EntryError> {
    if !mounts
        .mount_for(path)
        .map_err(|_| EntryError::UnsupportedMount)?
        .supports_local_files()
    {
        return Err(EntryError::UnsupportedMount);
    }
    Ok(())
}

fn read_access_flags(file: &File) -> io::Result<i32> {
    // SAFETY: F_GETFL only inspects the live descriptor.
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(flags)
    }
}

fn require_read_write(flags: i32) -> Result<(), EntryError> {
    if flags & libc::O_PATH != 0 || flags & libc::O_ACCMODE != libc::O_RDWR {
        Err(EntryError::AccessMode)
    } else {
        Ok(())
    }
}

fn require_regular(stat: &libc::statx) -> Result<(), EntryError> {
    if u32::from(stat.stx_mode) & libc::S_IFMT != libc::S_IFREG {
        return Err(EntryError::NotRegular);
    }
    match stat.stx_nlink {
        0 => Err(EntryError::Unlinked),
        1 => Ok(()),
        _ => Err(EntryError::AmbiguousLinks),
    }
}

fn identity(stat: &libc::statx) -> FileIdentity {
    FileIdentity {
        device: libc::makedev(stat.stx_dev_major, stat.stx_dev_minor),
        inode: stat.stx_ino,
        mount_id: stat.stx_mnt_id,
    }
}

fn stat_fd(file: &File) -> io::Result<libc::statx> {
    stat(
        file.as_raw_fd(),
        c"",
        libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW | libc::AT_NO_AUTOMOUNT,
    )
}

fn stat_at(parent: &File, name: &OsStr) -> io::Result<libc::statx> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.contains(&b'/') || bytes == b"." || bytes == b".." {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a single file name.",
        ));
    }
    let name = CString::new(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Invalid file name."))?;
    let mount_id = descriptor_mount_id(parent)?;
    let how = OpenHow {
        flags: (libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC) as u64,
        mode: 0,
        // NO_XDEV | NO_MAGICLINKS | NO_SYMLINKS | BENEATH. A mounted leaf can
        // otherwise enter FUSE between the mount-table read and this lookup.
        resolve: 0x01 | 0x02 | 0x04 | 0x08,
    };
    // SAFETY: live already-admitted local parent, terminated single basename,
    // correctly sized open_how; a success returns a newly owned descriptor.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent.as_raw_fd(),
            name.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat2 returned a new exclusively owned descriptor.
    let pinned = unsafe { File::from_raw_fd(fd as i32) };
    stat_on_mount(&pinned, mount_id)
}

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

fn stat_on_mount(file: &File, expected_mount: u64) -> io::Result<libc::statx> {
    stat_on_mount_with(file, expected_mount, stat_fd)
}

fn stat_on_mount_with(
    file: &File,
    expected_mount: u64,
    metadata: impl FnOnce(&File) -> io::Result<libc::statx>,
) -> io::Result<libc::statx> {
    if descriptor_mount_id(file)? != expected_mount {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The pinned object belongs to another mount.",
        ));
    }
    let stat = metadata(file)?;
    if stat.stx_mnt_id != expected_mount {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The object's mount identity changed.",
        ));
    }
    Ok(stat)
}

fn stat(fd: i32, name: &std::ffi::CStr, flags: i32) -> io::Result<libc::statx> {
    let mut result = std::mem::MaybeUninit::<libc::statx>::zeroed();
    let mask = libc::STATX_TYPE
        | libc::STATX_MODE
        | libc::STATX_NLINK
        | libc::STATX_UID
        | libc::STATX_INO
        | libc::STATX_MNT_ID;
    // SAFETY: live descriptor, terminated name, correctly sized writable statx.
    if unsafe { libc::statx(fd, name.as_ptr(), flags, mask, result.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statx succeeded and initialized the returned structure.
    let result = unsafe { result.assume_init() };
    if result.stx_mask & mask != mask {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The kernel cannot prove this file's mount identity.",
        ));
    }
    Ok(result)
}

fn writable_filesystem(file: &File) -> Result<(), EntryError> {
    let mut result = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: live descriptor and a correctly sized writable result.
    if unsafe { libc::fstatvfs(file.as_raw_fd(), result.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: fstatvfs succeeded and initialized the structure.
    if unsafe { result.assume_init() }.f_flag & libc::ST_RDONLY != 0 {
        return Err(EntryError::UnsupportedMount);
    }
    Ok(())
}

fn effective_access(file: &File, mode: i32) -> Result<(), EntryError> {
    // SAFETY: faccessat2 inspects this live descriptor using an empty path. No
    // fallback through a pathname or real-UID access() can retarget the check.
    let result = unsafe {
        libc::syscall(
            libc::SYS_faccessat2,
            file.as_raw_fd(),
            c"".as_ptr(),
            mode,
            libc::AT_EMPTY_PATH | libc::AT_EACCESS,
        )
    };
    if result != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::PermissionDenied {
            return Err(EntryError::PermissionDenied);
        }
        return Err(error.into());
    }
    Ok(())
}

fn sticky_allows(parent: &libc::statx, source: &libc::statx, uid: u32) -> bool {
    u32::from(parent.stx_mode) & libc::S_ISVTX == 0
        || uid == 0
        || uid == parent.stx_uid
        || uid == source.stx_uid
}

#[cfg(test)]
#[path = "entry_tests.rs"]
mod tests;

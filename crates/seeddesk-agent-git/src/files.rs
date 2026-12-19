//! Opening and reading below held descriptors, never following a link.

use crate::{Error, Result};
use std::{
    ffi::{CString, OsStr},
    fs::{File, OpenOptions},
    io::{self, Read},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::Path,
};

/// The most a Git pointer file (`.git`, `gitdir`, `commondir`) may hold.
pub const MAX_GIT_TOPOLOGY_FILE_BYTES: u64 = 4096;

/// The most a repository's `config`, or a file it includes, may hold.
pub(crate) const MAX_CONFIG_BYTES: u64 = 1 << 20;

pub(crate) fn account() -> u32 {
    // SAFETY: `geteuid` only reads the process's credentials.
    unsafe { libc::geteuid() }
}

fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

/// One path component: neither empty, `.`, `..`, nor holding a `/` or a
/// control character.
pub(crate) fn is_component(name: &[u8]) -> bool {
    !name.is_empty()
        && name != b"."
        && name != b".."
        && !name
            .iter()
            .any(|byte| *byte == b'/' || byte.is_ascii_control())
}

/// `openat(folder, name, flags | O_NOFOLLOW | O_CLOEXEC)` for one component.
pub(crate) fn open_at(folder: BorrowedFd<'_>, name: &OsStr, flags: i32) -> io::Result<OwnedFd> {
    if !is_component(name.as_bytes()) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let name = c_name(name)?;
    // SAFETY: a plain `openat` of a NUL-terminated name below a held folder.
    let descriptor = unsafe {
        libc::openat(
            folder.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel answered a new descriptor, owned here alone.
    Ok(unsafe { OwnedFd::from_raw_fd(descriptor) })
}

/// `struct open_how` of `linux/openat2.h`.
#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

/// Open `path`, an absolute path, with `flags`, refusing a link in any of its
/// components (`openat2` with `RESOLVE_NO_SYMLINKS`).
pub(crate) fn open_without_links(path: &Path, flags: i32) -> io::Result<OwnedFd> {
    if !path.is_absolute() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let name = c_name(path.as_os_str())?;
    let how = OpenHow {
        flags: (flags | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: libc::RESOLVE_NO_SYMLINKS,
    };
    // SAFETY: the kernel reads `how` and the NUL-terminated path.
    let descriptor = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            libc::AT_FDCWD,
            name.as_ptr(),
            std::ptr::addr_of!(how),
            std::mem::size_of::<OpenHow>(),
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel answered a new descriptor, owned here alone.
    Ok(unsafe { OwnedFd::from_raw_fd(descriptor as i32) })
}

pub(crate) fn status(descriptor: BorrowedFd<'_>) -> io::Result<libc::stat> {
    let mut status = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fstat` fills the status of an open descriptor.
    if unsafe { libc::fstat(descriptor.as_raw_fd(), status.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: filled by the successful call above.
    Ok(unsafe { status.assume_init() })
}

pub(crate) fn is_owned_directory(descriptor: BorrowedFd<'_>) -> io::Result<bool> {
    let status = status(descriptor)?;
    Ok(status.st_mode & libc::S_IFMT == libc::S_IFDIR && status.st_uid == account())
}

pub(crate) fn owned_folder_at(
    folder: BorrowedFd<'_>,
    name: &OsStr,
    shown: &Path,
    label: &str,
) -> Result<OwnedFd> {
    let held = open_at(folder, name, libc::O_RDONLY | libc::O_DIRECTORY)
        .map_err(|error| Error::io(format!("open {label} {}", shown.display()), error))?;
    if !is_owned_directory(held.as_fd())
        .map_err(|error| Error::io(format!("inspect {label} {}", shown.display()), error))?
    {
        return Err(Error::new(format!(
            "{label} {} must be a real directory owned by uid {}",
            shown.display(),
            account()
        )));
    }
    Ok(held)
}

/// Read the regular file `name` below `folder`: owned by the account, not
/// empty and at most `maximum` bytes. `Ok(None)` when it does not exist.
pub(crate) fn read_owned_file_at(
    folder: BorrowedFd<'_>,
    name: &OsStr,
    maximum: u64,
    shown: &Path,
    label: &str,
) -> Result<Option<Vec<u8>>> {
    let descriptor = match open_at(folder, name, libc::O_RDONLY | libc::O_NONBLOCK) {
        Ok(descriptor) => descriptor,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::io(
                format!("open {label} {}", shown.display()),
                error,
            ))
        }
    };
    read_owned_file(File::from(descriptor), maximum, shown, label).map(Some)
}

fn read_owned_file(mut file: File, maximum: u64, shown: &Path, label: &str) -> Result<Vec<u8>> {
    let metadata = file
        .metadata()
        .map_err(|error| Error::io(format!("inspect {label} {}", shown.display()), error))?;
    if !metadata.is_file()
        || metadata.uid() != account()
        || metadata.len() == 0
        || metadata.len() > maximum
    {
        return Err(Error::new(format!(
            "{label} {} must be a bounded regular file owned by uid {}",
            shown.display(),
            account()
        )));
    }
    let mut contents = Vec::new();
    Read::by_ref(&mut file)
        .take(maximum + 1)
        .read_to_end(&mut contents)
        .map_err(|error| Error::io(format!("read {label} {}", shown.display()), error))?;
    if contents.len() as u64 != metadata.len() {
        return Err(Error::new(format!(
            "{label} {} changed while it was read",
            shown.display()
        )));
    }
    Ok(contents)
}

/// Read a Git pointer file at `path` without following a link at its last
/// component: a bounded regular file of at most
/// [`MAX_GIT_TOPOLOGY_FILE_BYTES`] bytes, owned by the account.
pub fn read_git_topology_file(path: &Path, label: &str) -> Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| Error::io(format!("open {label} {}", path.display()), error))?;
    read_owned_file(file, MAX_GIT_TOPOLOGY_FILE_BYTES, path, label)
}

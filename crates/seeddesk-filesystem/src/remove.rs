//! Permanent removal below held directories stopping at every mount boundary; run on a worker
//! because filesystem requests can block.
//! The initial parent follows ordinary path/symlink semantics while subsequent lookups are one raw
//! name below a held fd; this does not bind an earlier user confirmation.

use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::fs::{
    open, openat2, statat, unlinkat, AtFlags, Dir, FileType, Mode, OFlags, ResolveFlags,
};
use rustix::io::Errno;

/// The first entry that could not be removed. Earlier entries may be gone.
#[derive(Debug)]
pub enum Error {
    /// No traversal or removal crossed this mount boundary.
    MountBoundary(PathBuf),
    Io {
        path: PathBuf,
        source: io::Error,
    },
    /// Told to stop before this entry, which is untouched.
    Cancelled(PathBuf),
}

impl Error {
    fn at(path: &Path, source: Errno) -> Self {
        if source == Errno::XDEV {
            Self::MountBoundary(path.to_owned())
        } else {
            Self::Io {
                path: path.to_owned(),
                source: source.into(),
            }
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MountBoundary(path) => write!(f, "Mount boundary at {}", path.display()),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::Cancelled(path) => write!(f, "Stopped before {}", path.display()),
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::MountBoundary(_) | Self::Cancelled(_) => None,
        }
    }
}

/// How a removal is stopped and followed while it runs. The flag is read before every entry, so a
/// stop waits for at most the one filesystem request under way.
pub struct Watch<'a> {
    pub cancelled: &'a AtomicBool,
    /// Called once for each entry that is gone.
    pub removed: &'a mut dyn FnMut(),
}

impl Watch<'_> {
    /// Run a removal that nobody stops or follows.
    pub fn none<R>(run: impl FnOnce(&mut Watch<'_>) -> R) -> R {
        run(&mut Watch {
            cancelled: &AtomicBool::new(false),
            removed: &mut || {},
        })
    }

    fn check(&self, path: &Path) -> Result<(), Error> {
        if self.cancelled.load(Ordering::Relaxed) {
            Err(Error::Cancelled(path.to_owned()))
        } else {
            Ok(())
        }
    }
}

/// Removes a file, symlink itself, or directory tree, refusing mount points and same-device bind
/// mounts before traversal while allowing ordinary entries inside a selected volume.
/// Holds one directory stream per active depth and stops at the first error without rollback,
/// returning its exact raw path.
pub fn remove(path: &Path) -> Result<(), Error> {
    Watch::none(|watch| remove_watched(path, watch))
}

/// [`remove`], stopped and followed by `watch`. Entries removed before a stop stay removed.
pub fn remove_watched(path: &Path, watch: &mut Watch<'_>) -> Result<(), Error> {
    remove_with_watch(path, &mut open_directory, watch)
}

/// Removes one raw basename relative to a caller-held parent; `path` labels results only and never
/// reacquires filesystem authority.
/// Returns the first boundary or filesystem failure, including invalid names.
pub fn remove_at(parent: BorrowedFd<'_>, name: &OsStr, path: &Path) -> Result<(), Error> {
    Watch::none(|watch| remove_at_watched(parent, name, path, watch))
}

/// [`remove_at`], stopped and followed by `watch`. Entries removed before a stop stay removed.
pub fn remove_at_watched(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    path: &Path,
    watch: &mut Watch<'_>,
) -> Result<(), Error> {
    let name = basename(name, path)?;
    remove_from(
        parent,
        name,
        path,
        &mut open_directory,
        Policy::default(),
        &mut hold_entry,
        watch,
    )
}

/// Removes `name` under `parent` only while it matches `identity` and is owned by this account,
/// holding each dir without following links or crossing mounts and adding owner rwx only on
/// verified owned dirs (so read-only archive folders delete; missing/replaced names succeed).
/// Linux unlinkat removes a name rather than an inode, so after the pre-check at worst an empty
/// directory that took the name in between is removed.
pub fn remove_own_directory_at(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    path: &Path,
    identity: (u64, u64),
) -> Result<(), Error> {
    remove_own_with(parent, name, path, identity, &mut hold_entry)
}

fn remove_own_with(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    path: &Path,
    identity: (u64, u64),
    hold: &mut impl FnMut(BorrowedFd<'_>, &CStr) -> rustix::io::Result<OwnedFd>,
) -> Result<(), Error> {
    let name = basename(name, path)?;
    let owner = rustix::process::geteuid().as_raw();
    let policy = Policy {
        root: Some(identity),
        owner: Some(owner),
    };
    Watch::none(|watch| remove_from(parent, name, path, &mut open_directory, policy, hold, watch))
}

#[derive(Clone, Copy, Default)]
struct Policy {
    /// The device and inode the removed directory must be.
    root: Option<(u64, u64)>,
    /// The account whose directories are made accessible before entering.
    owner: Option<u32>,
}

fn identity_of(stat: &rustix::fs::Stat) -> (u64, u64) {
    (stat.st_dev, stat.st_ino)
}

/// Hold the entry `name` below `parent` as itself: a link is held as the link,
/// and nothing across a mount is reached, as the walk itself never does.
fn hold_entry(parent: BorrowedFd<'_>, name: &CStr) -> rustix::io::Result<OwnedFd> {
    openat2(
        parent,
        name,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS | ResolveFlags::NO_XDEV,
    )
}

enum Held {
    /// A directory to empty, read through the very object checked.
    Directory(Dir),
    /// Not a directory; its name was removed.
    Removed,
    /// Gone, or not the directory it had to be.
    NotIt,
}

/// Hold `name` below `parent`, check it, and only then make it accessible and
/// open it for reading through that same held object.
fn enter_held(
    parent: BorrowedFd<'_>,
    name: &CStr,
    owner: u32,
    expected: Option<(u64, u64)>,
    hold: &mut impl FnMut(BorrowedFd<'_>, &CStr) -> rustix::io::Result<OwnedFd>,
) -> rustix::io::Result<Held> {
    let held = match hold(parent, name) {
        Ok(held) => held,
        Err(Errno::NOENT) => return Ok(Held::NotIt),
        Err(error) => return Err(error),
    };
    let stat = rustix::fs::fstat(&held)?;
    if expected.is_some_and(|expected| identity_of(&stat) != expected) {
        return Ok(Held::NotIt);
    }
    if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
        if expected.is_some() {
            return Ok(Held::NotIt);
        }
        // Listed as a directory and no longer one: its own name goes, and a
        // link's target is never reached.
        return match unlinkat(parent, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(Held::Removed),
            Err(error) => Err(error),
        };
    }
    if stat.st_uid == owner && stat.st_mode & 0o700 != 0o700 {
        // O_PATH descriptor cannot fchmod directly; chmod on /proc/self/fd targets that exact held
        // directory.
        rustix::fs::chmod(
            // descriptor-path: in-process changes the mode of this process's own held directory
            format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&held)),
            Mode::from_raw_mode((stat.st_mode | 0o700) & 0o7777),
        )?;
    }
    // "." of the held directory is that directory itself, whatever its name
    // names by now.
    let opened = rustix::fs::openat(
        &held,
        c".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    Ok(Held::Directory(Dir::new(opened)?))
}

fn basename(name: &OsStr, path: &Path) -> Result<CString, Error> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(Error::Io {
            path: path.to_owned(),
            source: io::Error::new(io::ErrorKind::InvalidInput, "Expected one raw basename"),
        });
    }
    CString::new(bytes).map_err(|error| Error::Io {
        path: path.to_owned(),
        source: io::Error::new(io::ErrorKind::InvalidInput, error),
    })
}

fn open_directory(parent: BorrowedFd<'_>, name: &CStr) -> rustix::io::Result<Dir> {
    let fd = openat2(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS | ResolveFlags::NO_XDEV,
    )?;
    Dir::new(fd)
}

struct Frame {
    directory: Dir,
    name: CString,
}

#[cfg(test)]
fn remove_with(
    path: &Path,
    directories: &mut impl FnMut(BorrowedFd<'_>, &CStr) -> rustix::io::Result<Dir>,
) -> Result<(), Error> {
    Watch::none(|watch| remove_with_watch(path, directories, watch))
}

fn remove_with_watch(
    path: &Path,
    directories: &mut impl FnMut(BorrowedFd<'_>, &CStr) -> rustix::io::Result<Dir>,
    watch: &mut Watch<'_>,
) -> Result<(), Error> {
    let name = path.file_name().ok_or_else(|| Error::Io {
        path: path.to_owned(),
        source: io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a named entry, not a filesystem root",
        ),
    })?;
    let name = basename(name, path)?;
    let parent_path = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // The parent may itself be on any mounted storage or reached through an
    // ordinary symlink. NO_XDEV belongs to the single entry below it.
    let parent = open(
        parent_path,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| Error::at(path, error))?;
    remove_from(
        parent.as_fd(),
        name,
        path,
        directories,
        Policy::default(),
        &mut hold_entry,
        watch,
    )
}

fn remove_from(
    parent: BorrowedFd<'_>,
    name: CString,
    path: &Path,
    directories: &mut impl FnMut(BorrowedFd<'_>, &CStr) -> rustix::io::Result<Dir>,
    policy: Policy,
    hold: &mut impl FnMut(BorrowedFd<'_>, &CStr) -> rustix::io::Result<OwnedFd>,
    watch: &mut Watch<'_>,
) -> Result<(), Error> {
    watch.check(path)?;
    let directory = match policy.owner {
        None => enter(parent, &name, directories).map_err(|error| Error::at(path, error))?,
        Some(owner) => match enter_held(parent, &name, owner, policy.root, hold)
            .map_err(|error| Error::at(path, error))?
        {
            Held::Directory(directory) => Some(directory),
            Held::Removed | Held::NotIt => None,
        },
    };
    let Some(directory) = directory else {
        (watch.removed)();
        return Ok(());
    };
    let mut frames = vec![Frame { directory, name }];
    let mut current = path.to_owned();
    loop {
        let frame = frames.last_mut().expect("an active directory");
        if let Some(entry) = frame.directory.read() {
            let entry = entry.map_err(|error| Error::at(&current, error))?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            current.push(OsStr::from_bytes(name.to_bytes()));
            watch.check(&current)?;
            let parent = frame
                .directory
                .fd()
                .map_err(|error| Error::at(&current, error))?;
            let entered = match (entry.file_type(), policy.owner) {
                (FileType::Directory | FileType::Unknown, None) => enter(parent, name, directories),
                (FileType::Directory | FileType::Unknown, Some(owner)) => {
                    enter_held(parent, name, owner, None, hold).map(|held| match held {
                        Held::Directory(directory) => Some(directory),
                        Held::Removed | Held::NotIt => None,
                    })
                }
                _ => unlinkat(parent, name, AtFlags::empty()).map(|()| None),
            };
            match entered {
                Ok(Some(directory)) => frames.push(Frame {
                    directory,
                    name: name.to_owned(),
                }),
                Ok(None) | Err(Errno::NOENT) => {
                    (watch.removed)();
                    current.pop();
                }
                Err(error) => return Err(Error::at(&current, error)),
            }
        } else {
            let frame = frames.pop().expect("the completed directory");
            let parent = match frames.last() {
                Some(frame) => frame
                    .directory
                    .fd()
                    .map_err(|error| Error::at(&current, error))?,
                None => {
                    if let Some(identity) = policy.root {
                        match statat(parent, &frame.name, AtFlags::SYMLINK_NOFOLLOW) {
                            Ok(stat) if identity_of(&stat) == identity => {}
                            Ok(_) | Err(Errno::NOENT) => return Ok(()),
                            Err(error) => return Err(Error::at(&current, error)),
                        }
                    }
                    parent
                }
            };
            match unlinkat(parent, &frame.name, AtFlags::REMOVEDIR) {
                Ok(()) | Err(Errno::NOENT) => (watch.removed)(),
                Err(error) => return Err(Error::at(&current, error)),
            }
            current.pop();
            if frames.is_empty() {
                return Ok(());
            }
        }
    }
}

fn enter(
    parent: BorrowedFd<'_>,
    name: &CStr,
    directories: &mut impl FnMut(BorrowedFd<'_>, &CStr) -> rustix::io::Result<Dir>,
) -> rustix::io::Result<Option<Dir>> {
    match directories(parent, name) {
        Ok(directory) => Ok(Some(directory)),
        // NOFOLLOW applies even if a directory was replaced with a symlink
        // after readdir. Unlinking that link never follows its target.
        Err(Errno::NOTDIR | Errno::LOOP) => unlinkat(parent, name, AtFlags::empty()).map(|()| None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[path = "remove_tests.rs"]
mod tests;

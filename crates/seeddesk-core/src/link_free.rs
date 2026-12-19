//! Open a named file or folder for a confined program without following any
//! symbolic link, and walk a path's links the way SeedDesk shows them to the
//! person.
//!
//! A document grant hands a confined program an opened object, never a name:
//! [`open_link_free`] has the kernel resolve the whole name with no symbolic
//! link (and no `/proc` magic link) anywhere in it, and the descriptor it
//! answers is what goes on, so the object granted is exactly the object
//! opened. [`open_beneath`] opens a name below a folder already opened that
//! way, following only links that stay inside it.
//!
//! Strict opens alone would refuse a person's legitimate picks through links
//! (a `/home` that is itself a link, a Documents folder linked to another
//! disk). [`walk_links`] therefore walks a path one component at a time: a
//! link root alone could have placed ([`root_placed`]) is followed silently;
//! the first link anyone else could have placed is reported, so the person is
//! shown where the path really leads before access is given. The walked path
//! it answers contains no link and opens with [`open_link_free`].

use std::{
    collections::{BTreeSet, VecDeque},
    ffi::{CString, OsStr, OsString},
    io,
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::ffi::{OsStrExt, OsStringExt},
    },
    path::{Component, Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};

/// The kernel's own limit on links followed while resolving one path.
pub const MAX_FOLLOWED_LINKS: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    File,
    Folder,
    Either,
}

/// The resolution of every link-free open: through no symbolic link and no
/// `/proc` magic link, anywhere in the path.
fn link_free_flags() -> rustix::fs::ResolveFlags {
    use rustix::fs::ResolveFlags;
    ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS
}

/// The resolution below an opened folder: never above it, through no `/proc`
/// magic link; links that stay inside it are followed.
fn beneath_flags() -> rustix::fs::ResolveFlags {
    use rustix::fs::ResolveFlags;
    ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS
}

fn open_flags(kind: ObjectKind, writable: bool) -> rustix::fs::OFlags {
    use rustix::fs::OFlags;
    let access = if writable {
        OFlags::RDWR
    } else {
        OFlags::RDONLY
    };
    // O_NONBLOCK prevents blocking if the target was replaced with a FIFO before fstat.
    let mut flags = access | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY;
    if kind == ObjectKind::Folder {
        flags |= OFlags::DIRECTORY;
    }
    flags
}

/// Refuses an opened object that is not the kind asked for, or that was
/// already deleted when it was opened.
fn checked(descriptor: OwnedFd, kind: ObjectKind) -> io::Result<OwnedFd> {
    let stat = rustix::fs::fstat(&descriptor)?;
    let file_type = rustix::fs::FileType::from_raw_mode(stat.st_mode);
    let accepted = match kind {
        ObjectKind::File => file_type == rustix::fs::FileType::RegularFile,
        ObjectKind::Folder => file_type == rustix::fs::FileType::Directory,
        ObjectKind::Either => matches!(
            file_type,
            rustix::fs::FileType::RegularFile | rustix::fs::FileType::Directory
        ),
    };
    if !accepted {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the chosen object is not a regular file or folder of the kind asked for",
        ));
    }
    if stat.st_nlink == 0 {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "the chosen object was deleted",
        ));
    }
    Ok(descriptor)
}

/// Opens `path` for reading (and writing if `writable`), close-on-exec and nonblocking, with no
/// symlinks or `/proc` magic links anywhere, refusing wrong kind or unlinked objects. Regular files
/// with additional hard links are allowed.
pub fn open_link_free(path: &Path, kind: ObjectKind, writable: bool) -> io::Result<OwnedFd> {
    let descriptor = rustix::fs::openat2(
        rustix::fs::CWD,
        path,
        open_flags(kind, writable),
        rustix::fs::Mode::empty(),
        link_free_flags(),
    )?;
    checked(descriptor, kind)
}

/// [`open_link_free`] for `relative` below the folder `base`: links that stay
/// inside `base` are followed; an absolute link, a `..` or a link climbing out
/// of it is refused by the kernel.
pub fn open_beneath(
    base: BorrowedFd<'_>,
    relative: &Path,
    kind: ObjectKind,
    writable: bool,
) -> io::Result<OwnedFd> {
    let descriptor = rustix::fs::openat2(
        base,
        relative,
        open_flags(kind, writable),
        rustix::fs::Mode::empty(),
        beneath_flags(),
    )?;
    checked(descriptor, kind)
}

/// The status of `name` in the folder `folder`, the name itself rather than
/// where it leads when it is a link.
pub fn stat_entry(folder: BorrowedFd<'_>, name: &OsStr) -> io::Result<rustix::fs::Stat> {
    Ok(rustix::fs::statat(
        folder,
        name,
        rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
    )?)
}

/// A link on the way to a path that root alone could not have placed. The
/// person is shown `target` and chooses whether to give access to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedLink {
    /// The first such link on the way.
    pub link: PathBuf,
    /// Where the path really leads, every link followed.
    pub target: PathBuf,
}

impl std::fmt::Display for RefusedLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} is a link to {}, which root did not place",
            self.link.display(),
            self.target.display()
        )
    }
}

impl std::error::Error for RefusedLink {}

#[derive(Debug)]
pub struct LinkWalk {
    /// The path with every followed link replaced by its target: it holds no
    /// link.
    pub walked: PathBuf,
    /// The object itself, path-only (`O_PATH`).
    pub object: OwnedFd,
    pub device: u64,
    pub inode: u64,
    /// The `st_mode` of `object`, as inspected when opened.
    pub mode: u32,
    /// Every folder from `/` down to the object's real parent, by device and
    /// inode.
    pub above: Vec<(u64, u64)>,
    /// The first link on the way that root alone could not have placed.
    pub unplaced: Option<PathBuf>,
}

impl LinkWalk {
    pub fn refused_link(&self) -> Option<RefusedLink> {
        self.unplaced.as_ref().map(|link| RefusedLink {
            link: link.clone(),
            target: self.walked.clone(),
        })
    }

    /// Whether the walked object is a directory.
    #[must_use]
    pub fn is_dir(&self) -> bool {
        self.mode & libc::S_IFMT == libc::S_IFDIR
    }

    /// Whether the walked object is a regular file.
    #[must_use]
    pub fn is_file(&self) -> bool {
        self.mode & libc::S_IFMT == libc::S_IFREG
    }
}

/// Whether a link held in a folder with this owner, mode and device is one
/// root alone could have placed: the folder is root's, nobody else may write
/// it, and it is on the filesystem `/` is on.
pub fn root_placed(owner: u32, mode: u32, device: u64, root_device: u64) -> bool {
    owner == 0 && mode & 0o022 == 0 && device == root_device
}

fn c_name(name: &OsStr) -> Result<CString> {
    CString::new(name.as_bytes()).context("a path component contains NUL")
}

fn fstat(fd: &OwnedFd) -> io::Result<libc::stat> {
    // SAFETY: zeroed `stat` is a valid output buffer.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open and `stat` is writable.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat)
}

fn fstatat_nofollow(dir: &OwnedFd, name: &CString) -> io::Result<libc::stat> {
    // SAFETY: zeroed `stat` is a valid output buffer.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir` is open, `name` is NUL-terminated and `stat` is writable.
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(stat)
}

fn open_at(dir: RawFd, name: &CString, flags: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: `name` is NUL-terminated; `openat` returns a new descriptor or -1.
    let fd = unsafe { libc::openat(dir, name.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a new descriptor owned here.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn read_link(link: &OwnedFd) -> io::Result<PathBuf> {
    let mut buffer = vec![0_u8; libc::PATH_MAX as usize + 1];
    // SAFETY: `link` is an `O_PATH` descriptor of a link; the empty name reads
    // that link itself; `buffer` is writable for its length.
    let length = unsafe {
        libc::readlinkat(
            link.as_raw_fd(),
            c"".as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if length < 0 {
        return Err(io::Error::last_os_error());
    }
    let length = usize::try_from(length).unwrap_or(buffer.len());
    if length >= buffer.len() {
        return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    buffer.truncate(length);
    Ok(PathBuf::from(OsString::from_vec(buffer)))
}

fn is_link(stat: &libc::stat) -> bool {
    stat.st_mode & libc::S_IFMT == libc::S_IFLNK
}

fn components_of(path: &Path) -> impl Iterator<Item = OsString> + '_ {
    path.components().filter_map(|component| match component {
        Component::Normal(name) => Some(name.to_owned()),
        Component::ParentDir => Some(OsString::from("..")),
        Component::CurDir | Component::RootDir | Component::Prefix(_) => None,
    })
}

/// Walks absolute `path` from `/`, following root-placed links silently and recording the first
/// non-root-placed link in [`LinkWalk::unplaced`]. Refuses `..` in `path` itself, while `..` in a
/// followed link's target moves to the real parent.
pub fn walk_links(path: &Path) -> Result<LinkWalk> {
    walk_links_trusting(path, |holder, root_device| {
        root_placed(holder.st_uid, holder.st_mode, holder.st_dev, root_device)
    })
}

/// [`walk_links`], with `placed_by_root` deciding from the status of the
/// folder holding a link, and the device of `/`, whether root alone could
/// have placed that link.
pub fn walk_links_trusting(
    path: &Path,
    placed_by_root: impl Fn(&libc::stat, u64) -> bool,
) -> Result<LinkWalk> {
    walk_links_recording(path, placed_by_root, &mut BTreeSet::new())
}

/// [`walk_links_trusting`], also recording in `passed` the `(device, inode)`
/// of every folder in which a name was looked up — including folders holding
/// links followed on the way, and on failure every folder up to the one in
/// which the missing name was looked up.
pub fn walk_links_recording(
    path: &Path,
    placed_by_root: impl Fn(&libc::stat, u64) -> bool,
    passed: &mut BTreeSet<(u64, u64)>,
) -> Result<LinkWalk> {
    let requested = path;
    ensure!(
        requested.is_absolute(),
        "{} is not an absolute path",
        requested.display()
    );
    ensure!(
        !requested
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::Prefix(_))),
        "{} must not contain parent-directory traversal",
        requested.display()
    );
    let root = open_at(
        libc::AT_FDCWD,
        &c_name(OsStr::new("/"))?,
        libc::O_PATH | libc::O_DIRECTORY,
    )
    .context("open / for the link walk")?;
    let root_stat = fstat(&root).context("inspect /")?;
    let root_device = root_stat.st_dev;

    // The folders walked so far, `/` first, each with its identity and mode,
    // beside the path they make up. A `..` in a followed link's target moves
    // to the real parent.
    let mut folders = vec![(
        root,
        (root_stat.st_dev, root_stat.st_ino),
        root_stat.st_mode,
    )];
    let mut walked = PathBuf::from("/");
    let mut pending: VecDeque<OsString> = components_of(requested).collect();
    let mut followed = 0_usize;
    let mut unplaced: Option<PathBuf> = None;
    while let Some(name) = pending.pop_front() {
        if name == ".." {
            if folders.len() > 1 {
                folders.pop();
                walked.pop();
            }
            continue;
        }
        let here = walked.join(&name);
        let c_component = c_name(&name)?;
        let (folder, folder_id, _) = folders.last().expect("the walk always holds /");
        passed.insert(*folder_id);
        let stat = fstatat_nofollow(folder, &c_component)
            .with_context(|| format!("inspect {}", here.display()))?;
        if is_link(&stat) {
            followed += 1;
            ensure!(
                followed <= MAX_FOLLOWED_LINKS,
                "{} leads through too many links",
                requested.display()
            );
            let holder = fstat(folder).with_context(|| format!("inspect {}", walked.display()))?;
            let link = open_at(
                folder.as_raw_fd(),
                &c_component,
                libc::O_PATH | libc::O_NOFOLLOW,
            )
            .with_context(|| format!("open the link {}", here.display()))?;
            ensure!(
                fstat(&link).is_ok_and(|opened| is_link(&opened)),
                "{} changed while SeedDesk checked it",
                here.display()
            );
            let target =
                read_link(&link).with_context(|| format!("read the link {}", here.display()))?;
            if !placed_by_root(&holder, root_device) {
                unplaced.get_or_insert(here);
            }
            if target.is_absolute() {
                folders.truncate(1);
                walked = PathBuf::from("/");
            }
            for component in components_of(&target).collect::<Vec<_>>().into_iter().rev() {
                pending.push_front(component);
            }
            continue;
        }
        // `O_DIRECTORY` on the way makes the kernel mount an automounted
        // folder; a bare `O_PATH` open would not.
        let flags = libc::O_PATH
            | libc::O_NOFOLLOW
            | if pending.is_empty() {
                0
            } else {
                libc::O_DIRECTORY
            };
        let opened = match open_at(folder.as_raw_fd(), &c_component, flags) {
            Ok(opened) => opened,
            Err(error) if matches!(error.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => {
                bail!("{} changed while SeedDesk checked it", here.display())
            }
            Err(error) => {
                return Err(error).with_context(|| format!("open {}", here.display()));
            }
        };
        let opened_stat = fstat(&opened).with_context(|| format!("inspect {}", here.display()))?;
        ensure!(
            !is_link(&opened_stat),
            "{} changed while SeedDesk checked it",
            here.display()
        );
        folders.push((
            opened,
            (opened_stat.st_dev, opened_stat.st_ino),
            opened_stat.st_mode,
        ));
        walked = here;
    }
    let (object, (device, inode), mode) = folders.pop().expect("the walk always holds /");
    let above = folders.into_iter().map(|(_, id, _)| id).collect();
    Ok(LinkWalk {
        walked,
        object,
        device,
        inode,
        mode,
        above,
        unplaced,
    })
}

#[cfg(test)]
#[path = "link_free_tests.rs"]
mod tests;

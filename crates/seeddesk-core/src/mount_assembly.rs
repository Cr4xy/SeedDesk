//! Mount a sandbox's binds onto places held open, before Bubblewrap runs.
//!
//! Bubblewrap 0.9.0 (Ubuntu's and Mint's) looks up each mount destination by
//! name after its own setup, follows links on the way, and creates whatever is
//! missing there; it creates a missing file by opening it for writing. A bind
//! whose destination lies inside a folder that something else can change while
//! a sandbox starts is therefore never handed to Bubblewrap. A small program
//! started in Bubblewrap's place mounts it instead: in a user and mount
//! namespace of its own ([`enter_namespace`]), onto a place opened without
//! following a link ([`open_beneath`], [`open_without_links`]), with the
//! kernel's descriptor-based mount interface ([`clone_path`], [`clone_held`],
//! [`mount_onto`]). Bubblewrap, started next ([`clear_ambient_capabilities`]),
//! binds only the enclosing folder, which carries those mounts in, and creates
//! nothing inside it.
//!
//! The broker's app-home assembly and the Mutator's chat-sandbox assembly both
//! use these calls; each parses its own arguments.

use std::{
    ffi::OsStr,
    io::{self, Write},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Folder,
    /// Anything but a folder: a regular file, and also a device, a pipe or
    /// a socket, which Bubblewrap binds the same way.
    File,
}

impl Kind {
    fn of(mode: u32) -> Self {
        if rustix::fs::FileType::from_raw_mode(mode) == rustix::fs::FileType::Directory {
            Self::Folder
        } else {
            Self::File
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::File => "file",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub device: u64,
    pub inode: u64,
}

impl Identity {
    pub fn to_argument(self) -> String {
        format!("{}:{}", self.device, self.inode)
    }

    pub fn parse(argument: &OsStr) -> Option<Self> {
        let (device, inode) = argument.to_str()?.split_once(':')?;
        Some(Self {
            device: device.parse().ok()?,
            inode: inode.parse().ok()?,
        })
    }
}

pub fn describe(file: impl AsFd) -> io::Result<(Kind, Identity)> {
    let stat = rustix::fs::fstat(file)?;
    Ok((
        Kind::of(stat.st_mode),
        Identity {
            device: stat.st_dev,
            inode: stat.st_ino,
        },
    ))
}

/// Whether `place` names something below its root by plain names only: not
/// absolute, not empty, and without `.`, `..` or empty components.
pub fn is_plain_relative(place: &Path) -> bool {
    let bytes = place.as_os_str().as_bytes();
    !bytes.is_empty()
        && bytes
            .split(|byte| *byte == b'/')
            .all(|name| !name.is_empty() && name != b"." && name != b"..")
}

/// Caller must be single-threaded (kernel rejects CLONE_NEWUSER otherwise); maps uid/gid to
/// themselves rather than 0 so Bubblewrap starts without namespace capabilities.
pub fn enter_namespace() -> io::Result<()> {
    use rustix::thread::UnshareFlags;
    // SAFETY: getuid and getgid only read this process's own ids.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    // SAFETY: the flags share no descriptor table between threads, and the
    // caller is single-threaded.
    unsafe { rustix::thread::unshare_unsafe(UnshareFlags::NEWUSER | UnshareFlags::NEWNS)? };
    write_process_file("setgroups", "deny")?;
    write_process_file("uid_map", &format!("{uid} {uid} 1\n"))?;
    write_process_file("gid_map", &format!("{gid} {gid} 1\n"))?;
    // A slave receives what is mounted and unmounted on this computer after
    // the sandbox starts, as Bubblewrap's own tree does, and passes nothing
    // back: what the assembly mounts stays in its namespace.
    rustix::mount::mount_change(
        "/",
        rustix::mount::MountPropagationFlags::DOWNSTREAM
            | rustix::mount::MountPropagationFlags::REC,
    )?;
    Ok(())
}

fn write_process_file(name: &str, text: &str) -> io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(Path::new("/proc/self").join(name))?;
    file.write_all(text.as_bytes())
}

const PATH_ONLY: rustix::fs::OFlags = rustix::fs::OFlags::PATH.union(rustix::fs::OFlags::CLOEXEC);

/// `folder` itself, as a path-only folder descriptor, when its last component
/// is no link.
pub fn open_folder(folder: &Path) -> io::Result<OwnedFd> {
    use rustix::fs::{open, Mode, OFlags};
    Ok(open(
        folder,
        PATH_ONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW,
        Mode::empty(),
    )?)
}

/// `path`, an absolute path, as a path-only descriptor, through no link and
/// no `/proc` magic link anywhere on the way.
pub fn open_without_links(path: &Path) -> io::Result<OwnedFd> {
    use rustix::fs::{openat2, Mode, ResolveFlags, CWD};
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path must be absolute",
        ));
    }
    Ok(openat2(
        CWD,
        path,
        PATH_ONLY,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    )?)
}

/// `place` below the folder `root`, as a path-only descriptor: never above
/// it, through no link and no `/proc` magic link. Mounts on the way are
/// crossed, so a place inside an earlier mount is reached through it.
pub fn open_beneath(root: impl AsFd, place: &Path) -> io::Result<OwnedFd> {
    use rustix::fs::{openat2, Mode, ResolveFlags};
    if !is_plain_relative(place) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the place must name something below its folder by plain names",
        ));
    }
    Ok(openat2(
        root,
        place,
        PATH_ONLY,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    )?)
}

fn clone_flags() -> rustix::mount::OpenTreeFlags {
    use rustix::mount::OpenTreeFlags;
    // Bubblewrap's binds are recursive too.
    OpenTreeFlags::OPEN_TREE_CLONE | OpenTreeFlags::OPEN_TREE_CLOEXEC | OpenTreeFlags::AT_RECURSIVE
}

pub fn clone_path(source: &Path) -> io::Result<OwnedFd> {
    Ok(rustix::mount::open_tree(
        rustix::fs::CWD,
        source,
        clone_flags(),
    )?)
}

pub fn clone_held(held: impl AsFd) -> io::Result<OwnedFd> {
    Ok(rustix::mount::open_tree(
        held,
        "",
        clone_flags() | rustix::mount::OpenTreeFlags::AT_EMPTY_PATH,
    )?)
}

fn make_read_only(tree: impl AsFd) -> io::Result<()> {
    // rustix has no `mount_setattr`, so it is called directly.
    let attributes = libc::mount_attr {
        attr_set: libc::MOUNT_ATTR_RDONLY,
        attr_clr: 0,
        propagation: 0,
        userns_fd: 0,
    };
    // SAFETY: the descriptor is open for the call's duration, the path is a
    // NUL-terminated empty string, and `attributes` is a valid `mount_attr`
    // of the size passed.
    let result = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            tree.as_fd().as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH | libc::AT_RECURSIVE,
            &attributes as *const libc::mount_attr,
            std::mem::size_of::<libc::mount_attr>(),
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub fn mount_onto(tree: OwnedFd, place: impl AsFd, kind: Kind, read_only: bool) -> io::Result<()> {
    use rustix::mount::{move_mount, MoveMountFlags};
    for (what, file) in [("source", tree.as_fd()), ("place", place.as_fd())] {
        let (found, _) = describe(file)?;
        if found != kind {
            return Err(io::Error::other(format!(
                "the {what} is no {}",
                kind.name()
            )));
        }
    }
    if read_only {
        make_read_only(&tree)?;
    }
    move_mount(
        &tree,
        "",
        place,
        "",
        MoveMountFlags::MOVE_MOUNT_F_EMPTY_PATH | MoveMountFlags::MOVE_MOUNT_T_EMPTY_PATH,
    )?;
    Ok(())
}

/// Clears ambient capabilities before exec because Bubblewrap refuses to start with them.
pub fn clear_ambient_capabilities() -> io::Result<()> {
    // SAFETY: `prctl` with these constant arguments only changes this
    // thread's capability sets.
    let result = unsafe {
        libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_names_something_below_its_folder_by_plain_names_only() {
        for plain in ["a", "a/b", ".hidden/x", "a/..b"] {
            assert!(is_plain_relative(Path::new(plain)), "{plain}");
        }
        for refused in ["", "/a", "a/../b", "..", ".", "./a", "a/.", "a//b", "a/"] {
            assert!(!is_plain_relative(Path::new(refused)), "{refused}");
        }
    }

    #[test]
    fn an_identity_round_trips_through_its_argument() {
        let identity = Identity {
            device: 2049,
            inode: 1_234_567,
        };
        assert_eq!(
            Identity::parse(OsStr::new(&identity.to_argument())),
            Some(identity)
        );
        for refused in ["", "1", "1:", ":1", "a:1", "1:2:3"] {
            assert_eq!(Identity::parse(OsStr::new(refused)), None, "{refused}");
        }
    }

    #[test]
    fn a_place_is_opened_beneath_its_folder_through_no_link() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("outside");
        let root = temp.path().join("root");
        std::fs::create_dir_all(root.join("folder")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let held = open_folder(&root).unwrap();
        let (kind, _) = describe(open_beneath(&held, Path::new("folder")).unwrap()).unwrap();
        assert_eq!(kind, Kind::Folder);
        for refused in ["link", "link/x", "../outside", "folder/../folder"] {
            open_beneath(&held, Path::new(refused)).unwrap_err();
        }
        open_without_links(&root.join("link")).unwrap_err();
        open_without_links(Path::new("relative")).unwrap_err();
        open_folder(&root.join("link")).unwrap_err();
    }
}

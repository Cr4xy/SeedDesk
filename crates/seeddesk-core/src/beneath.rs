//! Open a file a less trusted party named, only where it may name one.
//!
//! The path is resolved by the kernel relative to an already open root with
//! `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS)`:
//! no `..`, absolute component or symbolic link — anywhere in the path —
//! can lead outside the root, and a path rewritten between a check and the
//! open cannot either, because there is no separate check.
//!
//! This is how a host opens a file that a candidate, a gate or a chat can
//! write: [`open_regular_file`] or, from a folder already open,
//! [`open_regular_file_at`]. Neither waits on a named pipe or device put at
//! the name, and neither follows a link anywhere in its path.
//!
//! Folders opened the same way ([`open_directory`]) then name entries only
//! by a single file name, so a link or folder swapped in further up a path
//! after the open is never followed: [`replace_with_link`] and
//! [`rename_entry`] work on such folders.

use std::{
    ffi::OsStr,
    fs::File,
    io,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::{Component, Path},
};

fn beneath_flags() -> rustix::fs::ResolveFlags {
    use rustix::fs::ResolveFlags;
    ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS
}

fn below(relative: &Path) -> bool {
    relative
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
}

fn outside_root() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "the path must name a file below its root without . or ..",
    )
}

fn open_root(root: &Path) -> io::Result<OwnedFd> {
    use rustix::fs::{openat2, Mode, OFlags, ResolveFlags, CWD};
    Ok(openat2(
        CWD,
        root,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::empty(),
    )?)
}

/// Opens relative beneath root read-only/CLOEXEC and returns its size; opens FIFOs and devices with
/// O_NONBLOCK before refusing non-regular files.
pub fn open_regular_file(root: &Path, relative: &Path) -> io::Result<(File, u64)> {
    if relative.as_os_str().is_empty() || !below(relative) {
        return Err(outside_root());
    }
    open_regular_file_at(open_root(root)?, relative)
}

pub fn open_regular_file_at(root: impl AsFd, relative: &Path) -> io::Result<(File, u64)> {
    use rustix::fs::{openat2, Mode, OFlags};
    if relative.as_os_str().is_empty() || !below(relative) {
        return Err(outside_root());
    }
    let file = openat2(
        root,
        relative,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        Mode::empty(),
        beneath_flags(),
    )?;
    let file = File::from(file);
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path does not name a regular file",
        ));
    }
    // Reads of a regular file never block; clear the flag the open needed
    // so whoever reads it sees an ordinary file.
    rustix::fs::fcntl_setfl(&file, OFlags::empty())?;
    Ok((file, metadata.len()))
}

/// Open the folder `relative` beneath `root`, or `root` itself when
/// `relative` is empty, as a path-only descriptor (`O_PATH`) for naming the
/// entries it holds, resolved as [`open_regular_file`] resolves a file.
pub fn open_directory(root: &Path, relative: &Path) -> io::Result<OwnedFd> {
    use rustix::fs::{openat2, Mode, OFlags};
    if !below(relative) {
        return Err(outside_root());
    }
    let directory = open_root(root)?;
    if relative.as_os_str().is_empty() {
        return Ok(directory);
    }
    Ok(openat2(
        &directory,
        relative,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        beneath_flags(),
    )?)
}

fn single_name(name: &OsStr) -> io::Result<()> {
    let bytes = name.as_encoded_bytes();
    if bytes.is_empty() || bytes.contains(&b'/') || bytes == b"." || bytes == b".." {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "an entry is named by a single file name",
        ));
    }
    Ok(())
}

/// Atomically replaces name in folder with a zero-copy hard link to object in store via temp link +
/// rename (no symlink follow on object, replaces rather than writing through name; both
/// open_directory FDs must share a filesystem).
pub fn replace_with_link(
    folder: BorrowedFd<'_>,
    name: &OsStr,
    store: BorrowedFd<'_>,
    object: &OsStr,
) -> io::Result<()> {
    use rustix::fs::{linkat, renameat, unlinkat, AtFlags};
    use std::hash::{BuildHasher, RandomState};
    single_name(name)?;
    single_name(object)?;
    let mut attempt = 0u32;
    let temporary = loop {
        let nonce = RandomState::new().hash_one(attempt);
        let temporary = format!(".seeddesk-link-{nonce:016x}");
        match linkat(store, object, folder, temporary.as_str(), AtFlags::empty()) {
            Ok(()) => break temporary,
            Err(rustix::io::Errno::EXIST) if attempt < 16 => attempt += 1,
            Err(error) => return Err(error.into()),
        }
    };
    renameat(folder, temporary.as_str(), folder, name).map_err(|error| {
        let _ = unlinkat(folder, temporary.as_str(), AtFlags::empty());
        io::Error::from(error)
    })
}

/// Rename the entry `from_name` in `from` to `to_name` in `to`, both folders
/// from [`open_directory`], replacing what `to_name` names rather than
/// following it. Fails with `EXDEV` across file systems.
pub fn rename_entry(
    from: BorrowedFd<'_>,
    from_name: &OsStr,
    to: BorrowedFd<'_>,
    to_name: &OsStr,
) -> io::Result<()> {
    single_name(from_name)?;
    single_name(to_name)?;
    Ok(rustix::fs::renameat(from, from_name, to, to_name)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_regular_files_below_the_root_open() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("root");
        std::fs::create_dir_all(root.join("inner")).unwrap();
        seeddesk_atomic_file::write(root.join("inner/take.mp4"), b"frames").unwrap();
        seeddesk_atomic_file::write(directory.path().join("secret"), b"x").unwrap();
        std::os::unix::fs::symlink("../../secret", root.join("inner/link")).unwrap();
        std::os::unix::fs::symlink("take.mp4", root.join("inner/near")).unwrap();

        let (file, size) = open_regular_file(&root, Path::new("inner/take.mp4")).unwrap();
        assert_eq!(size, 6);
        let flags = rustix::fs::fcntl_getfl(&file).unwrap();
        assert_eq!(
            flags & rustix::fs::OFlags::RWMODE,
            rustix::fs::OFlags::RDONLY
        );
        rustix::fs::mknodat(
            rustix::fs::CWD,
            root.join("inner/pipe"),
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        let opened = open_directory(&root, Path::new("")).unwrap();
        let (file, size) = open_regular_file_at(&opened, Path::new("inner/take.mp4")).unwrap();
        assert_eq!(size, 6);
        assert_eq!(
            rustix::fs::fcntl_getfl(&file).unwrap() & rustix::fs::OFlags::NONBLOCK,
            rustix::fs::OFlags::empty()
        );
        for refused in [
            "inner/link",
            "inner/near",
            "inner/pipe",
            "../secret",
            "inner",
            "",
        ] {
            assert!(
                open_regular_file(&root, Path::new(refused)).is_err(),
                "{refused}"
            );
            assert!(
                open_regular_file_at(&opened, Path::new(refused)).is_err(),
                "{refused}"
            );
        }
        for not_regular in ["inner/pipe", "inner"] {
            for error in [
                open_regular_file(&root, Path::new(not_regular)).unwrap_err(),
                open_regular_file_at(&opened, Path::new(not_regular)).unwrap_err(),
            ] {
                assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{not_regular}");
            }
        }
    }

    #[test]
    fn only_folders_below_the_root_open_as_folders() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("root");
        std::fs::create_dir_all(root.join("inner/deeper")).unwrap();
        std::os::unix::fs::symlink(directory.path(), root.join("out")).unwrap();
        std::os::unix::fs::symlink("inner", root.join("near")).unwrap();
        seeddesk_atomic_file::write(root.join("file"), b"x").unwrap();
        for opened in ["", "inner", "inner/deeper"] {
            assert!(open_directory(&root, Path::new(opened)).is_ok(), "{opened}");
        }
        for refused in ["out", "near", "near/deeper", "../root", "file", "missing"] {
            assert!(
                open_directory(&root, Path::new(refused)).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_replaced_entry_becomes_the_store_file_whatever_stood_there() {
        use std::os::{fd::AsFd, unix::fs::MetadataExt};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir_all(root.join("tree/d")).unwrap();
        std::fs::create_dir(root.join("store")).unwrap();
        seeddesk_atomic_file::write(root.join("store/object"), b"content").unwrap();
        seeddesk_atomic_file::write(root.join("outside"), b"keep").unwrap();
        seeddesk_atomic_file::write(root.join("tree/d/file"), b"pointer").unwrap();
        std::os::unix::fs::symlink(root.join("outside"), root.join("tree/d/link")).unwrap();
        let folder = open_directory(root, Path::new("tree/d")).unwrap();
        let store = open_directory(root, Path::new("store")).unwrap();
        for name in ["file", "link", "new"] {
            replace_with_link(
                folder.as_fd(),
                OsStr::new(name),
                store.as_fd(),
                OsStr::new("object"),
            )
            .unwrap();
            let placed = std::fs::symlink_metadata(root.join("tree/d").join(name)).unwrap();
            let object = std::fs::metadata(root.join("store/object")).unwrap();
            assert!(placed.is_file(), "{name}");
            assert_eq!(placed.ino(), object.ino(), "{name}");
        }
        assert_eq!(std::fs::read(root.join("outside")).unwrap(), b"keep");
        let mut left = std::fs::read_dir(root.join("tree/d"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        left.sort();
        assert_eq!(left, ["file", "link", "new"], "no temporary name is left");
        for refused in ["", ".", "..", "a/b"] {
            assert!(replace_with_link(
                folder.as_fd(),
                OsStr::new(refused),
                store.as_fd(),
                OsStr::new("object")
            )
            .is_err());
        }
        // A store entry that is a link is linked as the link itself, never
        // followed to its target.
        std::os::unix::fs::symlink(root.join("outside"), root.join("store/linked")).unwrap();
        replace_with_link(
            folder.as_fd(),
            OsStr::new("file"),
            store.as_fd(),
            OsStr::new("linked"),
        )
        .unwrap();
        assert!(std::fs::symlink_metadata(root.join("tree/d/file"))
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn an_entry_renames_between_opened_folders() {
        use std::os::fd::AsFd;
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        seeddesk_atomic_file::write(root.join("a/x"), b"x").unwrap();
        let from = open_directory(root, Path::new("a")).unwrap();
        let to = open_directory(root, Path::new("b")).unwrap();
        rename_entry(from.as_fd(), OsStr::new("x"), to.as_fd(), OsStr::new("y")).unwrap();
        assert_eq!(std::fs::read(root.join("b/y")).unwrap(), b"x");
        assert!(rename_entry(
            from.as_fd(),
            OsStr::new("../b/y"),
            to.as_fd(),
            OsStr::new("z")
        )
        .is_err());
    }
}

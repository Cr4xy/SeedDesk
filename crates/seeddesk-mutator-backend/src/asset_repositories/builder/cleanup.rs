//! Output cleanup stays relative to directories opened without following links.

use std::{
    ffi::{CString, OsStr},
    fs::{self, File},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path},
};

fn name(value: &OsStr) -> io::Result<CString> {
    CString::new(value.as_bytes()).map_err(|_| io::Error::other("cleanup name contains a NUL byte"))
}

fn directory_at(parent: &File, value: &OsStr) -> io::Result<File> {
    let value = name(value)?;
    let descriptor = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            value.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

fn make_directory_at(parent: &File, value: &OsStr) -> io::Result<File> {
    let encoded = name(value)?;
    if unsafe { libc::mkdirat(parent.as_raw_fd(), encoded.as_ptr(), 0o700) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    directory_at(parent, value)
}

pub(super) fn open_directory_chain(path: &Path) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(io::Error::other("cleanup requires an absolute directory"));
    }
    let mut directory = File::open("/")?;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(value) => directory = directory_at(&directory, value)?,
            _ => {
                return Err(io::Error::other(
                    "cleanup directory must have no relative components",
                ))
            }
        }
    }
    Ok(directory)
}

fn metadata_at(parent: &File, value: &OsStr) -> io::Result<fs::Metadata> {
    // descriptor-path: in-process metadata resolves only a basename below our pinned directory
    fs::symlink_metadata(Path::new(&format!("/proc/self/fd/{}", parent.as_raw_fd())).join(value))
}

fn same(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    (left.dev(), left.ino(), left.mode() & libc::S_IFMT)
        == (right.dev(), right.ino(), right.mode() & libc::S_IFMT)
}

fn unlink_at(parent: &File, value: &OsStr, directory: bool) -> io::Result<()> {
    let value = name(value)?;
    let flags = if directory { libc::AT_REMOVEDIR } else { 0 };
    if unsafe { libc::unlinkat(parent.as_raw_fd(), value.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn remove_entry(parent: &File, value: &OsStr) -> io::Result<()> {
    let inspected = match metadata_at(parent, value) {
        Ok(info) => info,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !inspected.is_dir() {
        return unlink_at(parent, value, false);
    }
    struct Frame {
        directory: File,
        entries: fs::ReadDir,
        name: std::ffi::OsString,
        identity: fs::Metadata,
    }
    fn frame(parent: &File, value: &OsStr, inspected: fs::Metadata) -> io::Result<Frame> {
        let directory = directory_at(parent, value)?;
        if !same(&directory.metadata()?, &inspected) {
            return Err(io::Error::other(
                "cleanup directory changed while opening it",
            ));
        }
        // descriptor-path: in-process enumeration uses the directory held open by this frame
        let entries = fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))?;
        Ok(Frame {
            directory,
            entries,
            name: value.to_owned(),
            identity: inspected,
        })
    }
    let mut stack = vec![frame(parent, value, inspected)?];
    while let Some(current) = stack.last_mut() {
        if let Some(entry) = current.entries.next() {
            let value = entry?.file_name();
            let inspected = metadata_at(&current.directory, &value)?;
            if inspected.is_dir() {
                let child = frame(&current.directory, &value, inspected)?;
                stack.push(child);
            } else {
                unlink_at(&current.directory, &value, false)?;
            }
        } else {
            let finished = stack.pop().expect("cleanup stack is nonempty");
            let parent = stack.last().map_or(parent, |frame| &frame.directory);
            if !same(&metadata_at(parent, &finished.name)?, &finished.identity) {
                return Err(io::Error::other("cleanup directory changed before removal"));
            }
            unlink_at(parent, &finished.name, true)?;
        }
    }
    Ok(())
}

/// Create the output parents only inside the pinned checkout, clear the old
/// output and pin its replacement. A linked ancestor is an error; a final
/// symlink is an ordinary leaf to unlink, never a directory to traverse.
pub(super) fn prepare_output(worktree: &Path, output: &Path) -> io::Result<File> {
    let relative = output.strip_prefix(worktree).map_err(io::Error::other)?;
    let mut components = relative.components().peekable();
    let mut parent = open_directory_chain(worktree)?;
    while let Some(component) = components.next() {
        let Component::Normal(value) = component else {
            return Err(io::Error::other(
                "cleanup output must stay below the checkout",
            ));
        };
        if components.peek().is_none() {
            remove_entry(&parent, value)?;
            return make_directory_at(&parent, value);
        }
        parent = make_directory_at(&parent, value)?;
    }
    Err(io::Error::other(
        "cleanup cannot remove the checkout itself",
    ))
}

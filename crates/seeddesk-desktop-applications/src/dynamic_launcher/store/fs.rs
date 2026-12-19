//! Small descriptor-rooted mechanics; none of these operations follow links.
use std::{
    ffi::{CStr, CString, OsStr},
    fs::{File, Metadata},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path},
};

pub struct Dir(File);

fn name(value: &OsStr) -> io::Result<CString> {
    CString::new(value.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))
}
fn result(value: libc::c_int) -> io::Result<()> {
    if value < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn owned_fd(fd: libc::c_int) -> io::Result<File> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: the successful open call transferred a new descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}
impl Dir {
    /// Count only this rooted namespace. Unknown regular files and symlinks
    /// consume capacity too; links are never followed and nothing is deleted.
    /// Depth and a shared object allowance bound both traversal and allocation.
    pub fn charged_bytes(&self, objects_left: &mut usize, depth: usize) -> io::Result<u64> {
        let capacity =
            || io::Error::new(io::ErrorKind::StorageFull, "owned store capacity reached");
        let mut bytes = 0u64;
        for entry in self.entries(*objects_left)? {
            *objects_left = objects_left.checked_sub(1).ok_or_else(capacity)?;
            let metadata = self.stat(&entry)?;
            let kind = metadata.st_mode & libc::S_IFMT;
            let logical = u64::try_from(metadata.st_size).map_err(|_| capacity())?;
            let allocated = u64::try_from(metadata.st_blocks)
                .map_err(|_| capacity())?
                .checked_mul(512)
                .ok_or_else(capacity)?;
            bytes = bytes
                .checked_add(logical.max(allocated))
                .ok_or_else(capacity)?;
            match kind {
                libc::S_IFDIR => {
                    if depth == 0 {
                        return Err(capacity());
                    }
                    bytes = bytes
                        .checked_add(self.child(&entry)?.charged_bytes(objects_left, depth - 1)?)
                        .ok_or_else(capacity)?;
                }
                libc::S_IFREG | libc::S_IFLNK => (),
                _ => return Err(capacity()),
            }
        }
        Ok(bytes)
    }

    pub fn absolute(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // SAFETY: a static NUL-terminated absolute path and valid flags.
        let mut dir = Self(owned_fd(unsafe {
            libc::open(
                c"/".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        })?);
        for part in path.components() {
            match part {
                Component::RootDir => (),
                Component::Normal(part) => dir = dir.child_os(part)?,
                _ => return Err(io::ErrorKind::InvalidInput.into()),
            }
        }
        dir.check_owner()?;
        Ok(dir)
    }
    fn child_os(&self, part: &OsStr) -> io::Result<Self> {
        let part = name(part)?;
        // SAFETY: descriptor and name remain valid throughout openat.
        owned_fd(unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                part.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        })
        .map(Self)
    }
    pub fn child(&self, part: &str) -> io::Result<Self> {
        let dir = self.child_os(OsStr::new(part))?;
        dir.check_owner()?;
        Ok(dir)
    }
    pub fn same(&self, other: &Self) -> io::Result<bool> {
        let a = self.0.metadata()?;
        let b = other.0.metadata()?;
        Ok(a.dev() == b.dev() && a.ino() == b.ino())
    }
    pub fn private(&self) -> io::Result<()> {
        self.check_owner()?;
        if self.0.metadata()?.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
    pub fn check_owner(&self) -> io::Result<()> {
        let meta = self.0.metadata()?;
        // SAFETY: geteuid has no preconditions.
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "directory ownership or permissions changed",
            ));
        }
        Ok(())
    }
    pub fn ensure(&self, part: &str, mode: u32) -> io::Result<Self> {
        match self.mkdir(part, mode) {
            Ok(()) => self.sync()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        self.child(part)
    }
    pub fn mkdir(&self, part: &str, mode: u32) -> io::Result<()> {
        let part = name(OsStr::new(part))?;
        // SAFETY: valid descriptor, component and mode.
        result(unsafe { libc::mkdirat(self.0.as_raw_fd(), part.as_ptr(), mode) })
    }
    pub fn sync(&self) -> io::Result<()> {
        self.0.sync_all()
    }
    pub fn lock_file(&self) -> io::Result<File> {
        self.open_file("store.lock", libc::O_RDWR | libc::O_CREAT)
    }
    pub fn file(&self, part: &str, create: bool) -> io::Result<File> {
        self.open_file(
            part,
            if create {
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL
            } else {
                libc::O_RDONLY
            },
        )
    }
    fn open_file(&self, part: &str, flags: i32) -> io::Result<File> {
        let part = name(OsStr::new(part))?;
        // SAFETY: valid descriptor and component; EXCL prevents existing-file writes.
        let file = owned_fd(unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                part.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
                0o600,
            )
        })?;
        let meta = file.metadata()?;
        // SAFETY: geteuid has no preconditions.
        if !meta.is_file()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.nlink() != 1
            || meta.mode() & 0o022 != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "expected an owned regular file",
            ));
        }
        Ok(file)
    }
    pub fn write(&self, part: &str, bytes: &[u8]) -> io::Result<Metadata> {
        let mut file = self.file(part, true)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        file.metadata()
    }
    pub fn read(&self, part: &str, limit: usize) -> io::Result<(Vec<u8>, Metadata)> {
        let mut file = self.file(part, false)?;
        let meta = file.metadata()?;
        if meta.len() > limit as u64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > limit || file.metadata()?.len() != meta.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok((bytes, meta))
    }
    pub fn stat(&self, part: &str) -> io::Result<libc::stat> {
        let part = name(OsStr::new(part))?;
        // SAFETY: all-zero stat is valid output storage for fstatat.
        let mut stat = unsafe { std::mem::zeroed() };
        // SAFETY: live descriptor, name and stat pointer; links are inspected themselves.
        result(unsafe {
            libc::fstatat(
                self.0.as_raw_fd(),
                part.as_ptr(),
                &mut stat,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })?;
        Ok(stat)
    }
    pub fn link(&self, part: &str, target: &Path) -> io::Result<()> {
        let part = name(OsStr::new(part))?;
        let target = name(target.as_os_str())?;
        // SAFETY: both strings and parent descriptor remain valid.
        result(unsafe { libc::symlinkat(target.as_ptr(), self.0.as_raw_fd(), part.as_ptr()) })
    }
    pub fn hard_link(&self, from: &str, dest: &Self, to: &str) -> io::Result<()> {
        let from = name(OsStr::new(from))?;
        let to = name(OsStr::new(to))?;
        // SAFETY: valid directory descriptors and components. Flags zero links
        // a symlink inode itself, and an existing destination is never replaced.
        result(unsafe {
            libc::linkat(
                self.0.as_raw_fd(),
                from.as_ptr(),
                dest.0.as_raw_fd(),
                to.as_ptr(),
                0,
            )
        })
    }
    pub fn read_link(&self, part: &str) -> io::Result<std::path::PathBuf> {
        let part = name(OsStr::new(part))?;
        let mut bytes = [0u8; 4096];
        // SAFETY: valid descriptor/name and writable buffer of the advertised size.
        let len = unsafe {
            libc::readlinkat(
                self.0.as_raw_fd(),
                part.as_ptr(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
            )
        };
        if len < 0 {
            return Err(io::Error::last_os_error());
        }
        if len as usize == bytes.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Path::new(OsStr::from_bytes(&bytes[..len as usize])).to_owned())
    }
    pub fn move_to(&self, from: &str, dest: &Self, to: &str, replace: bool) -> io::Result<()> {
        let from = name(OsStr::new(from))?;
        let to = name(OsStr::new(to))?;
        // SAFETY: live directory descriptors and component strings. No destination follows links.
        result(unsafe {
            libc::renameat2(
                self.0.as_raw_fd(),
                from.as_ptr(),
                dest.0.as_raw_fd(),
                to.as_ptr(),
                if replace { 0 } else { libc::RENAME_NOREPLACE },
            )
        })
    }
    pub fn unlink(&self, part: &str, directory: bool) -> io::Result<()> {
        let part = name(OsStr::new(part))?;
        // SAFETY: valid descriptor and component; no recursive removal is possible.
        result(unsafe {
            libc::unlinkat(
                self.0.as_raw_fd(),
                part.as_ptr(),
                if directory { libc::AT_REMOVEDIR } else { 0 },
            )
        })
    }
    pub fn entries(&self, limit: usize) -> io::Result<Vec<String>> {
        let fresh = self.child_os(OsStr::new("."))?;
        use std::os::fd::IntoRawFd;
        let fd = fresh.0.into_raw_fd();
        // SAFETY: fd is owned and is a directory. fdopendir takes it on success.
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            let error = io::Error::last_os_error();
            // SAFETY: fdopendir failed so this descriptor is still ours.
            unsafe { libc::close(fd) };
            return Err(error);
        }
        struct Stream(*mut libc::DIR);
        impl Drop for Stream {
            fn drop(&mut self) {
                // SAFETY: this guard owns exactly one valid DIR.
                unsafe { libc::closedir(self.0) };
            }
        }
        let stream = Stream(stream);
        let mut names = Vec::new();
        loop {
            // SAFETY: errno is thread local and readdir receives a valid DIR.
            unsafe { *libc::__errno_location() = 0 };
            let entry = unsafe { libc::readdir(stream.0) };
            if entry.is_null() {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(0) {
                    return Err(error);
                }
                break;
            }
            // SAFETY: readdir's name is NUL terminated and valid until the next call.
            let part = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if part == b"." || part == b".." {
                continue;
            }
            if names.len() == limit {
                return Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "store entry limit reached",
                ));
            }
            names.push(
                std::str::from_utf8(part)
                    .map_err(|_| io::ErrorKind::InvalidData)?
                    .to_owned(),
            );
        }
        names.sort();
        Ok(names)
    }
}

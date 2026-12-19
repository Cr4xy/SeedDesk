//! Descriptor-owned local disk scratch, never an application destination path.
use super::*;
use seeddesk_core::spawner::{ChildCommand, ChildValue, Slot};
use std::{
    ffi::{CStr, CString},
    fs::{self, File, Metadata},
    io,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, RawFd},
        unix::fs::MetadataExt,
    },
    sync::atomic::{AtomicUsize, Ordering},
};
const ROOT_FD: &str = "SEEDDESK_GVFS_PULL_ROOT";
const ROOT_ERROR: &str = "SEEDDESK_GVFS_PULL_ROOT_ERROR";
const LEAF: &CStr = c"object";

pub fn local_error(error: io::Error) -> Failure {
    Failure {
        kind: match error.kind() {
            io::ErrorKind::PermissionDenied => FailureKind::Permission,
            io::ErrorKind::WouldBlock => FailureKind::Busy,
            _ => FailureKind::Io,
        },
        message: "The local import staging area could not finish the operation.".into(),
        native: error.raw_os_error().map(|code| NativeFailure {
            domain: "posix-errno".into(),
            code,
        }),
    }
}
fn invalid() -> Failure {
    Failure::new(
        FailureKind::Permission,
        "The local import staging capability is not valid.",
    )
}
fn identity(metadata: &Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

pub fn open_directory(parent: RawFd, name: &CStr) -> Result<File, Failure> {
    // SAFETY: name is terminated; openat returns a new descriptor owned here.
    let fd = unsafe {
        libc::openat(
            parent,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(local_error(io::Error::last_os_error()));
    }
    // SAFETY: this newly opened descriptor has no other Rust owner.
    Ok(unsafe { File::from_raw_fd(fd) })
}
fn entry(parent: &File, name: &CStr) -> io::Result<libc::stat> {
    // SAFETY: zero initializes the writable stat buffer passed to fstatat.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: parent/name remain live; NOFOLLOW observes the entry itself.
    if unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            &raw mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(stat)
}
fn same_entry(parent: &File, name: &CStr, metadata: &Metadata) -> bool {
    entry(parent, name).is_ok_and(|s| (s.st_dev, s.st_ino) == identity(metadata))
}
fn remove_empty_creation(parent: &File, name: &CStr, created: &libc::stat) {
    if !entry(parent, name)
        .is_ok_and(|current| (current.st_dev, current.st_ino) == (created.st_dev, created.st_ino))
    {
        return;
    }
    // SAFETY: mkdirat created this exact private entry, observed before open.
    // AT_REMOVEDIR can remove only an empty directory. This identity check is
    // best effort; it is not an atomic exclusion against a concurrent adversary.
    unsafe {
        libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR);
    }
}
fn unlink(parent: &File, name: &CStr, metadata: &Metadata, directory: bool) -> bool {
    if !same_entry(parent, name, metadata) {
        return false;
    }
    // SAFETY: only the verified fixed owned entry in this retained directory
    // is removed. Backend/caller names are never traversed during cleanup.
    unsafe {
        libc::unlinkat(
            parent.as_raw_fd(),
            name.as_ptr(),
            if directory { libc::AT_REMOVEDIR } else { 0 },
        ) == 0
    }
}
pub fn private_directory(file: &File) -> Result<Metadata, Failure> {
    let metadata = file.metadata().map_err(local_error)?;
    // SAFETY: geteuid has no pointer arguments and reads this process identity.
    if !metadata.is_dir()
        || metadata.mode() & 0o7777 != 0o700
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        return Err(invalid());
    }
    Ok(metadata)
}

#[cfg(test)]
pub fn disk_type(kind: libc::c_long, read_only: bool) -> Result<(), Failure> {
    if !seeddesk_core::system::is_writable_local_disk(kind, read_only) {
        return Err(Failure::new(
            FailureKind::Unsupported,
            "A writable local disk staging area is unavailable for this import.",
        ));
    }
    Ok(())
}
fn validate_root(file: &File) -> Result<(), Failure> {
    private_directory(file)?;
    seeddesk_core::system::require_writable_local_disk(file).map_err(|error| {
        if error.kind() == io::ErrorKind::Unsupported {
            Failure::new(
                FailureKind::Unsupported,
                "A writable local disk staging area is unavailable for this import.",
            )
        } else {
            local_error(error)
        }
    })
}

pub struct SupervisorRoot {
    parent: File,
    name: CString,
    root: Root,
}
impl SupervisorRoot {
    pub fn create() -> Result<Self, Failure> {
        // A candidate, not an assumption: the retained new directory is checked
        // before use. There is no RAM or application-destination fallback.
        let parent = open_directory(libc::AT_FDCWD, c"/var/tmp")?;
        Self::create_in(parent, validate_root)
    }
    pub fn create_in(
        parent: File,
        validate: impl FnOnce(&File) -> Result<(), Failure>,
    ) -> Result<Self, Failure> {
        Self::create_with(parent, validate, open_directory)
    }
    fn create_with(
        parent: File,
        validate: impl FnOnce(&File) -> Result<(), Failure>,
        open: impl FnOnce(RawFd, &CStr) -> Result<File, Failure>,
    ) -> Result<Self, Failure> {
        let name = CString::new(format!(
            "seeddesk-gvfs-pull-{}",
            uuid::Uuid::new_v4().simple()
        ))
        .unwrap();
        // SAFETY: mkdirat creates only our new random private entry.
        if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            return Err(local_error(io::Error::last_os_error()));
        }
        let created = entry(&parent, &name).map_err(local_error)?;
        let directory = match open(parent.as_raw_fd(), &name) {
            Ok(directory) => directory,
            Err(error) => {
                remove_empty_creation(&parent, &name, &created);
                return Err(error);
            }
        };
        let owner = Self {
            parent,
            name,
            root: Root::new(directory),
        };
        validate(&owner.root.directory)?;
        Ok(owner)
    }
    pub fn configure<'a>(command: &mut ChildCommand<'a>, result: &'a Result<Self, Failure>) {
        command.env_remove(ROOT_FD).env_remove(ROOT_ERROR);
        match result {
            Ok(owner) => {
                command
                    .env(ROOT_FD, ChildValue::number(Slot::GVFS_PULL_ROOT))
                    .inherit(owner.root.directory.as_fd(), Slot::GVFS_PULL_ROOT);
            }
            Err(failure) => {
                command.env(ROOT_ERROR, serde_json::to_string(failure).unwrap());
            }
        }
    }
    #[cfg(test)]
    pub fn test_open_failure(parent: File) -> Result<Self, Failure> {
        Self::create_with(
            parent,
            |_| panic!("open failed before validation"),
            |_, _| Err(local_error(io::Error::from_raw_os_error(libc::EMFILE))),
        )
    }
}
impl Drop for SupervisorRoot {
    fn drop(&mut self) {
        // Called after the subreaper joined all native/backend descendants.
        // Bounded cleanup visits only our generated private directories and
        // their fixed ordinary leaf; unexpected entries remain untouched.
        // descriptor-path: in-process this supervisor lists its own retained pull root
        let Ok(entries) =
            fs::read_dir(format!("/proc/self/fd/{}", self.root.directory.as_raw_fd()))
        else {
            return;
        };
        for entry in entries.take(MAX_IMPORTS).flatten() {
            let name = entry.file_name();
            let Some(name) = name
                .to_str()
                .filter(|name| name.strip_prefix("pull-").is_some_and(valid_epoch))
            else {
                continue;
            };
            let name = CString::new(name).unwrap();
            let Ok(directory) = open_directory(self.root.directory.as_raw_fd(), &name) else {
                continue;
            };
            let Ok(metadata) = private_directory(&directory) else {
                continue;
            };
            if metadata.dev() != self.root.directory.metadata().map_or(0, |m| m.dev()) {
                continue;
            }
            if let Ok(file) = ordinary_leaf(&directory, None) {
                if let Ok(metadata) = file.metadata() {
                    unlink(&directory, LEAF, &metadata, false);
                }
            }
            unlink(&self.root.directory, &name, &metadata, true);
        }
        if let Ok(metadata) = self.root.directory.metadata() {
            unlink(&self.parent, &self.name, &metadata, true);
        }
    }
}

pub struct Root {
    directory: File,
    entries: AtomicUsize,
}
impl Root {
    fn new(directory: File) -> Self {
        Self {
            directory,
            entries: AtomicUsize::new(0),
        }
    }
    pub fn inherited(excluded: &[RawFd]) -> Result<Self, Failure> {
        Self::take(excluded, validate_root)
    }
    fn take(
        excluded: &[RawFd],
        validate: impl FnOnce(&File) -> Result<(), Failure>,
    ) -> Result<Self, Failure> {
        if let Ok(error) = std::env::var(ROOT_ERROR) {
            return Err(serde_json::from_str(&error).unwrap_or_else(|_| invalid()));
        }
        let fd: RawFd = std::env::var(ROOT_FD)
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|fd| *fd == Slot::GVFS_PULL_ROOT.number() && !excluded.contains(fd))
            .ok_or_else(invalid)?;
        // SAFETY: supervisor transferred this distinct descriptor once; it is
        // immediately CLOEXEC before any bus/GVfs child can inherit a copy.
        let directory = unsafe { File::from_raw_fd(fd) };
        // SAFETY: fcntl updates only this retained fd's inheritance flags.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(local_error(io::Error::last_os_error()));
        }
        validate(&directory)?;
        Ok(Self::new(directory))
    }
    pub fn stage(&self) -> Result<Stage<'_>, Failure> {
        self.entries
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_IMPORTS).then_some(n + 1)
            })
            .map_err(|_| {
                Failure::new(
                    FailureKind::Limit,
                    "The local import staging area needs cleanup before another import.",
                )
            })?;
        let name = CString::new(format!("pull-{}", uuid::Uuid::new_v4().simple())).unwrap();
        let mut created = false;
        let mut create = || {
            // SAFETY: fixed private entry under the retained supervisor root.
            if unsafe { libc::mkdirat(self.directory.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
                return Err(local_error(io::Error::last_os_error()));
            }
            created = true;
            let directory = open_directory(self.directory.as_raw_fd(), &name)?;
            let metadata = private_directory(&directory)?;
            if metadata.dev() != self.directory.metadata().map_err(local_error)?.dev() {
                return Err(invalid());
            }
            Ok(directory)
        };
        match create() {
            Ok(directory) => Ok(Stage {
                root: self,
                name,
                directory,
                held: None,
            }),
            Err(error) => {
                if !created {
                    self.entries.fetch_sub(1, Ordering::AcqRel);
                }
                Err(error)
            }
        }
    }
}
pub struct Stage<'a> {
    root: &'a Root,
    name: CString,
    directory: File,
    held: Option<Metadata>,
}
impl Stage<'_> {
    pub fn destination(&self) -> Result<CString, Failure> {
        match entry(&self.directory, LEAF) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(local_error(error)),
            Ok(_) => return Err(invalid()),
        }
        Ok(CString::new(format!(
            "/proc/{}/fd/{}/object",
            std::process::id(),
            self.directory.as_raw_fd()
        ))
        .unwrap())
    }
    pub fn open(&mut self, sink: &File) -> Result<File, Failure> {
        let sink_identity = identity(&sink.metadata().map_err(local_error)?);
        let file = ordinary_leaf(&self.directory, Some(sink_identity))?;
        self.held = Some(file.metadata().map_err(local_error)?);
        Ok(file)
    }
}
fn ordinary_leaf(directory: &File, sink: Option<(u64, u64)>) -> Result<File, Failure> {
    let observed = entry(directory, LEAF).map_err(local_error)?;
    let parent = private_directory(directory)?;
    // SAFETY: geteuid reads the account identity without mutable memory.
    if observed.st_mode & libc::S_IFMT != libc::S_IFREG
        || observed.st_uid != unsafe { libc::geteuid() }
        || observed.st_nlink != 1
        || observed.st_dev != parent.dev()
    {
        return Err(invalid());
    }
    // SAFETY: openat names only the previously inspected fixed leaf under the
    // retained private directory. NONBLOCK prevents a substituted FIFO stall.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            LEAF.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(local_error(io::Error::last_os_error()));
    }
    // SAFETY: this fresh descriptor has a single Rust owner.
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata().map_err(local_error)?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != parent.uid()
        || metadata.dev() != parent.dev()
        || (observed.st_dev, observed.st_ino) != identity(&metadata)
        || !same_entry(directory, LEAF, &metadata)
        || sink == Some(identity(&metadata))
    {
        return Err(invalid());
    }
    Ok(file)
}
impl Drop for Stage<'_> {
    fn drop(&mut self) {
        if let Some(metadata) = &self.held {
            unlink(&self.directory, LEAF, metadata, false);
        }
        if let Ok(metadata) = self.directory.metadata() {
            if unlink(&self.root.directory, &self.name, &metadata, true) {
                self.root.entries.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }
}

#[cfg(test)]
pub fn test_root(directory: File) -> Root {
    Root::new(directory)
}

#[cfg(test)]
pub fn test_inherited(excluded: &[RawFd]) -> Result<Root, Failure> {
    // Filesystem facts are separately injected/checked by the disk policy test;
    // this real-process test exercises fd custody on any runner filesystem.
    Root::take(excluded, |file| private_directory(file).map(|_| ()))
}

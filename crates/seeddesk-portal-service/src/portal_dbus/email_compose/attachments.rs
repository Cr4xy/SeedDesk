//! Bounded copies of submitted regular-file objects. No caller pathname is
//! opened, and reading an attachment never advances the caller's file offset.
//!
//! This guard is provisional custody, not consumer lifetime policy. A handoff
//! must transfer the guard to its consumer lease before acknowledging success
//! or preserving an uncertain publication. Request/bus loss is not that lease.

use super::{owned_directory::Directory, MAX_ATTACHMENTS};
use std::{
    fs::{self, File, Metadata},
    io::Write,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    sync::Arc,
};

const COPY_BUFFER_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Cancelled,
    InvalidFile,
    Unreadable,
    Changed,
    TooLarge,
    InsufficientStorage,
    StorageUnavailable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    bytes: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Identity {
    fn of(metadata: &Metadata) -> Result<Self, Error> {
        if !metadata.is_file() {
            return Err(Error::InvalidFile);
        }
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            bytes: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

struct Source {
    _submitted: File,
    readable: File,
    identity: Identity,
    basename: Vec<u8>,
}

impl Source {
    fn open(descriptor: OwnedFd, index: usize) -> Result<Self, Error> {
        let submitted = File::from(descriptor);
        let metadata = submitted.metadata().map_err(|_| Error::Unreadable)?;
        let identity = Identity::of(&metadata)?;
        // SAFETY: F_GETFL only reads this owned descriptor's access flags.
        let flags = unsafe { libc::fcntl(submitted.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 {
            return Err(Error::Unreadable);
        }
        // Reject O_PATH descriptors rather than reopening them under this worker's broader read
        // context.
        if flags & libc::O_PATH != 0 || flags & libc::O_ACCMODE == libc::O_WRONLY {
            return Err(Error::Unreadable);
        }
        // descriptor-path: in-process this worker reads the name of the attachment descriptor it holds
        let descriptor_path = PathBuf::from(format!("/proc/self/fd/{}", submitted.as_raw_fd()));
        let readable = submitted.try_clone().map_err(|_| Error::Unreadable)?;
        if Identity::of(&readable.metadata().map_err(|_| Error::Unreadable)?)? != identity {
            return Err(Error::Changed);
        }
        let basename = fs::read_link(descriptor_path)
            .ok()
            .and_then(|path| path.file_name().map(|name| name.as_bytes().to_vec()))
            .map(|name| {
                if metadata.nlink() == 0 {
                    name.strip_suffix(b" (deleted)").unwrap_or(&name).to_vec()
                } else {
                    name
                }
            })
            .filter(|name| {
                !name.is_empty()
                    && name.len() <= 255
                    && !name.contains(&0)
                    && !name.contains(&b'/')
                    && name != b"."
                    && name != b".."
            })
            .unwrap_or_else(|| format!("attachment-{}", index + 1).into_bytes());
        Ok(Self {
            _submitted: submitted,
            readable,
            identity,
            basename,
        })
    }
}

pub struct Batch {
    pub directory: Directory,
    files: Vec<File>,
    paths: Vec<PathBuf>,
    identities: Vec<Identity>,
    bytes: u64,
}

impl Batch {
    /// Describe the completed provisional copy before the generation binds it
    /// to an operation. This contains object stamps and paths, never content.
    pub fn manifest(&self) -> Result<Option<crate::file_view::Manifest>, Error> {
        self.revalidate()?;
        if self.files.is_empty() {
            return Ok(None);
        }
        crate::file_view::Manifest::capture(&self.paths, &self.files)
            .map(Some)
            .map_err(|_| Error::Changed)
    }

    /// Runs off the generation thread with a fixed copy buffer, relying on filesystem-wide kernel
    /// space reservations across helpers instead of a per-file size cap.
    /// `root` must be a trusted staging directory (production uses `custody::SessionTemporary`).
    #[cfg(any(test, feature = "test-support"))]
    pub fn stage(
        root: &Path,
        descriptors: Vec<OwnedFd>,
        cancelled: impl FnMut() -> bool,
    ) -> Result<Self, Error> {
        Self::stage_with_reservation(root, descriptors, cancelled, reserve_storage)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn stage_with_reservation(
        root: &Path,
        descriptors: Vec<OwnedFd>,
        cancelled: impl FnMut() -> bool,
        reserve: impl FnMut(&File, u64) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let parent = File::options()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(root)
            .map_err(|_| Error::StorageUnavailable)?;
        Self::stage_in(root, Arc::new(parent), descriptors, cancelled, reserve)
    }

    pub fn stage_pinned(
        root: &Path,
        parent: Arc<File>,
        descriptors: Vec<OwnedFd>,
        cancelled: impl FnMut() -> bool,
    ) -> Result<Self, Error> {
        Self::stage_in(root, parent, descriptors, cancelled, reserve_storage)
    }

    fn stage_in(
        root: &Path,
        parent: Arc<File>,
        descriptors: Vec<OwnedFd>,
        mut cancelled: impl FnMut() -> bool,
        mut reserve: impl FnMut(&File, u64) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        if descriptors.len() > MAX_ATTACHMENTS {
            return Err(Error::TooLarge);
        }
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let sources = descriptors
            .into_iter()
            .enumerate()
            .map(|(index, descriptor)| Source::open(descriptor, index))
            .collect::<Result<Vec<_>, _>>()?;
        let bytes = sources.iter().try_fold(0u64, |total, source| {
            total
                .checked_add(source.identity.bytes)
                .ok_or(Error::TooLarge)
        })?;
        let directory = Directory::create(parent, root).map_err(|_| Error::StorageUnavailable)?;
        let mut batch = Self {
            directory,
            files: Vec::with_capacity(sources.len()),
            paths: Vec::with_capacity(sources.len()),
            identities: Vec::with_capacity(sources.len()),
            bytes,
        };
        let mut outputs = Vec::with_capacity(sources.len());
        // Reserve the entire batch before copying its first byte. A later
        // failure removes only this guard's provisional files and reservations.
        for (index, source) in sources.iter().enumerate() {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            // Separate descriptor-owned folders preserve duplicate raw names.
            let (path, output) = batch
                .directory
                .attachment(index, &source.basename)
                .map_err(|_| Error::StorageUnavailable)?;
            reserve(&output, source.identity.bytes)?;
            outputs.push(output);
            batch.paths.push(path);
        }
        let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
        for ((source, mut output), path) in sources.into_iter().zip(outputs).zip(&batch.paths) {
            let mut offset = 0;
            while offset < source.identity.bytes {
                if cancelled() {
                    return Err(Error::Cancelled);
                }
                let wanted =
                    usize::try_from((source.identity.bytes - offset).min(COPY_BUFFER_BYTES as u64))
                        .expect("the copy buffer fits usize");
                let read = source
                    .readable
                    .read_at(&mut buffer[..wanted], offset)
                    .map_err(|_| Error::Unreadable)?;
                if read == 0 {
                    return Err(Error::Changed);
                }
                output
                    .write_all(&buffer[..read])
                    .map_err(|_| Error::StorageUnavailable)?;
                offset += read as u64;
            }
            // Virtual regular files can report size 0 yet yield bytes; probe past expected EOF to
            // catch truncated reads.
            if source
                .readable
                .read_at(&mut buffer[..1], offset)
                .map_err(|_| Error::Unreadable)?
                != 0
            {
                return Err(Error::Changed);
            }
            if Identity::of(&source.readable.metadata().map_err(|_| Error::Unreadable)?)?
                != source.identity
            {
                return Err(Error::Changed);
            }
            output
                .set_permissions(fs::Permissions::from_mode(0o400))
                .map_err(|_| Error::StorageUnavailable)?;
            let pinned = File::options()
                .read(true)
                .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
                .open(path)
                .map_err(|_| Error::StorageUnavailable)?;
            let observed = pinned.metadata().map_err(|_| Error::StorageUnavailable)?;
            let written = output.metadata().map_err(|_| Error::StorageUnavailable)?;
            if (observed.dev(), observed.ino()) != (written.dev(), written.ino()) {
                return Err(Error::Changed);
            }
            batch.files.push(pinned);
            batch.identities.push(Identity::of(&observed)?);
        }
        if cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(batch)
    }

    pub fn revalidate(&self) -> Result<(), Error> {
        self.directory.revalidate().map_err(|_| Error::Changed)?;
        for (file, expected) in self.files.iter().zip(&self.identities) {
            if Identity::of(&file.metadata().map_err(|_| Error::Unreadable)?)? != *expected {
                return Err(Error::Changed);
            }
        }
        Ok(())
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn files(&self) -> &[File] {
        &self.files
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn uris(&self) -> Vec<String> {
        self.paths
            .iter()
            .map(|path| crate::program::file_uri(path.as_os_str().as_bytes()))
            .collect()
    }
}

fn reserve_storage(file: &File, bytes: u64) -> Result<(), Error> {
    if bytes == 0 {
        return Ok(());
    }
    let bytes = libc::off_t::try_from(bytes).map_err(|_| Error::TooLarge)?;
    // SAFETY: fallocate reserves space for this owned writable file;
    // its nonnegative range fits the platform's file-offset representation.
    // Use the Linux primitive directly: no libc emulation writes a second
    // file's worth of zeroes when a filesystem cannot reserve space.
    if unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, bytes) } == 0 {
        return Ok(());
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ENOSPC | libc::EDQUOT) => Err(Error::InsufficientStorage),
        _ => Err(Error::StorageUnavailable),
    }
}

#[cfg(test)]
#[path = "email_attachment_tests.rs"]
mod tests;

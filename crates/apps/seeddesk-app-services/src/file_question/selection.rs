//! Identity observed from the objects opened by the chooser's acceptance worker.
use std::fs::File;
use std::io;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionKind {
    File,
    Directory,
}

/// Identity check only (not a grant or snapshot): keep the File from Self::open; reopening its path
/// loses the check.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionReceipt {
    #[serde(with = "path_bytes")]
    path: PathBuf,
    device: u64,
    inode: u64,
    kind: SelectionKind,
}

impl SelectionReceipt {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub const fn device(&self) -> u64 {
        self.device
    }

    #[must_use]
    pub const fn inode(&self) -> u64 {
        self.inode
    }

    #[must_use]
    pub const fn kind(&self) -> SelectionKind {
        self.kind
    }

    pub(super) fn valid(&self) -> bool {
        let bytes = self.path.as_os_str().as_bytes();
        self.path.is_absolute() && bytes.len() <= 4096 && !bytes.contains(&0)
    }

    /// Opens once on a consumer worker (never on a window tick) while the chooser holds its
    /// acquisition lease, verifying identity/kind; apps must use SelectedFiles::into_opened rather
    /// than reopening paths after the lease ends.
    /// Errors if opening fails, the object is missing, or its identity/kind changed.
    pub fn open(&self) -> io::Result<File> {
        if !self.valid() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid selected pathname",
            ));
        }
        let file = open(&self.path, self.kind)?;
        let observed = Self::from_opened(self.path.clone(), &file)?;
        if observed != *self {
            return Err(io::Error::other(
                "The selected object changed. Choose it again.",
            ));
        }
        Ok(file)
    }

    fn from_opened(path: PathBuf, file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        let kind = if metadata.is_file() {
            SelectionKind::File
        } else if metadata.is_dir() {
            SelectionKind::Directory
        } else {
            return Err(io::Error::other("Choose a regular file or folder."));
        };
        if metadata.nlink() == 0 {
            return Err(io::Error::other(
                "The selected object disappeared. Choose it again.",
            ));
        }
        Ok(Self {
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
            kind,
        })
    }
}

fn open(path: &Path, kind: SelectionKind) -> io::Result<File> {
    use rustix::fs::{open, Mode, OFlags};
    let flags = OFlags::RDONLY
        | OFlags::CLOEXEC
        | OFlags::NONBLOCK
        | if kind == SelectionKind::Directory {
            OFlags::DIRECTORY
        } else {
            OFlags::empty()
        };
    // Links may resolve to the accepted target; fstat comparison, not pathname canonicalization,
    // decides identity.
    open(path, flags, Mode::empty())
        .map(File::from)
        .map_err(io::Error::from)
}

#[derive(Debug)]
pub struct SelectedFiles {
    pub(super) files: Vec<SelectionReceipt>,
    pub(super) filter: usize,
    opened: Vec<File>,
}

impl SelectedFiles {
    #[must_use]
    pub fn files(&self) -> &[SelectionReceipt] {
        &self.files
    }

    #[must_use]
    pub const fn filter(&self) -> usize {
        self.filter
    }

    /// Move the already acquired kernel objects to the consumer's worker.
    /// Keep these files throughout the operation instead of reopening paths.
    #[must_use]
    pub fn into_opened(self) -> Vec<(SelectionReceipt, File)> {
        self.files.into_iter().zip(self.opened).collect()
    }

    pub(super) fn acquire(receipts: Vec<SelectionReceipt>, filter: usize) -> io::Result<Self> {
        let opened = receipts
            .iter()
            .map(SelectionReceipt::open)
            .collect::<io::Result<Vec<_>>>()?;
        Ok(Self {
            files: receipts,
            filter,
            opened,
        })
    }

    /// Captures objects in the chooser's acceptance worker; keep this owner alive until acquisition
    /// is acknowledged or cancelled.
    /// Errors if any path is invalid, missing, or wrong kind—returning no partial selection and
    /// never creating or modifying files.
    pub fn capture(paths: &[PathBuf], kind: SelectionKind, filter: usize) -> io::Result<Self> {
        if paths.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose a file or folder.",
            ));
        }
        let mut files = Vec::with_capacity(paths.len());
        let mut held = Vec::with_capacity(paths.len());
        for path in paths {
            let bytes = path.as_os_str().as_bytes();
            if !path.is_absolute() || bytes.len() > 4096 || bytes.contains(&0) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Invalid selected pathname",
                ));
            }
            let file = open(path, kind)?;
            let receipt = SelectionReceipt::from_opened(path.clone(), &file)?;
            if receipt.kind != kind {
                return Err(io::Error::other("The selected object has the wrong kind."));
            }
            files.push(receipt);
            held.push(file);
        }
        Ok(Self {
            files,
            filter,
            opened: held,
        })
    }
}

mod path_bytes {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    pub(super) fn serialize<S: serde::Serializer>(
        path: &Path,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        path.as_os_str().as_bytes().serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PathBuf, D::Error> {
        Vec::<u8>::deserialize(deserializer).map(|bytes| std::ffi::OsString::from_vec(bytes).into())
    }
}

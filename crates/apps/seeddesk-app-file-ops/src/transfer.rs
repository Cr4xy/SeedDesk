//! What a copy or a copy-and-Trash move tells its window while it runs.
use std::ffi::OsStr;
use std::path::Path;

/// One report of a running transfer. The callback's answer says whether to
/// go on, so every report is also a place to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step<'a> {
    /// Nothing moved; only asks whether to go on.
    Check,
    /// Writing this entry begins.
    Copying(&'a OsStr),
    /// This many more bytes were accepted by the destination.
    Wrote(u64),
    /// Bytes already reported as written were thrown away: the same file is
    /// written again another way.
    Discarded(u64),
    /// This many bytes that were measured are not transferred after all: the person left the item
    /// out.
    Skipped(u64),
    /// Comparing this copied entry with its original begins.
    Verifying(&'a OsStr),
    /// This many more bytes were compared with the original.
    Compared(u64),
}

impl<'a> Step<'a> {
    /// Writing the entry at `path` begins.
    pub fn copying(path: &'a Path) -> Self {
        Self::Copying(path.file_name().unwrap_or(path.as_os_str()))
    }

    /// The bytes this report says were written.
    pub const fn written(self) -> u64 {
        match self {
            Self::Wrote(bytes) => bytes,
            _ => 0,
        }
    }
}

/// Receives every [`Step`] and answers whether the transfer goes on.
pub type Report<'a> = dyn FnMut(Step<'_>) -> bool + 'a;

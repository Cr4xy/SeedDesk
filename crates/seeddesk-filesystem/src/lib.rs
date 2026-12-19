//! Unprivileged filesystem capabilities, recoverable Trash, and Unix socket peer identity; mount
//! classification never opens the storage it describes.
//! Portal sources enter only through [`entry::CheckedEntry`], while native callers keep their
//! separate admission policy for directories and symlinks.

pub mod background;
pub mod entry;
pub mod metadata;
pub mod mounts;
pub mod remove;
pub mod scheduling;
pub mod scope;
pub mod socket_peer;

/// Atomically publish a name without replacing an existing entry or dangling link.
pub fn rename_exclusive(from: &std::path::Path, to: &std::path::Path) -> rustix::io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        from,
        rustix::fs::CWD,
        to,
        rustix::fs::RenameFlags::NOREPLACE,
    )
}
pub mod storage;
pub mod trash;

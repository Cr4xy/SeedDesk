//! The anchor that holds a Git directory a chat sandbox binds writable in
//! place across Git's own maintenance.

use anyhow::{bail, Context, Result};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

/// Leading dot prevents Git from treating this anchor file as a ref or packing it.
pub const SANDBOX_BIND_ANCHOR_NAME: &str = ".seeddesk-bind-anchor";

pub const SANDBOX_BIND_ANCHOR_CONTENTS: &str = concat!(
    "SeedDesk keeps this directory in place so that a chat sandbox's writable bind of it\n",
    "survives Git packing the reference it held. Deleting this file lets the chat holding\n",
    "that bind lose the ability to commit until it is given a fresh sandbox.\n",
);

/// Keeps dir non-empty so Git ref packing/deletion cannot rmdir it, which would detach sandbox bind
/// mounts and fail commits EROFS.
pub fn anchor_sandbox_bind_directory(directory: &Path, label: &str) -> Result<()> {
    let anchor = directory.join(SANDBOX_BIND_ANCHOR_NAME);
    #[allow(clippy::disallowed_methods)]
    // host-open: O_CREAT | O_EXCL makes a new file and never opens one put there, so it cannot wait
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&anchor)
    {
        Ok(mut file) => file
            .write_all(SANDBOX_BIND_ANCHOR_CONTENTS.as_bytes())
            .with_context(|| format!("describe the anchor of {label} {}", anchor.display()))?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("anchor {label} {}", directory.display()))
        }
    }
    let metadata = fs::symlink_metadata(&anchor)
        .with_context(|| format!("inspect the anchor of {label} {}", anchor.display()))?;
    if !metadata.file_type().is_file() {
        bail!(
            "anchor {} of {label} must be a regular file",
            anchor.display()
        );
    }
    // Fsync directory entry so the anchor survives a crash.
    sync_owned_directory(directory, label)
}

/// Flush `path`, a real directory this user owns, never following a link.
fn sync_owned_directory(path: &Path, label: &str) -> Result<()> {
    #[allow(clippy::disallowed_methods)]
    // host-open: O_DIRECTORY opens only a folder, which never waits
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("open {label} {} for syncing", path.display()))?;
    let metadata = directory.metadata()?;
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
        bail!("{label} is not a real directory owned by this user");
    }
    directory
        .sync_all()
        .with_context(|| format!("sync {label} {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_anchor_is_written_once_and_must_be_a_regular_file() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("chat-references");
        fs::create_dir(&directory).unwrap();

        anchor_sandbox_bind_directory(&directory, "chat branch reference directory").unwrap();
        let anchor = directory.join(SANDBOX_BIND_ANCHOR_NAME);
        let described = fs::read_to_string(&anchor).unwrap();
        assert!(
            !described.is_empty(),
            "whoever finds this file must be told what removing it costs"
        );
        anchor_sandbox_bind_directory(&directory, "chat branch reference directory").unwrap();
        assert_eq!(fs::read_to_string(&anchor).unwrap(), described);

        let occupied = temporary.path().join("occupied");
        fs::create_dir(&occupied).unwrap();
        fs::create_dir(occupied.join(SANDBOX_BIND_ANCHOR_NAME)).unwrap();
        assert!(
            anchor_sandbox_bind_directory(&occupied, "chat branch reference directory").is_err()
        );
    }
}

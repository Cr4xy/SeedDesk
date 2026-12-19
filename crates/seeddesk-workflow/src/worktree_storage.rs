//! Durable identity for Mutator worktree storage.
//!
//! A recorded chat path remains authoritative after its base directory is
//! removed from Settings, including while an archived checkout itself is
//! absent. The marker in the repository-specific storage directory is the
//! durable evidence that lets both the Mutator and the independently running
//! merge manager validate that historical location without consulting the
//! current placement policy.

use anyhow::{bail, ensure, Context, Result};
pub mod artifacts;
pub mod catalogs;
pub mod completion;
pub mod disk;
mod journal_fold;
pub mod peaks;
pub mod placement;
mod provider_caches;
pub mod removal;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub use seeddesk_core::protected_places::MUTATOR_WORKTREE_STORAGE_ROOT_NAME;
pub const MUTATOR_WORKTREE_STORAGE_MARKER_NAME: &str = ".seeddesk-storage-v1";
const MUTATOR_WORKTREE_STORAGE_MARKER_SCHEMA: u32 = 1;
const MAX_MUTATOR_WORKTREE_STORAGE_MARKER_BYTES: u64 = 512;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct MutatorWorktreeStorageMarker {
    schema: u32,
    git_device: u64,
    git_inode: u64,
}

fn expected_marker(common_git_directory: &Path) -> Result<MutatorWorktreeStorageMarker> {
    let metadata = fs::symlink_metadata(common_git_directory).with_context(|| {
        format!(
            "inspect common Git directory {} for worktree storage",
            common_git_directory.display()
        )
    })?;
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "common Git directory {} must be a real directory",
        common_git_directory.display()
    );
    Ok(MutatorWorktreeStorageMarker {
        schema: MUTATOR_WORKTREE_STORAGE_MARKER_SCHEMA,
        git_device: metadata.dev(),
        git_inode: metadata.ino(),
    })
}

fn require_owned_real_storage(directory: &Path) -> Result<File> {
    #[allow(clippy::disallowed_methods)]
    // host-open: O_DIRECTORY opens only a folder, which never waits
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(directory)
        .with_context(|| format!("open Mutator worktree storage {}", directory.display()))?;
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(directory)
        .with_context(|| format!("reinspect Mutator worktree storage {}", directory.display()))?;
    let effective_uid = unsafe { libc::geteuid() };
    ensure!(
        opened.is_dir()
            && opened.uid() == effective_uid
            && named.is_dir()
            && !named.file_type().is_symlink()
            && named.uid() == effective_uid
            && named.dev() == opened.dev()
            && named.ino() == opened.ino(),
        "Mutator worktree storage {} must be an owned real directory",
        directory.display()
    );
    Ok(file)
}

fn read_marker(storage: &Path) -> Result<MutatorWorktreeStorageMarker> {
    let path = storage.join(MUTATOR_WORKTREE_STORAGE_MARKER_NAME);
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
        .with_context(|| format!("open Mutator worktree storage marker {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect Mutator worktree storage marker {}", path.display()))?;
    let effective_uid = unsafe { libc::geteuid() };
    ensure!(
        metadata.is_file()
            && metadata.uid() == effective_uid
            && metadata.nlink() == 1
            && metadata.len() > 0
            && metadata.len() <= MAX_MUTATOR_WORKTREE_STORAGE_MARKER_BYTES,
        "Mutator worktree storage marker {} must be a bounded private file",
        path.display()
    );
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_MUTATOR_WORKTREE_STORAGE_MARKER_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read Mutator worktree storage marker {}", path.display()))?;
    ensure!(
        bytes.len() as u64 == metadata.len(),
        "Mutator worktree storage marker {} changed while it was read",
        path.display()
    );
    serde_json::from_slice(&bytes)
        .with_context(|| format!("parse Mutator worktree storage marker {}", path.display()))
}

pub fn validate_mutator_worktree_storage_marker(
    storage: &Path,
    common_git_directory: &Path,
) -> Result<()> {
    let _storage = require_owned_real_storage(storage)?;
    let actual = read_marker(storage)?;
    let expected = expected_marker(common_git_directory)?;
    ensure!(
        actual == expected,
        "Mutator worktree storage {} belongs to a different repository",
        storage.display()
    );
    Ok(())
}

pub fn initialize_mutator_worktree_storage_marker(
    storage: &Path,
    common_git_directory: &Path,
) -> Result<()> {
    let directory = require_owned_real_storage(storage)?;
    let marker_path = storage.join(MUTATOR_WORKTREE_STORAGE_MARKER_NAME);
    match fs::symlink_metadata(&marker_path) {
        Ok(_) => return validate_mutator_worktree_storage_marker(storage, common_git_directory),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "inspect Mutator worktree storage marker {}",
                    marker_path.display()
                )
            })
        }
    }
    let mut entries = fs::read_dir(storage)
        .with_context(|| format!("inspect new Mutator worktree storage {}", storage.display()))?;
    if entries.next().transpose()?.is_some() {
        bail!(
            "{} already contains files and is not marked for this repository",
            storage.display()
        );
    }
    let marker = expected_marker(common_git_directory)?;
    let mut bytes =
        serde_json::to_vec(&marker).context("encode Mutator worktree storage marker")?;
    bytes.push(b'\n');
    #[allow(clippy::disallowed_methods)]
    // host-open: O_CREAT | O_EXCL makes a new file and never opens one put there, so it cannot wait
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&marker_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return validate_mutator_worktree_storage_marker(storage, common_git_directory)
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "create Mutator worktree storage marker {}",
                    marker_path.display()
                )
            })
        }
    };
    if let Err(error) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&marker_path);
        return Err(error).with_context(|| {
            format!(
                "write Mutator worktree storage marker {}",
                marker_path.display()
            )
        });
    }
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(&marker_path)?;
    ensure!(
        opened.is_file()
            && opened.nlink() == 1
            && opened.uid() == unsafe { libc::geteuid() }
            && named.is_file()
            && !named.file_type().is_symlink()
            && named.dev() == opened.dev()
            && named.ino() == opened.ino(),
        "Mutator worktree storage marker {} changed while it was written",
        marker_path.display()
    );
    directory
        .sync_all()
        .with_context(|| format!("sync Mutator worktree storage {}", storage.display()))?;
    Ok(())
}

/// The directory shape shared by the default and every configured base.
pub fn mutator_worktree_storage_has_repository_shape(
    storage: &Path,
    repository_name: &str,
) -> bool {
    storage.file_name().and_then(|name| name.to_str()) == Some(repository_name)
        && storage
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            == Some(MUTATOR_WORKTREE_STORAGE_ROOT_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn a_storage_marker_binds_an_empty_directory_to_one_git_directory() {
        let temporary = tempdir().unwrap();
        let first_git = temporary.path().join("first.git");
        let second_git = temporary.path().join("second.git");
        let storage = temporary.path().join("storage");
        fs::create_dir(&first_git).unwrap();
        fs::create_dir(&second_git).unwrap();
        fs::create_dir(&storage).unwrap();

        assert!(validate_mutator_worktree_storage_marker(&storage, &first_git).is_err());
        initialize_mutator_worktree_storage_marker(&storage, &first_git).unwrap();
        validate_mutator_worktree_storage_marker(&storage, &first_git).unwrap();
        assert!(validate_mutator_worktree_storage_marker(&storage, &second_git).is_err());
    }

    #[test]
    fn an_unmarked_nonempty_storage_is_never_initialized() {
        let temporary = tempdir().unwrap();
        let git = temporary.path().join("repo.git");
        let storage = temporary.path().join("storage");
        fs::create_dir(&git).unwrap();
        fs::create_dir(&storage).unwrap();
        seeddesk_atomic_file::write(storage.join("foreign"), b"data").unwrap();

        let error = initialize_mutator_worktree_storage_marker(&storage, &git).unwrap_err();
        assert!(error.to_string().contains("already contains files"));
    }
}

#[cfg(test)]
#[path = "worktree_storage/storage_tests.rs"]
mod storage_tests;

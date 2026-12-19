use anyhow::{bail, Context, Result};
use seeddesk::desktop_protocol::MAX_GENERATION_ARTIFACT_BYTES;
use seeddesk::generation_bundle::GENERATION_ARTIFACT_WORKERS;
use std::fs;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)
        .with_context(|| format!("open directory {} for durability", path.display()))?
        .sync_all()
        .with_context(|| format!("sync directory {}", path.display()))
}

pub(crate) fn create_application_directory(path: &Path, mode: u32) -> Result<()> {
    fs::create_dir(path)
        .with_context(|| format!("create application bundle directory {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn copy_executable_with_mode_and_limit(
    source: &Path,
    target: &Path,
    mode: u32,
    maximum_bytes: Option<u64>,
) -> Result<()> {
    copy_executable_unsynced(source, target, mode, maximum_bytes)?.sync_all()?;
    Ok(())
}

/// Copies overlap without per-file fsync: the seal flushes once before rename, avoiding double
/// flushes per publication.
/// Failures report the first failing file in order, and every write fd is closed before any binary
/// runs.
pub(crate) fn copy_executables_for_sealing(copies: &[(PathBuf, PathBuf)], mode: u32) -> Result<()> {
    seeddesk::ordered_parallel::try_map_in_order(
        copies,
        GENERATION_ARTIFACT_WORKERS,
        |(source, target)| {
            copy_executable_unsynced(source, target, mode, Some(MAX_GENERATION_ARTIFACT_BYTES))
                .map(drop)
        },
    )?;
    Ok(())
}

/// Child writes copy so parent forks never retain a write fd and cause ETXTBSY on probe.
fn copy_executable_unsynced(
    source: &Path,
    target: &Path,
    mode: u32,
    maximum_bytes: Option<u64>,
) -> Result<File> {
    let input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(source)
        .with_context(|| format!("open executable source {} without links", source.display()))?;
    let source_metadata = input.metadata()?;
    if !source_metadata.is_file() {
        bail!(
            "executable source {} is not a regular file",
            source.display()
        );
    }
    if maximum_bytes.is_some_and(|maximum| source_metadata.len() > maximum) {
        let maximum = maximum_bytes.expect("maximum was checked as present");
        bail!(
            "executable source {} is {} bytes, exceeding the copy limit of {maximum}",
            source.display(),
            source_metadata.len()
        );
    }
    let copier = seeddesk::executable_copy::command(target, maximum_bytes)
        .stdin(Stdio::from(input))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("start copying {} to {}", source.display(), target.display()))?;
    if !copier.status.success() {
        bail!(
            "copy {} to {} exited with {}: {}",
            source.display(),
            target.display(),
            copier.status,
            String::from_utf8_lossy(&copier.stderr).trim()
        );
    }
    let output = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(target)
        .with_context(|| format!("open executable copy {}", target.display()))?;
    let copied = output.metadata()?;
    if !copied.is_file() {
        bail!("executable copy {} is not a regular file", target.display());
    }
    if maximum_bytes.is_some_and(|maximum| copied.len() > maximum) {
        let maximum = maximum_bytes.expect("maximum was checked as present");
        bail!(
            "executable source {} grew beyond the copy limit of {maximum}",
            source.display()
        );
    }
    output.set_permissions(fs::Permissions::from_mode(mode))?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_test_seal::descriptors::ForkedDescriptorHolder;
    use std::process::Command;

    #[test]
    fn a_copy_runs_while_a_fork_taken_before_it_was_closed_holds_everything() {
        // Guards against ETXTBSY ("Text file busy") when a concurrent fork inherits a copy fd still
        // open for writing.
        // A child process writes the copy so the parent receives only a read-only handle.
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        seeddesk_atomic_file::write(&source, b"#!/bin/sh\nexit 7\n").unwrap();
        let target = directory.path().join("copy");
        let copy = copy_executable_unsynced(&source, &target, 0o700, Some(1024)).unwrap();
        let holder = ForkedDescriptorHolder::fork();
        drop(copy);

        let status = Command::new(&target).status().expect(
            "a fork taken while the copy was open holds nothing that keeps it from running",
        );
        drop(holder);
        assert_eq!(status.code(), Some(7));
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn a_copy_never_replaces_an_existing_target() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        seeddesk_atomic_file::write(&source, b"0123456789").unwrap();
        let target = directory.path().join("copy");
        copy_executable_unsynced(&source, &target, 0o700, None).unwrap();
        assert!(copy_executable_unsynced(&source, &target, 0o700, None).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"0123456789");
    }
}

//! Private, leased directories for work a background owner has not published.
//!
//! A reclaimer never waits for another owner. Only a published lease may be
//! claimed, and its kernel lock is the authority for removing an abandoned
//! attempt. Call this module on a worker: creation and dropping touch files.

use crate::lock::{HeldLock, LockPurpose};
use std::{
    fs::{self, OpenOptions},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);
const RECLAIM: LockPurpose = LockPurpose::named("work_directory_reclaim");

/// An attempt's directory, removed while its lease is still held on drop.
#[derive(Debug)]
pub struct WorkDirectory {
    path: PathBuf,
    lease: Option<HeldLock>,
}

impl WorkDirectory {
    /// Creates an attempt directory under root and publishes its held lease before returning so
    /// callers can write payloads; errors if creation or lease publishing fails.
    pub fn create(root: &Path, purpose: LockPurpose) -> io::Result<Self> {
        Self::create_using(root, |file| HeldLock::try_exclusive_for(file, purpose))
    }

    fn create_using(
        root: &Path,
        mut claim: impl FnMut(std::fs::File) -> io::Result<Result<HeldLock, std::fs::File>>,
    ) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("{}-{sequence}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
            let fresh = path.join("lease.new");
            let file = match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&fresh)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    let _ = fs::remove_dir(&path);
                    return Err(error);
                }
            };
            let lease = match claim(file) {
                Ok(Ok(lease)) => lease,
                Ok(Err(_)) => {
                    let _ = fs::remove_file(&fresh);
                    let _ = fs::remove_dir(&path);
                    continue;
                }
                Err(error) => {
                    let _ = fs::remove_file(&fresh);
                    let _ = fs::remove_dir(&path);
                    return Err(error);
                }
            };
            match fs::rename(&fresh, path.join("lease")) {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        lease: Some(lease),
                    })
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    let _ = fs::remove_file(&fresh);
                    let _ = fs::remove_dir(&path);
                    return Err(error);
                }
            }
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// End the lease and leave the attempt's files where they are, for a
    /// later [`reclaim_with`] to deal with: for an attempt whose work outside
    /// this directory could not be undone yet.
    pub fn keep(mut self) {
        self.lease = None;
    }
}

impl Drop for WorkDirectory {
    fn drop(&mut self) {
        if self.lease.is_some() {
            remove_files(&self.path);
        }
    }
}

/// Removes abandoned attempts under root (skipping live owners, unpublished leases, symlinks, and
/// nested dirs); errors only if root cannot be listed, ignoring per-attempt races/access errors.
pub fn reclaim(root: &Path) -> io::Result<()> {
    reclaim_with(root, |_| true)
}

/// Like reclaim, but calls finish(&path) while holding the attempt's lease so external work can be
/// undone; removes the attempt iff finish returns true. Errors if root cannot be listed.
pub fn reclaim_with(root: &Path, mut finish: impl FnMut(&Path) -> bool) -> io::Result<()> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        let lease = path.join("lease");
        if !fs::symlink_metadata(&lease).is_ok_and(|meta| meta.file_type().is_file()) {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&lease) else {
            continue;
        };
        let Ok(Ok(held)) = HeldLock::try_exclusive_for(file, RECLAIM) else {
            continue;
        };
        // A lease another reclaimer removed while this one opened it, and
        // a new attempt since published at the same name, is not this one.
        let still_named = match (held.file().metadata(), fs::symlink_metadata(&lease)) {
            (Ok(held), Ok(named)) => held.dev() == named.dev() && held.ino() == named.ino(),
            _ => false,
        };
        if still_named && finish(&path) {
            remove_files(&path);
        }
    }
    Ok(())
}

fn remove_files(path: &Path) {
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_file()) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    let _ = fs::remove_dir(path);
}

#[cfg(test)]
mod tests {
    use super::*;
    const PURPOSE: LockPurpose = LockPurpose::named("fixture_work_directory");

    #[test]
    fn a_lease_acquisition_error_removes_the_unpublished_attempt() {
        let root = crate::test_scratch_directory("work-directory", "claim-error");
        let error =
            WorkDirectory::create_using(&root, |_| Err(io::Error::other("lease unavailable")))
                .unwrap_err();
        assert_eq!(error.to_string(), "lease unavailable");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        crate::remove_test_scratch(&root);
    }

    #[test]
    fn reclaimer_skips_live_and_unpublished_attempts_and_cleans_only_abandoned_files() {
        let root = crate::test_scratch_directory("work-directory", "reclaim");
        let live = WorkDirectory::create(&root, PURPOSE).unwrap();
        seeddesk_atomic_file::write(live.path().join("output.avi"), b"unfinished").unwrap();
        let abandoned = root.join("abandoned");
        fs::create_dir(&abandoned).unwrap();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(abandoned.join("lease"))
            .unwrap();
        let held = HeldLock::exclusive_for(file, PURPOSE).unwrap();
        seeddesk_atomic_file::write(abandoned.join("output.wav"), b"unfinished").unwrap();
        let unpublished = root.join("unpublished");
        fs::create_dir(&unpublished).unwrap();
        seeddesk_atomic_file::write(unpublished.join("lease.new"), b"").unwrap();
        reclaim(&root).unwrap();
        assert!(abandoned.join("output.wav").exists());
        drop(held);
        reclaim(&root).unwrap();
        assert!(!abandoned.exists());
        assert!(live.path().join("output.avi").exists());
        assert_eq!(
            crate::lock::Acquisition::published(&live.path().join("lease"))
                .map(|record| record.purpose),
            Some(PURPOSE.as_str().to_owned()),
            "reclaim does not disturb a live owner's published lease record"
        );
        assert!(unpublished.join("lease.new").exists());
        let live_path = live.path().to_owned();
        drop(live);
        assert!(!live_path.exists());
        crate::remove_test_scratch(&root);
    }

    #[test]
    fn a_kept_attempt_outlives_its_owner_until_its_reclaimer_is_done_with_it() {
        let root = crate::test_scratch_directory("work-directory", "kept");
        let kept = WorkDirectory::create(&root, PURPOSE).unwrap();
        seeddesk_atomic_file::write(kept.path().join("names-elsewhere"), b"outside work").unwrap();
        let path = kept.path().to_owned();
        kept.keep();
        assert!(
            path.join("names-elsewhere").exists(),
            "keeping removes nothing"
        );
        // The reclaimer is asked while it holds the lease, and its answer
        // decides whether the attempt goes.
        let mut asked = Vec::new();
        let mut observed_purpose = None;
        reclaim_with(&root, |attempt| {
            asked.push(attempt.to_owned());
            observed_purpose = crate::lock::Acquisition::published(&attempt.join("lease"))
                .map(|record| record.purpose);
            false
        })
        .unwrap();
        assert_eq!(asked, std::slice::from_ref(&path));
        assert_eq!(observed_purpose.as_deref(), Some("work_directory_reclaim"));
        assert!(path.join("names-elsewhere").exists());
        reclaim_with(&root, |_| true).unwrap();
        assert!(!path.exists());
        crate::remove_test_scratch(&root);
    }

    #[test]
    fn work_owners_do_not_share_files_and_cleanup_never_follows_links() {
        use std::os::unix::fs::symlink;
        let root = crate::test_scratch_directory("work-directory", "links");
        let first = WorkDirectory::create(&root, PURPOSE).unwrap();
        let second = WorkDirectory::create(&root, PURPOSE).unwrap();
        assert_ne!(first.path(), second.path());
        seeddesk_atomic_file::write(second.path().join("output.avi"), b"second").unwrap();
        symlink(second.path(), root.join("linked-attempt")).unwrap();
        symlink(
            second.path().join("output.avi"),
            first.path().join("linked-output"),
        )
        .unwrap();
        let first_path = first.path().to_owned();
        drop(first);
        reclaim(&root).unwrap();
        assert_eq!(
            fs::read(second.path().join("output.avi")).unwrap(),
            b"second"
        );
        assert!(first_path.join("linked-output").is_symlink());
        drop(second);
        crate::remove_test_scratch(&root);
    }
}

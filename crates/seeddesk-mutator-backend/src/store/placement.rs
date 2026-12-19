//! Worktree placement coordination and advisory allocation observations.

use super::*;
use crate::{report_lock_contention, validate_chat_identity};
use anyhow::{ensure, Context, Result};
use seeddesk_core::lock_diagnostics::{
    publish_lock_context, CrossProcessLockPurpose, HeldFlock, LockAttempt, LockMode, LockProvenance,
};
use std::{
    fs::OpenOptions,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// Serializes the short interval from observing projected headroom until a
/// independent placement record makes that choice
/// visible to the next allocator.
pub const CHAT_WORKTREE_PLACEMENT_LOCK_NAME: &str = ".worktree-placement.lock";
/// Advisory allocation retained for size displays and observations. It is
/// never chat or recovery state, and does not reduce future-growth reserves.
pub const CHAT_WORKTREE_USAGE_SUFFIX: &str = ".worktree-usage";
use seeddesk_workflow::worktree_storage::artifacts::ChatFilesystemUsage as ChatWorktreeUsageRecord;

impl ChatStore {
    pub fn worktree_usage_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_WORKTREE_USAGE_SUFFIX}"))
    }

    /// Read the last complete worktree-local disk walk. This is an allocation
    /// hint, so every malformed, foreign, oversized, or absent file becomes
    /// an unknown reading rather than making the chat or allocator fail.
    fn read_chat_worktree_usage_record(&self, identity: &str) -> Option<ChatWorktreeUsageRecord> {
        ChatWorktreeUsageRecord::read(&self.directory, identity)
    }

    /// Returns usage only for the exact directory incarnation (`matches_worktree`); archive restore
    /// or interrupted recreation at the same path must yield unknown rather than stale predecessor
    /// size.
    pub fn read_chat_worktree_usage(&self, identity: &str, worktree: &Path) -> Option<u64> {
        let record = self.read_chat_worktree_usage_record(identity)?;
        record
            .matches_worktree(worktree)
            .then_some(record.allocated_bytes)
    }

    pub fn read_chat_allocated_bytes(&self, identity: &str, worktree: &Path) -> Option<u64> {
        let record = self.read_chat_worktree_usage_record(identity)?;
        record
            .matches_worktree(worktree)
            .then_some(record.chat_allocated_bytes)
            .flatten()
    }

    pub fn read_chat_filesystem_usages(
        &self,
        identity: &str,
        worktree: &Path,
    ) -> Option<std::collections::BTreeMap<u64, u64>> {
        let record = self.read_chat_worktree_usage_record(identity)?;
        record
            .matches_worktree(worktree)
            .then_some(record.filesystem_allocated_bytes)
    }

    /// Atomically writes a changed advisory usage file: contents are fenced like other tiny
    /// sidecars, but its directory entry need not be (crash absence means unknown). Skips unchanged
    /// rewrites so periodic scans don't churn storage on stable build trees.
    pub fn write_chat_worktree_usage(
        &self,
        identity: &str,
        record: &ChatWorktreeUsageRecord,
    ) -> Result<()> {
        validate_chat_identity(identity)?;
        if self.read_chat_worktree_usage_record(identity) == Some(record.clone()) {
            return Ok(());
        }
        let encoded = serde_json::to_vec(record).context("encode chat worktree usage")?;
        self.replace_sidecar_observed(&self.worktree_usage_path(identity), &encoded, |_| Ok(()))
    }

    /// Claim the repository's placement decision interval. The durable chat
    /// placement record remains the semantic reservation; this flock
    /// only closes the observation-to-publication race between processes.
    pub fn lock_worktree_placement(&self) -> Result<HeldFlock> {
        self.worktree_placement_claim(false)?
            .context("blocking placement claim was unavailable")
    }

    /// A janitor holding its own claim must never wait on a creator that
    /// holds placement and needs the janitor's shared creation claim.
    pub fn try_lock_worktree_placement(&self) -> Result<Option<HeldFlock>> {
        self.worktree_placement_claim(true)
    }

    fn worktree_placement_claim(&self, nonblocking: bool) -> Result<Option<HeldFlock>> {
        let path = self.directory.join(CHAT_WORKTREE_PLACEMENT_LOCK_NAME);
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("open worktree placement lock {}", path.display()))?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.nlink() == 1,
            "worktree placement lock {} is not a private owned regular file",
            path.display()
        );
        let purpose = CrossProcessLockPurpose::WorkspaceChatStarts;
        let mut contention_reported = false;
        loop {
            match HeldFlock::acquire(
                file,
                LockMode::Exclusive,
                nonblocking || !contention_reported,
                purpose,
            )
            .context("coordinate worktree placement")?
            {
                Ok(lock) => {
                    publish_lock_context(
                        lock.file(),
                        purpose,
                        LockMode::Exclusive,
                        LockProvenance::ExclusiveAcquisition,
                    )
                    .context("publish worktree placement acquisition")?;
                    return Ok(Some(lock));
                }
                Err((returned, LockAttempt::Contended)) => {
                    if nonblocking {
                        return Ok(None);
                    }
                    report_lock_contention(&path, purpose);
                    contention_reported = true;
                    file = returned;
                }
                Err((returned, _)) => file = returned,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use std::fs;

    #[test]
    fn worktree_placement_lock_excludes_a_second_allocator() {
        let (_temporary, store) = test_chat_store();
        let held = store.lock_worktree_placement().unwrap();
        let claim = || {
            HeldFlock::acquire(
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                    .open(store.directory.join(CHAT_WORKTREE_PLACEMENT_LOCK_NAME))
                    .unwrap(),
                LockMode::Exclusive,
                true,
                CrossProcessLockPurpose::WorkspaceChatStarts,
            )
            .unwrap()
        };
        assert!(matches!(claim(), Err((_, LockAttempt::Contended))));

        // Released, it is free at once, even while a child forked meanwhile
        // still holds a copy of its descriptor.
        let _holder = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
        drop(held);
        assert!(
            claim().is_ok(),
            "the released placement lock stayed held by a fork's copy"
        );
    }

    #[test]
    fn worktree_usage_sidecar_survives_reopen_but_never_becomes_authority() {
        let (_temporary, store) = test_chat_store();
        let identity = "01010101010101010101010101010101";
        let worktree = store.directory.parent().unwrap().join("usage-worktree");
        fs::create_dir(&worktree).unwrap();
        let metadata = fs::metadata(&worktree).unwrap();
        assert_eq!(store.read_chat_worktree_usage(identity, &worktree), None);

        store
            .write_chat_worktree_usage(
                identity,
                &ChatWorktreeUsageRecord {
                    schema: CHAT_SIDECAR_SCHEMA,
                    allocated_bytes: 17 * 1024 * 1024 * 1024,
                    filesystem_device: metadata.dev(),
                    directory_inode: metadata.ino(),
                    directory_ctime: metadata.ctime(),
                    directory_ctime_nsec: metadata.ctime_nsec(),
                    chat_allocated_bytes: None,
                    filesystem_allocated_bytes: std::collections::BTreeMap::new(),
                },
            )
            .unwrap();
        assert_eq!(
            independently_reopened_chat_store(&store).read_chat_worktree_usage(identity, &worktree),
            Some(17 * 1024 * 1024 * 1024)
        );

        fs::rename(&worktree, worktree.with_extension("previous")).unwrap();
        fs::create_dir(&worktree).unwrap();
        assert_eq!(
            store.read_chat_worktree_usage(identity, &worktree),
            None,
            "a new worktree at the same path must not inherit its predecessor's estimate"
        );

        seeddesk_atomic_file::write(
            store.worktree_usage_path(identity),
            b"not a complete reading",
        )
        .unwrap();
        assert_eq!(
            store.read_chat_worktree_usage(identity, &worktree),
            None,
            "a damaged estimate must become unknown so placement reserves the full target"
        );
    }
}

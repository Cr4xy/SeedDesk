//! Tracks per-repo worktree start/base commits in a sidecar because a chat's immutable `Created`
//! header predates lazy `open_worktree` starts. Prepared chats pre-record `opened: false` before
//! host creation; once `opened: true`, a missing branch is reported as damage, never recreated.

use super::*;
use crate::validate_chat_identity;
use anyhow::{ensure, Context, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub const CHAT_WORKTREES_SUFFIX: &str = ".worktrees";
/// More than the record can honestly hold: a handful of commits and names.
const MAX_CHAT_WORKTREES_FILE_BYTES: u64 = 16 * 1024;
pub const CHAT_WORKTREES_SCHEMA: u32 = 1;
/// The most worktrees one chat records: SeedDesk's and one in each app
/// repository, of which a configuration lists at most 32. The bound only
/// keeps the file honest.
const MAX_CHAT_WORKTREES: usize = 33;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatWorktreeRecord {
    /// The repository, by the name `open_worktree` takes: `SeedDesk`, or an
    /// asset repository's configured name.
    pub repository: String,
    /// Start commit OID, or the null OID (crate::is_unborn_start) when the repo had no commits yet.
    pub start_oid: String,
    /// The branch the chat's work merges into, and the commit its work is
    /// measured from. A chat started on its own records its start commit
    /// here; a chat forked from another keeps that chat's base.
    pub base_branch: String,
    pub base_oid: String,
    /// Whether the worktree was created. False only for a chat prepared with
    /// work whose first host has not started yet.
    pub opened: bool,
}

/// The whole sidecar. Read liberally: a field a later version adds is
/// skipped, so a chat a newer Mutator wrote still opens in this one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatWorktrees {
    pub schema: u32,
    pub worktrees: Vec<ChatWorktreeRecord>,
}

impl ChatWorktrees {
    pub fn repository(&self, name: &str) -> Option<&ChatWorktreeRecord> {
        self.worktrees
            .iter()
            .find(|record| record.repository == name)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == CHAT_WORKTREES_SCHEMA,
            "this chat's worktree record was written by another version"
        );
        ensure!(
            self.worktrees.len() <= MAX_CHAT_WORKTREES,
            "this chat's worktree record names too many worktrees"
        );
        let valid_oid = |oid: &str| {
            matches!(oid.len(), 40 | 64)
                && oid
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        };
        let valid_name = |name: &str| {
            !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
        };
        let mut seen = std::collections::BTreeSet::new();
        for record in &self.worktrees {
            ensure!(
                valid_name(&record.repository)
                    && !record.repository.contains('/')
                    && record.repository != "."
                    && record.repository != "..",
                "this chat's worktree record names an invalid repository"
            );
            ensure!(
                seen.insert(record.repository.as_str()),
                "this chat's worktree record names {} twice",
                record.repository
            );
            ensure!(
                valid_oid(&record.start_oid) && valid_oid(&record.base_oid),
                "this chat's worktree record names an invalid commit"
            );
            ensure!(
                valid_name(&record.base_branch),
                "this chat's worktree record names an invalid base branch"
            );
        }
        Ok(())
    }
}

impl ChatStore {
    pub fn worktrees_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_WORKTREES_SUFFIX}"))
    }

    /// Returns empty if no sidecar exists (normal for pre-workspace or worktree-free chats), but
    /// errors if a present file is unreadable—treating corruption as absent would silently restart
    /// from canonical and hide branch loss.
    pub fn read_chat_worktrees(&self, identity: &str) -> Result<ChatWorktrees> {
        validate_chat_identity(identity)?;
        read_chat_worktrees_at(&self.worktrees_path(identity))
    }

    /// Record `record` as this chat's worktree in its repository, replacing
    /// what the chat recorded for that repository before.
    pub fn write_chat_worktree(&self, identity: &str, record: &ChatWorktreeRecord) -> Result<()> {
        validate_chat_identity(identity)?;
        let _lifecycle = self.claim_retained_chat_write(
            identity,
            CrossProcessLockPurpose::WorkspaceWorktreeRecord,
        )?;
        let mut recorded = self.read_chat_worktrees(identity)?;
        recorded.schema = CHAT_WORKTREES_SCHEMA;
        if let Some(existing) = recorded
            .worktrees
            .iter()
            .find(|existing| existing.repository == record.repository)
        {
            ensure!(
                !existing.opened || record.opened,
                "this chat already opened its {} worktree",
                record.repository
            );
        }
        recorded
            .worktrees
            .retain(|existing| existing.repository != record.repository);
        recorded.worktrees.push(record.clone());
        recorded.validate()?;
        let encoded =
            serde_json::to_vec(&recorded).context("encode this chat's worktree record")?;
        ensure!(
            encoded.len() as u64 <= MAX_CHAT_WORKTREES_FILE_BYTES,
            "this chat's worktree record exceeds its size"
        );
        self.replace_sidecar(&self.worktrees_path(identity), &encoded)?;
        self.ensure_sidecars_durable()?;
        crate::publish_chat_to_agent_view(&self.shared_state_directory, identity)?;
        Ok(())
    }
}

/// Read one chat's worktree record at `path`, as the frontend's sidecar
/// observation does without a store of its own.
pub fn read_chat_worktrees_at(path: &Path) -> Result<ChatWorktrees> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ChatWorktrees {
                schema: CHAT_WORKTREES_SCHEMA,
                worktrees: Vec::new(),
            })
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect this chat's worktree record {}", path.display()))
        }
        Ok(metadata) => ensure!(
            metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
            "this chat's worktree record is not its own regular file"
        ),
    }
    // Cannot use the single-link sidecar reader because this file is also hard-linked into the
    // read-only agent history view.
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .context("open this chat's worktree record")?;
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    ensure!(
        opened.is_file()
            && opened.uid() == unsafe { libc::geteuid() }
            && (1..=2).contains(&opened.nlink())
            && opened.len() <= MAX_CHAT_WORKTREES_FILE_BYTES
            && named.is_file()
            && !named.file_type().is_symlink()
            && named.dev() == opened.dev()
            && named.ino() == opened.ino(),
        "this chat's worktree record is not a bounded owned published regular file"
    );
    let mut bytes = Vec::new();
    bytes
        .try_reserve(opened.len() as usize)
        .context("reserve this chat's worktree record")?;
    Read::by_ref(&mut file)
        .take(MAX_CHAT_WORKTREES_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == opened.len() && bytes.len() as u64 <= MAX_CHAT_WORKTREES_FILE_BYTES,
        "this chat's worktree record changed while it was read"
    );
    let recorded: ChatWorktrees =
        serde_json::from_slice(&bytes).context("read this chat's worktree record")?;
    recorded.validate()?;
    Ok(recorded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    fn record(opened: bool) -> ChatWorktreeRecord {
        ChatWorktreeRecord {
            repository: "SeedDesk".to_owned(),
            start_oid: "a".repeat(40),
            base_branch: "main".to_owned(),
            base_oid: "b".repeat(40),
            opened,
        }
    }

    #[test]
    fn a_chat_without_a_record_has_opened_nothing() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000001";
        assert!(store
            .read_chat_worktrees(identity)
            .unwrap()
            .worktrees
            .is_empty());
    }

    #[test]
    fn a_requested_worktree_becomes_opened_and_never_goes_back() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000002";
        store.write_chat_worktree(identity, &record(false)).unwrap();
        assert_eq!(
            store
                .read_chat_worktrees(identity)
                .unwrap()
                .repository("SeedDesk"),
            Some(&record(false))
        );
        store.write_chat_worktree(identity, &record(true)).unwrap();
        let view = store
            .shared_state_directory
            .join(crate::AGENT_CHAT_VIEW_DIRECTORY_NAME);
        let projected = view.join(format!("{identity}{CHAT_WORKTREES_SUFFIX}"));
        assert_eq!(fs::metadata(&projected).unwrap().nlink(), 2);
        assert_eq!(
            read_chat_worktrees_at(&projected).unwrap().worktrees,
            vec![record(true)]
        );
        let unexpected = view.join("unexpected-link");
        fs::hard_link(&projected, &unexpected).unwrap();
        assert!(store.read_chat_worktrees(identity).is_err());
        fs::remove_file(unexpected).unwrap();
        let mut moved = record(true);
        moved.base_oid = "c".repeat(40);
        store.write_chat_worktree(identity, &moved).unwrap();
        assert_eq!(
            read_chat_worktrees_at(&projected).unwrap().worktrees,
            vec![moved]
        );
        store.write_chat_worktree(identity, &record(true)).unwrap();
        assert_eq!(
            store.read_chat_worktrees(identity).unwrap().worktrees,
            vec![record(true)]
        );
        assert!(
            store.write_chat_worktree(identity, &record(false)).is_err(),
            "an opened worktree must never be recorded as merely requested again"
        );
    }

    #[test]
    fn a_damaged_record_is_an_error_and_never_an_absence() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000003";
        seeddesk_atomic_file::write(store.worktrees_path(identity), b"{\"schema\":1,").unwrap();
        assert!(store.read_chat_worktrees(identity).is_err());
        seeddesk_atomic_file::write(
            store.worktrees_path(identity),
            br#"{"schema":1,"worktrees":[{"repository":"../x","start_oid":"aa","base_branch":"main","base_oid":"bb","opened":true}]}"#,
        )
        .unwrap();
        assert!(store.read_chat_worktrees(identity).is_err());
    }

    #[test]
    fn a_field_a_later_version_adds_is_read_past() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000004";
        let start = "a".repeat(40);
        let base = "b".repeat(40);
        seeddesk_atomic_file::write(
            store.worktrees_path(identity),
            format!(
                r#"{{"schema":1,"later":true,"worktrees":[{{"repository":"SeedDesk","start_oid":"{start}","base_branch":"main","base_oid":"{base}","opened":true,"remote":"x"}}]}}"#
            ),
        )
        .unwrap();
        assert_eq!(
            store.read_chat_worktrees(identity).unwrap().worktrees,
            vec![record(true)]
        );
    }
}

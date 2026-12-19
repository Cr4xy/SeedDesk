//! Permanent quarantine taint and storage isolated from ordinary chat worktrees.
use super::ChatStore;
use anyhow::{ensure, Context, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

pub const QUARANTINE_SUFFIX: &str = ".quarantine-v1";
pub const QUARANTINE_EGRESS_SUFFIX: &str = ".quarantine-egress-v1";
/// A Quarantine provider's standard error, kept beside its chat's journal and
/// never shown to another chat.
pub const QUARANTINE_STDERR_SUFFIX: &str = ".quarantine-stderr";
/// A Quarantine chat host's own standard error, kept beside the provider's
/// and never in the shared component log.
pub const QUARANTINE_HOST_STDERR_SUFFIX: &str = ".quarantine-host-stderr";
pub use seeddesk_core::protected_places::QUARANTINE_STORAGE_ROOT_NAME;
const MAX_QUARANTINE_BYTES: u64 = 64 * 1024;
const MAX_QUARANTINE_EGRESS_BYTES: u64 = 512 * 1024;
const MAX_BLOCKED_EGRESS_EVENTS: usize = 128;

/// Serializes writes to a chat's blocked-egress record within the one host
/// process that owns the chat.
static BLOCKED_EGRESS_RECORD_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuarantineRole {
    CodeReview,
    AdversarialSecurity,
    Freeform,
}
impl QuarantineRole {
    pub const fn key(&self) -> &'static str {
        match self {
            Self::CodeReview => "code_review",
            Self::AdversarialSecurity => "adversarial_security",
            Self::Freeform => "freeform",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum QuarantineSource {
    GitHubPullRequest {
        repository: String,
        number: u64,
        url: String,
        head_sha: String,
        base_sha: String,
        fetched_unix_ms: u64,
    },
    ExternalBundle {
        label: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuarantineRecord {
    pub schema: u64,
    pub role: QuarantineRole,
    pub source: QuarantineSource,
    pub bundle_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_group_id: Option<String>,
    pub model: String,
    pub created_unix_ms: u64,
}
impl QuarantineRecord {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.schema == 1, "unsupported quarantine record schema");
        crate::validate_chat_identity(&self.bundle_id).context("invalid quarantine bundle ID")?;
        if let Some(group) = &self.review_group_id {
            crate::validate_chat_identity(group).context("invalid quarantine review group ID")?;
        }
        ensure!(
            seeddesk_workflow::agent_models::MODELS
                .iter()
                .any(|model| model.key == self.model),
            "The quarantine model is not in SeedDesk's model catalog."
        );
        match &self.source {
            QuarantineSource::GitHubPullRequest {
                repository,
                number,
                url,
                head_sha,
                base_sha,
                ..
            } => {
                validate_text(repository, 256, "pull request repository")?;
                ensure!(*number > 0, "pull request number must be positive");
                validate_text(url, 2048, "pull request URL")?;
                for sha in [head_sha, base_sha] {
                    ensure!(
                        sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()),
                        "pull request revisions must contain 40 hexadecimal bytes"
                    );
                }
            }
            QuarantineSource::ExternalBundle { label } => {
                validate_text(label, 1024, "external bundle label")?;
            }
        }
        Ok(())
    }
}

fn validate_text(text: &str, limit: usize, label: &str) -> Result<()> {
    ensure!(
        !text.trim().is_empty() && text.len() <= limit && !text.chars().any(char::is_control),
        "{label} must be nonempty, contain no control characters and fit within {limit} bytes"
    );
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
// Each read returns one bounded record, rather than a collection of states.
// Keeping it inline avoids another allocation for every readable sidecar.
#[allow(clippy::large_enum_variant)]
pub enum QuarantineState {
    Absent,
    Unreadable,
    Quarantine(QuarantineRecord),
}
impl QuarantineState {
    pub fn is_quarantined(&self) -> bool {
        !matches!(self, Self::Absent)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockedEgressEvent {
    pub unix_ms: u64,
    pub host: String,
    pub port: u16,
    pub reason: String,
}
impl BlockedEgressEvent {
    fn validate(&self) -> Result<()> {
        validate_text(&self.host, 256, "blocked egress host")?;
        validate_text(&self.reason, 1024, "blocked egress reason")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuarantineEgressLog {
    pub schema: u64,
    pub blocked_count: u64,
    /// Newest events in arrival order; the counter includes discarded events.
    pub events: Vec<BlockedEgressEvent>,
}
impl QuarantineEgressLog {
    fn validate(&self) -> Result<()> {
        ensure!(self.schema == 1, "unsupported quarantine egress schema");
        ensure!(
            self.events.len() <= MAX_BLOCKED_EGRESS_EVENTS
                && self.events.len() as u64
                    == self.blocked_count.min(MAX_BLOCKED_EGRESS_EVENTS as u64),
            "quarantine egress event count does not match its bounded history"
        );
        for event in &self.events {
            event.validate()?;
        }
        Ok(())
    }
}

/// The existence of any marker is taint, including an inaccessible or broken one.
pub fn has_quarantine_sidecar(chat_store_directory: &Path, identity: &str) -> bool {
    if !crate::is_chat_identity(identity) {
        return true;
    }
    !matches!(
        fs::symlink_metadata(chat_store_directory.join(format!("{identity}{QUARANTINE_SUFFIX}"))),
        Err(error) if error.kind() == io::ErrorKind::NotFound
    )
}

impl ChatStore {
    pub fn quarantine_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{QUARANTINE_SUFFIX}"))
    }

    pub fn quarantine_egress_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{QUARANTINE_EGRESS_SUFFIX}"))
    }

    /// Where a Quarantine chat's provider standard error is kept: only the
    /// person reads it, in a host terminal.
    pub fn quarantine_stderr_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{QUARANTINE_STDERR_SUFFIX}"))
    }
}

/// Where a Quarantine chat's host keeps its own standard error: only the
/// person reads it, in a host terminal. The host seals it before it opens the
/// store, so this takes the store's directory rather than the store.
pub fn quarantine_host_stderr_path(chat_store_directory: &Path, identity: &str) -> PathBuf {
    chat_store_directory.join(format!("{identity}{QUARANTINE_HOST_STDERR_SUFFIX}"))
}

impl ChatStore {
    pub fn quarantine_state(&self, identity: &str) -> QuarantineState {
        let read = || -> Result<Option<QuarantineRecord>> {
            crate::validate_chat_identity(identity)?;
            let record: Option<QuarantineRecord> =
                read_quarantine_sidecar(&self.quarantine_path(identity), MAX_QUARANTINE_BYTES)?;
            if let Some(record) = &record {
                record.validate()?;
            }
            Ok(record)
        };
        match read() {
            Ok(None) => QuarantineState::Absent,
            Ok(Some(record)) => QuarantineState::Quarantine(record),
            Err(_) => QuarantineState::Unreadable,
        }
    }

    pub fn is_quarantined_or_unreadable(&self, identity: &str) -> bool {
        self.quarantine_state(identity).is_quarantined()
    }

    /// Publish before exposing a quarantined chat. Taint cannot be replaced,
    /// even by an identical record, and has deliberately no removal operation.
    pub fn write_quarantine_record(&self, identity: &str, record: &QuarantineRecord) -> Result<()> {
        crate::validate_chat_identity(identity)?;
        record.validate()?;
        let _claim = self.claim_retained_chat_write(
            identity,
            CrossProcessLockPurpose::WorkspaceCoordinatorSetting,
        )?;
        ensure!(
            !has_quarantine_sidecar(&self.directory, identity),
            "This chat already has a quarantine record; it cannot be replaced."
        );
        let bytes = serde_json::to_vec(record)?;
        ensure!(
            bytes.len() as u64 <= MAX_QUARANTINE_BYTES,
            "The quarantine record is too large to save."
        );
        self.replace_sidecar(&self.quarantine_path(identity), &bytes)?;
        self.ensure_sidecars_durable()?;
        self.publish_chat_change(identity);
        Ok(())
    }

    pub fn read_quarantine_egress_log(
        &self,
        identity: &str,
    ) -> Result<Option<QuarantineEgressLog>> {
        crate::validate_chat_identity(identity)?;
        let log: Option<QuarantineEgressLog> = read_quarantine_sidecar(
            &self.quarantine_egress_path(identity),
            MAX_QUARANTINE_EGRESS_BYTES,
        )?;
        if let Some(log) = &log {
            log.validate()?;
        }
        Ok(log)
    }

    pub fn record_quarantine_blocked_egress(
        &self,
        identity: &str,
        event: BlockedEgressEvent,
    ) -> Result<QuarantineEgressLog> {
        crate::validate_chat_identity(identity)?;
        event.validate()?;
        // In-process lock suffices because one host owns a chat, avoiding lifecycle-claim
        // contention with saves/Stop; a second writer process would need a cross-process lock.
        let _write_lock = BLOCKED_EGRESS_RECORD_WRITE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut log = self
            .read_quarantine_egress_log(identity)?
            .unwrap_or(QuarantineEgressLog {
                schema: 1,
                blocked_count: 0,
                events: Vec::new(),
            });
        log.blocked_count = log
            .blocked_count
            .checked_add(1)
            .context("quarantine blocked egress count overflow")?;
        if log.events.len() == MAX_BLOCKED_EGRESS_EVENTS {
            log.events.remove(0);
        }
        log.events.push(event);
        log.validate()?;
        let bytes = serde_json::to_vec(&log)?;
        ensure!(
            bytes.len() as u64 <= MAX_QUARANTINE_EGRESS_BYTES,
            "The quarantine egress log is too large to save."
        );
        self.replace_sidecar(&self.quarantine_egress_path(identity), &bytes)?;
        self.ensure_sidecars_durable()?;
        self.publish_chat_change(identity);
        Ok(log)
    }
}

fn read_quarantine_sidecar<T: serde::de::DeserializeOwned>(
    path: &Path,
    limit: u64,
) -> Result<Option<T>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(_) => {}
    }
    // Once a name was observed, even its disappearance is an unreadable
    // record, never permission to treat the chat as ordinary.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.len() <= limit,
        "The quarantine sidecar must be an owned regular file within its size limit."
    );
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "quarantine sidecar is too large"
    );
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn require_quarantine_directory(path: &Path) -> Result<()> {
    ensure!(
        !path.components().any(|component| {
            matches!(component, Component::ParentDir)
                || component.as_os_str()
                    == seeddesk_workflow::worktree_storage::MUTATOR_WORKTREE_STORAGE_ROOT_NAME
        }),
        "Quarantine storage must be outside Mutator worktrees and contain no parent traversal."
    );
    // Strip trailing separators before lstat: `link/` would otherwise ask the
    // kernel to follow a directory symlink even through symlink_metadata.
    let path: PathBuf = path.components().collect();
    for ancestor in path
        .ancestors()
        .filter(|ancestor| !ancestor.as_os_str().is_empty())
    {
        crate::require_real_directory(ancestor, "quarantine storage ancestor")?;
    }
    crate::require_owned_real_directory(&path, "quarantine storage directory")
}

fn private_quarantine_subdirectory(parent: &Path, name: &str) -> Result<PathBuf> {
    require_quarantine_directory(parent)?;
    ensure!(
        Path::new(name).components().count() == 1
            && matches!(
                Path::new(name).components().next(),
                Some(Component::Normal(_))
            ),
        "quarantine directory name must be one normal component"
    );
    let path = parent.join(name);
    match DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let path = crate::create_or_verify_real_subdirectory(
        parent,
        Path::new(name),
        "quarantine storage directory",
    )?;
    require_quarantine_directory(&path)?;
    crate::restrict_directory_durably(&path, 0o700, "quarantine storage directory")?;
    Ok(path)
}

pub fn quarantine_storage_directory(canonical_root: &Path) -> Result<PathBuf> {
    require_quarantine_directory(canonical_root)?;
    let canonical_root = fs::canonicalize(canonical_root)?;
    let parent = canonical_root
        .parent()
        .context("canonical checkout has no parent for quarantine storage")?;
    let repository = canonical_root
        .file_name()
        .and_then(|name| name.to_str())
        .context("canonical checkout has no valid repository name")?;
    let root = private_quarantine_subdirectory(parent, QUARANTINE_STORAGE_ROOT_NAME)?;
    private_quarantine_subdirectory(&root, repository)
}

pub fn existing_quarantine_storage_directory(canonical_root: &Path) -> Result<Option<PathBuf>> {
    require_quarantine_directory(canonical_root)?;
    let canonical_root = fs::canonicalize(canonical_root)?;
    let parent = canonical_root
        .parent()
        .context("canonical checkout has no parent for quarantine storage")?;
    let repository = canonical_root
        .file_name()
        .and_then(|name| name.to_str())
        .context("canonical checkout has no valid repository name")?;
    let root = parent.join(QUARANTINE_STORAGE_ROOT_NAME);
    match fs::symlink_metadata(&root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(_) => require_quarantine_directory(&root)?,
    }
    let storage = root.join(repository);
    match fs::symlink_metadata(&storage) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(_) => require_quarantine_directory(&storage)?,
    }
    Ok(Some(storage))
}

pub fn quarantine_cell_directory(storage_root: &Path, identity: &str) -> Result<PathBuf> {
    crate::validate_chat_identity(identity)?;
    let cells = private_quarantine_subdirectory(storage_root, "cells")?;
    private_quarantine_subdirectory(&cells, identity)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn quarantine_bundle_directory(storage_root: &Path, bundle_id: &str) -> Result<PathBuf> {
    crate::validate_chat_identity(bundle_id).context("invalid quarantine bundle ID")?;
    let bundles = private_quarantine_subdirectory(storage_root, "bundles")?;
    private_quarantine_subdirectory(&bundles, bundle_id)
}

pub fn existing_quarantine_bundle_directory(
    storage_root: &Path,
    bundle_id: &str,
) -> Result<Option<PathBuf>> {
    crate::validate_chat_identity(bundle_id).context("invalid quarantine bundle ID")?;
    require_quarantine_directory(storage_root)?;
    let bundles = storage_root.join("bundles");
    match fs::symlink_metadata(&bundles) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(_) => require_quarantine_directory(&bundles)?,
    }
    let path = bundles.join(bundle_id);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(_) => require_quarantine_directory(&path)?,
    }
    Ok(Some(path))
}

pub fn remove_quarantine_cell(storage_root: &Path, identity: &str) -> Result<()> {
    crate::validate_chat_identity(identity)?;
    require_quarantine_directory(storage_root)?;
    let cells = storage_root.join("cells");
    let path = cells.join(identity);
    for directory in [&cells, &path] {
        match fs::symlink_metadata(directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
            Ok(_) => require_quarantine_directory(directory)?,
        }
    }
    // Rust's descriptor-relative remove_dir_all does not follow symlinks in
    // the cell's untrusted contents. A symlink at the cell root was refused.
    fs::remove_dir_all(&path).context("remove quarantine cell")?;
    crate::sync_directory(&cells, "quarantine cells after removal")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::test_chat_store;
    use serde_json::json;
    use std::os::unix::fs::{symlink, PermissionsExt};

    const CHAT: &str = "0123456789abcdef0123456789abcdef";
    const BUNDLE: &str = "fedcba9876543210fedcba9876543210";

    fn fixture(role: QuarantineRole, source: QuarantineSource) -> QuarantineRecord {
        QuarantineRecord {
            schema: 1,
            role,
            source,
            bundle_id: BUNDLE.into(),
            review_group_id: Some(CHAT.into()),
            model: seeddesk_workflow::agent_models::MODELS[0].key.into(),
            created_unix_ms: 100,
        }
    }

    fn sources() -> [QuarantineSource; 2] {
        [
            QuarantineSource::GitHubPullRequest {
                repository: "example/project".into(),
                number: 42,
                url: "https://github.com/example/project/pull/42".into(),
                head_sha: "a".repeat(40),
                base_sha: "b".repeat(40),
                fetched_unix_ms: 90,
            },
            QuarantineSource::ExternalBundle {
                label: "External review material".into(),
            },
        ]
    }

    fn event(unix_ms: u64) -> BlockedEgressEvent {
        BlockedEgressEvent {
            unix_ms,
            host: "example.invalid".into(),
            port: 443,
            reason: "Quarantine blocks external connections.".into(),
        }
    }

    #[test]
    fn all_roles_and_sources_roundtrip_and_remain_quarantined() {
        for role in [
            QuarantineRole::CodeReview,
            QuarantineRole::AdversarialSecurity,
            QuarantineRole::Freeform,
        ] {
            assert_eq!(serde_json::to_value(role).unwrap(), json!(role.key()));
            for source in sources() {
                let (_temporary, store) = test_chat_store();
                assert_eq!(store.quarantine_state(CHAT), QuarantineState::Absent);
                assert!(!store.is_quarantined_or_unreadable(CHAT));
                assert!(!has_quarantine_sidecar(&store.directory, CHAT));
                let mut record = fixture(role, source);
                if role == QuarantineRole::Freeform {
                    record.review_group_id = None;
                }
                store.write_quarantine_record(CHAT, &record).unwrap();
                assert_eq!(
                    store.quarantine_state(CHAT),
                    QuarantineState::Quarantine(record)
                );
                assert!(store.is_quarantined_or_unreadable(CHAT));
                assert!(has_quarantine_sidecar(&store.directory, CHAT));
                assert_eq!(
                    fs::metadata(store.quarantine_path(CHAT))
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o777,
                    0o600
                );
            }
        }
    }

    #[test]
    fn taint_cannot_be_overwritten_even_with_the_same_record() {
        let (_temporary, store) = test_chat_store();
        let record = fixture(QuarantineRole::CodeReview, sources()[0].clone());
        store.write_quarantine_record(CHAT, &record).unwrap();
        let original = fs::read(store.quarantine_path(CHAT)).unwrap();
        assert!(store.write_quarantine_record(CHAT, &record).is_err());
        let mut changed = record;
        changed.role = QuarantineRole::Freeform;
        changed.source = sources()[1].clone();
        assert!(store.write_quarantine_record(CHAT, &changed).is_err());
        assert_eq!(fs::read(store.quarantine_path(CHAT)).unwrap(), original);
    }

    #[test]
    fn corrupt_unknown_and_invalid_records_fail_closed_and_are_preserved() {
        let (_temporary, store) = test_chat_store();
        let record = fixture(QuarantineRole::CodeReview, sources()[0].clone());
        let value = serde_json::to_value(&record).unwrap();
        let mut invalid = vec![b"{".to_vec(), vec![b' '; MAX_QUARANTINE_BYTES as usize + 1]];
        for (field, replacement) in [
            ("schema", json!(2)),
            ("model", json!("unknown-model")),
            ("bundle_id", json!("A".repeat(32))),
            ("review_group_id", json!("../escape")),
            ("extra", json!(true)),
        ] {
            let mut changed = value.clone();
            changed[field] = replacement;
            invalid.push(serde_json::to_vec(&changed).unwrap());
        }
        for (field, replacement) in [
            ("extra", json!(true)),
            ("repository", json!(" ")),
            ("repository", json!("r".repeat(257))),
            ("number", json!(0)),
            ("url", json!("")),
            ("url", json!("u".repeat(2049))),
            ("head_sha", json!("g".repeat(40))),
            ("base_sha", json!("a".repeat(39))),
        ] {
            let mut changed = value.clone();
            changed["source"][field] = replacement;
            invalid.push(serde_json::to_vec(&changed).unwrap());
        }
        for label in ["".into(), "bad\nlabel".into(), "x".repeat(1025)] {
            let mut changed = record.clone();
            changed.source = QuarantineSource::ExternalBundle { label };
            assert!(changed.validate().is_err());
            invalid.push(serde_json::to_vec(&changed).unwrap());
        }
        for bytes in invalid {
            seeddesk_atomic_file::write(store.quarantine_path(CHAT), &bytes).unwrap();
            assert_eq!(store.quarantine_state(CHAT), QuarantineState::Unreadable);
            assert!(store.quarantine_state(CHAT).is_quarantined());
            assert!(store.is_quarantined_or_unreadable(CHAT));
            assert!(has_quarantine_sidecar(&store.directory, CHAT));
            assert!(store.write_quarantine_record(CHAT, &record).is_err());
            assert_eq!(fs::read(store.quarantine_path(CHAT)).unwrap(), bytes);
        }
        let mut invalid_record = record;
        invalid_record.model = "unknown-model".into();
        assert!(store
            .write_quarantine_record(BUNDLE, &invalid_record)
            .is_err());
        assert!(!store.quarantine_path(BUNDLE).exists());
    }

    #[test]
    fn symlinks_directories_and_inspection_errors_are_taint() {
        let (_temporary, store) = test_chat_store();
        let record = fixture(QuarantineRole::Freeform, sources()[1].clone());
        let target = store.directory.join("target");
        seeddesk_atomic_file::write(&target, serde_json::to_vec(&record).unwrap()).unwrap();
        let path = store.quarantine_path(CHAT);
        for destination in [&target, &store.directory.join("missing")] {
            symlink(destination, &path).unwrap();
            assert_eq!(store.quarantine_state(CHAT), QuarantineState::Unreadable);
            assert!(has_quarantine_sidecar(&store.directory, CHAT));
            assert!(store.write_quarantine_record(CHAT, &record).is_err());
            assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
            fs::remove_file(&path).unwrap();
        }
        fs::create_dir(&path).unwrap();
        assert_eq!(store.quarantine_state(CHAT), QuarantineState::Unreadable);
        assert!(has_quarantine_sidecar(&store.directory, CHAT));
        // ENOTDIR is deterministic even when tests run with elevated ownership.
        assert!(has_quarantine_sidecar(&target, CHAT));
        let mut inaccessible = store.clone();
        inaccessible.directory = target;
        assert_eq!(
            inaccessible.quarantine_state(CHAT),
            QuarantineState::Unreadable
        );
        assert_eq!(
            store.quarantine_state("../escape"),
            QuarantineState::Unreadable
        );
        assert!(has_quarantine_sidecar(&store.directory, "../escape"));
        assert!(store.write_quarantine_record("../escape", &record).is_err());
    }

    #[test]
    fn egress_retains_the_newest_events_and_the_total_count() {
        let (_temporary, store) = test_chat_store();
        assert_eq!(store.read_quarantine_egress_log(CHAT).unwrap(), None);
        for index in 0..MAX_BLOCKED_EGRESS_EVENTS + 3 {
            let log = store
                .record_quarantine_blocked_egress(CHAT, event(index as u64))
                .unwrap();
            assert_eq!(log.blocked_count, index as u64 + 1);
            assert_eq!(log.events.len(), (index + 1).min(MAX_BLOCKED_EGRESS_EVENTS));
            assert_eq!(store.read_quarantine_egress_log(CHAT).unwrap(), Some(log));
        }
        let log = store.read_quarantine_egress_log(CHAT).unwrap().unwrap();
        let expected: Vec<_> = (3..MAX_BLOCKED_EGRESS_EVENTS + 3)
            .map(|index| event(index as u64))
            .collect();
        assert_eq!(log.events, expected);
        // Neither validation failure nor counter overflow may lose history.
        let original = fs::read(store.quarantine_egress_path(CHAT)).unwrap();
        let mut invalid = event(1000);
        invalid.reason = "r".repeat(1025);
        assert!(store
            .record_quarantine_blocked_egress(CHAT, invalid)
            .is_err());
        assert_eq!(
            fs::read(store.quarantine_egress_path(CHAT)).unwrap(),
            original
        );
        let mut full = log;
        full.blocked_count = u64::MAX;
        let bytes = serde_json::to_vec(&full).unwrap();
        seeddesk_atomic_file::write(store.quarantine_egress_path(CHAT), &bytes).unwrap();
        assert!(store
            .record_quarantine_blocked_egress(CHAT, event(1000))
            .is_err());
        assert_eq!(fs::read(store.quarantine_egress_path(CHAT)).unwrap(), bytes);
    }

    #[test]
    fn unreadable_egress_logs_are_never_replaced() {
        let (_temporary, store) = test_chat_store();
        let valid = json!({"schema": 1, "blocked_count": 1, "events": [event(1)]});
        let mut invalid = vec![
            b"{".to_vec(),
            vec![b' '; MAX_QUARANTINE_EGRESS_BYTES as usize + 1],
        ];
        for (field, replacement) in [
            ("schema", json!(2)),
            ("blocked_count", json!(0)),
            ("extra", json!(true)),
            (
                "events",
                json!(vec![event(1); MAX_BLOCKED_EGRESS_EVENTS + 1]),
            ),
        ] {
            let mut changed = valid.clone();
            changed[field] = replacement;
            invalid.push(serde_json::to_vec(&changed).unwrap());
        }
        for (field, replacement) in [
            ("extra", json!(true)),
            ("host", json!("")),
            ("host", json!("h".repeat(257))),
            ("reason", json!("")),
            ("reason", json!("r".repeat(1025))),
        ] {
            let mut changed = valid.clone();
            changed["events"][0][field] = replacement;
            invalid.push(serde_json::to_vec(&changed).unwrap());
        }
        let path = store.quarantine_egress_path(CHAT);
        for bytes in invalid {
            seeddesk_atomic_file::write(&path, &bytes).unwrap();
            assert!(store.read_quarantine_egress_log(CHAT).is_err());
            assert!(store
                .record_quarantine_blocked_egress(CHAT, event(2))
                .is_err());
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
        fs::remove_file(&path).unwrap();
        let target = store.directory.join("egress-target");
        seeddesk_atomic_file::write(&target, serde_json::to_vec(&valid).unwrap()).unwrap();
        for destination in [&target, &store.directory.join("missing")] {
            symlink(destination, &path).unwrap();
            assert!(store.read_quarantine_egress_log(CHAT).is_err());
            assert!(store
                .record_quarantine_blocked_egress(CHAT, event(2))
                .is_err());
            assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
            fs::remove_file(&path).unwrap();
        }
        assert_eq!(
            fs::read(&target).unwrap(),
            serde_json::to_vec(&valid).unwrap()
        );
    }

    #[test]
    fn retained_write_claim_blocks_quarantine_marker_but_allows_blocked_egress_record() {
        let (_temporary, store) = test_chat_store();
        let _claim = store
            .claim_retained_chat_write(CHAT, CrossProcessLockPurpose::WorkspaceCoordinatorSetting)
            .unwrap();
        let record = fixture(QuarantineRole::CodeReview, sources()[0].clone());
        assert!(store.write_quarantine_record(CHAT, &record).is_err());
        assert!(!has_quarantine_sidecar(&store.directory, CHAT));

        let expected_event = event(1);
        let written = store
            .record_quarantine_blocked_egress(CHAT, expected_event.clone())
            .unwrap();
        assert_eq!(written.blocked_count, 1);
        assert_eq!(written.events, [expected_event]);
        assert_eq!(
            store.read_quarantine_egress_log(CHAT).unwrap(),
            Some(written)
        );
    }

    #[test]
    fn quarantine_storage_is_private_and_separate_and_cells_remove_safely() {
        let temporary = tempfile::tempdir().unwrap();
        let canonical = temporary.path().join("repository");
        fs::create_dir(&canonical).unwrap();
        let storage = quarantine_storage_directory(&canonical).unwrap();
        assert_eq!(
            storage,
            temporary
                .path()
                .join(QUARANTINE_STORAGE_ROOT_NAME)
                .join("repository")
        );
        let ordinary = temporary.path().join(".seeddesk-mutator-worktrees");
        assert!(!storage.starts_with(&ordinary));
        let cell = quarantine_cell_directory(&storage, CHAT).unwrap();
        let bundle = quarantine_bundle_directory(&storage, BUNDLE).unwrap();
        for directory in [
            storage.parent().unwrap(),
            storage.as_path(),
            cell.parent().unwrap(),
            cell.as_path(),
            bundle.parent().unwrap(),
            bundle.as_path(),
        ] {
            assert_eq!(
                fs::symlink_metadata(directory).unwrap().mode() & 0o777,
                0o700
            );
        }
        seeddesk_atomic_file::write(bundle.join("bundle"), b"review material").unwrap();
        fs::create_dir(cell.join("nested")).unwrap();
        seeddesk_atomic_file::write(cell.join("nested/file"), b"cell material").unwrap();
        symlink(&bundle, cell.join("outside")).unwrap();
        remove_quarantine_cell(&storage, CHAT).unwrap();
        assert!(!cell.exists());
        assert_eq!(fs::read(bundle.join("bundle")).unwrap(), b"review material");
        remove_quarantine_cell(&storage, CHAT).unwrap();
        symlink(&bundle, &cell).unwrap();
        assert!(remove_quarantine_cell(&storage, CHAT).is_err());
        assert!(quarantine_cell_directory(&storage, CHAT).is_err());
        assert!(fs::symlink_metadata(&cell).unwrap().is_symlink());
        assert!(bundle.join("bundle").exists());
        for invalid in ["../escape", "", "A23456789abcdef0123456789abcdef", "short"] {
            assert!(quarantine_cell_directory(&storage, invalid).is_err());
            assert!(quarantine_bundle_directory(&storage, invalid).is_err());
            assert!(remove_quarantine_cell(&storage, invalid).is_err());
        }
        fs::create_dir(&ordinary).unwrap();
        let checkout = ordinary.join("repository");
        fs::create_dir(&checkout).unwrap();
        assert!(quarantine_storage_directory(&checkout).is_err());
        assert!(quarantine_cell_directory(&checkout, CHAT).is_err());
    }

    #[test]
    fn storage_refuses_symlinked_roots_and_intermediate_directories() {
        let temporary = tempfile::tempdir().unwrap();
        let canonical = temporary.path().join("repository");
        fs::create_dir(&canonical).unwrap();
        let target = temporary.path().join("outside");
        fs::create_dir(&target).unwrap();
        let root = temporary.path().join(QUARANTINE_STORAGE_ROOT_NAME);
        symlink(&target, &root).unwrap();
        assert!(quarantine_storage_directory(&canonical).is_err());
        fs::remove_file(&root).unwrap();
        fs::create_dir(&root).unwrap();
        symlink(&target, root.join("repository")).unwrap();
        assert!(quarantine_storage_directory(&canonical).is_err());
        fs::remove_file(root.join("repository")).unwrap();
        let storage = quarantine_storage_directory(&canonical).unwrap();
        for kind in ["cells", "bundles"] {
            symlink(&target, storage.join(kind)).unwrap();
        }
        assert!(quarantine_cell_directory(&storage, CHAT).is_err());
        assert!(quarantine_bundle_directory(&storage, BUNDLE).is_err());
        assert!(remove_quarantine_cell(&storage, CHAT).is_err());
        let alias = temporary.path().join("alias");
        symlink(&storage, &alias).unwrap();
        assert!(quarantine_cell_directory(&alias, CHAT).is_err());
        let with_separator = PathBuf::from(format!("{}/", alias.display()));
        assert!(quarantine_cell_directory(&with_separator, CHAT).is_err());
        assert!(remove_quarantine_cell(&alias, CHAT).is_err());
        assert!(quarantine_cell_directory(&storage.join(".."), CHAT).is_err());
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    }
}

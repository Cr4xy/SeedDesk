//! Coordinator host writes `ChildSetting` (`spawn_child`, gate mode, archive/integrated) and child
//! host writes `ChildReport` (`report_to_coordinator`), each replacing its sidecar under the child
//! lifecycle claim and coordinator lock purpose. Children are discovered via store scan
//! (`ChatStore::coordinator_children`) so a coordinator's child count is unbounded.

use super::*;
use crate::{is_chat_identity, validate_chat_identity};
use anyhow::{ensure, Context, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

const CHILD_SUFFIX: &str = ".child-v1";
const CHILD_REPORT_SUFFIX: &str = ".child-report-v1";
const CHILD_START_TAKEN_SUFFIX: &str = ".child-start-taken";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildStartState {
    Pending,
    Settled,
    Cancelled,
}

/// The obligation refers to the prepared opening by digest; its text stays
/// in the existing prepared sidecar and frontend submission checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildStartObligation {
    schema: u32,
    pub request_id: String,
    pub agent: crate::ChatAgent,
    pub prepared_fingerprint: String,
    pub after_explicit_stop: Option<String>,
    pub state: ChildStartState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChildStartClaim {
    Legacy,
    Obligation(ChildStartObligation),
}

pub fn child_opening_fingerprint(prepared: &[String]) -> String {
    use sha2::{Digest, Sha256};
    seeddesk_core::digest::hex(Sha256::digest(
        serde_json::to_vec(prepared).expect("serialize prepared messages"),
    ))
}

impl ChildStartObligation {
    pub fn submission_id(&self, ordinal: usize) -> String {
        child_start_submission_id(&self.request_id, ordinal)
    }

    fn validate(&self) -> Result<()> {
        ensure!(self.schema == 1, "unsupported child start obligation");
        validate_start_obligation_fields(&self.request_id, &self.prepared_fingerprint)?;
        Ok(())
    }
}

pub(super) fn validate_start_obligation_fields(request: &str, fingerprint: &str) -> Result<()> {
    ensure!(
        uuid::Uuid::try_parse(request).is_ok_and(|id| id.hyphenated().to_string() == request),
        "invalid start submission identity"
    );
    ensure!(
        fingerprint.len() == 64 && fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid prepared opening fingerprint"
    );
    Ok(())
}

pub fn child_start_submission_id(root: &str, ordinal: usize) -> String {
    if ordinal == 0 {
        return root.to_owned();
    }
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"seeddesk-child-opening-message-v1");
    digest.update(root.as_bytes());
    digest.update((ordinal as u64).to_be_bytes());
    let hash = digest.finalize();
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    // Derived submissions use a name UUID version, disjoint from random
    // v4 admissions, without adding a UUID feature or another dependency.
    uuid::Builder::from_random_bytes(bytes)
        .with_version(uuid::Version::Sha1)
        .into_uuid()
        .hyphenated()
        .to_string()
}

/// The most a report's summary takes. The whole report shares one sidecar's
/// [`MAX_CHAT_SIDECAR_BYTES`] with its other fields, and the agent is told to
/// keep it short: the commit itself is the work.
pub const MAX_CHILD_REPORT_SUMMARY_BYTES: usize = 2048;
/// The most what a child verified, and what it left open, each take.
pub const MAX_CHILD_REPORT_NOTE_BYTES: usize = 768;

/// Whether a child chat runs SeedDesk's gates on its own work. Its parent
/// chooses; the child cannot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildGateMode {
    /// The child runs neither `make check` nor `make flake-gate`; its parent's
    /// own gate is where its work is gated. The default for a child a
    /// coordinator starts.
    #[default]
    NoGates,
    /// The child reports only a commit its own `make check` accepted.
    Mandatory,
    /// The child gates when it judges it worth it, and its report says
    /// whether the reported commit was accepted.
    ChildDecides,
}

impl ChildGateMode {
    pub const ALL: [Self; 3] = [Self::NoGates, Self::Mandatory, Self::ChildDecides];

    /// How the tools name the mode.
    pub fn key(self) -> &'static str {
        match self {
            Self::NoGates => "no_gates",
            Self::Mandatory => "mandatory",
            Self::ChildDecides => "child_decides",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.key() == key)
    }

    /// The mode as a sentence about the child, for its agent and its parent's.
    pub fn sentence(self) -> &'static str {
        match self {
            Self::NoGates => {
                "Its parent chose no gates: it runs neither `make check` nor `make flake-gate`, \
                 whose requests its build broker refuses, and its parent's gate is where its \
                 work is gated. Focused diagnostics — `make focused`, `make test-vm`, `make job` \
                 — still run."
            }
            Self::Mandatory => {
                "Its parent chose mandatory gates: for implementation work it reports only a commit its own final \
                 clean-commit `make check` accepted, and `report_to_coordinator` refuses any \
                 other."
            }
            Self::ChildDecides => {
                "Its parent left gating to it: it runs `make check` when it judges that worth \
                 it, and its report says whether the reported commit was accepted."
            }
        }
    }
}

/// A coordinator's record of one chat it started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildSetting {
    /// The coordinator that started the chat, which is also the chat whose
    /// branch it is measured against.
    pub parent: String,
    pub gate_mode: ChildGateMode,
    /// Child lands on canonical instead of `parent` (canonical tip/base, ordinary gate/merge
    /// offers, always `ChildGateMode::Mandatory`). Auto-merge applies only while every ancestor
    /// coordinator also has auto-merge active (`crate::coordination::auto_merge_in_effect`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lands_itself: bool,
    /// A window sends the chat's opening once, without a person's press, and
    /// claims that with [`ChatStore::claim_child_start`] first.
    #[serde(default)]
    pub start_automatically: bool,
    /// Keep the chat after its work was integrated instead of archiving it.
    #[serde(default)]
    pub keep_after_integration: bool,
    /// The coordinator asked for the chat to be archived; a window does it.
    #[serde(default)]
    pub archive_requested: bool,
    /// The reported commit the coordinator found in its own branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrated: Option<String>,
    /// When the report the coordinator's agent was last handed was made
    /// ([`ChildReport::reported_unix_ms`]). A wait for this chat wakes only
    /// on a report its coordinator has not been handed yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged: Option<u64>,
    /// Unix ms when the person first wrote to the chat; stops auto-start, coordinator archiving,
    /// and gate-mode changes while still letting the coordinator read reports and merge. Set only
    /// by person messages (never coordinator/window/Mutator) and cleared only by Give back to
    /// Coordinator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_over: Option<u64>,
    /// The coordinator's agent was told that the person took the chat over,
    /// so it is told once.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub takeover_told: bool,
    /// A return of control the coordinator has not been told about yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returned: Option<u64>,
    /// Coordinator already received the child's latest final report or idle rest with no new work
    /// since. Suppresses autonomous news (`crate::children_wait::may_bring_news`) until cleared by
    /// a follow-up or new report.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rest_told: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archive_told: bool,
}

impl ChildSetting {
    pub fn new(parent: &str, gate_mode: ChildGateMode, keep: bool) -> Self {
        Self {
            parent: parent.to_owned(),
            gate_mode,
            lands_itself: false,
            start_automatically: true,
            keep_after_integration: keep,
            archive_requested: false,
            integrated: None,
            acknowledged: None,
            taken_over: None,
            takeover_told: false,
            returned: None,
            rest_told: false,
            archive_told: false,
        }
    }

    pub fn is_taken_over(&self) -> bool {
        self.taken_over.is_some()
    }

    /// Whether the child's build broker refuses `make check` and
    /// `make flake-gate`: while its coordinator holds it to No gates. A chat
    /// the person took over is theirs, and gates like any chat.
    pub fn refuses_gates(&self) -> bool {
        self.gate_mode == ChildGateMode::NoGates && !self.is_taken_over()
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            is_chat_identity(&self.parent),
            "A child chat's record names its parent in a form no Mutator writes."
        );
        if let Some(commit) = &self.integrated {
            ensure!(
                is_commit(commit),
                "A child chat's record names an integrated commit in a form no Mutator writes."
            );
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// How many times this thread listed a coordinator's children from the
    /// store, for a test that holds a poll to the store reads it costs.
    pub static COORDINATOR_CHILDREN_SCANS: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildReport {
    /// Published before the report; survives workspace reclamation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_manifest: Option<String>,
    #[serde(default, skip_serializing_if = "ChildReportMode::is_implementation")]
    pub mode: ChildReportMode,
    /// This checkpoint can be merged, but the child still has work to do.
    /// Older reports remain final and keep their existing archive behaviour.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interim: bool,
    /// Source evidence only; never offered for merging.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_revision: Option<String>,
    /// The commit on the child's branch its work is, for its parent to merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<ChildRepositoryCommit>,
    pub summary: String,
    #[serde(default)]
    pub verified: String,
    #[serde(default)]
    pub open_risks: String,
    /// Whether the child's own build broker held acceptance for exactly this
    /// commit when it reported: its broker's word, never the agent's.
    pub accepted: bool,
    pub reported_unix_ms: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildReportMode {
    #[default]
    Implementation,
    FindingsOnly,
}

impl ChildReportMode {
    pub fn is_implementation(&self) -> bool {
        *self == Self::Implementation
    }
}

pub fn validate_report_target(
    mode: ChildReportMode,
    commit: Option<&str>,
    repositories: &[ChildRepositoryCommit],
    reviewed_revision: Option<&str>,
) -> Result<()> {
    match mode {
        ChildReportMode::Implementation => {
            ensure!(
                commit.is_some_and(is_commit),
                "commit must be the full id of a commit on this chat's branch"
            );
            ensure!(
                reviewed_revision.is_none(),
                "reviewed_revision belongs to findings_only reports"
            );
        }
        ChildReportMode::FindingsOnly => {
            ensure!(
                commit.is_none() && repositories.is_empty(),
                "A findings_only report offers nothing for merging; omit commit and repositories."
            );
            ensure!(
                reviewed_revision.is_none_or(is_commit),
                "reviewed_revision must be a full commit id"
            );
        }
    }
    Ok(())
}

impl ChildReport {
    pub fn is_findings_only(&self) -> bool {
        self.mode == ChildReportMode::FindingsOnly
    }

    pub fn is_integrated(&self, setting: &ChildSetting) -> bool {
        self.commit
            .as_ref()
            .is_some_and(|commit| setting.integrated.as_ref() == Some(commit))
    }

    pub fn validate(&self) -> Result<()> {
        validate_report_target(
            self.mode,
            self.commit.as_deref(),
            &self.repositories,
            self.reviewed_revision.as_deref(),
        )?;
        ensure!(
            !self.is_findings_only() || !self.accepted,
            "A findings-only report carries no gate acceptance."
        );
        ensure!(
            !self.interim || self.mode.is_implementation(),
            "An interim report offers an implementation checkpoint, not a completed review."
        );
        ensure!(
            !self.summary.trim().is_empty() && self.summary.len() <= MAX_CHILD_REPORT_SUMMARY_BYTES,
            "A child's report needs a summary of at most {MAX_CHILD_REPORT_SUMMARY_BYTES} bytes."
        );
        ensure!(
            self.verified.len() <= MAX_CHILD_REPORT_NOTE_BYTES
                && self.open_risks.len() <= MAX_CHILD_REPORT_NOTE_BYTES,
            "What a child verified and what it left open take at most \
             {MAX_CHILD_REPORT_NOTE_BYTES} bytes each."
        );
        validate_report_repositories(&self.repositories)?;
        if let Some(path) = &self.evidence_manifest {
            ensure!(
                path.len() <= 1024
                    && PathBuf::from(path)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .and_then(crate::handoff_name_parts)
                        .is_some(),
                "The evidence manifest must name retained diagnostic evidence."
            );
        }
        // Leave room for this report in a parked coordinator's durable wake.
        ensure!(
            serde_json::to_vec(self)?.len() <= MAX_CHILD_REPORT_RECORD_BYTES,
            "The report is too large to save; the complete saved report takes at most \
             {MAX_CHILD_REPORT_RECORD_BYTES} UTF-8 bytes, including JSON escaping, repository \
             commits and host metadata. Shorten its summary or notes."
        );
        Ok(())
    }
}

/// A report names at most eight asset repositories, each once.
pub const MAX_CHILD_REPORT_REPOSITORIES: usize = 8;
pub const MAX_CHILD_REPORT_RECORD_BYTES: usize = 3500;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildRepositoryCommit {
    pub repository: String,
    pub commit: String,
}

pub fn validate_report_repositories(repositories: &[ChildRepositoryCommit]) -> Result<()> {
    ensure!(
        repositories.len() <= MAX_CHILD_REPORT_REPOSITORIES,
        "A report names at most {MAX_CHILD_REPORT_REPOSITORIES} asset repositories."
    );
    for (index, part) in repositories.iter().enumerate() {
        ensure!(
            seeddesk_asset_repositories::RepositoryName::parse(&part.repository).is_ok()
                && is_commit(&part.commit)
                && repositories[..index]
                    .iter()
                    .all(|earlier| earlier.repository != part.repository),
            "Name each asset repository once, with its full commit id."
        );
    }
    Ok(())
}

fn is_commit(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64)
        && commit
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl ValidatedSidecar for ChildSetting {
    const SUFFIX: &'static str = CHILD_SUFFIX;

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }

    fn oversize_error() -> String {
        "The child chat's record is too large to save.".to_owned()
    }
}

impl ValidatedSidecar for ChildReport {
    const SUFFIX: &'static str = CHILD_REPORT_SUFFIX;

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }

    fn oversize_error() -> String {
        "The child chat's record is too large to save.".to_owned()
    }
}

impl ChatStore {
    /// The coordinator's record of the chat, or `None` for a chat no
    /// coordinator started. A record that cannot be trusted is an error.
    pub fn read_child_setting(&self, identity: &str) -> Result<Option<ChildSetting>> {
        self.read_validated_sidecar(identity)
    }

    pub fn write_child_setting(&self, identity: &str, setting: &ChildSetting) -> Result<()> {
        validate_chat_identity(identity)?;
        setting.validate()?;
        let _lifecycle = self.claim_retained_chat_write(
            identity,
            CrossProcessLockPurpose::WorkspaceCoordinatorSetting,
        )?;
        self.write_validated_sidecar(identity, setting, true)
    }

    /// Change the coordinator's record of `identity` under its lifecycle
    /// claim, answering what it left stored. A chat with no record refuses.
    pub fn change_child_setting(
        &self,
        identity: &str,
        change: impl FnOnce(&mut ChildSetting),
    ) -> Result<ChildSetting> {
        validate_chat_identity(identity)?;
        let _lifecycle = self.claim_retained_chat_write(
            identity,
            CrossProcessLockPurpose::WorkspaceCoordinatorSetting,
        )?;
        let mut setting = self
            .read_child_setting(identity)?
            .context("No coordinator started that chat.")?;
        change(&mut setting);
        self.write_validated_sidecar(identity, &setting, true)?;
        if setting.is_taken_over() || setting.archive_requested || !setting.start_automatically {
            self.cancel_pending_child_start_held(identity)?;
        }
        Ok(setting)
    }

    /// Record that the person wrote into `identity` at `at_unix_ms`, which
    /// takes it out of its coordinator's control, answering what it
    /// left stored. The first moment stays: a later message changes nothing.
    pub fn take_over_child(&self, identity: &str, at_unix_ms: u64) -> Result<ChildSetting> {
        self.change_child_setting(identity, |setting| {
            setting.taken_over.get_or_insert(at_unix_ms);
            setting.returned = None;
        })
    }

    /// The person explicitly returns this chat to its original coordinator.
    /// Keep its gate mode, report and integration/archive preferences intact.
    pub fn return_child_to_coordinator(
        &self,
        identity: &str,
        at_unix_ms: u64,
    ) -> Result<ChildSetting> {
        self.change_child_setting(identity, |setting| {
            if setting.taken_over.take().is_some() {
                setting.takeover_told = false;
                setting.returned = Some(at_unix_ms);
            }
        })
    }

    pub fn read_child_report(&self, identity: &str) -> Result<Option<ChildReport>> {
        self.read_validated_sidecar(identity)
    }

    pub fn write_child_report(&self, identity: &str, report: &ChildReport) -> Result<()> {
        validate_chat_identity(identity)?;
        report.validate()?;
        let _lifecycle = self.claim_retained_chat_write(
            identity,
            CrossProcessLockPurpose::WorkspaceCoordinatorSetting,
        )?;
        if let Some(mut setting) = self.read_child_setting(identity)? {
            setting.integrated = None;
            setting.rest_told = false;
            self.write_validated_sidecar(identity, &setting, true)?;
        }
        self.write_validated_sidecar(identity, report, true)
    }

    /// Mark only the exact report the coordinator checked. A later report may
    /// keep the SeedDesk commit while changing its asset repository commits.
    pub fn mark_child_report_integrated(
        &self,
        identity: &str,
        report: &ChildReport,
    ) -> Result<bool> {
        validate_chat_identity(identity)?;
        if report.is_findings_only() {
            return Ok(false);
        }
        let _lifecycle = self.claim_retained_chat_write(
            identity,
            CrossProcessLockPurpose::WorkspaceCoordinatorSetting,
        )?;
        if self.read_child_report(identity)?.as_ref() != Some(report) {
            return Ok(false);
        }
        let mut setting = self
            .read_child_setting(identity)?
            .context("No coordinator started that chat.")?;
        setting.integrated = report.commit.clone();
        self.write_validated_sidecar(identity, &setting, true)?;
        Ok(true)
    }

    /// Every chat whose coordinator record names `parent`, in no particular
    /// order. A record that cannot be read is skipped: it names nobody this
    /// coordinator can act for.
    pub fn coordinator_children(&self, parent: &str) -> Result<Vec<String>> {
        validate_chat_identity(parent)?;
        let mut children = Vec::new();
        self.each_coordinator_child(|identity, setting| {
            if setting.parent == parent {
                children.push(identity.to_owned());
            }
        })?;
        Ok(children)
    }

    /// Builds the full parent-to-children map in one store scan (unordered, skipping unreadable
    /// records like `coordinator_children`). Use this for walking a coordinator tree; calling
    /// `coordinator_children` per chat would scan the entire store hundreds of times.
    pub fn coordinator_families(&self) -> Result<BTreeMap<String, Vec<String>>> {
        let mut families: BTreeMap<String, Vec<String>> = BTreeMap::new();
        self.each_coordinator_child(|identity, setting| {
            families
                .entry(setting.parent)
                .or_default()
                .push(identity.to_owned());
        })?;
        Ok(families)
    }

    fn each_coordinator_child(&self, mut found: impl FnMut(&str, ChildSetting)) -> Result<()> {
        #[cfg(any(test, feature = "test-support"))]
        COORDINATOR_CHILDREN_SCANS.set(COORDINATOR_CHILDREN_SCANS.get() + 1);
        for entry in std::fs::read_dir(&self.directory)
            .with_context(|| format!("list chat store {}", self.directory.display()))?
        {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(identity) = name
                .to_str()
                .and_then(|name| name.strip_suffix(CHILD_SUFFIX))
            else {
                continue;
            };
            if !is_chat_identity(identity) {
                continue;
            }
            if let Ok(Some(setting)) = self.read_child_setting(identity) {
                found(identity, setting);
            }
        }
        Ok(())
    }

    /// Caller must hold the chat lifecycle claim and validate its role before calling.
    fn publish_start_obligation(
        &self,
        identity: &str,
        path: &std::path::Path,
        bytes: &[u8],
    ) -> Result<()> {
        validate_chat_identity(identity)?;
        ensure!(
            bytes.len() as u64 <= MAX_CHAT_SIDECAR_BYTES,
            "start obligation exceeds the sidecar bound"
        );
        let temporary = self.directory.join(format!(
            ".{identity}.start-{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)?;
        let written = (|| -> Result<()> {
            file.write_all(bytes)?;
            file.sync_all()?;
            std::fs::hard_link(&temporary, path).context("publish complete start obligation")?;
            Ok(())
        })();
        let _ = std::fs::remove_file(&temporary);
        written
    }

    pub fn read_child_start(&self, identity: &str) -> Result<Option<ChildStartClaim>> {
        validate_chat_identity(identity)?;
        let path = self
            .directory
            .join(format!("{identity}{CHILD_START_TAKEN_SUFFIX}"));
        match std::fs::symlink_metadata(&path) {
            Ok(metadata)
                if metadata.is_file() && metadata.len() == 0 && {
                    use std::os::unix::fs::MetadataExt;
                    metadata.uid() == unsafe { libc::geteuid() }
                } =>
            {
                return Ok(Some(ChildStartClaim::Legacy))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            _ => {}
        }
        let record: Option<ChildStartObligation> = self.read_sidecar(&path)?;
        if let Some(record) = &record {
            record.validate()?;
        }
        Ok(record.map(ChildStartClaim::Obligation))
    }

    /// Publish a complete, synced obligation before any window admits its
    /// opening. Existing Pending records are re-read and fenced every time.
    pub fn claim_child_start(
        &self,
        identity: &str,
        agent: crate::ChatAgent,
        prepared: &[String],
    ) -> Result<ChildStartClaim> {
        self.claim_child_start_with_sync(identity, agent, prepared, || {
            self.ensure_sidecars_durable()
        })
    }

    fn claim_child_start_with_sync(
        &self,
        identity: &str,
        agent: crate::ChatAgent,
        prepared: &[String],
        fence: impl FnOnce() -> Result<()>,
    ) -> Result<ChildStartClaim> {
        validate_chat_identity(identity)?;
        let purpose = CrossProcessLockPurpose::WorkspaceCoordinatorSetting;
        let _lifecycle = self
            .claim_workspace_lifecycle(identity, purpose)?
            .ok_or_else(|| self.workspace_lifecycle_contention(identity, purpose))?;
        let path = self
            .directory
            .join(format!("{identity}{CHILD_START_TAKEN_SUFFIX}"));
        let stop = self
            .read_owner_record(identity)?
            .and_then(|owner| owner.last_stop)
            .and_then(|stop| stop.explicit_request_id().map(str::to_owned));
        let mut record = match self.read_child_start(identity)? {
            Some(ChildStartClaim::Legacy) => {
                fence()?;
                return Ok(ChildStartClaim::Legacy);
            }
            Some(ChildStartClaim::Obligation(record)) => record,
            None => {
                ensure!(
                    !self.read_chat_deleting(identity),
                    "this child is being deleted"
                );
                ensure!(!prepared.is_empty(), "this child has no prepared opening");
                ensure!(
                    matches!(self.read_chat_prepared_state(identity), PreparedMessagesRead::Loaded(ref current) if current == prepared),
                    "the prepared opening changed before its start was claimed"
                );
                let record = ChildStartObligation {
                    schema: 1,
                    request_id: uuid::Uuid::new_v4().hyphenated().to_string(),
                    agent,
                    prepared_fingerprint: child_opening_fingerprint(prepared),
                    after_explicit_stop: stop.clone(),
                    state: ChildStartState::Pending,
                };
                self.publish_start_obligation(identity, &path, &serde_json::to_vec(&record)?)?;
                record
            }
        };
        let setting = self.read_child_setting(identity)?;
        let cancelled = self.read_chat_deleting(identity)
            || self.read_chat_archived(identity)
            || setting.as_ref().is_none_or(|child| {
                !child.start_automatically || child.archive_requested || child.is_taken_over()
            })
            || stop != record.after_explicit_stop
            || (record.after_explicit_stop.is_some() && record.state == ChildStartState::Pending);
        if cancelled && record.state == ChildStartState::Pending {
            record.state = ChildStartState::Cancelled;
            self.replace_sidecar(&path, &serde_json::to_vec(&record)?)?;
        }
        fence()?;
        Ok(ChildStartClaim::Obligation(record))
    }

    /// The caller already holds the chat lifecycle claim.
    pub(super) fn cancel_pending_child_start_held(&self, identity: &str) -> Result<()> {
        if let Some(ChildStartClaim::Obligation(mut record)) = self.read_child_start(identity)? {
            if record.state == ChildStartState::Pending {
                record.state = ChildStartState::Cancelled;
                self.replace_sidecar(
                    &self
                        .directory
                        .join(format!("{identity}{CHILD_START_TAKEN_SUFFIX}")),
                    &serde_json::to_vec(&record)?,
                )?;
                self.ensure_sidecars_durable()?;
            }
        }
        Ok(())
    }

    pub fn finish_child_start(
        &self,
        identity: &str,
        root_request: &str,
        state: ChildStartState,
    ) -> Result<ChildStartObligation> {
        validate_chat_identity(identity)?;
        ensure!(
            state != ChildStartState::Pending,
            "a finished child start cannot become pending again"
        );
        let purpose = CrossProcessLockPurpose::WorkspaceCoordinatorSetting;
        let _lifecycle = self
            .claim_workspace_lifecycle(identity, purpose)?
            .ok_or_else(|| self.workspace_lifecycle_contention(identity, purpose))?;
        let Some(ChildStartClaim::Obligation(mut record)) = self.read_child_start(identity)? else {
            anyhow::bail!("this child has no versioned start obligation");
        };
        ensure!(
            record.request_id == root_request,
            "the child start belongs to a different submission"
        );
        if record.state == ChildStartState::Pending {
            record.state = state;
            self.replace_sidecar(
                &self
                    .directory
                    .join(format!("{identity}{CHILD_START_TAKEN_SUFFIX}")),
                &serde_json::to_vec(&record)?,
            )?;
        }
        self.ensure_sidecars_durable()?;
        self.publish_chat_change(identity);
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::test_chat_store;

    const PARENT: &str = "0123456789abcdef0123456789abcdef";
    const CHILD: &str = "fedcba9876543210fedcba9876543210";
    const OTHER: &str = "00112233445566778899aabbccddeeff";

    #[test]
    fn a_coordinator_finds_the_children_whose_records_name_it() {
        let (_temporary, store) = test_chat_store();
        assert!(store.read_child_setting(CHILD).unwrap().is_none());
        store
            .write_child_setting(
                CHILD,
                &ChildSetting::new(PARENT, ChildGateMode::NoGates, false),
            )
            .unwrap();
        store
            .write_child_setting(
                OTHER,
                &ChildSetting::new(CHILD, ChildGateMode::Mandatory, true),
            )
            .unwrap();
        assert_eq!(store.coordinator_children(PARENT).unwrap(), [CHILD]);
        assert_eq!(store.coordinator_children(CHILD).unwrap(), [OTHER]);
        let before = COORDINATOR_CHILDREN_SCANS.get();
        assert_eq!(
            store.coordinator_families().unwrap(),
            BTreeMap::from([
                (PARENT.to_owned(), vec![CHILD.to_owned()]),
                (CHILD.to_owned(), vec![OTHER.to_owned()]),
            ])
        );
        assert_eq!(
            COORDINATOR_CHILDREN_SCANS.get() - before,
            1,
            "a whole family is read in one listing of the store"
        );
        let changed = store
            .change_child_setting(CHILD, |setting| {
                setting.gate_mode = ChildGateMode::ChildDecides;
                setting.integrated = Some("a".repeat(40));
            })
            .unwrap();
        assert_eq!(store.read_child_setting(CHILD).unwrap(), Some(changed));
        assert!(store.change_child_setting(PARENT, |_| {}).is_err());
    }

    /// The person's first message takes a child over, and later messages keep
    /// that moment. A record nobody took over is written without the field, so a
    /// Mutator that predates it still reads it.
    #[test]
    fn a_takeover_is_recorded_once_and_kept() {
        let (_temporary, store) = test_chat_store();
        let setting = ChildSetting::new(PARENT, ChildGateMode::NoGates, false);
        assert!(!setting.is_taken_over());
        let written = serde_json::to_value(&setting).unwrap();
        assert!(written.get("taken_over").is_none(), "{written}");
        assert!(written.get("takeover_told").is_none(), "{written}");
        store.write_child_setting(CHILD, &setting).unwrap();

        let taken = store.take_over_child(CHILD, 7).unwrap();
        assert_eq!(taken.taken_over, Some(7));
        assert_eq!(store.read_child_setting(CHILD).unwrap(), Some(taken));
        let later = store.take_over_child(CHILD, 9).unwrap();
        assert_eq!(
            later.taken_over,
            Some(7),
            "the first message's moment stays"
        );
        let changed = store
            .change_child_setting(CHILD, |setting| {
                setting.integrated = Some("c".repeat(40));
                setting.takeover_told = true;
            })
            .unwrap();
        assert_eq!(changed.taken_over, Some(7), "other changes keep it");
        assert!(
            store.take_over_child(OTHER, 1).is_err(),
            "a chat no coordinator started is nobody's to take over"
        );
    }

    #[test]
    fn a_report_is_bounded_and_names_a_commit() {
        let (_temporary, store) = test_chat_store();
        let report = ChildReport {
            evidence_manifest: None,
            mode: crate::ChildReportMode::Implementation,
            interim: false,
            reviewed_revision: None,
            repositories: Vec::new(),
            commit: Some("b".repeat(40)),
            summary: "Added the thing.".to_owned(),
            verified: "Its tests pass.".to_owned(),
            open_risks: String::new(),
            accepted: false,
            reported_unix_ms: 1,
        };
        store.write_child_report(CHILD, &report).unwrap();
        assert_eq!(
            store.read_child_report(CHILD).unwrap(),
            Some(report.clone())
        );
        for refused in [
            ChildReport {
                repositories: Vec::new(),
                commit: Some("HEAD".to_owned()),
                ..report.clone()
            },
            ChildReport {
                summary: " ".to_owned(),
                ..report.clone()
            },
            ChildReport {
                summary: "x".repeat(MAX_CHILD_REPORT_SUMMARY_BYTES + 1),
                ..report.clone()
            },
        ] {
            assert!(
                store.write_child_report(CHILD, &refused).is_err(),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn a_final_report_at_the_same_commit_must_be_integrated_again() {
        let (_temporary, store) = test_chat_store();
        store
            .write_child_setting(
                CHILD,
                &ChildSetting::new(PARENT, ChildGateMode::NoGates, false),
            )
            .unwrap();
        let interim = ChildReport {
            evidence_manifest: None,
            mode: ChildReportMode::Implementation,
            interim: true,
            reviewed_revision: None,
            commit: Some("b".repeat(40)),
            repositories: Vec::new(),
            summary: "Checkpoint; more work follows.".to_owned(),
            verified: String::new(),
            open_risks: String::new(),
            accepted: false,
            reported_unix_ms: 1,
        };
        store.write_child_report(CHILD, &interim).unwrap();
        assert!(store.mark_child_report_integrated(CHILD, &interim).unwrap());
        let final_report = ChildReport {
            interim: false,
            reported_unix_ms: 2,
            ..interim.clone()
        };
        store.write_child_report(CHILD, &final_report).unwrap();
        assert!(!store.mark_child_report_integrated(CHILD, &interim).unwrap());
        assert!(store
            .read_child_setting(CHILD)
            .unwrap()
            .unwrap()
            .integrated
            .is_none());
        assert!(store
            .mark_child_report_integrated(CHILD, &final_report)
            .unwrap());
        assert_eq!(store.read_child_report(CHILD).unwrap(), Some(final_report));
    }

    #[test]
    fn a_new_app_report_cannot_inherit_an_earlier_integration() {
        let (_temporary, store) = test_chat_store();
        store
            .write_child_setting(
                CHILD,
                &ChildSetting::new(PARENT, ChildGateMode::NoGates, true),
            )
            .unwrap();
        let earlier = ChildReport {
            evidence_manifest: None,
            mode: crate::ChildReportMode::Implementation,
            interim: false,
            reviewed_revision: None,
            repositories: vec![ChildRepositoryCommit {
                repository: "our-apps".to_owned(),
                commit: "a".repeat(40),
            }],
            commit: Some("b".repeat(40)),
            summary: "Updated apps.".to_owned(),
            verified: String::new(),
            open_risks: String::new(),
            accepted: false,
            reported_unix_ms: 1,
        };
        store.write_child_report(CHILD, &earlier).unwrap();
        assert!(store.mark_child_report_integrated(CHILD, &earlier).unwrap());
        let mut later = earlier.clone();
        later.repositories[0].commit = "c".repeat(40);
        later.reported_unix_ms = 2;
        store.write_child_report(CHILD, &later).unwrap();
        assert!(!store.mark_child_report_integrated(CHILD, &earlier).unwrap());
        assert!(store
            .read_child_setting(CHILD)
            .unwrap()
            .unwrap()
            .integrated
            .is_none());
        assert!(store.mark_child_report_integrated(CHILD, &later).unwrap());
        assert_eq!(
            store.read_child_setting(CHILD).unwrap().unwrap().integrated,
            later.commit
        );
    }

    #[test]
    fn a_visible_child_start_is_resumed_with_its_original_identity_after_a_failed_fence() {
        use crate::tests_prelude::*;
        let (_temporary, store) = test_chat_store();
        drop(
            store
                .create_recorder(&test_created_record(CHILD, 1))
                .unwrap(),
        );
        let mut setting = ChildSetting::new(PARENT, ChildGateMode::NoGates, false);
        setting.start_automatically = true;
        store.write_child_setting(CHILD, &setting).unwrap();
        let prepared = vec!["first opening".into(), "second opening".into()];
        store.write_chat_prepared(CHILD, &prepared).unwrap();
        assert!(store
            .claim_child_start_with_sync(
                CHILD,
                crate::ChatAgent::chosen(crate::AgentModel::CodexSol),
                &prepared,
                || anyhow::bail!("injected directory sync failure")
            )
            .is_err());
        let Some(ChildStartClaim::Obligation(visible)) = store.read_child_start(CHILD).unwrap()
        else {
            panic!("complete pending record must already be visible");
        };
        assert_eq!(visible.state, ChildStartState::Pending);
        let reopened = independently_reopened_chat_store(&store);
        assert_eq!(
            reopened
                .claim_child_start(CHILD, visible.agent, &prepared)
                .unwrap(),
            ChildStartClaim::Obligation(visible.clone())
        );
        assert_ne!(visible.submission_id(0), visible.submission_id(1));
        assert_eq!(
            uuid::Uuid::parse_str(&visible.submission_id(1))
                .unwrap()
                .get_version_num(),
            5
        );
        let settled = reopened
            .finish_child_start(CHILD, &visible.request_id, ChildStartState::Settled)
            .unwrap();
        assert_eq!(
            reopened
                .claim_child_start(CHILD, visible.agent, &prepared)
                .unwrap(),
            ChildStartClaim::Obligation(settled)
        );
        assert!(reopened
            .finish_child_start(CHILD, "different", ChildStartState::Settled)
            .is_err());
    }

    #[test]
    fn a_legacy_child_start_marker_is_never_assigned_a_new_uuid() {
        use crate::tests_prelude::*;
        let (_temporary, store) = test_chat_store();
        drop(
            store
                .create_recorder(&test_created_record(CHILD, 1))
                .unwrap(),
        );
        seeddesk_atomic_file::write(
            store
                .directory
                .join(format!("{CHILD}{CHILD_START_TAKEN_SUFFIX}")),
            b"",
        )
        .unwrap();
        assert_eq!(
            store
                .claim_child_start(CHILD, crate::ChatAgent::Mixed, &[])
                .unwrap(),
            ChildStartClaim::Legacy
        );
    }

    #[test]
    fn only_a_child_its_coordinator_holds_to_no_gates_refuses_gates() {
        let mut setting = ChildSetting::new(PARENT, ChildGateMode::NoGates, false);
        assert!(setting.refuses_gates());
        for mode in [ChildGateMode::Mandatory, ChildGateMode::ChildDecides] {
            setting.gate_mode = mode;
            assert!(!setting.refuses_gates(), "{mode:?}");
        }
        setting.gate_mode = ChildGateMode::NoGates;
        setting.taken_over = Some(7);
        assert!(!setting.refuses_gates(), "the person's chat gates like any");
    }

    #[test]
    fn every_gate_mode_has_a_key_its_tools_read_back() {
        for mode in ChildGateMode::ALL {
            assert_eq!(ChildGateMode::from_key(mode.key()), Some(mode));
            assert!(!mode.sentence().is_empty());
        }
        assert_eq!(ChildGateMode::from_key("gates"), None);
        assert_eq!(ChildGateMode::default(), ChildGateMode::NoGates);
    }
}

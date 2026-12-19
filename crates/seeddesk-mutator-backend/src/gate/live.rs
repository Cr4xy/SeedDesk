//! Running-generation identity, performance identity, and restart probes.

use super::{
    probe_canonical_reload, CanonicalReloadInputs, CanonicalReloadProbe, CanonicalReloadState,
};
use crate::checkout_git_status;
use crate::checkout_git_stdout;
use crate::events::mpsc::Sender;
use crate::gate::protocol::{
    MutatorGenerationControlResponse, GENERATION_CONTROL_IO_TIMEOUT, GENERATION_CONTROL_PATH,
    GENERATION_CONTROL_VERSION, MAX_GENERATION_CONTROL_MESSAGE_BYTES,
};
use crate::mutator_panic_detail;
use crate::now_unix_ms;
use anyhow::{bail, Context, Result};
use seeddesk_workflow::preview_closure::standing_closure_changes_between;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{FileTypeExt, OpenOptionsExt},
    path::{Path, PathBuf},
    thread,
    time::Instant,
};

/// The newest performance snapshot names the loaded generation, so the file a
/// window reads for it is one measurement document. Anything this much larger
/// is not that document and is refused rather than parsed.
pub const MAX_PERFORMANCE_SNAPSHOT_BYTES: u64 = 4 * 1024 * 1024;
/// Max snapshot age (several missed ~1-minute broker writes) to tolerate delays while preventing
/// leftover records from ended sessions from claiming a generation is running.
pub const MAX_PERFORMANCE_SNAPSHOT_AGE_SECONDS: u64 = 300;
pub const PERFORMANCE_SNAPSHOT_NAME: &str = "current.json";

/// Queries the running broker's build identity directly on the generation-control socket, bypassing
/// the root-owned trusted controller (only replaced by `sudo make run`, so after a stable-boundary
/// landing it is as old as the running broker).
pub fn probe_broker_identity() -> Result<String> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(path) = crate::hosted_hooks::hosted_broker_control_socket() {
        let mut stream =
            seeddesk_core::unix_socket::connect_with_timeout(&path, GENERATION_CONTROL_IO_TIMEOUT)?;
        return query_broker_identity(&mut stream);
    }
    let layout = seeddesk_core::locations::RuntimeLocations::from_session()?;
    let socket_path = layout.resolve(GENERATION_CONTROL_PATH);
    let socket = socket_path.as_path();
    let metadata = fs::symlink_metadata(socket).with_context(|| {
        format!(
            "SeedDesk generation control socket {} is unavailable",
            socket.display()
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_socket() {
        bail!(
            "SeedDesk generation control endpoint {} is not a real Unix socket",
            socket.display()
        );
    }
    let mut stream = seeddesk_core::unix_socket::connect_broker(
        &layout,
        "generation-control.sock",
        Some(GENERATION_CONTROL_IO_TIMEOUT),
    )
    .with_context(|| {
        format!(
            "connect to SeedDesk generation control socket {}",
            socket.display()
        )
    })?;
    query_broker_identity(&mut stream)
}

fn query_broker_identity(stream: &mut std::os::unix::net::UnixStream) -> Result<String> {
    stream.set_read_timeout(Some(crate::host_pressure::dilated(
        GENERATION_CONTROL_IO_TIMEOUT,
    )))?;
    stream.set_write_timeout(Some(crate::host_pressure::dilated(
        GENERATION_CONTROL_IO_TIMEOUT,
    )))?;
    let request = json!({
        "version": GENERATION_CONTROL_VERSION,
        "command": "broker_identity",
    });
    stream
        .write_all(&serde_json::to_vec(&request).context("encode generation control request")?)
        .context("write generation control request")?;
    stream
        .shutdown(std::net::Shutdown::Write)
        .context("finish generation control request")?;
    let mut response_bytes = Vec::new();
    stream
        .take((MAX_GENERATION_CONTROL_MESSAGE_BYTES + 1) as u64)
        .read_to_end(&mut response_bytes)
        .context("read generation control response")?;
    if response_bytes.len() > MAX_GENERATION_CONTROL_MESSAGE_BYTES {
        bail!("generation control response exceeds the protocol limit");
    }
    parse_broker_identity_response(&response_bytes)
}

/// A definite answer from a broker whose wire version requires a new session.
#[derive(Debug)]
pub(super) struct BrokerProtocolMismatch {
    version: u64,
}
impl std::fmt::Display for BrokerProtocolMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the running SeedDesk uses generation control version {} instead of {}",
            self.version, GENERATION_CONTROL_VERSION
        )
    }
}
impl std::error::Error for BrokerProtocolMismatch {}

pub fn parse_broker_identity_response(response: &[u8]) -> Result<String> {
    let response: MutatorGenerationControlResponse =
        serde_json::from_slice(response).context("decode generation control response")?;
    match response {
        MutatorGenerationControlResponse::Identity { version, .. }
        | MutatorGenerationControlResponse::Rejected { version, .. }
            if version != GENERATION_CONTROL_VERSION =>
        {
            Err(BrokerProtocolMismatch { version }.into())
        }
        MutatorGenerationControlResponse::Identity { version, build_id }
            if version == GENERATION_CONTROL_VERSION =>
        {
            if build_id.is_empty() {
                bail!("broker reported an empty build identity");
            }
            Ok(build_id)
        }
        MutatorGenerationControlResponse::Rejected { version, reason }
            if version == GENERATION_CONTROL_VERSION =>
        {
            bail!("broker rejected identity query: {reason}")
        }
        _ => bail!("broker returned an unexpected generation control response"),
    }
}

/// Extract the commit a build identity was built from. `-dirty` and `-fault`
/// suffixed identities keep their leading commit, which remains the best
/// available lower bound for what that broker contains.
pub fn build_id_commit(build_id: &str) -> Option<&str> {
    git_object_id(build_id.split('-').next().unwrap_or(build_id))
}

/// One Git object name, in either hash size, or `None` for anything else Git
/// may write where an object name is expected — `(initial)` for a branch with
/// no commit on it, most of all.
pub fn git_object_id(text: &str) -> Option<&str> {
    (matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
    .then_some(text)
}

/// Lists stable-boundary paths differing between `broker_oid` and `canonical_oid` (same comparison
/// as preview eligibility): any difference means only a whole-session restart can apply it.
pub fn stable_paths_between(
    repository: &Path,
    broker_oid: &str,
    canonical_oid: &str,
) -> Result<Vec<String>> {
    standing_closure_changes_between(repository, broker_oid, canonical_oid)
        .context("compare the running broker's source with the canonical checkout")
}

/// The identity a performance snapshot opens with. The record carries far more
/// than this; a reader takes what it came for and ignores the rest, so the
/// measurement document stays free to grow without breaking this one question.
#[derive(Debug, Deserialize)]
pub struct PerformanceRecordIdentity {
    pub broker_build_id: String,
    pub generation_build_id: String,
    #[serde(default)]
    pub generation_candidate_id: Option<String>,
    pub captured_unix_seconds: u64,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub session_uptime_seconds: Option<f64>,
}

/// Reads the broker's newest performance snapshot identity; returns `Ok(None)` when missing (normal
/// during a session's first minute) but errors if an existing file cannot be read.
pub fn read_performance_record_identity(
    directory: &Path,
) -> Result<Option<PerformanceRecordIdentity>> {
    let path = directory.join(PERFORMANCE_SNAPSHOT_NAME);
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("open the performance record {}", path.display()));
        }
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect the performance record {}", path.display()))?;
    if !metadata.is_file() || metadata.len() > MAX_PERFORMANCE_SNAPSHOT_BYTES {
        bail!(
            "{} is not one performance snapshot of at most {MAX_PERFORMANCE_SNAPSHOT_BYTES} bytes",
            path.display()
        );
    }
    let mut bytes = Vec::new();
    file.take(MAX_PERFORMANCE_SNAPSHOT_BYTES)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read the performance record {}", path.display()))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .with_context(|| format!("decode the identity of {}", path.display()))
}

/// Reads the running generation commit from the unprivileged performance snapshot (updated ~1/min;
/// readable across `Super+W` reloads without an activation token, unlike chat previews). Fails
/// closed to `None` unless the live broker's build ID matches the record and the snapshot is fresh.
pub fn running_generation_commit(
    performance_directory: &Path,
    now_unix_seconds: u64,
) -> Result<Option<String>> {
    let Some(identity) = read_performance_record_identity(performance_directory)? else {
        return Ok(None);
    };
    if now_unix_seconds.saturating_sub(identity.captured_unix_seconds)
        > MAX_PERFORMANCE_SNAPSHOT_AGE_SECONDS
    {
        return Ok(None);
    }
    let running_broker = probe_broker_identity()?;
    if running_broker != identity.broker_build_id {
        return Ok(None);
    }
    Ok(build_id_commit(&identity.generation_build_id).map(str::to_owned))
}

/// Pre-auth restart readiness of the canonical checkout: the restart worker only copies retained
/// builds and never builds, so the UI checks cleanliness and kept builds up front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartReadiness {
    /// The canonical checkout has uncommitted changes. No build belongs to
    /// that state, and the worker refuses it, so the control does too.
    Uncommitted,
    /// A build is kept for the exact commit, whether a gate accepted it or it
    /// was only built: the worker installs either the same way.
    Kept,
    /// Nothing is kept for the exact commit, so a restart builds its complete
    /// runtime first, as the desktop user, before asking for authorization.
    Missing,
}

impl RestartReadiness {
    pub const fn is_actionable(self) -> bool {
        !matches!(self, Self::Uncommitted)
    }

    pub const fn needs_build(self) -> bool {
        matches!(self, Self::Missing)
    }
}

/// The cached answer to "does canonical stable code differ from the running
/// broker", re-evaluated on its own slow cadence.
pub struct RestartProbe {
    pub reload: CanonicalReloadState,
    pub root_work: Option<seeddesk_core::root_work::Status>,
    pub next_check: Instant,
    pub required: bool,
    /// Only the stable-code comparison is retained across unchanged identities.
    /// Host setup and temporary check failures are current facts, never this cache.
    pub broker_required: bool,
    /// What a press would have to do, or `None` while nothing has answered
    /// that yet. An unknown answer leaves the control saying exactly what it
    /// said before this was measured, and the worker its last line of defence.
    pub readiness: Option<RestartReadiness>,
    /// The (broker build id, canonical HEAD) pair the current answer was
    /// computed from, so unchanged identities skip the Git comparison.
    pub computed_for: Option<(String, String)>,
    /// The last probe failure already written to diagnostics, so a persistent
    /// outage produces one line instead of one every interval.
    pub last_error: Option<String>,
    pub pending: bool,
}

impl RestartProbe {
    pub fn new() -> Self {
        Self {
            reload: CanonicalReloadState::default(),
            root_work: None,
            next_check: seeddesk_core::clock::behaviour(),
            required: false,
            broker_required: false,
            readiness: None,
            computed_for: None,
            last_error: None,
            pending: false,
        }
    }
}

impl Default for RestartProbe {
    fn default() -> Self {
        Self::new()
    }
}

pub struct RestartProbeAnswer {
    pub reload: Option<Result<CanonicalReloadProbe>>,
    pub root_work: seeddesk_core::root_work::Status,
    pub broker_required: bool,
    pub readiness: Option<RestartReadiness>,
    pub computed_for: Option<(String, String)>,
}

pub struct RestartProbeResult {
    pub response: Result<RestartProbeAnswer>,
}

pub struct RestartRequirementCalculation {
    /// `None` means the two identities equal the cached pair and the retained
    /// answer is still authoritative.
    required: Option<bool>,
    /// What a press would do now. Unlike the comparison above this is read
    /// every pass: the store and the checkout change without either identity
    /// moving, and a build kept a moment ago changes what the control says.
    readiness: Option<RestartReadiness>,
    computed_for: Option<(String, String)>,
}

/// Computes restart readiness for the canonical checkout; returns `None` when the store is
/// unreadable (distinct from `Missing`, to avoid promising a build that may not be possible).
pub fn canonical_restart_readiness(
    project_root: &Path,
    common_git_directory: &Path,
    head: &str,
) -> Option<RestartReadiness> {
    let clean = checkout_git_stdout(
        project_root,
        &["status", "--porcelain=v1", "--untracked-files=all"],
        "read the canonical checkout's state for the restart probe",
    )
    .ok()?
    .trim()
    .is_empty();
    if !clean {
        return Some(RestartReadiness::Uncommitted);
    }
    // Uses `seeddesk_core`'s frozen handoff rule so it matches the restart worker: this window may
    // be older than the target build, so an unreadable receipt must not hide an installable build.
    match seeddesk_core::canonical_build::kept_build_is_present(common_git_directory, head) {
        Ok(true) => Some(RestartReadiness::Kept),
        Ok(false) => Some(RestartReadiness::Missing),
        Err(_) => None,
    }
}

pub fn calculate_restart_requirement(
    project_root: &Path,
    common_git_directory: &Path,
    already_computed: Option<&(String, String)>,
) -> Result<RestartRequirementCalculation> {
    restart_requirement_for_broker(
        project_root,
        common_git_directory,
        already_computed,
        probe_broker_identity(),
    )
}

fn restart_requirement_for_broker(
    project_root: &Path,
    common_git_directory: &Path,
    already_computed: Option<&(String, String)>,
    broker: Result<String>,
) -> Result<RestartRequirementCalculation> {
    let incompatible = broker
        .as_ref()
        .err()
        .is_some_and(|error| error.downcast_ref::<BrokerProtocolMismatch>().is_some());
    let broker = if incompatible { None } else { Some(broker?) };
    let head = checkout_git_stdout(
        project_root,
        &["rev-parse", "HEAD"],
        "read the canonical HEAD for the restart probe",
    )?
    .trim()
    .to_owned();
    let readiness = git_object_id(&head)
        .and_then(|head| canonical_restart_readiness(project_root, common_git_directory, head));
    let Some(build_id) = broker else {
        // This is a definite older/newer broker answer, not a failed query.
        // Keep the title-bar restart available even without a readable build ID.
        return Ok(RestartRequirementCalculation {
            required: Some(true),
            readiness,
            computed_for: None,
        });
    };
    let identity_pair = (build_id.clone(), head.clone());
    if already_computed == Some(&identity_pair) {
        // The caller retains the required answer paired with these
        // identities; no Git topology walk can change it.
        return Ok(RestartRequirementCalculation {
            required: None,
            readiness,
            computed_for: Some(identity_pair),
        });
    }
    let broker_oid = build_id_commit(&build_id)
        .with_context(|| format!("unparseable broker build identity {build_id}"))?;
    let required = !stable_paths_between(project_root, broker_oid, &head)?.is_empty();
    Ok(RestartRequirementCalculation {
        required: Some(required),
        readiness,
        computed_for: Some(identity_pair),
    })
}

#[cfg(test)]
mod restart_version_tests {
    use super::*;

    #[test]
    fn a_version_five_broker_keeps_the_title_bar_restart_required() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, repository) = crate::tests_prelude::test_repository();
        let common = PathBuf::from(
            checkout_git_stdout(
                &repository,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                "read fixture Git directory",
            )
            .unwrap()
            .trim(),
        );
        for status in ["rejected", "identity"] {
            let (mut client, mut server) = std::os::unix::net::UnixStream::pair().unwrap();
            let fixture = thread::spawn(move || {
                let mut bytes = Vec::new();
                server.read_to_end(&mut bytes).unwrap();
                let request: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(request["version"], GENERATION_CONTROL_VERSION);
                assert_eq!(request["command"], "broker_identity");
                let answer = if status == "rejected" {
                    json!({"status": "rejected", "version": 5, "reason": "unsupported generation-control version"})
                } else {
                    json!({"status": "identity", "version": 5, "build_id": "1".repeat(40)})
                };
                server
                    .write_all(&serde_json::to_vec(&answer).unwrap())
                    .unwrap();
                server.shutdown(std::net::Shutdown::Write).unwrap();
            });
            let answer = query_broker_identity(&mut client);
            fixture.join().unwrap();
            assert!(answer
                .as_ref()
                .unwrap_err()
                .downcast_ref::<BrokerProtocolMismatch>()
                .is_some());
            let calculation =
                restart_requirement_for_broker(&repository, &common, None, answer).unwrap();
            assert_eq!(calculation.required, Some(true));
            assert_eq!(calculation.computed_for, None);
        }
        let unreadable = restart_requirement_for_broker(
            &repository,
            &common,
            None,
            Err(std::io::Error::other("temporary connection failure").into()),
        );
        assert!(
            unreadable.is_err(),
            "an I/O failure does not certify a restart requirement"
        );
    }
}

/// The cached answer to "which landed work is the desktop actually running",
/// re-evaluated on its own slow cadence beside the restart probe.
pub struct ActiveGenerationProbe {
    pub next_check: Instant,
    /// Merged commits contained in the running generation; half of the `Active` check (alongside
    /// `unmoved` proving the chat hasn't changed since).
    pub contained: BTreeSet<String>,
    /// Chats whose HEAD is in the running generation and whose worktree has no local modifications;
    /// fails closed so chats that moved on or could not be compared are excluded from Active.
    pub unmoved: BTreeSet<String>,
    /// What the last pass may hand this one, so unchanged inputs skip the Git
    /// walks that already answered them.
    pub retained: ActiveGenerationRetained,
    /// The last probe failure already written to diagnostics, so a persistent
    /// outage produces one line instead of one every interval.
    pub last_error: Option<String>,
    pub pending: bool,
}

impl ActiveGenerationProbe {
    pub fn new() -> Self {
        Self {
            next_check: seeddesk_core::clock::behaviour(),
            contained: BTreeSet::new(),
            unmoved: BTreeSet::new(),
            retained: ActiveGenerationRetained::default(),
            last_error: None,
            pending: false,
        }
    }
}

impl Default for ActiveGenerationProbe {
    fn default() -> Self {
        Self::new()
    }
}

/// Retained commit-ancestry answers for the next pass (`yes` verdicts carry forward when the new
/// generation descends from the previous one). Worktree dirtiness is deliberately uncached and
/// re-measured each pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveGenerationRetained {
    /// The generation commit these answers are for, and whether it contains
    /// each commit the last pass asked about.
    pub ancestry: Option<(String, BTreeMap<String, bool>)>,
}

/// What could put Active on a chat's row, which is what makes its work worth
/// reading at all.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ActiveClaim {
    /// The commit a landing of this chat's was merged as. The row can say
    /// Active only while the running generation contains it, so until then
    /// nothing the chat holds can change what the row says.
    Landing(String),
    /// A preview of this chat's whose host is too old to name the commit it
    /// loaded, which is measured against the running generation instead.
    UnnamedPreview,
}

/// One chat as the probe must read it: which chat, the worktree its agent
/// works in, and the branch that still holds its commits after that worktree
/// has been reclaimed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ChatWorkLocation {
    pub identity: String,
    pub branch: String,
    /// `None` once the linked checkout is gone. Such a chat has no working
    /// files at all, so its branch is the whole of what it can hold.
    pub worktree: Option<PathBuf>,
    /// Existing host evidence for the app portion of the same landing.
    pub app_landing_matches: bool,
    pub claim: ActiveClaim,
}

pub struct ActiveGenerationProbeResult {
    pub response: Result<ActiveGenerationCalculation>,
}

#[derive(Debug)]
pub struct ActiveGenerationCalculation {
    pub contained: BTreeSet<String>,
    /// Always measured afresh, because the worktree reads behind it are the
    /// one question no cache can stand in for.
    pub unmoved: BTreeSet<String>,
    pub retained: ActiveGenerationRetained,
}

/// Which of `merged` the running generation was built from and which of
/// `chats` hold nothing beyond it, or nothing at all while no live session
/// vouches for a generation identity.
pub fn calculate_active_generation(
    project_root: &Path,
    performance_directory: &Path,
    merged: BTreeSet<String>,
    chats: &[ChatWorkLocation],
    retained: &ActiveGenerationRetained,
    now_unix_seconds: u64,
) -> Result<ActiveGenerationCalculation> {
    let Some(generation_oid) = running_generation_commit(performance_directory, now_unix_seconds)?
    else {
        // Nothing is loaded that this window may speak for. No chat is
        // running, no chat can hold nothing beyond what is running, and no
        // answer is worth retaining.
        return Ok(ActiveGenerationCalculation {
            contained: BTreeSet::new(),
            unmoved: BTreeSet::new(),
            retained: ActiveGenerationRetained::default(),
        });
    };
    Ok(active_generation_answers(
        project_root,
        &generation_oid,
        &merged,
        chats,
        retained,
    ))
}

/// Computes `Active` containment and unmoved status for a known `generation_oid`. Reads only chats
/// eligible to show Active, and per-item comparison failures fail closed without affecting other
/// chats.
pub fn active_generation_answers(
    project_root: &Path,
    generation_oid: &str,
    merged: &BTreeSet<String>,
    chats: &[ChatWorkLocation],
    retained: &ActiveGenerationRetained,
) -> ActiveGenerationCalculation {
    let mut answers =
        generation_ancestry_carried_over(project_root, generation_oid, retained.ancestry.as_ref());
    answer_generation_ancestry(
        project_root,
        generation_oid,
        &mut answers,
        merged.iter().map(String::as_str),
    );
    let contained = merged
        .iter()
        .filter(|oid| answers.get(*oid) == Some(&true))
        .cloned()
        .collect::<BTreeSet<_>>();
    let could_say_active = chats
        .iter()
        .filter(|chat| match &chat.claim {
            ActiveClaim::Landing(oid) => contained.contains(oid),
            ActiveClaim::UnnamedPreview => true,
        })
        .cloned()
        .collect::<Vec<_>>();
    let comparison = chats_without_work_beyond_generation(
        project_root,
        generation_oid,
        &could_say_active,
        Some(&answers),
    );
    // Keep the answers this pass needed and no others, so what is retained
    // never outgrows the chats there are.
    let mut kept = merged
        .iter()
        .filter_map(|oid| answers.get(oid).map(|contained| (oid.clone(), *contained)))
        .collect::<BTreeMap<_, _>>();
    kept.extend(comparison.ancestry);
    ActiveGenerationCalculation {
        contained,
        unmoved: comparison.unmoved,
        retained: ActiveGenerationRetained {
            ancestry: Some((generation_oid.to_owned(), kept)),
        },
    }
}

pub struct ChatWorkComparison {
    /// The chats holding nothing the generation does not. A chat whose
    /// comparison could not be made is absent rather than present: an
    /// unanswerable check must never put Active on a row.
    pub unmoved: BTreeSet<String>,
    pub ancestry: BTreeMap<String, bool>,
}

/// Returns chats in `chats` with no commits or uncommitted edits beyond `generation_oid`. Reuses
/// immutable `already_answered` ancestry verdicts while re-reading worktree state every pass.
pub fn chats_without_work_beyond_generation(
    project_root: &Path,
    generation_oid: &str,
    chats: &[ChatWorkLocation],
    already_answered: Option<&BTreeMap<String, bool>>,
) -> ChatWorkComparison {
    // Only a chat whose app work the host has vouched for as part of the
    // same landing may say Active, so no other chat's work is read.
    let chats = chats
        .iter()
        .filter(|chat| chat.app_landing_matches)
        .cloned()
        .collect::<Vec<_>>();
    let heads = chat_work_heads(project_root, &chats);
    let mut answers = already_answered.cloned().unwrap_or_default();
    answer_generation_ancestry(
        project_root,
        generation_oid,
        &mut answers,
        heads.iter().map(|(_, head)| head.as_str()),
    );
    let mut unmoved = BTreeSet::new();
    let mut ancestry = BTreeMap::new();
    for (identity, head) in heads {
        // Unanswerable: retain nothing, and leave the row to say what it says
        // when the desktop is running something else.
        let Some(&contained) = answers.get(&head) else {
            continue;
        };
        ancestry.insert(head, contained);
        if contained {
            unmoved.insert(identity.to_owned());
        }
    }
    ChatWorkComparison { unmoved, ancestry }
}

/// Returns `(identity, head)` for clean chats; intentionally omits both dirty chats and unreadable
/// states (mid-rebase, locked index, deleted branch) so neither can claim Active.
fn chat_work_heads<'a>(
    project_root: &Path,
    chats: &'a [ChatWorkLocation],
) -> Vec<(&'a str, String)> {
    // Batch-lists branches once for all reclaimed workspaces (which have no working files to
    // modify), avoiding a separate Git process per reclaimed chat.
    let branches = chats
        .iter()
        .any(|chat| chat.worktree.is_none())
        .then(|| branch_heads(project_root).ok())
        .flatten();
    // The SeedDesk checkout's own `.git` folder is its common Git directory;
    // Git is asked only for a checkout that has none.
    let dot_git = project_root.join(".git");
    let common = if dot_git.is_dir() {
        std::fs::canonicalize(&dot_git).ok()
    } else {
        crate::resolve_canonical_repository(project_root)
            .ok()
            .map(|(_, common)| common)
    };
    chats
        .iter()
        .filter_map(|chat| {
            let head = match &chat.worktree {
                Some(worktree) => {
                    let (head, modified) =
                        worktree_head_and_modification(common.as_deref()?, worktree).ok()?;
                    (!modified).then_some(head)?
                }
                None => branches.as_ref()?.get(&chat.branch)?.clone(),
            };
            Some((chat.identity.as_str(), head))
        })
        .collect()
}

/// The commit every local branch names, by branch name. A branch naming
/// anything but a commit is left out, as if it were gone.
fn branch_heads(project_root: &Path) -> Result<BTreeMap<String, String>> {
    let listing = checkout_git_stdout(
        project_root,
        &[
            "for-each-ref",
            "--format=%(objecttype) %(objectname) %(refname)",
            "refs/heads/",
        ],
        "read every branch's commit",
    )?;
    Ok(listing
        .lines()
        .filter_map(|line| {
            let (kind, line) = line.split_once(' ')?;
            let (oid, name) = line.split_once(' ')?;
            (kind == "commit").then_some(())?;
            Some((
                name.strip_prefix("refs/heads/")?.to_owned(),
                git_object_id(oid)?.to_owned(),
            ))
        })
        .collect())
}

/// Threshold before switching from per-commit Git processes to a single `rev-list` walk (one
/// process taking tens of milliseconds) of the generation's history.
const MAX_SEPARATE_ANCESTRY_QUESTIONS: usize = 8;

/// Carries over only `true` ancestry verdicts when `generation_oid` descends from `previous`;
/// `false` verdicts may become true, and non-descendant generations (e.g. older-branch previews)
/// may lack prior commits.
fn generation_ancestry_carried_over(
    project_root: &Path,
    generation_oid: &str,
    retained: Option<&(String, BTreeMap<String, bool>)>,
) -> BTreeMap<String, bool> {
    let Some((previous, answers)) = retained else {
        return BTreeMap::new();
    };
    if previous == generation_oid {
        return answers.clone();
    }
    if !answers.values().any(|contained| *contained) {
        return BTreeMap::new();
    }
    match checkout_git_status(
        project_root,
        &["merge-base", "--is-ancestor", previous, generation_oid],
        "ask whether the running generation was built on the previous one",
    ) {
        Ok(true) => answers
            .iter()
            .filter(|(_, contained)| **contained)
            .map(|(commit, _)| (commit.clone(), true))
            .collect(),
        Ok(false) | Err(_) => BTreeMap::new(),
    }
}

/// Populates `answers` for unresolved `commits` in `generation_oid`; unanswerable commits are
/// omitted (never counted as contained) and retried next pass.
fn answer_generation_ancestry<'a>(
    project_root: &Path,
    generation_oid: &str,
    answers: &mut BTreeMap<String, bool>,
    commits: impl IntoIterator<Item = &'a str>,
) {
    let unknown = commits
        .into_iter()
        .filter(|commit| !answers.contains_key(*commit))
        .collect::<BTreeSet<_>>();
    if unknown.len() <= MAX_SEPARATE_ANCESTRY_QUESTIONS {
        for commit in unknown {
            if let Ok(contained) = checkout_git_status(
                project_root,
                &["merge-base", "--is-ancestor", commit, generation_oid],
                "ask whether the running generation contains a commit",
            ) {
                answers.insert(commit.to_owned(), contained);
            }
        }
        return;
    }
    // A commit the history does not list is one the generation does not
    // contain, whether it exists elsewhere or not at all.
    let Ok(history) = checkout_git_stdout(
        project_root,
        &["rev-list", generation_oid],
        "list every commit the running generation was built from",
    ) else {
        return;
    };
    let history = history.lines().collect::<std::collections::HashSet<_>>();
    for commit in unknown {
        answers.insert(commit.to_owned(), history.contains(commit));
    }
}

/// Uses --no-optional-locks to avoid contending with active chat agents for git index locks.
pub fn worktree_head_and_modification(common: &Path, worktree: &Path) -> Result<(String, bool)> {
    let git = crate::ChatGit::open_for_reading(common, worktree)?;
    let porcelain = git.stdout(
        git.tree()
            .status(&["--porcelain=v2", "--branch", "-z", "--untracked-files=all"]),
        "inspect a chat worktree for work beyond its own HEAD",
    )?;
    parse_worktree_status(&porcelain)
        .with_context(|| format!("read the HEAD {} stands on", worktree.display()))
}

/// Parses NUL-terminated `git status --porcelain=v2 --branch -z` output (headers are NUL-terminated
/// too; any non-header record counts as work beyond HEAD).
pub fn parse_worktree_status(porcelain: &str) -> Result<(String, bool)> {
    let mut head = None;
    let mut modified = false;
    for field in porcelain.split('\0').filter(|field| !field.is_empty()) {
        match field.strip_prefix("# branch.oid ") {
            Some(oid) => head = git_object_id(oid.trim()).map(str::to_owned),
            None => modified = modified || !field.starts_with('#'),
        }
    }
    let head = head.context("Git named no commit for this worktree")?;
    Ok((head, modified))
}

pub fn spawn_active_generation_probe(
    project_root: PathBuf,
    performance_directory: PathBuf,
    inputs: std::sync::Arc<(BTreeSet<String>, Vec<ChatWorkLocation>)>,
    retained: ActiveGenerationRetained,
    sender: Sender<ActiveGenerationProbeResult>,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-generation-probe".to_owned())
        .spawn(move || {
            let response = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                calculate_active_generation(
                    &project_root,
                    &performance_directory,
                    inputs.0.clone(),
                    &inputs.1,
                    &retained,
                    now_unix_ms() / 1000,
                )
            }))
            .unwrap_or_else(|payload| {
                Err(anyhow::anyhow!(
                    "active generation probe panicked: {}",
                    mutator_panic_detail(payload.as_ref())
                ))
            });
            let _ = sender.send(ActiveGenerationProbeResult { response });
        })
        .map(|_| ())
        .context("start active-generation probe")
}

pub fn spawn_restart_probe(
    project_root: PathBuf,
    common_git_directory: PathBuf,
    already_computed: Option<(String, String)>,
    retained_broker_required: bool,
    reload_inputs: CanonicalReloadInputs,
    sender: Sender<RestartProbeResult>,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-restart-probe".to_owned())
        .spawn(move || {
            let root_work = seeddesk_core::root_work::read(&project_root).unwrap_or_else(|error| seeddesk_core::root_work::Status {
                error: true,
                reason: format!("Could not verify SeedDesk's root-owned part: {error:#}. Run sudo make run-fast in the canonical checkout."),
                ..seeddesk_core::root_work::Status::default()
            });
            let response = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let calculation = calculate_restart_requirement(
                    &project_root, &common_git_directory, already_computed.as_ref(),
                )?;
                let broker_required = calculation.required.unwrap_or(retained_broker_required);
                let reload = if !broker_required && root_work.restart_blocked().is_none() {
                    calculation.computed_for.as_ref().map(|(broker, _)| {
                        probe_canonical_reload(&project_root, broker, reload_inputs)
                    })
                } else { None };
                Ok(RestartProbeAnswer {
                    reload, broker_required, root_work,
                    readiness: calculation.readiness,
                    computed_for: calculation.computed_for,
                })
            }))
            .unwrap_or_else(|payload| {
                Err(anyhow::anyhow!(
                    "restart requirement probe panicked: {}",
                    mutator_panic_detail(payload.as_ref())
                ))
            });
            let _ = sender.send(RestartProbeResult { response });
        })
        .map(|_| ())
        .context("start restart-requirement probe")
}

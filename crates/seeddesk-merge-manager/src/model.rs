use super::*;

pub(super) const STATE_SCHEMA: u32 = 11;
pub(super) const EARLIEST_READABLE_STATE_SCHEMA: u32 = 6;
pub(super) const RECONCILE_INTERVAL: Duration = Duration::from_secs(60);
pub(super) const MAX_MUTATOR_WORKSPACE_CLEANUP_WORKERS: usize = 4;
pub(super) const MAX_MUTATOR_METADATA_CLEANUPS_PER_RECONCILE: usize = 16;
pub(super) const SUBSCRIBER_HEARTBEAT: Duration = Duration::from_secs(30);
/// Memory cap for retained event history (FIFO eviction only, also governs `events.jsonl` replay in
/// reopened Merge Manager windows); at 3 idle events/min (~0.9 MB/day), 16 MiB retains ~18 days.
pub(super) const MAX_RETAINED_EVENT_BYTES: usize = 16 * 1024 * 1024;
/// How far `events.jsonl` may grow past the events still retained before it
/// is rewritten to hold only those. Recording an event appends one line; this
/// spreads the rewrite of the whole log over this many appended bytes.
pub(super) const EVENT_LOG_COMPACTION_SLACK_BYTES: u64 = 4 * 1024 * 1024;
/// Disk cap for `validation/` gate and repair logs (oldest-first eviction, per-child cap
/// `MAX_CHILD_LOG_BYTES`); running gate logs and logs named by waiting repairs are pinned
/// regardless of size.
pub(super) const MAX_RETAINED_OUTPUT_LOG_BYTES: u64 = 1024 * 1024 * 1024;
pub(super) const MAX_DIAGNOSTIC_BYTES: usize = 16 * 1024;
pub(super) const MAX_GIT_OUTPUT_BYTES: usize = MAX_MERGE_MANAGER_MESSAGE_BYTES;
pub(super) const MAX_MERGE_COMMIT_SUBJECT_CHARS: usize = 120;
pub(super) const MERGE_COMMIT_OID_ABBREVIATION_CHARS: usize = 12;
pub(super) const GIT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub(super) const INTEGRATION_REFERENCE: &str = "refs/seeddesk/merge-manager/integration";
pub(super) const PROPOSAL_REFERENCE_PREFIX: &str = "refs/seeddesk/merge-manager/proposals";
/// Where the state lives, which the asset repository builder reads its
/// landing record from (`seeddesk_workflow::repository_landings`).
pub(super) const DEFAULT_STATE_SUBDIRECTORY: &str =
    seeddesk_workflow::repository_landings::STATE_SUBDIRECTORY;
pub(super) const SOCKET_FILE_NAME: &str = "manager.sock";
/// Must live beside (never inside) the state directory so sandboxes hide the socket while exposing
/// state read-only.
pub(super) const CONTROL_DIRECTORY_SUFFIX: &str = "-control";
pub(super) const STATE_FILE_NAME: &str = seeddesk_workflow::repository_landings::STATE_FILE;
pub(super) const EVENT_FILE_NAME: &str = "events.jsonl";
pub(super) const ARCHIVE_FILE_NAME: &str = "record-archive.jsonl";
pub(super) const LOCK_FILE_NAME: &str = "manager.lock";
pub(super) const CANONICAL_OPERATION_LOCK_FILE_NAME: &str = "canonical-operation.lock";
pub(super) const SCRATCH_DIRECTORY_NAME: &str = "integration-worktree";
pub(super) const VALIDATION_DIRECTORY_NAME: &str = "validation";
pub(super) const MAX_MUTATOR_CHAT_HEADER_BYTES: u64 = 8 * 1024 * 1024;
/// Retire finished proposal history opportunistically on submission. Active
/// proposals may exceed this target; it never limits admission.
pub(super) const PROPOSAL_HISTORY_TARGET: usize = 24;
pub(super) const MAX_REPAIR_RECORDS: usize = 24;
/// The directory below the manager's logs where a manager that ran its own
/// repair agents kept their provider conversations. Repairs are carried in
/// Mutator chats now, so whatever such a manager left there is removed.
pub(super) const RETIRED_REPAIR_SESSION_DIRECTORY: &str = "repair-sessions";
pub(super) const REPAIR_CAPACITY_RETRY_INTERVAL: Duration = Duration::from_secs(5 * 60);
pub(super) const CONTROLLER_TIMEOUT: Duration = Duration::from_secs(30);
/// Timeout covering filesystem sandbox setup and probes (adds no pacing on completion); set to 10
/// min because concurrent gates have stalled >4 min in kernel sandbox setup before running even a
/// trivial probe.
pub(super) const VALIDATION_PREREQUISITE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub(super) const MAX_CHILD_LOG_BYTES: usize = 16 * 1024 * 1024;
/// The largest patch a repair decision shows a person.
pub(super) const MAX_REPAIR_PATCH_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const MAX_GIT_POINTER_BYTES: u64 = 4096;
pub(super) const CHILD_LOG_TRUNCATION_MARKER: &[u8] =
    b"\n... child output truncated by merge manager ...\n";
/// Byte cap before flushing an incomplete activity line without `\n`, keeping CR-only progress
/// displays observable and preventing unbounded memory growth on huge lines.
pub(super) const MAX_ACTIVITY_LINE_BYTES: usize = 8 * 1024;
pub(super) const GIT_PATH: &str = "/usr/bin/git";
pub(super) const BWRAP_PATH: &str = "/usr/bin/bwrap";
pub(super) const TRUSTED_CONTROLLER_PATH: &str = seeddesk_core::locations::TRUSTED_CONTROLLER_PATH;
pub(super) const DEFAULT_VALIDATION_PROGRAM: &str = "/usr/bin/make";
pub(super) const VALIDATION_VM_CACHE_ENV: &str = "SEEDDESK_VALIDATION_VM_CACHE";
pub(super) const VALIDATION_VM_LOCK_ENV: &str = "SEEDDESK_VALIDATION_VM_LOCK";
pub(super) const VALIDATION_REQUIRE_FREE_VM_SLOT_ENV: &str =
    "SEEDDESK_VALIDATION_REQUIRE_FREE_VM_SLOT";
#[cfg(test)]
pub(super) const MUTATOR_VM_LAB_DIRECTORY: &str = "mutator-vm-labs";
#[cfg(test)]
pub(super) const MUTATOR_VM_BASELINE_DIRECTORY: &str = "mutator-vm-baselines";
pub(super) const CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const MAX_CLIENTS: usize = 32;
/// Must match the broker's generation-worker copy exactly.
pub(super) const GENERATION_CONTROL_VERSION: u32 = 7;
pub(super) const OWNER_RECORD_SCHEMA: u32 = 1;
pub(super) const OWNER_STATUS_SCHEMA: u32 = 1;
pub(super) const OWNER_RECORD_MAX_BYTES: u64 = 16 * 1024;
pub(super) const OWNER_RECOVERY_PING_TIMEOUT: Duration = Duration::from_millis(750);
pub(super) const OWNER_RECOVERY_LOCK_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug)]
pub(super) struct ManagerPaths {
    pub(super) repository_root: PathBuf,
    pub(super) git_common_directory: PathBuf,
    /// Repository's shared SeedDesk state directory co-owned with the Mutator, storing the single
    /// shared proof store, check history, and per-source gate work history read/written by both
    /// chat windows and this daemon.
    pub(super) shared_state_directory: PathBuf,
    pub(super) state_directory: PathBuf,
    pub(super) control_directory: PathBuf,
    pub(super) socket_path: PathBuf,
    pub(super) state_path: PathBuf,
    pub(super) event_path: PathBuf,
    pub(super) lock_path: PathBuf,
    pub(super) canonical_operation_lock_path: PathBuf,
    pub(super) scratch_worktree: PathBuf,
    pub(super) validation_directory: PathBuf,
    pub(super) archive_path: PathBuf,
    /// The controller's launch-operation lock, which staging a landed runtime
    /// waits for while another launch operation holds it.
    pub(super) launch_operation_lock_path: PathBuf,
    pub(super) asset_repositories: Option<seeddesk_asset_repositories::Locations>,
    pub(super) private_terms: Option<seeddesk_workflow::private_terms::Configuration>,
    /// The home directory whose external dependency approval CSV lists switch
    /// on and record young-release and unestablished-crate confirmations.
    /// `None` disables the switch (used in unrelated unit tests).
    pub(super) dependency_approvals_home: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub(super) struct ValidationCommand {
    pub(super) prerequisite_program: PathBuf,
    pub(super) prerequisite_arguments: Vec<OsString>,
    pub(super) program: PathBuf,
    pub(super) arguments: Vec<OsString>,
    /// Run the programs as they are, outside the validation sandbox: only
    /// the stand-in a headless test names for both, which tests nothing and
    /// has no sandbox to be kept in (`harness_validation_command`).
    pub(super) unsandboxed: bool,
}

/// Nothing: no manager owes a landing's publication any more, so
/// [`PersistentState::publication_debt`] can only ever be empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum NoPublicationDebt {}

/// Durable write-ahead intent for the one canonical fast-forward currently
/// being attempted. Recovery classifies canonical HEAD against both endpoints
/// before it changes this record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingLanding {
    pub(super) from_oid: String,
    pub(super) to_oid: String,
    /// Legacy publication evidence retained in the existing state shape.
    pub(super) expected_candidate_id: String,
    pub(super) observed_build_oid: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PersistentState {
    pub(super) schema: u32,
    pub(super) repository_root: PathBuf,
    pub(super) phase: ManagerPhase,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) pause_requested: Option<String>,
    pub(super) canonical: CanonicalState,
    pub(super) integration: IntegrationState,
    /// Always null; kept so older managers can still deserialize state after downgrade.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) publication_debt: Option<NoPublicationDebt>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) pending_landing: Option<PendingLanding>,
    pub(super) proposals: Vec<ProposalRecord>,
    pub(super) repairs: Vec<RepairRecord>,
    /// The one repair operation for which a person explicitly authorized
    /// stable-boundary results. It survives intervening conflicts and daemon
    /// recovery, and is cleared when that operation completes.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) stable_repair_authorization: Option<String>,
    /// The exact repair results a person accepted on the repair's decision
    /// card, newest last and at most [`MAX_PERSON_ACCEPTED_REPAIRS`]. Landing
    /// counts as covered by that press only the root paths that repair
    /// result's own range listed; see `root_code_no_press_covered`. A state
    /// written before this existed holds none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) person_accepted_repairs: Vec<PersonAcceptedRepair>,
    /// Open decline of a landing held on dependency approvals, persisted so a
    /// restart keeps the decline open and keeps Approve rows active beside the
    /// repair chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) open_dependency_decline: Option<OpenDependencyDecline>,
    pub(super) next_event_id: u64,
    pub(super) validation_attempt: u32,
    /// Count of genuine authoritative gate rejections since new work was last merged (0 for legacy
    /// state); repairs keep incrementing across candidate rewrites so convergence is visible, and
    /// only merging new work resets it.
    #[serde(default)]
    pub(super) validation_failures_since_merge: u32,
    /// Line-of-work identifier for gate check-ordering history (kept across repairs, regenerated
    /// whenever `validation_failures_since_merge` resets on merging new work); when empty (legacy
    /// state), gates run checks in declared order.
    #[serde(default)]
    pub(super) validation_environment: String,
    /// Maps each unpushed asset repo to the SeedDesk commit its landed work requires; repo pushes
    /// wait until SeedDesk's remote branch has that commit because repo release CI builds against
    /// SeedDesk immediately on arrival.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) repository_pushes_follow: BTreeMap<String, String>,
    /// Legacy rejected-repair cache, accepted when reading old records and
    /// omitted from new ones. It no longer suppresses incoming repository work.
    #[expect(dead_code, reason = "deserialize-only compatibility with old state")]
    #[serde(default, skip_serializing)]
    pub(super) declined_remote_work: Vec<DeclinedRemoteWork>,
}

/// How many person-accepted repair results the manager remembers. One batch
/// holds far fewer; older ones have landed long since.
pub(super) const MAX_PERSON_ACCEPTED_REPAIRS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PersonAcceptedRepair {
    pub(super) before_oid: String,
    pub(super) resulting_oid: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenDependencyDecline {
    pub(super) operation_id: String,
    pub(super) commit_oid: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) repositories: Vec<RepositoryCommit>,
    pub(super) releases: Vec<DependencyApprovalRelease>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) refusals: Vec<String>,
}

/// The shape of an obsolete cache in existing manager state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeclinedRemoteWork {
    pub(super) repository: String,
    /// What `refs/remotes/origin/<branch>` named in the repository's clone
    /// when the repair was rejected.
    pub(super) upstream_oid: String,
}

#[derive(Serialize)]
#[serde(tag = "record", rename_all = "snake_case")]
pub(super) enum ArchiveRecord<'a> {
    Proposal {
        archived_unix_ms: u64,
        proposal: &'a ProposalRecord,
    },
    Repair {
        archived_unix_ms: u64,
        repair: &'a RepairRecord,
    },
}

pub(super) struct RuntimeState {
    pub(super) persistent: PersistentState,
    pub(super) events: EventHistory,
    pub(super) reconcile_generation: u64,
    pub(super) next_reconcile_unix_ms: u64,
    pub(super) shutdown: bool,
    /// What the child the manager is running is saying, while one runs, and
    /// what the last one said before it ended. Runtime-only: it describes a
    /// live process, so a restart has nothing to replay.
    pub(super) activity: Option<ActivityStream>,
    /// The gate run a person has asked to stop. Runtime-only for the same
    /// reason: it can only ever name a child of this process, and a manager
    /// that restarted is running no gate to stop.
    pub(super) cancel_validation: Option<ValidationRun>,
    /// Current unapproved young releases / unestablished crates for the commit
    /// being gated or landed. Runtime-only unless restored from
    /// [`PersistentState::open_dependency_decline`]; a restart judges again.
    pub(super) dependency_approval: Option<DependencyApprovalQuestion>,
    /// Set when the person pressed Decline while the gate was still running;
    /// once validation unwinds, the manager opens the declined-landing repair.
    pub(super) pending_dependency_decline: Option<String>,
    /// Co-developed asset repository commits verified in the current landing
    /// pass before `land_repositories` fast-forwards their clone branches.
    pub(super) dependency_verified_repositories: HashSet<(String, String, String)>,
}

pub(super) struct Shared {
    pub(super) paths: ManagerPaths,
    pub(super) validation_command: ValidationCommand,
    /// Per-fixture observation, so unit tests and a fault daemon beside a
    /// headless window never borrow the host's capacity or change another
    /// fixture's storage conditions. Production always reads native capacity.
    #[cfg(any(test, feature = "harness-clock"))]
    pub(super) check_host_storage: fn(&[&Path]) -> io::Result<()>,
    /// The random source a repair model choice picks within a picker row
    /// by: an index below the count it is given. Production picks uniformly
    /// at random; a test injects a fixed choice.
    pub(super) pick_repair_model: fn(usize) -> usize,
    pub(super) manager_pid: u32,
    pub(super) boot_id: String,
    /// Held behind an `Arc` so the threads reading a running child's output
    /// can publish what it says without borrowing the whole daemon.
    pub(super) state: Arc<Mutex<RuntimeState>>,
    pub(super) changed: Arc<Condvar>,
    /// Wakes every supervised child's wait to look at the manager again:
    /// raised by whatever may end a running child early, which is the manager
    /// shutting down and a person stopping a gate run.
    pub(super) supervision: seeddesk_wait::Signal,
    pub(super) git_operation: Mutex<()>,
    pub(super) active_clients: AtomicUsize,
    /// How many cleanup workers run, which a test waits on to see a
    /// scheduled pass finish.
    pub(super) mutator_workspace_cleanup_workers: Arc<seeddesk_wait::Shared<usize>>,
    /// `proposal_id -> (chat HEAD, delegated integration)` deduplicating delegation renewals per
    /// distinct conflict pair; deliberately unpersisted so restarts simply re-notify rather than
    /// reconciling stale records with moved chats.
    pub(super) conflict_notices: Mutex<HashMap<String, (String, String)>>,
    /// What the workspace reapers last wrote about each chat, so a chat they
    /// cannot read is named once rather than on every reconciliation.
    pub(super) chat_cleanup_problems: Arc<ChatCleanupProblems>,
    /// Set when `try_lock_canonical_operation` sees the cross-process lock busy; `worker_loop` then
    /// spawns one `seeddesk_wait::lock_free` watcher to wake landing immediately on release instead
    /// of waiting the 60 s reconcile interval.
    pub(super) canonical_lock_contended: AtomicBool,
    pub(super) canonical_lock_watcher_active: AtomicBool,
    pub(super) early_dependency_judge_workers: Arc<AtomicUsize>,
    #[cfg(test)]
    pub(super) dependency_judge: Option<DependencyJudgeHook>,
}

pub(super) struct ClientReservation {
    pub(super) shared: Arc<Shared>,
}

impl Drop for ClientReservation {
    fn drop(&mut self) {
        self.shared.active_clients.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) struct MutatorWorkspaceCleanupReservation {
    pub(super) active: Arc<seeddesk_wait::Shared<usize>>,
}

impl Drop for MutatorWorkspaceCleanupReservation {
    fn drop(&mut self) {
        self.active.update(|active| *active -= 1);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CanonicalObservation {
    pub(super) branch: String,
    pub(super) oid: String,
    pub(super) clean: bool,
    pub(super) dirty_detail: Option<String>,
}

#[derive(Debug)]
pub(super) struct GitOutput {
    pub(super) status: ExitStatus,
    pub(super) stdout: String,
    pub(super) stderr: String,
}

pub(super) struct RawCommandOutput {
    pub(super) status: ExitStatus,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

#[derive(Debug)]
pub(super) struct CommandOutputLimitExceeded {
    pub(super) label: String,
    pub(super) limit: usize,
}

impl std::fmt::Display for CommandOutputLimitExceeded {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} output exceeded the bounded {}-byte limit",
            self.label, self.limit
        )
    }
}

impl std::error::Error for CommandOutputLimitExceeded {}

pub(super) struct SupervisedExit {
    pub(super) status: ExitStatus,
    pub(super) timed_out: bool,
    pub(super) shutdown: bool,
    /// A person stopped this exact run. Only the candidate gate can carry
    /// this: nothing else the manager supervises is offered for stopping.
    pub(super) cancelled: bool,
}

/// Identifies a cancellable candidate gate by both `oid` and `attempt`; matching `oid` alone would
/// let a double-press or stale UI cancel the next attempt started immediately after stopping the
/// first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ValidationRun {
    pub(super) oid: String,
    pub(super) attempt: u32,
}

pub(super) enum ValidationProgress {
    NotNeeded,
    Progressed,
    Waiting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ValidationGateExit {
    Success,
    Failure,
}

pub(super) enum IntegrationInitializationProgress {
    Ready,
    Progressed,
    Waiting,
}

pub(super) enum CanonicalSynchronizationProgress {
    NotNeeded,
    Progressed,
    Halted,
}

pub(super) enum LandingProgress {
    NotNeeded,
    Progressed,
    Halted,
}

pub(super) enum ProposalIntegrationProgress {
    NotNeeded,
    Progressed,
    Halted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MergeCommitSource {
    Canonical,
    Proposal,
    /// What an asset repository's clone branch or remote gained elsewhere.
    Upstream,
}

impl MergeCommitSource {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Canonical => "canonical",
            Self::Proposal => "proposal",
            Self::Upstream => "upstream",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Eligibility<T> {
    Eligible(T),
    Ineligible(String),
}

pub(super) struct BoundedChildLog {
    pub(super) file: File,
    pub(super) written: usize,
    pub(super) truncated: bool,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ActiveConfirmationResponse {
    Activated {
        version: u32,
        candidate_id: String,
        build_id: String,
        activation_token: String,
    },
    Confirmed {
        version: u32,
        candidate_id: String,
        build_id: String,
        activation_token: String,
    },
    Rejected {
        version: u32,
        reason: String,
    },
}

pub(super) struct ProposalSubmission<'a> {
    pub(super) automatic: bool,
    pub(super) chat_id: &'a str,
    pub(super) backend: RecordedRepairBackend,
    pub(super) model: RepairModel,
    pub(super) title: &'a str,
    pub(super) worktree: &'a Path,
    pub(super) base_oid: &'a str,
    pub(super) commit_oid: &'a str,
    pub(super) hot_reloadable: bool,
    pub(super) documentation_only: bool,
    pub(super) repositories: &'a [ProposalRepository],
}

//! Consent-gated, broker-owned flake soaks of the complete diagnostic gate.
//!
//! A soak deliberately does not enter the acceptance broker. Each member gets
//! an exact detached Git worktree and invokes the already non-accepting
//! `test-all-profile` target in the ordinary isolated build sandbox. The
//! controller owns authorization, scheduling, process groups, measurements,
//! recovery, and a read-only status protocol.

use crate::{
    bounded_command_output, constant_time_bytes_eq, is_chat_identity, now_unix_ms,
    remove_chat_agent_cache, shared_seeddesk_state_directory, validate_build_credential,
    wait_observed_child, BuildSandboxResources, ChatStore, ChatWorkspace,
    BUILD_BROKER_REQUEST_TIMEOUT,
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::os::fd::AsFd;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread,
    time::Duration,
};

pub const SOAK_CLIENT_ARGUMENT: &str = "--seeddesk-mutator-soak-client";
pub const SOAK_SOCKET_ENV: &str = "SEEDDESK_MUTATOR_SOAK_SOCKET";
pub const SOAK_CREDENTIAL_ENV: &str = "SEEDDESK_MUTATOR_SOAK_CREDENTIAL";
pub const SOAK_CLIENT_ENV: &str = "SEEDDESK_MUTATOR_SOAK_CLIENT";
pub const SOAK_SOCKET_NAME: &str = "s.sock";
const SOAK_PROTOCOL_VERSION: u32 = 1;
const SOAK_STATE_SCHEMA: u32 = 1;
const SOAK_REQUEST_MAX_BYTES: usize = 8 * 1024;
const SOAK_RESPONSE_MAX_BYTES: usize = 256 * 1024;
const SOAK_STATUS_DETAIL_MAX_BYTES: usize = 16 * 1024;
/// A killed soak worker is a real process group that may not go away.
const SOAK_WORKER_STOP: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.soak_worker_stop");
/// A retired run's last writer can still be flushing into its worktree while
/// Git removes it; removal is repeated until that settles.
const SOAK_WORKTREE_REMOVAL: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.soak_worktree_removal");
const SOAK_APPROVAL_DIGEST_DOMAIN: &[u8] = b"seeddesk-full-repository-soak-approval-v1\0";
const SOAK_STATE_FILE: &str = "state.json";
const SOAK_ARTIFACT_DIRECTORY: &str = "flake-soak";
const SOAK_WORKTREE_PREFIX: &str = "seeddesk-soak";
const SOAK_COMMAND_OUTPUT_MAX_BYTES: usize = 1024 * 1024;
const SOAK_STATUS_WAIT_MAX_MILLIS: u64 = 1_000;
const SOAK_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const SOAK_MAX_STAGGER_SECONDS: u64 = 60 * 60;
const SOAK_PROFILE_MODE: &str = "light";
pub const SOAK_MAX_RUNS: usize = 8;
pub const SOAK_MAX_CONCURRENT_RUNS: usize = 2;
pub const SOAK_CARGO_JOBS_PER_RUN: usize = 2;
pub const SOAK_TEST_THREADS_PER_RUN: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoakSpec {
    pub source_commit: String,
    pub runs: usize,
    pub stagger_seconds: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoakConsentWire {
    pub operation_id: String,
    pub source_commit: String,
    pub runs: usize,
    pub stagger_seconds: u64,
    pub max_concurrent_runs: usize,
    pub cargo_jobs_per_run: usize,
    pub test_threads_per_run: usize,
    pub profile_mode: String,
    pub digest: String,
    pub requested_unix_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoakOperationPhase {
    AwaitingApproval,
    Preparing,
    Running,
    Cancelling,
    Completed,
    Denied,
    Interrupted,
}

impl SoakOperationPhase {
    pub const fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Denied | Self::Interrupted)
    }

    const fn in_progress(self) -> bool {
        matches!(self, Self::Preparing | Self::Running | Self::Cancelling)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoakRunPhase {
    Queued,
    Active,
    Completed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoakRunOutcome {
    Passed,
    Failed,
    Cancelled,
    Interrupted,
    PreparationFailed,
    NotStartedDenied,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedLoadMeasurements {
    pub samples: u64,
    pub load_one_milli_latest: Option<u64>,
    pub load_one_milli_peak: Option<u64>,
    pub memory_available_bytes_min: Option<u64>,
    pub cpu_pressure_some_total_usec_first: Option<u64>,
    pub cpu_pressure_some_total_usec_latest: Option<u64>,
}

impl TrustedLoadMeasurements {
    fn observe(&mut self, sample: TrustedLoadSample) {
        self.samples = self.samples.saturating_add(1);
        if let Some(load) = sample.load_one_milli {
            self.load_one_milli_latest = Some(load);
            self.load_one_milli_peak =
                Some(self.load_one_milli_peak.map_or(load, |old| old.max(load)));
        }
        if let Some(memory) = sample.memory_available_bytes {
            self.memory_available_bytes_min = Some(
                self.memory_available_bytes_min
                    .map_or(memory, |old| old.min(memory)),
            );
        }
        if let Some(pressure) = sample.cpu_pressure_some_total_usec {
            self.cpu_pressure_some_total_usec_first
                .get_or_insert(pressure);
            self.cpu_pressure_some_total_usec_latest = Some(pressure);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TrustedLoadSample {
    load_one_milli: Option<u64>,
    memory_available_bytes: Option<u64>,
    cpu_pressure_some_total_usec: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoakRunStatus {
    pub run_id: String,
    pub ordinal: usize,
    pub phase: SoakRunPhase,
    pub queued_unix_ms: u64,
    pub started_unix_ms: Option<u64>,
    pub completed_unix_ms: Option<u64>,
    pub worktree_path: Option<PathBuf>,
    pub profile_artifact_path: Option<PathBuf>,
    pub failure_artifact_path: Option<PathBuf>,
    pub worker_pid: Option<u32>,
    pub worker_start_ticks: Option<u64>,
    pub load: TrustedLoadMeasurements,
    pub exit_code: Option<i32>,
    pub outcome: Option<SoakRunOutcome>,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoakStatus {
    pub schema: u32,
    pub revision: u64,
    pub operation_id: String,
    pub chat_identity: String,
    pub spec: SoakSpec,
    pub phase: SoakOperationPhase,
    pub requested_unix_ms: u64,
    pub approved_unix_ms: Option<u64>,
    pub completed_unix_ms: Option<u64>,
    pub cancellation_requested: bool,
    pub max_concurrent_runs: usize,
    pub cargo_jobs_per_run: usize,
    pub test_threads_per_run: usize,
    pub profile_mode: String,
    pub runs: Vec<SoakRunStatus>,
    pub detail: Option<String>,
}

impl SoakStatus {
    fn consent(&self) -> Option<SoakConsentWire> {
        (self.phase == SoakOperationPhase::AwaitingApproval).then(|| SoakConsentWire {
            operation_id: self.operation_id.clone(),
            source_commit: self.spec.source_commit.clone(),
            runs: self.spec.runs,
            stagger_seconds: self.spec.stagger_seconds,
            max_concurrent_runs: self.max_concurrent_runs,
            cargo_jobs_per_run: self.cargo_jobs_per_run,
            test_threads_per_run: self.test_threads_per_run,
            profile_mode: self.profile_mode.clone(),
            digest: soak_approval_digest(
                &self.chat_identity,
                &self.operation_id,
                self.requested_unix_ms,
                &self.profile_mode,
                &self.spec,
            ),
            requested_unix_ms: self.requested_unix_ms,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SoakWireRequest {
    version: u32,
    credential: String,
    command: SoakWireCommand,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
enum SoakWireCommand {
    Request {
        source_commit: String,
        runs: usize,
        stagger_seconds: u64,
    },
    Status {
        operation_id: Option<String>,
        after_revision: Option<u64>,
        wait_millis: u64,
    },
    Cancel {
        operation_id: String,
    },
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum SoakWireResponse {
    AwaitingApproval { operation: SoakStatus },
    Snapshot { operation: Option<SoakStatus> },
    CancellationRequested { operation: SoakStatus },
    Rejected { reason: String },
}

#[derive(Debug, Default)]
struct Cancellation {
    requested: AtomicBool,
    raised: seeddesk_wait::Signal,
}

impl Cancellation {
    fn request(&self) {
        self.requested.store(true, Ordering::Release);
        self.raised.notify();
    }

    fn reset(&self) {
        self.requested.store(false, Ordering::Release);
    }

    fn is_requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    /// A wake that becomes readable when cancellation is requested; taken
    /// before the first look at [`Cancellation::is_requested`].
    fn subscribe(&self) -> Result<Arc<seeddesk_wait::Wake>> {
        self.raised
            .subscribe()
            .context("watch a flake soak for its cancellation")
    }
}

#[derive(Debug)]
pub struct SoakController {
    workspace: ChatWorkspace,
    chat_id: u64,
    state_path: PathBuf,
    state: Mutex<Option<SoakStatus>>,
    changed: Condvar,
    cancellation: Cancellation,
    active_operations: Arc<AtomicUsize>,
    coordinator: Mutex<Option<thread::JoinHandle<()>>>,
}

struct ActiveSoakOperation {
    active_operations: Arc<AtomicUsize>,
}

impl Drop for ActiveSoakOperation {
    fn drop(&mut self) {
        self.active_operations.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Keep child unreaped until killing its process group so PID reuse cannot misdirect cleanup.
struct SupervisedSoakChild {
    child: Option<Child>,
}

impl SupervisedSoakChild {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn child(&self) -> &Child {
        self.child.as_ref().expect("soak child is still owned")
    }

    fn child_mut(&mut self) -> &mut Child {
        self.child.as_mut().expect("soak child is still owned")
    }

    fn take_reaped(&mut self) {
        self.child.take();
    }
}

impl Drop for SupervisedSoakChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            crate::kill_process_group(&child);
            let _ = wait_observed_child(&mut child);
        }
    }
}

/// Caller must hold this chat's owner and process-exclusion locks.
pub fn withdraw_stopped_chat_soak(common: &Path, identity: &str) -> Result<()> {
    use seeddesk_workflow::worktree_storage::artifacts::{chat_artifacts, ChatStoreKind};
    for artifact in chat_artifacts(common, identity)? {
        if artifact.kind != ChatStoreKind::Soak || artifact.record {
            continue;
        }
        let path = artifact.path.join(SOAK_STATE_FILE);
        let Some(mut status) = read_soak_state(&path)? else {
            continue;
        };
        ensure!(
            status.chat_identity == identity,
            "the retained soak belongs to another chat"
        );
        if status.phase != SoakOperationPhase::AwaitingApproval {
            continue;
        }
        deny_soak_status(&mut status, now_unix_ms());
        status.revision = status.revision.saturating_add(1);
        persist_soak_state(&path, &status)?;
    }
    Ok(())
}

fn deny_soak_status(status: &mut SoakStatus, now: u64) {
    status.phase = SoakOperationPhase::Denied;
    status.completed_unix_ms = Some(now);
    status.detail = Some("The frozen flake-soak request was withdrawn; no run started.".to_owned());
    for run in &mut status.runs {
        run.phase = SoakRunPhase::Completed;
        run.completed_unix_ms = Some(now);
        run.outcome = Some(SoakRunOutcome::NotStartedDenied);
        run.detail = Some("Not started because the request was withdrawn.".to_owned());
    }
}

impl SoakController {
    pub fn open(
        workspace: ChatWorkspace,
        chat_id: u64,
        active_operations: Arc<AtomicUsize>,
    ) -> Result<Arc<Self>> {
        let state_directory = workspace
            .private_store(seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Soak)?
            .join(&workspace.identity);
        let state_path = state_directory.join(SOAK_STATE_FILE);
        let restored = read_soak_state(&state_path)?;
        if let Some(status) = restored.as_ref() {
            validate_restored_status(&workspace, status)?;
        }
        let controller = Arc::new(Self {
            workspace,
            chat_id,
            state_path,
            state: Mutex::new(restored),
            changed: Condvar::new(),
            cancellation: Cancellation::default(),
            active_operations,
            coordinator: Mutex::new(None),
        });
        controller.recover_interrupted_operation()?;
        Ok(controller)
    }

    pub fn pending_consent(&self) -> Option<SoakConsentWire> {
        self.lock_state().ok()?.as_ref()?.consent()
    }

    pub fn in_progress(&self) -> bool {
        self.lock_state()
            .ok()
            .and_then(|state| state.as_ref().map(|status| status.phase.in_progress()))
            .unwrap_or(false)
    }

    pub fn request(&self, spec: SoakSpec) -> Result<SoakStatus> {
        let store = ChatStore::open(&self.workspace.canonical_root)?;
        if let Some(reason) =
            crate::coordination::quarantine_refusal(&store, &self.workspace.identity)
        {
            bail!(reason);
        }
        validate_soak_spec(&spec)?;
        // A soak keeps each run's failure artifacts in the requesting
        // worktree, which a workspace chat may not have opened yet, or at all.
        ensure!(
            self.workspace.path.join(".git").exists(),
            "{}",
            crate::NO_WORKTREE_SENTENCE
        );
        resolve_exact_commit(&self.workspace.canonical_root, &spec.source_commit)?;
        let mut state = self.lock_state()?;
        if state
            .as_ref()
            .is_some_and(|status| !status.phase.terminal())
        {
            bail!("this chat already has a flake-soak request awaiting a decision or running");
        }
        self.cleanup_previous_artifacts(state.as_ref())?;
        let operation_id = uuid::Uuid::new_v4().simple().to_string();
        let requested_unix_ms = now_unix_ms();
        let runs = (0..spec.runs)
            .map(|ordinal| SoakRunStatus {
                run_id: uuid::Uuid::new_v4().simple().to_string(),
                ordinal: ordinal + 1,
                phase: SoakRunPhase::Queued,
                queued_unix_ms: requested_unix_ms,
                started_unix_ms: None,
                completed_unix_ms: None,
                worktree_path: None,
                profile_artifact_path: None,
                failure_artifact_path: None,
                worker_pid: None,
                worker_start_ticks: None,
                load: TrustedLoadMeasurements::default(),
                exit_code: None,
                outcome: None,
                detail: None,
            })
            .collect();
        let status = SoakStatus {
            schema: SOAK_STATE_SCHEMA,
            revision: 1,
            operation_id,
            chat_identity: self.workspace.identity.clone(),
            spec,
            phase: SoakOperationPhase::AwaitingApproval,
            requested_unix_ms,
            approved_unix_ms: None,
            completed_unix_ms: None,
            cancellation_requested: false,
            max_concurrent_runs: SOAK_MAX_CONCURRENT_RUNS,
            cargo_jobs_per_run: SOAK_CARGO_JOBS_PER_RUN,
            test_threads_per_run: SOAK_TEST_THREADS_PER_RUN,
            profile_mode: SOAK_PROFILE_MODE.to_owned(),
            runs,
            detail: None,
        };
        persist_soak_state(&self.state_path, &status)?;
        *state = Some(status.clone());
        drop(state);
        self.changed.notify_all();
        crate::events::notify();
        Ok(status)
    }

    pub fn approve(self: &Arc<Self>, operation_id: &str) -> Result<SoakStatus> {
        self.join_finished_coordinator();
        let mut state = self.lock_state()?;
        let status = state.as_mut().context("no flake-soak request is pending")?;
        ensure!(
            status.operation_id == operation_id,
            "the flake-soak approval does not name the pending request"
        );
        ensure!(
            status.phase == SoakOperationPhase::AwaitingApproval,
            "that flake-soak request has already been decided"
        );
        // An approval may follow a host restart or a long-lived card. Resolve
        // the frozen object again at the moment authority is consumed; a
        // disappeared object fails without creating any worker.
        resolve_exact_commit(&self.workspace.canonical_root, &status.spec.source_commit)?;
        ensure!(
            self.active_operations
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "another brokered build or diagnostic is already running for this chat"
        );
        let previous = status.clone();
        self.cancellation.reset();
        status.phase = SoakOperationPhase::Preparing;
        status.approved_unix_ms = Some(now_unix_ms());
        status.revision = status.revision.wrapping_add(1).max(1);
        if let Err(error) = persist_soak_state(&self.state_path, status) {
            *status = previous;
            self.active_operations.fetch_sub(1, Ordering::AcqRel);
            return Err(error);
        }
        let answer = status.clone();
        drop(state);
        self.changed.notify_all();
        crate::events::notify();

        let controller = Arc::clone(self);
        let handle = match thread::Builder::new()
            .name(format!("mutator-soak-{}", self.chat_id))
            .spawn(move || controller.run_coordinator())
        {
            Ok(handle) => handle,
            Err(error) => {
                let detail =
                    format!("The approved flake soak could not start its coordinator: {error}");
                let finish =
                    self.finish_unfinished(SoakRunOutcome::PreparationFailed, 125, &detail);
                self.active_operations.fetch_sub(1, Ordering::AcqRel);
                finish?;
                return Err(error).context("start the approved flake-soak coordinator");
            }
        };
        match self.coordinator.lock() {
            Ok(mut coordinator) => *coordinator = Some(handle),
            Err(_) => {
                self.cancellation.request();
                let _ = handle.join();
                let detail = "The approved flake soak could not retain its coordinator handle.";
                let _ = self.finish_unfinished(SoakRunOutcome::PreparationFailed, 125, detail);
                bail!("flake-soak coordinator lock was poisoned");
            }
        }
        Ok(answer)
    }

    pub fn deny(&self, operation_id: &str) -> Result<SoakStatus> {
        let now = now_unix_ms();
        self.mutate_status(|status| {
            ensure!(
                status.operation_id == operation_id,
                "the flake-soak denial does not name the pending request"
            );
            ensure!(
                status.phase == SoakOperationPhase::AwaitingApproval,
                "that flake-soak request has already been decided"
            );
            deny_soak_status(status, now);
            Ok(())
        })
    }

    pub fn cancel(&self, operation_id: &str) -> Result<SoakStatus> {
        let now = now_unix_ms();
        let answer = self.mutate_status(|status| {
            ensure!(
                status.operation_id == operation_id,
                "the cancellation does not name the current flake soak"
            );
            if status.phase.terminal() {
                return Ok(());
            }
            status.cancellation_requested = true;
            if status.phase == SoakOperationPhase::AwaitingApproval {
                status.phase = SoakOperationPhase::Denied;
                status.completed_unix_ms = Some(now);
                status.detail = Some(
                    "The pending flake-soak request was cancelled; no run started.".to_owned(),
                );
                for run in &mut status.runs {
                    run.phase = SoakRunPhase::Completed;
                    run.completed_unix_ms = Some(now);
                    run.outcome = Some(SoakRunOutcome::NotStartedDenied);
                    run.detail = Some("Not started because the request was cancelled.".to_owned());
                }
            } else {
                status.phase = SoakOperationPhase::Cancelling;
            }
            Ok(())
        })?;
        self.cancellation.request();
        self.changed.notify_all();
        crate::events::notify();
        Ok(answer)
    }

    pub fn snapshot_wait(
        &self,
        operation_id: Option<&str>,
        after_revision: Option<u64>,
        wait_millis: u64,
    ) -> Result<Option<SoakStatus>> {
        ensure!(
            wait_millis <= SOAK_STATUS_WAIT_MAX_MILLIS,
            "status wait exceeds the {} ms limit",
            SOAK_STATUS_WAIT_MAX_MILLIS
        );
        let mut state = self.lock_state()?;
        if let Some(after) = after_revision {
            if wait_millis > 0 {
                let (next, _) = seeddesk_wait::wait_condvar_until(
                    &self.changed,
                    state,
                    &seeddesk_wait::Once::after(Duration::from_millis(wait_millis)),
                    |state| {
                        state.as_ref().is_none_or(|current| {
                            current.revision != after || current.phase.terminal()
                        })
                    },
                );
                state = next;
            }
        }
        if let (Some(expected), Some(current)) = (operation_id, state.as_ref()) {
            ensure!(
                current.operation_id == expected,
                "that flake-soak operation is not retained by this chat"
            );
        }
        Ok(state.clone())
    }

    pub fn shutdown(&self) {
        if self.in_progress() {
            self.cancellation.request();
            let _ = self.mutate_status(|status| {
                if status.phase.in_progress() {
                    status.phase = SoakOperationPhase::Cancelling;
                    status.cancellation_requested = true;
                }
                Ok(())
            });
        }
        if let Ok(mut coordinator) = self.coordinator.lock() {
            if let Some(handle) = coordinator.take() {
                let _ = handle.join();
            }
        }
    }

    fn run_coordinator(self: Arc<Self>) {
        let _active = ActiveSoakOperation {
            active_operations: Arc::clone(&self.active_operations),
        };
        if let Err(error) = self.run_coordinator_inner() {
            // Signals all members to stop before returning on error; members also own children via
            // RAII guards and the scheduler joins all threads, so this covers preparation errors
            // too.
            self.cancellation.request();
            let detail = format!("The flake-soak coordinator failed: {error:#}");
            let _ = self.finish_unfinished(SoakRunOutcome::PreparationFailed, 125, &detail);
        }
    }

    fn run_coordinator_inner(self: &Arc<Self>) -> Result<()> {
        let (operation_id, source_commit, run_ids, stagger_seconds) = {
            let state = self.lock_state()?;
            let status = state
                .as_ref()
                .context("approved flake-soak state disappeared")?;
            (
                status.operation_id.clone(),
                status.spec.source_commit.clone(),
                status
                    .runs
                    .iter()
                    .map(|run| run.run_id.clone())
                    .collect::<Vec<_>>(),
                status.spec.stagger_seconds,
            )
        };

        for (index, run_id) in run_ids.iter().enumerate() {
            if self.cancellation.is_requested() {
                break;
            }
            match self.prepare_run_worktree(&operation_id, run_id, &source_commit) {
                Ok(workspace) => {
                    self.mutate_run(run_id, |run| {
                        run.worktree_path = Some(workspace.path.clone());
                        Ok(())
                    })?;
                }
                Err(error) => {
                    let detail = format!("Could not prepare the exact source worktree: {error:#}");
                    self.fail_run_and_cleanup(
                        run_id,
                        SoakRunOutcome::PreparationFailed,
                        125,
                        &detail,
                    )?;
                }
            }
            // Serialized so git worktree administration does not race and preparation time is
            // excluded from stagger.
            let _ = index;
        }

        if self.cancellation.is_requested() {
            return self.finish_cancelled_runs();
        }
        self.mutate_status(|status| {
            status.phase = SoakOperationPhase::Running;
            Ok(())
        })?;

        // The launch stagger is the soak's own schedule: behaviour time.
        let schedule_started = seeddesk_core::clock::behaviour();
        let cancelled = self.cancellation.subscribe()?;
        let mut active = Vec::<(String, seeddesk_wait::Thread<Result<()>>)>::new();
        let mut next = 0_usize;
        let mut scheduler_failure = None;
        while next < run_ids.len() || !active.is_empty() {
            while next < run_ids.len()
                && scheduled_launch_is_ready(
                    seeddesk_core::clock::behaviour_since(schedule_started),
                    stagger_seconds,
                    next,
                    active.len(),
                )
            {
                if self.cancellation.is_requested() {
                    break;
                }
                let run_id = run_ids[next].clone();
                next += 1;
                let runnable = match self.lock_state() {
                    Ok(state) => state
                        .as_ref()
                        .filter(|status| status.operation_id.as_str() == operation_id)
                        .and_then(|status| status.runs.iter().find(|run| run.run_id == run_id))
                        .is_some_and(|run| {
                            run.phase == SoakRunPhase::Queued && run.worktree_path.is_some()
                        }),
                    Err(error) => {
                        scheduler_failure = Some(format!(
                            "The broker could not inspect the next isolated run: {error:#}"
                        ));
                        self.cancellation.request();
                        break;
                    }
                };
                if !runnable {
                    continue;
                }
                let controller = Arc::clone(self);
                let thread_run_id = run_id.clone();
                match seeddesk_wait::spawn(
                    thread::Builder::new().name(format!("mutator-soak-run-{}", next)),
                    move || controller.run_member(&thread_run_id),
                ) {
                    Ok(handle) => active.push((run_id, handle)),
                    Err(error) => {
                        let detail = format!(
                            "The broker could not start an isolated flake-soak worker: {error}"
                        );
                        let mut detail = detail;
                        if let Err(cleanup_error) = self.fail_run_and_cleanup(
                            &run_id,
                            SoakRunOutcome::PreparationFailed,
                            125,
                            &detail,
                        ) {
                            detail.push_str(&format!(
                                " The failed worker could not be recorded: {cleanup_error:#}"
                            ));
                        }
                        scheduler_failure = Some(detail);
                        self.cancellation.request();
                        break;
                    }
                }
            }

            let mut still_active = Vec::with_capacity(active.len());
            for (run_id, handle) in active.drain(..) {
                if handle.is_finished() {
                    if let Some(detail) = self.finish_member_thread(&run_id, handle) {
                        scheduler_failure.get_or_insert(detail);
                        self.cancellation.request();
                    }
                } else {
                    still_active.push((run_id, handle));
                }
            }
            active = still_active;
            if self.cancellation.is_requested() {
                break;
            }
            // Every run launched and finished: there is nothing left to wait
            // for, and a wait now would be on cancellation alone.
            if next >= run_ids.len() && active.is_empty() {
                break;
            }
            let mut watched = active
                .iter()
                .map(|(_, member)| (member.as_fd(), seeddesk_wait::Interest::Readable))
                .collect::<Vec<_>>();
            watched.push((cancelled.as_fd(), seeddesk_wait::Interest::Readable));
            let waited = if next < run_ids.len() && active.len() < SOAK_MAX_CONCURRENT_RUNS {
                let launch = schedule_started
                    + Duration::from_secs(
                        stagger_seconds.saturating_mul(u64::try_from(next).unwrap_or(u64::MAX)),
                    );
                seeddesk_wait::first_ready(&watched, &seeddesk_core::clock::behaviour_until(launch))
            } else {
                seeddesk_wait::first_ready(&watched, &seeddesk_wait::Forever)
            };
            if let Err(error) = waited {
                scheduler_failure.get_or_insert(format!(
                    "The broker could not wait for its isolated runs: {error}"
                ));
                self.cancellation.request();
            }
            cancelled.clear().ok();
        }
        for (run_id, handle) in active {
            if let Some(detail) = self.finish_member_thread(&run_id, handle) {
                scheduler_failure.get_or_insert(detail);
            }
        }

        if let Some(detail) = scheduler_failure {
            self.finish_unfinished(SoakRunOutcome::PreparationFailed, 125, &detail)
        } else if self.cancellation.is_requested() {
            self.finish_cancelled_runs()
        } else {
            self.finish_operation()
        }
    }

    fn prepare_run_worktree(
        &self,
        operation_id: &str,
        run_id: &str,
        source_commit: &str,
    ) -> Result<ChatWorkspace> {
        let path = self.run_worktree_path(operation_id, run_id)?;
        ensure!(!path.exists(), "flake-soak worktree path already exists");
        let mut command = seeddesk_agent_git::own_repository_git(&self.workspace.canonical_root)?;
        command
            .args(["worktree", "add", "--quiet", "--detach"])
            .arg(&path)
            .arg(source_commit)
            .stdin(Stdio::null());
        let output = {
            bounded_command_output(
                &mut command,
                "create exact flake-soak worktree",
                Duration::from_secs(60),
                SOAK_COMMAND_OUTPUT_MAX_BYTES,
            )?
        };
        if !output.status.success() {
            bail!(
                "Git could not create {} at {}: {}",
                path.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let run_workspace = ChatWorkspace::from_checkout(
            self.workspace.canonical_root.clone(),
            self.workspace.common_git_directory.clone(),
            run_id.to_owned(),
            path.clone(),
            format!("mutator/{run_id}/soak"),
            self.workspace.base_branch.clone(),
            source_commit.to_owned(),
        );
        match run_workspace {
            Ok(workspace) => {
                let workspace = self.place_member_storage(workspace)?;
                verify_exact_worktree(
                    &self.workspace.common_git_directory,
                    &workspace.path,
                    source_commit,
                )?;
                Ok(workspace)
            }
            Err(error) => {
                let _ = self.retire_worktree(&path);
                Err(error)
            }
        }
    }

    fn run_member(&self, run_id: &str) -> Result<()> {
        let (source_commit, path, operation_id) = {
            let state = self.lock_state()?;
            let status = state.as_ref().context("flake-soak state disappeared")?;
            let run = status
                .runs
                .iter()
                .find(|run| run.run_id == run_id)
                .context("flake-soak run disappeared")?;
            (
                status.spec.source_commit.clone(),
                run.worktree_path
                    .clone()
                    .context("flake-soak run has no worktree")?,
                status.operation_id.clone(),
            )
        };
        let workspace = ChatWorkspace::from_checkout(
            self.workspace.canonical_root.clone(),
            self.workspace.common_git_directory.clone(),
            run_id.to_owned(),
            path.clone(),
            format!("mutator/{run_id}/soak"),
            self.workspace.base_branch.clone(),
            source_commit.clone(),
        )?;
        let workspace = self.place_member_storage(workspace)?;
        verify_exact_worktree(&self.workspace.common_git_directory, &path, &source_commit)?;

        let artifact_path = self.run_artifact_path(&operation_id, run_id);
        create_private_directory(&artifact_path)?;
        let log_path = artifact_path.join("broker.log");
        let log = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&log_path)
            .with_context(|| format!("create flake-soak log {}", log_path.display()))?;
        let stderr = log
            .try_clone()
            .context("duplicate flake-soak log descriptor")?;

        let mut command = workspace.sandboxed_build_helper_command_inner(
            Path::new("/usr/bin/make"),
            &[
                format!("PROFILE_MODE={SOAK_PROFILE_MODE}"),
                "test-all-profile".to_owned(),
            ],
            self.chat_id,
            BuildSandboxResources::VM_DIAGNOSTIC,
            None,
            None,
        )?;
        command
            .env("CARGO_BUILD_JOBS", SOAK_CARGO_JOBS_PER_RUN.to_string())
            .env("RUST_TEST_THREADS", SOAK_TEST_THREADS_PER_RUN.to_string())
            .env("SEEDDESK_FLAKE_SOAK_OPERATION", &operation_id)
            .env("SEEDDESK_FLAKE_SOAK_RUN", run_id)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(stderr));
        let child = command
            .spawn_supervised()
            .context("start exact isolated `make test-all-profile`")?;
        let mut child = SupervisedSoakChild::new(child);
        let pid = child.child().id();
        let start_ticks = process_start_ticks(pid)
            .context("identify the isolated flake-soak worker before recording it")?;
        let initial_load = read_trusted_load_sample();
        self.mutate_run(run_id, |run| {
            run.phase = SoakRunPhase::Active;
            run.started_unix_ms = Some(now_unix_ms());
            run.worker_pid = Some(pid);
            run.worker_start_ticks = Some(start_ticks);
            run.load.observe(initial_load);
            Ok(())
        })?;

        let status = self.wait_for_member(run_id, &mut child)?;
        let mut exit_code = normalized_exit_code(status);
        let mut detail = None;
        let mut outcome = if self.cancellation.is_requested() {
            SoakRunOutcome::Cancelled
        } else if status.success() {
            SoakRunOutcome::Passed
        } else {
            SoakRunOutcome::Failed
        };
        if let Err(error) =
            verify_exact_worktree(&self.workspace.common_git_directory, &path, &source_commit)
        {
            exit_code = 125;
            outcome = SoakRunOutcome::Failed;
            detail = Some(format!("The run's exact source changed: {error:#}"));
        }
        let profile_path = match retain_run_artifacts(&path, &artifact_path) {
            Ok(Some(path)) => Some(path),
            Ok(None) => {
                exit_code = 125;
                outcome = SoakRunOutcome::Failed;
                append_detail(
                    &mut detail,
                    "The diagnostic run retained no job records or VM artifact output.",
                );
                None
            }
            Err(error) => {
                exit_code = 125;
                outcome = SoakRunOutcome::Failed;
                append_detail(
                    &mut detail,
                    &format!("The run's diagnostic artifacts could not be retained: {error:#}"),
                );
                None
            }
        };
        if let Err(error) = self.retire_worktree(&path) {
            exit_code = 125;
            outcome = SoakRunOutcome::Failed;
            append_detail(
                &mut detail,
                &format!("The run ended but its isolated worktree could not be retired: {error:#}"),
            );
        }
        if let Err(error) = self.cleanup_run_shared_state(run_id) {
            exit_code = 125;
            outcome = SoakRunOutcome::Failed;
            append_detail(
                &mut detail,
                &format!("The run's private build cache could not be retired: {error:#}"),
            );
        }
        let failure_path = (outcome != SoakRunOutcome::Passed).then_some(artifact_path);
        self.complete_run(
            run_id,
            outcome,
            exit_code,
            detail,
            profile_path,
            failure_path,
        )?;
        Ok(())
    }

    fn wait_for_member(
        &self,
        run_id: &str,
        child: &mut SupervisedSoakChild,
    ) -> Result<std::process::ExitStatus> {
        // Load samples are only reported: their cadence is measurement time.
        let mut next_sample = seeddesk_core::clock::measurement();
        let cancelled = self.cancellation.subscribe()?;
        let ended = seeddesk_wait::Process::of_child(child.child())
            .context("watch a flake-soak member for its end")?;
        loop {
            if self.cancellation.is_requested() {
                crate::kill_process_group(child.child());
                let status = wait_observed_child(child.child_mut())
                    .context("reap cancelled flake-soak member")?;
                child.take_reaped();
                return Ok(status);
            }
            if let Some(status) = crate::try_wait_observed_child(child.child_mut())
                .context("poll flake-soak member")?
            {
                child.take_reaped();
                return Ok(status);
            }
            if seeddesk_core::clock::measurement() >= next_sample {
                let sample = read_trusted_load_sample();
                self.mutate_run(run_id, |run| {
                    run.load.observe(sample);
                    Ok(())
                })?;
                next_sample = seeddesk_core::clock::measurement() + SOAK_SAMPLE_INTERVAL;
            }
            seeddesk_wait::first_ready(
                &[
                    (ended.as_fd(), seeddesk_wait::Interest::Readable),
                    (cancelled.as_fd(), seeddesk_wait::Interest::Readable),
                ],
                &seeddesk_core::clock::measurement_until(next_sample),
            )
            .context("wait for a flake-soak member")?;
        }
    }

    fn complete_run(
        &self,
        run_id: &str,
        outcome: SoakRunOutcome,
        exit_code: i32,
        detail: Option<String>,
        profile_path: Option<PathBuf>,
        failure_path: Option<PathBuf>,
    ) -> Result<SoakStatus> {
        self.mutate_run(run_id, |run| {
            // A racing infrastructure error may arrive after the ordinary
            // member completion. The first terminal record owns the result.
            if run.phase == SoakRunPhase::Completed {
                return Ok(());
            }
            run.phase = SoakRunPhase::Completed;
            run.completed_unix_ms = Some(now_unix_ms());
            run.worker_pid = None;
            run.worker_start_ticks = None;
            run.exit_code = Some(exit_code);
            run.outcome = Some(outcome);
            run.detail = detail;
            run.profile_artifact_path = profile_path;
            run.failure_artifact_path = failure_path;
            Ok(())
        })
    }

    fn finish_member_thread(
        &self,
        run_id: &str,
        handle: seeddesk_wait::Thread<Result<()>>,
    ) -> Option<String> {
        let detail = match handle.join() {
            Ok(Ok(())) => return None,
            Ok(Err(error)) => {
                format!("The isolated run failed before it could report a result: {error:#}")
            }
            Err(_) => "The isolated run worker stopped unexpectedly.".to_owned(),
        };
        match self.fail_run_and_cleanup(run_id, SoakRunOutcome::Failed, 125, &detail) {
            Ok(()) => None,
            Err(error) => Some(format!(
                "The broker could not retain the failed run's terminal status: {error:#}"
            )),
        }
    }

    /// Give every abnormal exit a concrete retained namespace before the
    /// linked worktree is retired. Cleanup failures become terminal detail
    /// rather than leaving a run ambiguously Active.
    fn fail_run_and_cleanup(
        &self,
        run_id: &str,
        outcome: SoakRunOutcome,
        exit_code: i32,
        detail: &str,
    ) -> Result<()> {
        let (operation_id, recorded_worktree_path) = {
            let state = self.lock_state()?;
            let status = state.as_ref().context("flake-soak state disappeared")?;
            let run = status
                .runs
                .iter()
                .find(|run| run.run_id == run_id)
                .context("flake-soak run disappeared")?;
            (status.operation_id.clone(), run.worktree_path.clone())
        };
        let worktree_path = self
            .run_worktree_path(&operation_id, run_id)
            .ok()
            .or(recorded_worktree_path);
        let artifact_path = self.run_artifact_path(&operation_id, run_id);
        let mut final_detail = Some(detail.to_owned());
        let mut failure_path = None;
        if let Err(error) = create_private_directory(&artifact_path) {
            append_detail(
                &mut final_detail,
                &format!("Its failure namespace could not be created: {error:#}"),
            );
        } else {
            failure_path = Some(artifact_path.clone());
            let failure_file = artifact_path.join("failure.txt");
            if let Err(error) = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&failure_file)
                .and_then(|mut file| file.write_all(detail.as_bytes()))
            {
                append_detail(
                    &mut final_detail,
                    &format!("Its failure detail could not be retained: {error}"),
                );
            }
        }

        let mut profile_path = None;
        if let Some(path) = worktree_path {
            match retain_run_artifacts(&path, &artifact_path) {
                Ok(retained) => profile_path = retained,
                Err(error) => append_detail(
                    &mut final_detail,
                    &format!("Its diagnostic artifacts could not be retained: {error:#}"),
                ),
            }
            if let Err(error) = self.retire_worktree(&path) {
                append_detail(
                    &mut final_detail,
                    &format!("Its isolated worktree could not be retired: {error:#}"),
                );
            }
        }
        if let Err(error) = self.cleanup_run_shared_state(run_id) {
            append_detail(
                &mut final_detail,
                &format!("Its private build cache could not be retired: {error:#}"),
            );
        }
        self.complete_run(
            run_id,
            outcome,
            exit_code,
            final_detail,
            profile_path,
            failure_path,
        )?;
        Ok(())
    }

    fn finish_operation(&self) -> Result<()> {
        self.mutate_status(|status| {
            ensure!(
                status
                    .runs
                    .iter()
                    .all(|run| run.phase == SoakRunPhase::Completed),
                "the flake soak cannot finish while a run is still queued or active"
            );
            status.phase = SoakOperationPhase::Completed;
            status.completed_unix_ms = Some(now_unix_ms());
            let failed = status
                .runs
                .iter()
                .filter(|run| run.outcome != Some(SoakRunOutcome::Passed))
                .count();
            status.detail = Some(if failed == 0 {
                format!(
                    "All {} Full Repository diagnostic runs passed.",
                    status.runs.len()
                )
            } else {
                format!(
                    "{failed} of {} Full Repository diagnostic runs did not pass.",
                    status.runs.len()
                )
            });
            Ok(())
        })?;
        Ok(())
    }

    fn finish_cancelled_runs(&self) -> Result<()> {
        let run_ids = {
            let state = self.lock_state()?;
            state
                .as_ref()
                .map(|status| {
                    status
                        .runs
                        .iter()
                        .filter(|run| run.phase != SoakRunPhase::Completed)
                        .map(|run| run.run_id.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let mut errors = Vec::new();
        for run_id in run_ids {
            if let Err(error) = self.fail_run_and_cleanup(
                &run_id,
                SoakRunOutcome::Cancelled,
                130,
                "Cancelled before this run completed.",
            ) {
                errors.push(format!("{}: {error:#}", run_id));
            }
        }
        ensure!(
            errors.is_empty(),
            "could not record every cancelled flake-soak run: {}",
            errors.join("; ")
        );
        self.mutate_status(|status| {
            ensure!(
                status
                    .runs
                    .iter()
                    .all(|run| run.phase == SoakRunPhase::Completed),
                "the cancelled flake soak still has an unfinished run"
            );
            status.phase = SoakOperationPhase::Completed;
            status.completed_unix_ms = Some(now_unix_ms());
            status.detail =
                Some("The flake soak was cancelled; every active process was reaped.".to_owned());
            Ok(())
        })?;
        Ok(())
    }

    fn finish_unfinished(
        &self,
        outcome: SoakRunOutcome,
        exit_code: i32,
        detail: &str,
    ) -> Result<()> {
        let run_ids = self
            .lock_state()?
            .as_ref()
            .map(|status| {
                status
                    .runs
                    .iter()
                    .filter(|run| run.phase != SoakRunPhase::Completed)
                    .map(|run| run.run_id.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut errors = Vec::new();
        for run_id in run_ids {
            if let Err(error) = self.fail_run_and_cleanup(&run_id, outcome, exit_code, detail) {
                errors.push(format!("{}: {error:#}", run_id));
            }
        }
        ensure!(
            errors.is_empty(),
            "could not record every unfinished flake-soak run: {}",
            errors.join("; ")
        );
        self.mutate_status(|status| {
            ensure!(
                status
                    .runs
                    .iter()
                    .all(|run| run.phase == SoakRunPhase::Completed),
                "the interrupted flake soak still has an unfinished run"
            );
            status.phase = SoakOperationPhase::Interrupted;
            status.completed_unix_ms = Some(now_unix_ms());
            status.detail = Some(detail.to_owned());
            Ok(())
        })?;
        Ok(())
    }

    fn recover_interrupted_operation(&self) -> Result<()> {
        let recovered = self.lock_state()?.clone();
        let Some(status) = recovered else {
            return Ok(());
        };
        if status.phase == SoakOperationPhase::AwaitingApproval || status.phase.terminal() {
            return Ok(());
        }
        let mut stop_errors = Vec::new();
        for run in &status.runs {
            if let (Some(pid), Some(start_ticks)) = (run.worker_pid, run.worker_start_ticks) {
                if let Err(error) = kill_recovered_worker(pid, start_ticks) {
                    stop_errors.push(format!("{}: {error:#}", run.run_id));
                }
            }
        }
        ensure!(
            stop_errors.is_empty(),
            "could not stop every retained flake-soak worker: {}",
            stop_errors.join("; ")
        );
        self.finish_unfinished(
            SoakRunOutcome::Interrupted,
            125,
            "The Mutator host restarted during this soak. Every unfinished run was marked interrupted and any matching worker was killed.",
        )
    }

    fn mutate_run(
        &self,
        run_id: &str,
        mutation: impl FnOnce(&mut SoakRunStatus) -> Result<()>,
    ) -> Result<SoakStatus> {
        self.mutate_status(|status| {
            let run = status
                .runs
                .iter_mut()
                .find(|run| run.run_id == run_id)
                .context("flake-soak run identity is not part of this operation")?;
            mutation(run)
        })
    }

    fn mutate_status(
        &self,
        mutation: impl FnOnce(&mut SoakStatus) -> Result<()>,
    ) -> Result<SoakStatus> {
        let mut state = self.lock_state()?;
        let status = state
            .as_mut()
            .context("no flake-soak operation is retained")?;
        let previous = status.clone();
        if let Err(error) = mutation(status) {
            *status = previous;
            return Err(error);
        }
        bound_status_details(status);
        status.revision = status.revision.wrapping_add(1).max(1);
        if let Err(error) = persist_soak_state(&self.state_path, status) {
            *status = previous;
            return Err(error);
        }
        let answer = status.clone();
        drop(state);
        self.changed.notify_all();
        crate::events::notify();
        Ok(answer)
    }

    fn lock_state(&self) -> Result<MutexGuard<'_, Option<SoakStatus>>> {
        self.state
            .lock()
            .map_err(|_| anyhow::anyhow!("flake-soak state lock was poisoned"))
    }

    fn retire_worktree(&self, path: &Path) -> Result<()> {
        remove_soak_worktree(&self.workspace.canonical_root, path)
    }

    fn join_finished_coordinator(&self) {
        if let Ok(mut coordinator) = self.coordinator.lock() {
            if coordinator
                .as_ref()
                .is_some_and(thread::JoinHandle::is_finished)
            {
                if let Some(handle) = coordinator.take() {
                    let _ = handle.join();
                }
            }
        }
    }

    fn run_artifact_path(&self, operation_id: &str, run_id: &str) -> PathBuf {
        self.workspace
            .path
            .join(".artifacts")
            .join(SOAK_ARTIFACT_DIRECTORY)
            .join(operation_id)
            .join(run_id)
    }

    fn run_worktree_path(&self, operation_id: &str, run_id: &str) -> Result<PathBuf> {
        ensure!(
            is_chat_identity(operation_id) && is_chat_identity(run_id),
            "flake-soak operation and run identities are invalid"
        );
        let storage = self
            .workspace
            .directory
            .parent()
            .context("requesting Mutator chat has no storage directory")?;
        Ok(storage.join(format!(
            "{SOAK_WORKTREE_PREFIX}-{}-{run_id}",
            &operation_id[..12]
        )))
    }

    fn place_member_storage(&self, mut workspace: ChatWorkspace) -> Result<ChatWorkspace> {
        use seeddesk_workflow::worktree_storage::artifacts::{ensure_directory, ChatStoreKind};
        let store = self.workspace.private_store(ChatStoreKind::Soak)?;
        let owner = ensure_directory(&store.join(&self.workspace.identity))?;
        let members = ensure_directory(&owner.join("members"))?;
        workspace.private_state_directory = ensure_directory(&members.join(&workspace.identity))?;
        workspace.build_proof_path = workspace
            .private_store(ChatStoreKind::Proof)?
            .join(&workspace.identity);
        workspace.vm_lab_path = workspace
            .private_store(ChatStoreKind::Lab)?
            .join(&workspace.identity);
        workspace.vm_baseline_path = workspace
            .private_store(ChatStoreKind::Baseline)?
            .join(&workspace.identity);
        Ok(workspace)
    }

    fn cleanup_run_shared_state(&self, run_id: &str) -> Result<()> {
        ensure!(
            is_chat_identity(run_id),
            "flake-soak run identity is invalid"
        );
        let shared = shared_seeddesk_state_directory(&self.workspace.common_git_directory)?;
        remove_chat_agent_cache(&shared, run_id, "flake-soak member build cache")?;
        let member = self
            .workspace
            .private_store(seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Soak)?
            .join(&self.workspace.identity)
            .join("members")
            .join(run_id);
        if seeddesk_workflow::worktree_storage::artifacts::validate_owned_path(&member)? {
            fs::remove_dir_all(&member).context("retire private flake-soak member storage")?;
        }
        for path in [
            self.workspace
                .common_git_directory
                .join("refs/heads/mutator")
                .join(run_id),
            self.workspace
                .common_git_directory
                .join("logs/refs/heads/mutator")
                .join(run_id),
        ] {
            remove_run_git_namespace(&path)?;
        }
        Ok(())
    }

    fn cleanup_previous_artifacts(&self, previous: Option<&SoakStatus>) -> Result<()> {
        let Some(previous) = previous else {
            return Ok(());
        };
        let mut errors = Vec::new();
        for run in &previous.runs {
            let path = self
                .run_worktree_path(&previous.operation_id, &run.run_id)
                .ok()
                .or_else(|| run.worktree_path.clone());
            if let Some(path) = path {
                if let Err(error) = self.retire_worktree(&path) {
                    errors.push(format!("{} worktree: {error:#}", run.run_id));
                }
            }
            if let Err(error) = self.cleanup_run_shared_state(&run.run_id) {
                errors.push(format!("{} private state: {error:#}", run.run_id));
            }
        }
        let path = self
            .workspace
            .path
            .join(".artifacts")
            .join(SOAK_ARTIFACT_DIRECTORY)
            .join(&previous.operation_id);
        if path.starts_with(
            self.workspace
                .path
                .join(".artifacts")
                .join(SOAK_ARTIFACT_DIRECTORY),
        ) {
            match fs::remove_dir_all(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => errors.push(format!("retained artifacts: {error}")),
            }
        }
        ensure!(
            errors.is_empty(),
            "could not retire the previous flake soak: {}",
            errors.join("; ")
        );
        Ok(())
    }
}

fn remove_run_git_namespace(path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect flake-soak Git namespace {}", path.display()))
        }
    };
    ensure!(
        metadata.is_dir()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == unsafe { libc::geteuid() },
        "flake-soak Git namespace {} is not an owned real directory",
        path.display()
    );
    // Removes the entire broker-generated UUID namespace (sandbox anchor plus Git synthetic
    // branch/reflog) because no other chat can legitimately own entries beneath it.
    fs::remove_dir_all(path)
        .with_context(|| format!("remove flake-soak Git namespace {}", path.display()))
}

pub fn soak_approval_digest(
    chat_identity: &str,
    operation_id: &str,
    requested_unix_ms: u64,
    profile_mode: &str,
    spec: &SoakSpec,
) -> String {
    let mut digest = Sha256::new();
    digest.update(SOAK_APPROVAL_DIGEST_DOMAIN);
    for field in [chat_identity, operation_id, &spec.source_commit] {
        digest.update(u64::try_from(field.len()).unwrap_or(u64::MAX).to_le_bytes());
        digest.update(field.as_bytes());
    }
    digest.update(requested_unix_ms.to_le_bytes());
    digest.update(u64::try_from(spec.runs).unwrap_or(u64::MAX).to_le_bytes());
    digest.update(spec.stagger_seconds.to_le_bytes());
    digest.update(
        u64::try_from(SOAK_MAX_CONCURRENT_RUNS)
            .unwrap_or(u64::MAX)
            .to_le_bytes(),
    );
    digest.update(
        u64::try_from(SOAK_CARGO_JOBS_PER_RUN)
            .unwrap_or(u64::MAX)
            .to_le_bytes(),
    );
    digest.update(
        u64::try_from(SOAK_TEST_THREADS_PER_RUN)
            .unwrap_or(u64::MAX)
            .to_le_bytes(),
    );
    digest.update(
        u64::try_from(profile_mode.len())
            .unwrap_or(u64::MAX)
            .to_le_bytes(),
    );
    digest.update(profile_mode.as_bytes());
    seeddesk_core::digest::hex(digest.finalize())
}

fn validate_soak_spec(spec: &SoakSpec) -> Result<()> {
    ensure!(
        spec.source_commit.len() == 40
            && spec
                .source_commit
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
        "source commit must be one exact 40-character lowercase hexadecimal object ID"
    );
    ensure!(
        (1..=SOAK_MAX_RUNS).contains(&spec.runs),
        "run count must be between 1 and {SOAK_MAX_RUNS}"
    );
    ensure!(
        spec.stagger_seconds <= SOAK_MAX_STAGGER_SECONDS,
        "stagger interval must be at most {SOAK_MAX_STAGGER_SECONDS} seconds"
    );
    Ok(())
}

fn resolve_exact_commit(repository: &Path, requested: &str) -> Result<()> {
    let mut command = seeddesk_agent_git::own_repository_git(repository)?;
    command
        .args(["rev-parse", "--verify"])
        .arg(format!("{requested}^{{commit}}"))
        .stdin(Stdio::null());
    let output = bounded_command_output(
        &mut command,
        "resolve flake-soak source commit",
        Duration::from_secs(10),
        4096,
    )?;
    ensure!(
        output.status.success(),
        "the requested source commit does not exist"
    );
    ensure!(
        String::from_utf8(output.stdout)?.trim() == requested,
        "the requested source does not resolve to that exact commit"
    );
    Ok(())
}

fn verify_exact_worktree(common: &Path, path: &Path, source_commit: &str) -> Result<()> {
    let git = crate::ChatGit::open_for_reading(common, path)?;
    let position = crate::WorkspacePosition::of(&git)?;
    ensure!(
        position.head_oid.as_deref() == Some(source_commit),
        "worktree HEAD moved away from the selected commit"
    );
    ensure!(
        !position.dirty,
        "worktree source contains tracked or unexpected untracked changes"
    );
    Ok(())
}

fn remove_soak_worktree(repository: &Path, path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let leaf = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    ensure!(
        leaf.starts_with(&format!("{SOAK_WORKTREE_PREFIX}-")),
        "refusing to remove a path that is not a flake-soak worktree"
    );
    let deadline =
        SOAK_WORKTREE_REMOVAL.deadline(crate::host_pressure::dilated(Duration::from_secs(10)));
    loop {
        let mut command = seeddesk_agent_git::own_repository_git(repository)?;
        command
            .args(["worktree", "remove", "--force"])
            .arg(path)
            .stdin(Stdio::null());
        let output = bounded_command_output(
            &mut command,
            "remove flake-soak worktree",
            Duration::from_secs(60),
            SOAK_COMMAND_OUTPUT_MAX_BYTES,
        )?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        // A cancelled run's last writer can create a file mid-deletion, causing "Directory not
        // empty"; once the run has exited, the retry removes it.
        if !stderr.contains("Directory not empty") || SOAK_WORKTREE_REMOVAL.expired(deadline) {
            bail!("Git could not remove {}: {}", path.display(), stderr.trim());
        }
    }
}

fn retain_run_artifacts(run_path: &Path, destination: &Path) -> Result<Option<PathBuf>> {
    // The run's sandboxes write its worktree, so each part is found through
    // held folders and moved only when it is a real directory: a link or
    // anything else there is never carried into the retained record.
    let run = crate::HeldDirectory::open(run_path, "soak worktree")?;
    let retained_record = crate::HeldDirectory::open(destination, "soak run record")?;
    let mut retained = false;
    // Every job a Full Repository run ran keeps its log, verdict and timings
    // there (`scripts/test_job_runner.py`).
    for (folder, name, target, what) in [
        (".artifacts/test-jobs", "runs", "jobs", "the job records"),
        (
            "tests/vm",
            "artifacts",
            "vm-failures",
            "VM failure artifacts",
        ),
    ] {
        match retained_part(&run, folder, name) {
            Ok(Some(source)) => {
                match retained_record.entry(target)? {
                    Some(crate::EntryKind::Directory) => retained_record.remove_tree(target)?,
                    Some(_) => retained_record.remove_file(target)?,
                    None => {}
                }
                source
                    .rename_to(name, &retained_record, target)
                    .with_context(|| {
                        format!("retain {what} at {}", destination.join(target).display())
                    })?;
                retained = true;
            }
            Ok(None) => {}
            Err(error) => {
                let _ = crate::diagnostic_line(format!(
                    "mutator_soak_artifacts_unretained part={target} reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }
    Ok(retained.then(|| destination.to_path_buf()))
}

/// The held folder of the run's `folder` that holds `name` as a real
/// directory, `None` when the run left none there, and an error when
/// anything else stands in the way.
fn retained_part(
    run: &crate::HeldDirectory,
    folder: &str,
    name: &str,
) -> Result<Option<crate::HeldDirectory>> {
    let mut held = None;
    for component in Path::new(folder).components() {
        let parent = held.as_ref().unwrap_or(run);
        if parent.entry(component.as_os_str())?.is_none() {
            return Ok(None);
        }
        held = Some(parent.child(component.as_os_str(), crate::Create::Never)?);
    }
    let held = held.context("a soak part lies below a folder")?;
    match held.entry(name)? {
        None => Ok(None),
        Some(crate::EntryKind::Directory) => Ok(Some(held)),
        Some(_) => Err(crate::in_the_way(&held.path().join(name))),
    }
}

fn append_detail(detail: &mut Option<String>, addition: &str) {
    match detail {
        Some(detail) => {
            detail.push(' ');
            detail.push_str(addition);
        }
        None => *detail = Some(addition.to_owned()),
    }
}

fn bound_status_details(status: &mut SoakStatus) {
    bound_status_detail(&mut status.detail);
    for run in &mut status.runs {
        bound_status_detail(&mut run.detail);
    }
}

fn bound_status_detail(detail: &mut Option<String>) {
    let Some(detail) = detail.as_mut() else {
        return;
    };
    if detail.len() <= SOAK_STATUS_DETAIL_MAX_BYTES {
        return;
    }
    let marker = "…";
    let mut boundary = SOAK_STATUS_DETAIL_MAX_BYTES.saturating_sub(marker.len());
    while !detail.is_char_boundary(boundary) {
        boundary = boundary.saturating_sub(1);
    }
    detail.truncate(boundary);
    detail.push_str(marker);
}

fn scheduled_launch_is_ready(
    elapsed: Duration,
    stagger_seconds: u64,
    zero_based_ordinal: usize,
    active_runs: usize,
) -> bool {
    active_runs < SOAK_MAX_CONCURRENT_RUNS
        && elapsed
            >= Duration::from_secs(
                stagger_seconds
                    .saturating_mul(u64::try_from(zero_based_ordinal).unwrap_or(u64::MAX)),
            )
}

fn normalized_exit_code(status: std::process::ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(125)
}

fn process_start_ticks(pid: u32) -> Result<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    seeddesk_core::session_control::process_start_ticks(&stat)
}

fn kill_recovered_worker(pid: u32, expected_start_ticks: u64) -> Result<()> {
    if process_start_ticks(pid).ok() != Some(expected_start_ticks) {
        return Ok(());
    }
    let comm = fs::read(format!("/proc/{pid}/comm")).unwrap_or_default();
    ensure!(
        matches!(
            comm.as_slice(),
            b"bwrap\n" | b"bwrap" | b"seeddeskctl\n" | b"seeddeskctl"
        ),
        "the retained flake-soak worker identity now names an unexpected process"
    );
    let process_group = i32::try_from(pid).context("flake-soak worker PID does not fit pid_t")?;
    // Validate the recovered identity again after pinning, and keep the handle
    // to wait for its exit. A pidfd does not itself protect a numeric group
    // signal from identity loss after that final check.
    kill_pinned_recovered_worker(
        expected_start_ticks,
        || seeddesk_wait::Process::pin(pid).context("watch the recovered flake-soak worker"),
        || process_start_ticks(pid).ok(),
        || {
            let killed = unsafe { libc::kill(-process_group, libc::SIGKILL) };
            if killed != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error).context("kill recovered flake-soak process group");
                }
            }
            Ok(())
        },
        |worker| {
            // A reparented worker may remain a zombie until its new parent
            // reaps it. Its pidfd still reports that the workload has ended.
            ensure!(
                worker
                    .wait(
                        &SOAK_WORKER_STOP
                            .within(crate::host_pressure::dilated(Duration::from_secs(10)))
                    )
                    .context("wait for the recovered flake-soak worker")?,
                "the recovered flake-soak worker did not stop after SIGKILL"
            );
            Ok(())
        },
    )
}

fn kill_pinned_recovered_worker<W>(
    expected_start_ticks: u64,
    pin: impl FnOnce() -> Result<Option<W>>,
    probe: impl FnOnce() -> Option<u64>,
    signal: impl FnOnce() -> Result<()>,
    wait: impl FnOnce(W) -> Result<()>,
) -> Result<()> {
    let Some(worker) = pin()? else {
        return Ok(());
    };
    if probe() != Some(expected_start_ticks) {
        return Ok(());
    }
    signal()?;
    wait(worker)
}

#[cfg(test)]
fn process_state(pid: u32) -> Option<u8> {
    let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let closing = stat.windows(2).rposition(|pair| pair == b") ")?;
    stat.get(closing + 2).copied()
}

fn read_trusted_load_sample() -> TrustedLoadSample {
    TrustedLoadSample {
        load_one_milli: fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|text| text.split_whitespace().next()?.parse::<f64>().ok())
            .map(|load| (load.max(0.0) * 1000.0).round() as u64),
        memory_available_bytes: fs::read_to_string("/proc/meminfo").ok().and_then(|text| {
            text.lines().find_map(|line| {
                let value = line
                    .strip_prefix("MemAvailable:")?
                    .split_whitespace()
                    .next()?;
                value.parse::<u64>().ok()?.checked_mul(1024)
            })
        }),
        cpu_pressure_some_total_usec: fs::read_to_string("/proc/pressure/cpu").ok().and_then(
            |text| {
                text.lines()
                    .find(|line| line.starts_with("some "))
                    .and_then(|line| {
                        line.split_whitespace()
                            .find_map(|field| field.strip_prefix("total=")?.parse::<u64>().ok())
                    })
            },
        ),
    }
}

fn create_private_directory(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700).recursive(true);
    match builder.create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).with_context(|| format!("create {}", path.display())),
    }
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "{} is not a real directory",
        path.display()
    );
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn persist_soak_state(path: &Path, status: &SoakStatus) -> Result<()> {
    let parent = path
        .parent()
        .context("flake-soak state path has no parent")?;
    create_private_directory(parent)?;
    let temporary = parent.join(format!(".state-{}.tmp", uuid::Uuid::new_v4().simple()));
    let bytes = serde_json::to_vec(status).context("encode flake-soak state")?;
    ensure!(
        bytes.len() <= SOAK_RESPONSE_MAX_BYTES,
        "flake-soak state exceeds its durable protocol limit"
    );
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn read_soak_state(path: &Path) -> Result<Option<SoakStatus>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    ensure!(
        bytes.len() <= SOAK_RESPONSE_MAX_BYTES,
        "retained flake-soak state is too large"
    );
    let state =
        serde_json::from_slice::<SoakStatus>(&bytes).context("decode retained flake-soak state")?;
    ensure!(
        state.schema == SOAK_STATE_SCHEMA,
        "unsupported retained flake-soak schema"
    );
    Ok(Some(state))
}

fn validate_restored_status(workspace: &ChatWorkspace, status: &SoakStatus) -> Result<()> {
    ensure!(
        status.chat_identity == workspace.identity,
        "retained flake-soak state belongs to another chat"
    );
    ensure!(
        is_chat_identity(&status.operation_id),
        "retained flake-soak operation identity is invalid"
    );
    validate_soak_spec(&status.spec)?;
    ensure!(status.revision > 0, "retained flake-soak revision is zero");
    ensure!(
        status.max_concurrent_runs == SOAK_MAX_CONCURRENT_RUNS
            && status.cargo_jobs_per_run == SOAK_CARGO_JOBS_PER_RUN
            && status.test_threads_per_run == SOAK_TEST_THREADS_PER_RUN
            && status.profile_mode == SOAK_PROFILE_MODE,
        "retained flake-soak resource limits do not match this broker"
    );
    ensure!(
        status.runs.len() == status.spec.runs,
        "retained flake-soak run list has the wrong length"
    );
    let storage = workspace
        .directory
        .parent()
        .context("requesting Mutator chat has no storage directory")?;
    let artifact_root = workspace
        .path
        .join(".artifacts")
        .join(SOAK_ARTIFACT_DIRECTORY)
        .join(&status.operation_id);
    let mut identities = std::collections::BTreeSet::new();
    for (index, run) in status.runs.iter().enumerate() {
        ensure!(
            is_chat_identity(&run.run_id) && identities.insert(run.run_id.clone()),
            "retained flake-soak run identity is invalid or repeated"
        );
        ensure!(
            run.ordinal == index + 1,
            "retained flake-soak run ordinals are not canonical"
        );
        let expected_worktree = storage.join(format!(
            "{SOAK_WORKTREE_PREFIX}-{}-{}",
            &status.operation_id[..12],
            run.run_id
        ));
        ensure!(
            run.worktree_path
                .as_ref()
                .is_none_or(|path| path == &expected_worktree),
            "retained flake-soak worktree path is not this run's isolated path"
        );
        let expected_artifacts = artifact_root.join(&run.run_id);
        for path in [
            run.profile_artifact_path.as_ref(),
            run.failure_artifact_path.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            ensure!(
                path == &expected_artifacts,
                "retained flake-soak artifact path is not this run's namespace"
            );
        }
        ensure!(
            (run.worker_pid.is_some() == run.worker_start_ticks.is_some()),
            "retained flake-soak worker identity is incomplete"
        );
        if run.phase == SoakRunPhase::Completed {
            ensure!(
                run.completed_unix_ms.is_some()
                    && run.outcome.is_some()
                    && (run.exit_code.is_some()
                        || run.outcome == Some(SoakRunOutcome::NotStartedDenied))
                    && run.worker_pid.is_none(),
                "retained completed flake-soak run is missing its terminal result"
            );
        } else {
            ensure!(
                run.completed_unix_ms.is_none() && run.exit_code.is_none() && run.outcome.is_none(),
                "retained unfinished flake-soak run carries a terminal result"
            );
        }
    }
    if status.phase.terminal() {
        ensure!(
            status.completed_unix_ms.is_some()
                && status
                    .runs
                    .iter()
                    .all(|run| run.phase == SoakRunPhase::Completed),
            "retained terminal flake soak has unfinished state"
        );
    }
    Ok(())
}

pub fn serve_soak_portal(
    listener: UnixListener,
    credential: String,
    controller: Arc<SoakController>,
    stop: Arc<seeddesk_wait::Flag>,
) {
    // Ending this loop ends the listener itself, so it refuses at once even
    // while a child another thread is forking still holds a copy of it.
    let listener = seeddesk_core::socket_end::EndOnDrop::new(listener);
    while !stop.is_raised() {
        match listener.accept() {
            Ok((stream, _)) => {
                if let Err(error) = handle_soak_connection(stream, &credential, &controller) {
                    let _ = crate::diagnostic_line(format!(
                        "mutator_soak_portal_failed reason={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let _ = crate::await_connection_or_stop(&*listener, &stop);
            }
            Err(_) if stop.is_raised() => return,
            Err(error) => {
                let _ = crate::diagnostic_line(format!(
                    "mutator_soak_portal_accept_failed reason={}\n",
                    serde_json::to_string(&error.to_string()).unwrap_or_default()
                ));
                return;
            }
        }
    }
}

fn handle_soak_connection(
    mut stream: UnixStream,
    credential: &str,
    controller: &Arc<SoakController>,
) -> Result<()> {
    ensure!(
        crate::unix_peer_uid(&stream)? == unsafe { libc::geteuid() },
        "flake-soak client has the wrong Unix user identity"
    );
    stream.set_read_timeout(Some(crate::host_pressure::dilated(
        BUILD_BROKER_REQUEST_TIMEOUT,
    )))?;
    let mut bytes = Vec::new();
    (&mut stream)
        .take((SOAK_REQUEST_MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= SOAK_REQUEST_MAX_BYTES,
        "flake-soak request exceeds its protocol limit"
    );
    let request =
        serde_json::from_slice::<SoakWireRequest>(&bytes).context("decode flake-soak request")?;
    ensure!(
        request.version == SOAK_PROTOCOL_VERSION,
        "flake-soak protocol version mismatch"
    );
    ensure!(
        constant_time_bytes_eq(request.credential.as_bytes(), credential.as_bytes()),
        "flake-soak request authentication failed"
    );
    let response = match request.command {
        SoakWireCommand::Request {
            source_commit,
            runs,
            stagger_seconds,
        } => controller
            .request(SoakSpec {
                source_commit,
                runs,
                stagger_seconds,
            })
            .map(|operation| SoakWireResponse::AwaitingApproval { operation }),
        SoakWireCommand::Status {
            operation_id,
            after_revision,
            wait_millis,
        } => controller
            .snapshot_wait(operation_id.as_deref(), after_revision, wait_millis)
            .map(|operation| SoakWireResponse::Snapshot { operation }),
        SoakWireCommand::Cancel { operation_id } => controller
            .cancel(&operation_id)
            .map(|operation| SoakWireResponse::CancellationRequested { operation }),
    }
    .unwrap_or_else(|error| SoakWireResponse::Rejected {
        reason: format!("{error:#}"),
    });
    let encoded = serde_json::to_vec(&response)?;
    ensure!(
        encoded.len() <= SOAK_RESPONSE_MAX_BYTES,
        "flake-soak response exceeds its protocol limit"
    );
    stream.set_write_timeout(Some(crate::host_pressure::dilated(
        BUILD_BROKER_REQUEST_TIMEOUT,
    )))?;
    stream.write_all(&encoded)?;
    Ok(())
}

pub fn run_soak_client_from_env(arguments: &[String]) -> Result<()> {
    let socket = PathBuf::from(
        std::env::var_os(SOAK_SOCKET_ENV).context("Mutator flake-soak portal is not set")?,
    );
    ensure!(
        socket.is_absolute(),
        "Mutator flake-soak portal is not absolute"
    );
    let credential =
        std::env::var(SOAK_CREDENTIAL_ENV).context("Mutator flake-soak credential is not set")?;
    validate_build_credential(&credential)?;
    match arguments {
        [command, source_commit, runs, stagger] if command == "request" => {
            let response = call_soak_portal(
                &socket,
                &credential,
                SoakWireCommand::Request {
                    source_commit: source_commit.clone(),
                    runs: runs.parse().context("run count is not an integer")?,
                    stagger_seconds: stagger.parse().context("stagger interval is not an integer number of seconds")?,
                },
            )?;
            print_soak_response(&response)?;
            if let SoakWireResponse::AwaitingApproval { operation } = response {
                eprintln!(
                    "A frozen Full Repository flake-soak card is awaiting the person's decision. Operation: {}",
                    operation.operation_id
                );
            }
            Ok(())
        }
        [command, operation_id] if command == "cancel" => {
            let response = call_soak_portal(
                &socket,
                &credential,
                SoakWireCommand::Cancel { operation_id: operation_id.clone() },
            )?;
            print_soak_response(&response)
        }
        args if args.first().map(String::as_str) == Some("status") => {
            let (operation_id, follow) = match args {
                [_] => (None, false),
                [_, flag] if flag == "--follow" => (None, true),
                [_, operation_id] => (Some(operation_id.clone()), false),
                [_, operation_id, flag] if flag == "--follow" => {
                    (Some(operation_id.clone()), true)
                }
                _ => bail!(
                    "usage: {SOAK_CLIENT_ARGUMENT} status [OPERATION] [--follow]"
                ),
            };
            let mut after_revision = None;
            loop {
                let response = call_soak_portal(
                    &socket,
                    &credential,
                    SoakWireCommand::Status {
                        operation_id: operation_id.clone(),
                        after_revision,
                        wait_millis: if follow { SOAK_STATUS_WAIT_MAX_MILLIS } else { 0 },
                    },
                )?;
                let Some(operation) = (match response {
                    SoakWireResponse::Snapshot { operation } => operation,
                    SoakWireResponse::Rejected { reason } => bail!("{reason}"),
                    _ => None,
                }) else {
                    print_soak_response(&SoakWireResponse::Snapshot { operation: None })?;
                    return Ok(());
                };
                if after_revision != Some(operation.revision) {
                    print_soak_response(&SoakWireResponse::Snapshot {
                        operation: Some(operation.clone()),
                    })?;
                }
                if !follow || operation.phase.terminal() {
                    return Ok(());
                }
                after_revision = Some(operation.revision);
            }
        }
        _ => bail!(
            "usage: {SOAK_CLIENT_ARGUMENT} request EXACT_COMMIT RUNS STAGGER_SECONDS | status [OPERATION] [--follow] | cancel OPERATION"
        ),
    }
}

fn call_soak_portal(
    socket: &Path,
    credential: &str,
    command: SoakWireCommand,
) -> Result<SoakWireResponse> {
    let request = serde_json::to_vec(&SoakWireRequest {
        version: SOAK_PROTOCOL_VERSION,
        credential: credential.to_owned(),
        command,
    })?;
    ensure!(
        request.len() <= SOAK_REQUEST_MAX_BYTES,
        "flake-soak request exceeds its protocol limit"
    );
    let mut stream = seeddesk_core::unix_socket::connect(socket).with_context(|| {
        format!(
            "connect to this chat's flake-soak portal at {}",
            socket.display()
        )
    })?;
    stream.set_write_timeout(Some(crate::host_pressure::dilated(
        BUILD_BROKER_REQUEST_TIMEOUT,
    )))?;
    stream.write_all(&request)?;
    stream.shutdown(std::net::Shutdown::Write)?;
    stream.set_read_timeout(Some(crate::host_pressure::dilated(Duration::from_millis(
        SOAK_STATUS_WAIT_MAX_MILLIS + 5_000,
    ))))?;
    let mut response = Vec::new();
    (&mut stream)
        .take((SOAK_RESPONSE_MAX_BYTES + 1) as u64)
        .read_to_end(&mut response)?;
    ensure!(
        response.len() <= SOAK_RESPONSE_MAX_BYTES,
        "flake-soak response exceeds its protocol limit"
    );
    serde_json::from_slice(&response).context("decode flake-soak response")
}

fn print_soak_response(response: &SoakWireResponse) -> Result<()> {
    match response {
        SoakWireResponse::Rejected { reason } => bail!("{reason}"),
        _ => println!("{}", serde_json::to_string(response)?),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::{
        commit_file, run_git, test_repository, AgentGitFixture, WorktreeMarkerGuard,
        TEST_LOADED_PROCESS_DEADLINE,
    };
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    /// Verifies symlinked runs or parent folders retain nothing, put no link in the record, and
    /// leave symlink targets untouched.
    #[test]
    fn a_soak_retains_no_link_its_run_left_in_place_of_a_part() {
        let temporary = tempfile::tempdir().unwrap();
        let run = temporary.path().join("run");
        let record = temporary.path().join("record");
        let outside = temporary.path().join("outside");
        fs::create_dir_all(run.join(".artifacts/test-jobs")).unwrap();
        fs::create_dir_all(run.join("tests")).unwrap();
        fs::create_dir_all(outside.join("runs")).unwrap();
        fs::create_dir(&record).unwrap();
        seeddesk_atomic_file::write(outside.join("runs/log"), "kept").unwrap();
        std::os::unix::fs::symlink(outside.join("runs"), run.join(".artifacts/test-jobs/runs"))
            .unwrap();
        std::os::unix::fs::symlink(&outside, run.join("tests/vm")).unwrap();
        assert_eq!(retain_run_artifacts(&run, &record).unwrap(), None);
        assert_eq!(fs::read_dir(&record).unwrap().count(), 0);
        assert_eq!(
            fs::read_to_string(outside.join("runs/log")).unwrap(),
            "kept"
        );
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);

        fs::remove_file(run.join(".artifacts/test-jobs/runs")).unwrap();
        fs::create_dir(run.join(".artifacts/test-jobs/runs")).unwrap();
        seeddesk_atomic_file::write(run.join(".artifacts/test-jobs/runs/log"), "job").unwrap();
        assert_eq!(
            retain_run_artifacts(&run, &record).unwrap(),
            Some(record.clone())
        );
        assert_eq!(fs::read_to_string(record.join("jobs/log")).unwrap(), "job");
        assert!(!run.join(".artifacts/test-jobs/runs").exists());
    }

    #[test]
    fn recovered_worker_signals_only_after_pinning_and_rechecking_identity() {
        use std::cell::RefCell;
        for (pinned, ticks, expected) in [
            (false, Some(7), vec!["pin"]),
            (true, None, vec!["pin", "probe"]),
            (true, Some(8), vec!["pin", "probe"]),
            (true, Some(7), vec!["pin", "probe", "signal", "wait"]),
        ] {
            let calls = RefCell::new(Vec::new());
            kill_pinned_recovered_worker(
                7,
                || {
                    calls.borrow_mut().push("pin");
                    Ok(pinned.then_some(()))
                },
                || {
                    calls.borrow_mut().push("probe");
                    ticks
                },
                || {
                    calls.borrow_mut().push("signal");
                    Ok(())
                },
                |()| {
                    calls.borrow_mut().push("wait");
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(calls.into_inner(), expected);
        }
    }

    fn wait_for_fixture_comm(
        child: &Child,
        expected: &[u8],
        mut on_pending: impl FnMut(),
    ) -> Result<()> {
        // Linux closes exec's inherited descriptors before updating comm, so
        // a successful spawn alone does not establish the recovery identity.
        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
        let pid = child.id();
        loop {
            let comm = fs::read(format!("/proc/{pid}/comm"))?;
            ensure!(
                process_state(pid).is_some_and(|state| state != b'Z'),
                "recovery fixture exited before establishing its process name"
            );
            if comm == expected {
                return Ok(());
            }
            ensure!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "recovery fixture never established its process name: {comm:?}"
            );
            on_pending();
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt the kernel announces a process taking its new name
            // at exec to nobody, and closes exec's inherited descriptors
            // before it does, so no descriptor's end can stand in for it
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn recovery_fixture_waits_for_exec_to_establish_its_process_name() {
        let mut child = SupervisedSoakChild::new(
            Command::new("/bin/sh")
                .args(["-c", "read -r ready; exec /usr/bin/sleep infinity"])
                .stdin(Stdio::piped())
                .process_group(0)
                .spawn()
                .unwrap(),
        );
        let mut release_exec = Some(child.child_mut().stdin.take().unwrap());
        let mut pending = 0;
        wait_for_fixture_comm(child.child(), b"sleep\n", || {
            pending += 1;
            // Hold exec until the readiness check has observed the old name.
            if let Some(mut release) = release_exec.take() {
                release.write_all(b"ready\n").unwrap();
            }
        })
        .unwrap();
        assert!(pending > 0);
        assert_eq!(
            fs::read(format!("/proc/{}/comm", child.child().id())).unwrap(),
            b"sleep\n"
        );
    }

    fn fake_soak_workspace(
        chat_id: u64,
        recipe_tail: &str,
        advance_after_selected_commit: bool,
    ) -> (tempfile::TempDir, ChatWorkspace, String) {
        let (temporary, repository) = test_repository();
        seeddesk_atomic_file::write(
            repository.join("Makefile"),
            format!(
                "test-all-profile:\n\t@mkdir -p .artifacts/test-jobs/runs/member\n\t@printf 'job\\n' >.artifacts/test-jobs/runs/member/summary\n\t@git rev-parse HEAD\n\t@printf 'mode=%s jobs=%s threads=%s run=%s\\n' \"$(PROFILE_MODE)\" \"$$CARGO_BUILD_JOBS\" \"$$RUST_TEST_THREADS\" \"$$SEEDDESK_FLAKE_SOAK_RUN\"\n{recipe_tail}" // atomic-write: exempt retained only after the fixture run exits
            ),
        )
        .unwrap();
        run_git(&repository, &["add", "Makefile"]);
        run_git(&repository, &["commit", "-q", "-m", "add fake soak gate"]);
        // Fixture setup uses the same direct Git boundary as run_git above;
        // the controller still validates the selected revision in its sandbox.
        let selected = Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert!(selected.status.success());
        let selected = String::from_utf8(selected.stdout)
            .unwrap()
            .trim()
            .to_owned();
        if advance_after_selected_commit {
            seeddesk_atomic_file::write(repository.join("later"), "later source\n").unwrap();
            run_git(&repository, &["add", "later"]);
            run_git(&repository, &["commit", "-q", "-m", "advance source"]);
        }
        let workspace = ChatWorkspace::create(&repository, chat_id).unwrap();
        (temporary, workspace, selected)
    }

    fn wait_for_operation(
        controller: &SoakController,
        operation_id: &str,
        condition: impl Fn(&SoakStatus) -> bool,
    ) -> SoakStatus {
        // Uses at least 120s because worktree creation, worker launch, and retirement can wait >20s
        // for CPU/I/O under full-gate load; this is a test guard, not an operation SLA.
        let deadline = seeddesk_test_seal::hang_guard::deadline(
            TEST_LOADED_PROCESS_DEADLINE.max(Duration::from_secs(120)),
        );
        let mut revision = None;
        loop {
            let status = controller
                .snapshot_wait(Some(operation_id), revision, 100)
                .unwrap()
                .unwrap();
            if condition(&status) {
                return status;
            }
            if seeddesk_test_seal::hang_guard::passed(deadline) {
                // Reap the worker before the fixture's temporary repository
                // disappears, including the member that waits for cancellation.
                controller.shutdown();
                panic!("timed out waiting for flake-soak status: {status:?}");
            }
            revision = Some(status.revision);
        }
    }

    fn open_controller(workspace: ChatWorkspace, chat_id: u64) -> Arc<SoakController> {
        SoakController::open(
            workspace,
            chat_id,
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        )
        .unwrap()
    }

    #[test]
    fn approval_digest_binds_every_authorized_and_resource_field() {
        let spec = SoakSpec {
            source_commit: "a".repeat(40),
            runs: 3,
            stagger_seconds: 17,
        };
        let digest = soak_approval_digest(
            &"b".repeat(32),
            &"c".repeat(32),
            41,
            SOAK_PROFILE_MODE,
            &spec,
        );
        let mut changed = spec.clone();
        changed.runs += 1;
        assert_ne!(
            digest,
            soak_approval_digest(
                &"b".repeat(32),
                &"c".repeat(32),
                41,
                SOAK_PROFILE_MODE,
                &changed,
            )
        );
        changed = spec.clone();
        changed.stagger_seconds += 1;
        assert_ne!(
            digest,
            soak_approval_digest(
                &"b".repeat(32),
                &"c".repeat(32),
                41,
                SOAK_PROFILE_MODE,
                &changed,
            )
        );
        changed = spec.clone();
        changed.source_commit.replace_range(..1, "d");
        assert_ne!(
            digest,
            soak_approval_digest(
                &"b".repeat(32),
                &"c".repeat(32),
                41,
                SOAK_PROFILE_MODE,
                &changed,
            )
        );
        assert_ne!(
            digest,
            soak_approval_digest(
                &"e".repeat(32),
                &"c".repeat(32),
                41,
                SOAK_PROFILE_MODE,
                &spec,
            )
        );
        assert_ne!(
            digest,
            soak_approval_digest(
                &"b".repeat(32),
                &"f".repeat(32),
                41,
                SOAK_PROFILE_MODE,
                &spec,
            )
        );
        assert_ne!(
            digest,
            soak_approval_digest(
                &"b".repeat(32),
                &"c".repeat(32),
                42,
                SOAK_PROFILE_MODE,
                &spec,
            )
        );
        assert_ne!(
            digest,
            soak_approval_digest(&"b".repeat(32), &"c".repeat(32), 41, "heavy", &spec)
        );
    }

    #[test]
    fn request_bounds_are_explicit() {
        for runs in [1, SOAK_MAX_RUNS] {
            validate_soak_spec(&SoakSpec {
                source_commit: "a".repeat(40),
                runs,
                stagger_seconds: SOAK_MAX_STAGGER_SECONDS,
            })
            .unwrap();
        }
        assert!(validate_soak_spec(&SoakSpec {
            source_commit: "a".repeat(40),
            runs: 0,
            stagger_seconds: 0,
        })
        .is_err());
        assert!(validate_soak_spec(&SoakSpec {
            source_commit: "A".repeat(40),
            runs: 1,
            stagger_seconds: 0,
        })
        .is_err());
        assert!(validate_soak_spec(&SoakSpec {
            source_commit: "a".repeat(40),
            runs: SOAK_MAX_RUNS + 1,
            stagger_seconds: 0,
        })
        .is_err());
        assert!(validate_soak_spec(&SoakSpec {
            source_commit: "a".repeat(40),
            runs: 1,
            stagger_seconds: SOAK_MAX_STAGGER_SECONDS + 1,
        })
        .is_err());
        assert_eq!(SOAK_MAX_CONCURRENT_RUNS, 2);
        assert_eq!(SOAK_CARGO_JOBS_PER_RUN, 2);
        assert_eq!(SOAK_TEST_THREADS_PER_RUN, 2);
    }

    #[test]
    fn scheduler_enforces_stagger_and_concurrency_independently() {
        assert!(scheduled_launch_is_ready(Duration::ZERO, 7, 0, 0));
        assert!(!scheduled_launch_is_ready(Duration::from_secs(6), 7, 1, 0));
        assert!(scheduled_launch_is_ready(Duration::from_secs(7), 7, 1, 1));
        assert!(!scheduled_launch_is_ready(
            Duration::from_secs(70),
            7,
            4,
            SOAK_MAX_CONCURRENT_RUNS
        ));
    }

    #[test]
    fn trusted_load_aggregation_keeps_peak_and_minimum() {
        let mut load = TrustedLoadMeasurements::default();
        load.observe(TrustedLoadSample {
            load_one_milli: Some(1200),
            memory_available_bytes: Some(9000),
            cpu_pressure_some_total_usec: Some(40),
        });
        load.observe(TrustedLoadSample {
            load_one_milli: Some(800),
            memory_available_bytes: Some(7000),
            cpu_pressure_some_total_usec: Some(55),
        });
        assert_eq!(load.samples, 2);
        assert_eq!(load.load_one_milli_latest, Some(800));
        assert_eq!(load.load_one_milli_peak, Some(1200));
        assert_eq!(load.memory_available_bytes_min, Some(7000));
        assert_eq!(load.cpu_pressure_some_total_usec_first, Some(40));
        assert_eq!(load.cpu_pressure_some_total_usec_latest, Some(55));
    }

    #[test]
    fn durable_status_bounds_error_detail_without_breaking_utf8() {
        let mut detail = Some("é".repeat(SOAK_STATUS_DETAIL_MAX_BYTES));
        bound_status_detail(&mut detail);
        let detail = detail.unwrap();
        assert!(detail.len() <= SOAK_STATUS_DETAIL_MAX_BYTES);
        assert!(detail.ends_with('…'));
    }

    #[test]
    fn unauthenticated_request_cannot_create_a_permission_card() {
        let (_temporary, workspace, selected) = fake_soak_workspace(2101, "", false);
        let controller = open_controller(workspace, 2101);
        let (server, mut client) = UnixStream::pair().unwrap();
        let request = serde_json::to_vec(&SoakWireRequest {
            version: SOAK_PROTOCOL_VERSION,
            credential: "0".repeat(32),
            command: SoakWireCommand::Request {
                source_commit: selected,
                runs: 1,
                stagger_seconds: 0,
            },
        })
        .unwrap();
        let server_controller = Arc::clone(&controller);
        let worker = thread::spawn(move || {
            handle_soak_connection(server, &"1".repeat(32), &server_controller)
        });
        client.write_all(&request).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        assert!(worker.join().unwrap().is_err());
        assert!(controller.snapshot_wait(None, None, 0).unwrap().is_none());
        controller.shutdown();
    }

    #[test]
    fn denial_starts_nothing_and_cannot_be_replayed_as_approval() {
        let (_temporary, workspace, selected) = fake_soak_workspace(2102, "", false);
        let controller = open_controller(workspace.clone(), 2102);
        let requested = controller
            .request(SoakSpec {
                source_commit: selected,
                runs: 2,
                stagger_seconds: 0,
            })
            .unwrap();
        assert_eq!(requested.phase, SoakOperationPhase::AwaitingApproval);
        assert!(requested.runs.iter().all(|run| run.worktree_path.is_none()));
        let denied = controller.deny(&requested.operation_id).unwrap();
        assert_eq!(denied.phase, SoakOperationPhase::Denied);
        assert!(denied.runs.iter().all(|run| {
            run.outcome == Some(SoakRunOutcome::NotStartedDenied) && run.exit_code.is_none()
        }));
        assert!(controller.approve(&requested.operation_id).is_err());
        assert!(!workspace.path.join(".artifacts/flake-soak").exists());
        controller.shutdown();
    }

    #[test]
    fn disconnected_host_stop_withdraws_the_durable_soak_card_without_starting_runs() {
        let (_temporary, workspace, selected) = fake_soak_workspace(2110, "", false);
        let store = crate::ChatStore::open(&workspace.canonical_root).unwrap();
        let controller = open_controller(workspace.clone(), 2110);
        let requested = controller
            .request(SoakSpec {
                source_commit: selected,
                runs: 2,
                stagger_seconds: 0,
            })
            .unwrap();
        drop(controller);
        let _claim = store
            .claim_chat_quiescence(&workspace.identity)
            .unwrap()
            .unwrap();
        withdraw_stopped_chat_soak(
            store.shared_state_directory.parent().unwrap(),
            &workspace.identity,
        )
        .unwrap();
        let reopened = open_controller(workspace, 2110);
        let status = reopened.snapshot_wait(None, None, 0).unwrap().unwrap();
        assert_eq!(status.operation_id, requested.operation_id);
        assert_eq!(status.phase, SoakOperationPhase::Denied);
        assert!(status.runs.iter().all(|run| run.worktree_path.is_none()
            && run.outcome == Some(SoakRunOutcome::NotStartedDenied)));
        assert!(reopened.pending_consent().is_none());
        assert!(reopened.approve(&requested.operation_id).is_err());
        reopened.shutdown();
    }

    #[test]
    fn approval_cannot_overlap_an_existing_brokered_operation() {
        let (_temporary, workspace, selected) = fake_soak_workspace(2107, "", false);
        let active = Arc::new(std::sync::atomic::AtomicUsize::new(1));
        let controller = SoakController::open(workspace, 2107, Arc::clone(&active)).unwrap();
        let requested = controller
            .request(SoakSpec {
                source_commit: selected,
                runs: 1,
                stagger_seconds: 0,
            })
            .unwrap();
        assert!(controller.approve(&requested.operation_id).is_err());
        let unchanged = controller.snapshot_wait(None, None, 0).unwrap().unwrap();
        assert_eq!(unchanged.phase, SoakOperationPhase::AwaitingApproval);
        assert!(unchanged.runs[0].worktree_path.is_none());
        active.store(0, Ordering::Release);
        controller.deny(&requested.operation_id).unwrap();
        controller.shutdown();
    }

    #[test]
    fn approved_run_uses_exact_commit_and_has_no_acceptance_side_effect() {
        let (_temporary, workspace, selected) = fake_soak_workspace(2103, "", true);
        create_private_directory(&workspace.build_proof_path).unwrap();
        let acceptance_sentinel = workspace.build_proof_path.join("preexisting-proof");
        seeddesk_atomic_file::write(
            &acceptance_sentinel,
            b"must remain byte-for-byte untouched\n",
        )
        .unwrap();
        let controller = open_controller(workspace.clone(), 2103);
        let requested = controller
            .request(SoakSpec {
                source_commit: selected.clone(),
                runs: 1,
                stagger_seconds: 0,
            })
            .unwrap();
        assert!(controller.approve(&"f".repeat(32)).is_err());
        controller.approve(&requested.operation_id).unwrap();
        let finished = wait_for_operation(&controller, &requested.operation_id, |status| {
            status.phase.terminal()
        });
        controller.shutdown();

        assert_eq!(finished.phase, SoakOperationPhase::Completed);
        let run = &finished.runs[0];
        assert_eq!(run.phase, SoakRunPhase::Completed);
        assert_eq!(run.outcome, Some(SoakRunOutcome::Passed), "{run:?}");
        assert_eq!(run.exit_code, Some(0));
        assert!(run.load.samples > 0);
        let artifacts = run.profile_artifact_path.as_ref().unwrap();
        let log = fs::read_to_string(artifacts.join("broker.log")).unwrap();
        assert!(log.contains(&selected), "{log}");
        assert!(log.contains("mode=light jobs=2 threads=2"), "{log}");
        assert!(artifacts.join("jobs/member/summary").is_file());
        assert!(run.failure_artifact_path.is_none());
        assert!(!run.worktree_path.as_ref().unwrap().exists());
        let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
        assert!(!shared
            .join(crate::AGENT_CACHE_STORE_DIRECTORY_NAME)
            .join(&run.run_id)
            .exists());
        assert!(!workspace
            .common_git_directory
            .join("refs/heads/mutator")
            .join(&run.run_id)
            .exists());
        assert_eq!(
            fs::read(&acceptance_sentinel).unwrap(),
            b"must remain byte-for-byte untouched\n",
            "the diagnostic may neither write nor clear an acceptance namespace"
        );
        assert!(!workspace.vm_lab_path.exists());
    }

    #[test]
    fn failed_run_reports_exit_load_and_retained_failure_namespace() {
        let (_temporary, workspace, selected) = fake_soak_workspace(2104, "\t@exit 7\n", false);
        let controller = open_controller(workspace.clone(), 2104);
        let requested = controller
            .request(SoakSpec {
                source_commit: selected,
                runs: 1,
                stagger_seconds: 0,
            })
            .unwrap();
        controller.approve(&requested.operation_id).unwrap();
        let finished = wait_for_operation(&controller, &requested.operation_id, |status| {
            status.phase.terminal()
        });
        controller.shutdown();

        let run = &finished.runs[0];
        assert_eq!(run.phase, SoakRunPhase::Completed);
        assert_eq!(run.outcome, Some(SoakRunOutcome::Failed), "{run:?}");
        assert!(run.exit_code.is_some_and(|code| code != 0));
        assert!(run.load.samples > 0);
        let failure = run.failure_artifact_path.as_ref().unwrap();
        assert!(failure.join("broker.log").is_file());
        assert!(failure.join("jobs/member/summary").is_file());
        assert!(!run.worktree_path.as_ref().unwrap().exists());
        assert!(!workspace.build_proof_path.exists());
    }

    #[test]
    fn cancellation_reaps_an_active_member_and_finishes_every_run() {
        let (_temporary, workspace, selected) =
            fake_soak_workspace(2105, "\t@while :; do /usr/bin/sleep 1; done\n", false);
        let controller = open_controller(workspace, 2105);
        let requested = controller
            .request(SoakSpec {
                source_commit: selected,
                runs: 2,
                stagger_seconds: 0,
            })
            .unwrap();
        controller.approve(&requested.operation_id).unwrap();
        let active = wait_for_operation(&controller, &requested.operation_id, |status| {
            status
                .runs
                .iter()
                .any(|run| run.phase == SoakRunPhase::Active)
        });
        assert!(
            active
                .runs
                .iter()
                .filter(|run| run.phase == SoakRunPhase::Active)
                .count()
                <= SOAK_MAX_CONCURRENT_RUNS
        );
        let cancelling = controller.cancel(&requested.operation_id).unwrap();
        assert_eq!(cancelling.phase, SoakOperationPhase::Cancelling);
        let finished = wait_for_operation(&controller, &requested.operation_id, |status| {
            status.phase.terminal()
        });
        controller.shutdown();
        assert!(finished.cancellation_requested);
        assert!(finished
            .runs
            .iter()
            .all(|run| run.phase == SoakRunPhase::Completed));
        assert!(finished.runs.iter().all(|run| {
            matches!(
                run.outcome,
                Some(SoakRunOutcome::Cancelled | SoakRunOutcome::Failed)
            )
        }));
        for run in &finished.runs {
            assert!(
                run.worktree_path.as_ref().is_none_or(|path| !path.exists()),
                "run {} kept its worktree: {:?}",
                run.run_id,
                run.detail
            );
        }
    }

    #[test]
    fn worktree_retirement_waits_its_turn_at_git_worktree_administration() {
        // Git enumerates all linked worktrees during removal and fails ("failed to read
        // .../commondir" or "Invalid path") if a concurrent removal deletes a sibling entry, which
        // caused cancellation_reaps_an_active_member_and_finishes_every_run to flake under full
        // gate.
        let (temporary, workspace, selected) = fake_soak_workspace(2109, "", false);
        let path = temporary
            .path()
            .join(format!("{SOAK_WORKTREE_PREFIX}-waits-its-turn"));
        run_git(
            &workspace.canonical_root,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                path.to_str().unwrap(),
                &selected,
            ],
        );
        let controller = open_controller(workspace, 2109);

        let common = crate::checkout_git_stdout(
            &controller.workspace.canonical_root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            "resolve common Git directory",
        )
        .unwrap();
        let administration = seeddesk_core::lock_diagnostics::git_worktree_administration_lock(
            Path::new(common.trim()),
        )
        .unwrap();
        let (starting, started) = crate::events::mpsc::channel();
        let retiring = {
            let controller = Arc::clone(&controller);
            let path = path.clone();
            thread::spawn(move || {
                starting.send(()).unwrap();
                controller.retire_worktree(&path)
            })
        };
        started.recv().unwrap();
        assert!(path.exists());

        drop(administration);
        retiring.join().unwrap().unwrap();
        assert!(!path.exists());
        controller.shutdown();
    }

    #[test]
    fn restart_recovery_retires_even_an_unrecorded_derived_worktree() {
        let (_temporary, workspace, selected) = fake_soak_workspace(2106, "", false);
        let controller = open_controller(workspace.clone(), 2106);
        let requested = controller
            .request(SoakSpec {
                source_commit: selected.clone(),
                runs: 1,
                stagger_seconds: 0,
            })
            .unwrap();
        controller
            .mutate_status(|status| {
                status.phase = SoakOperationPhase::Preparing;
                status.approved_unix_ms = Some(now_unix_ms());
                Ok(())
            })
            .unwrap();
        let run_id = requested.runs[0].run_id.clone();
        let prepared = controller
            .prepare_run_worktree(&requested.operation_id, &run_id, &selected)
            .unwrap();
        let prepared_path = prepared.path;
        assert!(prepared_path.exists());
        drop(controller);

        let restored = open_controller(workspace, 2106);
        let status = restored.snapshot_wait(None, None, 0).unwrap().unwrap();
        assert_eq!(status.phase, SoakOperationPhase::Interrupted);
        assert_eq!(status.runs[0].outcome, Some(SoakRunOutcome::Interrupted));
        assert!(!prepared_path.exists());
        assert!(status.runs[0]
            .failure_artifact_path
            .as_ref()
            .is_some_and(|path| path.join("failure.txt").is_file()));
        restored.shutdown();
    }

    #[test]
    fn restart_recovery_kills_a_matching_active_worker_group() {
        let (temporary, workspace, selected) = fake_soak_workspace(2108, "", false);
        let controller = open_controller(workspace.clone(), 2108);
        let requested = controller
            .request(SoakSpec {
                source_commit: selected.clone(),
                runs: 1,
                stagger_seconds: 0,
            })
            .unwrap();
        let run_id = requested.runs[0].run_id.clone();
        let prepared = controller
            .prepare_run_worktree(&requested.operation_id, &run_id, &selected)
            .unwrap();
        let prepared_path = prepared.path;

        // Written by a child process, so no fork of this one can hold the
        // fixture open for writing and make its exec fail with ETXTBSY.
        let launcher = temporary.path().join("bwrap");
        seeddesk_test_seal::descriptors::write_executable(
            &launcher,
            &fs::read("/usr/bin/sleep").unwrap(),
        )
        .unwrap();
        let mut child = SupervisedSoakChild::new(
            Command::new(&launcher)
                .arg("infinity")
                .process_group(0)
                .spawn()
                .unwrap(),
        );
        wait_for_fixture_comm(child.child(), b"bwrap\n", || {}).unwrap();
        let pid = child.child().id();
        let start_ticks = process_start_ticks(pid).unwrap();
        controller
            .mutate_status(|status| {
                status.phase = SoakOperationPhase::Running;
                status.approved_unix_ms = Some(now_unix_ms());
                let run = &mut status.runs[0];
                run.phase = SoakRunPhase::Active;
                run.started_unix_ms = Some(now_unix_ms());
                run.worktree_path = Some(prepared_path.clone());
                run.worker_pid = Some(pid);
                run.worker_start_ticks = Some(start_ticks);
                Ok(())
            })
            .unwrap();
        drop(controller);

        let restored = match SoakController::open(workspace, 2108, Arc::new(AtomicUsize::new(0))) {
            Ok(restored) => restored,
            Err(error) => {
                panic!("restart recovery failed: {error:#}");
            }
        };
        let child_status = child.child_mut().wait().unwrap();
        child.take_reaped();
        assert!(!child_status.success());
        assert!(process_start_ticks(pid).is_err());
        let status = restored.snapshot_wait(None, None, 0).unwrap().unwrap();
        assert_eq!(status.phase, SoakOperationPhase::Interrupted);
        assert_eq!(status.runs[0].outcome, Some(SoakRunOutcome::Interrupted));
        assert!(status.runs[0].worker_pid.is_none());
        assert!(!prepared_path.exists());
        restored.shutdown();
    }

    #[test]
    fn verify_exact_worktree_checks_cleanliness_head_and_ignores_markers() {
        let (temporary, workspace, selected) = fake_soak_workspace(2112, "", false);
        let common = workspace.common_git_directory.clone();
        let run_wt = temporary.path().join("flake-soak-check");
        run_git(
            &workspace.canonical_root,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                run_wt.to_str().unwrap(),
                &selected,
            ],
        );

        // Clean detached worktree at the selected commit is accepted.
        verify_exact_worktree(&common, &run_wt, &selected).unwrap();

        // Untracked file is refused.
        seeddesk_atomic_file::write(run_wt.join("stray.txt"), "untracked\n").unwrap();
        let untracked_err = verify_exact_worktree(&common, &run_wt, &selected)
            .unwrap_err()
            .to_string();
        assert!(
            untracked_err.contains("tracked or unexpected untracked changes"),
            "{untracked_err}"
        );
        fs::remove_file(run_wt.join("stray.txt")).unwrap();
        verify_exact_worktree(&common, &run_wt, &selected).unwrap();

        // Tracked change is refused.
        let tracked = run_wt.join("crates/seeddesk-desktop/src/main.rs");
        let original = fs::read(&tracked).unwrap();
        seeddesk_atomic_file::write(&tracked, b"fn main() { /* edited */ }\n").unwrap();
        let tracked_err = verify_exact_worktree(&common, &run_wt, &selected)
            .unwrap_err()
            .to_string();
        assert!(
            tracked_err.contains("tracked or unexpected untracked changes"),
            "{tracked_err}"
        );
        seeddesk_atomic_file::write(&tracked, &original).unwrap();
        verify_exact_worktree(&common, &run_wt, &selected).unwrap();

        // Moved HEAD is refused.
        commit_file(&run_wt, "moved.txt", "new commit\n", "move head");
        let moved_err = verify_exact_worktree(&common, &run_wt, &selected)
            .unwrap_err()
            .to_string();
        assert!(
            moved_err.contains("worktree HEAD moved away"),
            "{moved_err}"
        );

        // Shape 1: fixture worktree with a staged/committed nested repo holding markers.
        let fixture = AgentGitFixture::new();
        verify_exact_worktree(&fixture.common, &fixture.worktree, &fixture.head).unwrap();
        fixture.assert_no_marker("verify_exact_worktree with nested repo");

        // Shape 2: worktree .git replaced to point to a rogue repository with markers.
        let guard = WorktreeMarkerGuard::new();
        let rogue = guard.make_rogue_repo("rogue-soak");
        guard.replace_pointer(&fixture.worktree, &rogue);
        assert!(verify_exact_worktree(&fixture.common, &fixture.worktree, &fixture.head).is_err());
        guard.assert_no_marker("verify_exact_worktree with replaced .git");
        fixture.assert_no_marker("verify_exact_worktree fixture with replaced .git");
    }
}

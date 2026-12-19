//! Broker state, active attempts, and lifecycle events.

use crate::canon_color;
use crate::finished_gate_jobs_label;
use crate::gate::artifacts::protected::ProtectedArtifactDirectory;
use crate::gate::artifacts::types::{
    app_artifact_hard_limit_label, AppArtifactSizeAdvisory, BuildReceipt, VmLabReceipt,
};
use crate::gate::output_log::GateOutputLog;
use crate::gate::retain_output_tail;
use crate::gate_elapsed_label;
use crate::gate_failed_accent;
use crate::gate_failed_bubble_color;
use crate::gate_running_accent_color;
use crate::gate_running_bubble_color;
use crate::gate_succeeded_bubble_color;
use crate::gate_warning_accent_color;
use crate::gate_warning_bubble_color;
use crate::now_unix_ms;
use crate::vm_bridge;
use crate::vm_controller;
use crate::AgentModel;
use crate::ChatStore;
use crate::ChatWorkspace;
use crate::Color;
use crate::DiagnosticPortalRequest;
use crate::PicturePortalRequest;
use crate::PrepareChatPortalRequest;
use crate::SoakController;
use crate::TranscriptRecord;
use anyhow::{ensure, Context, Result};
use seeddesk_core::application_performance_protocol::ApplicationProcessRole;
use seeddesk_core::desktop_observation::ObservedProcess;
use seeddesk_core::repository_apps::PreviewScope;
use seeddesk_workflow::live_gate::GateJobCounts;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

/// The gate is holding its slot and doing the work.
pub(super) const GATE_PHASE_RUNNING: &str = "running";
/// The phases of an attempt whose sandbox has ended, in order: the broker is
/// recording its result, so no gate process is left to observe.
pub(super) const GATE_PHASE_CLEANING: &str = "cleaning stopped VM inputs";
pub(super) const GATE_PHASE_VALIDATING: &str = "validating output";
pub(super) const GATE_PHASE_FINALIZING: &str = "finalizing";
pub(super) const GATE_FINISHING_PHASES: [&str; 3] = [
    GATE_PHASE_CLEANING,
    GATE_PHASE_VALIDATING,
    GATE_PHASE_FINALIZING,
];
/// The gate has started but is waiting in `SDScheduler` before its first job starts.
pub(super) const GATE_PHASE_QUEUED: &str = "queued";

pub const AUTHORITATIVE_GATE_NOTICE_PREFIX: &str = "authoritative-gate:";
/// Bound for 64 start/finish pairs if transcript recovery is delayed (host normally retires starts
/// on wake). When full, new requests are refused before starting rather than running unreported
/// work.
pub const MAX_PENDING_GATE_LIFECYCLE_EVENTS: usize = 128;
/// Finished attempt verdicts retained beside `last_finished` so a parked
/// attempt's verdict is never overwritten by later attempts finishing before
/// the parked turn ends.
const MAX_RETAINED_COMPLETIONS: usize = 16;
#[derive(Clone, Debug)]
pub struct BuildBrokerAccess {
    pub socket_path: PathBuf,
    pub credential: String,
    pub diagnostic_socket_path: PathBuf,
    pub diagnostic_credential: String,
    pub soak_socket_path: PathBuf,
    pub soak_credential: String,
    pub prepare_chat_socket_path: PathBuf,
    pub prepare_chat_credential: String,
    pub picture_socket_path: PathBuf,
    pub picture_credential: String,
    /// The chat-scoped VM capability. Only the declared MCP tools cross it,
    /// and lifecycle calls can replace a disposable guest only beneath the
    /// human grant. Nothing here can create, retain, or reacquire that grant.
    pub vm_socket_path: PathBuf,
    pub vm_credential: String,
    pub client_source: PathBuf,
    pub client_path: PathBuf,
}

impl BuildBrokerAccess {
    /// Declares this chat's MCP server using the shared trusted read-only Mutator executable so
    /// providers need nothing SeedDesk-specific on PATH and the proxy grants only the declared
    /// tools.
    pub fn mcp_bridge(
        &self,
        model: AgentModel,
        roles: crate::ToolRoles,
        coordinator_models: &[String],
    ) -> vm_bridge::McpBridgeDeclaration {
        let (client_path, vm_socket_path) = if roles.quarantine.is_some() {
            (
                Path::new(vm_bridge::QUARANTINE_PINNED_BIN_PATH),
                Path::new(vm_bridge::QUARANTINE_MCP_SOCKET_PATH),
            )
        } else {
            (self.client_path.as_path(), self.vm_socket_path.as_path())
        };
        let declaration = vm_bridge::McpBridgeDeclaration::new(
            client_path,
            vm_socket_path,
            &self.vm_credential,
            &self.prepare_chat_socket_path,
            &self.prepare_chat_credential,
            model,
            roles,
        )
        .with_coordinator_models(coordinator_models);
        // A host a hosted headless window started is the test executable,
        // and so is its mounted client, which cannot take the bridge's own
        // argument: the harness points the declaration at its bridge role.
        #[cfg(any(test, feature = "test-support"))]
        let declaration = crate::hosted_hooks::bridge_through_test_role(declaration);
        declaration
    }
}

pub struct ChatBuildBroker {
    pub access: BuildBrokerAccess,
    pub build_state: Arc<Mutex<BrokerBuildState>>,
    pub active_builds: Arc<AtomicUsize>,
    pub(super) stop: Arc<seeddesk_wait::Flag>,
    pub(super) thread: Option<thread::JoinHandle<()>>,
    /// Gates the chat host starts itself, with no client: the build loop
    /// admits them exactly as it admits a connection.
    pub(super) unattended_gates: seeddesk_wait::Sender<super::server::UnattendedGateRequest>,
    pub(super) diagnostic_requests: seeddesk_wait::Receiver<DiagnosticPortalRequest>,
    pub(super) diagnostic_thread: Option<thread::JoinHandle<()>>,
    pub(super) prepare_chat_requests: seeddesk_wait::Receiver<PrepareChatPortalRequest>,
    pub(super) prepare_chat_thread: Option<thread::JoinHandle<()>>,
    pub(super) picture_requests: seeddesk_wait::Receiver<PicturePortalRequest>,
    pub(super) picture_thread: Option<thread::JoinHandle<()>>,
    /// Authorization, durable status, workers, and recovery for the one
    /// diagnostic Full Repository soak this chat may own at a time.
    pub soak_controller: Arc<SoakController>,
    pub(super) soak_thread: Option<thread::JoinHandle<()>>,
    /// What every VM tool call is answered against. The chat host's serial
    /// loop is its only writer; the portal below only reads it.
    pub(super) vm_gateway: Arc<vm_controller::VmGateway>,
    pub(super) vm_thread: Option<thread::JoinHandle<()>>,
    pub(super) workspace: Arc<Mutex<ChatWorkspace>>,
    /// Shared flag mirrored with `BrokerBuildState::parked_turn_finishing` so
    /// the MCP portal (`VmGateway`) can refuse every tool call while an
    /// accepted park waits for its turn to end.
    pub(super) parked_turn_finishing: Arc<AtomicBool>,
}

#[derive(Clone)]
pub struct BuildBrokerExecution {
    /// Latest chat workspace from the host; read afresh per operation rather than cached at broker
    /// start because a chat can open its worktree while the broker is running.
    pub(super) workspace: Arc<Mutex<ChatWorkspace>>,
    pub(super) chat_id: u64,
    pub(super) process_store: Option<ChatStore>,
}

impl BuildBrokerExecution {
    pub(super) fn workspace(&self) -> ChatWorkspace {
        self.workspace
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Authoritative gate milestone queued for the chat host (the sole durable transcript writer) to
/// poll and record as user-visible system notices deliberately excluded from all provider input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateLifecycleEvent {
    Started {
        attempt_id: String,
    },
    Finished {
        attempt_id: String,
        elapsed: Duration,
        succeeded: bool,
        host_unusable: bool,
        app_size_advisories: Vec<AppArtifactSizeAdvisory>,
        jobs: Option<GateJobCounts>,
        /// What the chat had done in asset repositories when the gate
        /// started, which it covered with SeedDesk.
        app_work: Vec<crate::AppWorktreeWork>,
    },
    /// Notifies the user when a Build preview fails: preview builds neither park nor wake the agent
    /// and the button just resets, so without this notice the failure appears silent.
    PreviewBuildFailed {
        attempt_id: String,
        output_tail: String,
        output_log: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateBubbleKind {
    Started,
    Succeeded,
    SucceededWithWarnings,
    Failed,
    /// The Flake Gate repeating the tests this revision changed. Like a
    /// started authoritative gate it is replaced in place as the run moves,
    /// so one conversation keeps one of these however many tests it repeats.
    FlakeRunning,
    FlakePassed,
    FlakeSignedOff,
    FlakeFailed,
    /// Authoritative gate refusal when changed tests lack a Flake Gate run; attributed to the
    /// authoritative gate and styled as a warning rather than a failure.
    FlakeRequired,
    /// A Build preview press whose build failed: the acceptance stands, but
    /// nothing Try this version could preview was built.
    PreviewBuildFailed,
}

impl GateBubbleKind {
    fn item_suffix(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Succeeded => "succeeded",
            Self::SucceededWithWarnings => "succeeded-with-warnings",
            Self::Failed => "failed",
            Self::FlakeRunning => "flake-running",
            Self::FlakePassed => "flake-passed",
            Self::FlakeSignedOff => "flake-signed-off",
            Self::FlakeFailed => "flake-failed",
            Self::FlakeRequired => "flake-required",
            Self::PreviewBuildFailed => "preview-build-failed",
        }
    }

    pub fn palette(self) -> (Color, Color) {
        match self {
            Self::Started | Self::FlakeRunning => {
                (gate_running_bubble_color(), gate_running_accent_color())
            }
            Self::Succeeded | Self::FlakePassed => (gate_succeeded_bubble_color(), canon_color()),
            Self::SucceededWithWarnings | Self::FlakeRequired | Self::FlakeSignedOff => {
                (gate_warning_bubble_color(), gate_warning_accent_color())
            }
            Self::Failed | Self::FlakeFailed | Self::PreviewBuildFailed => {
                (gate_failed_bubble_color(), gate_failed_accent())
            }
        }
    }

    /// Speaker label above the bubble; `FlakeRequired` is deliberately attributed to the
    /// authoritative gate rather than "Flake Gate" because that gate issued the refusal.
    pub fn speaker_label(self) -> &'static str {
        match self {
            Self::FlakeRunning | Self::FlakePassed | Self::FlakeFailed | Self::FlakeSignedOff => {
                "Flake Gate"
            }
            Self::PreviewBuildFailed => "Preview build",
            _ => "Authoritative gate",
        }
    }
}

impl GateLifecycleEvent {
    fn attempt_id(&self) -> &str {
        match self {
            Self::Started { attempt_id, .. }
            | Self::Finished { attempt_id, .. }
            | Self::PreviewBuildFailed { attempt_id, .. } => attempt_id,
        }
    }

    fn kind(&self) -> GateBubbleKind {
        match self {
            Self::Started { .. } => GateBubbleKind::Started,
            Self::Finished {
                succeeded: true,
                app_size_advisories,
                ..
            } if !app_size_advisories.is_empty() => GateBubbleKind::SucceededWithWarnings,
            Self::Finished {
                succeeded: true, ..
            } => GateBubbleKind::Succeeded,
            Self::Finished {
                succeeded: false, ..
            } => GateBubbleKind::Failed,
            Self::PreviewBuildFailed { .. } => GateBubbleKind::PreviewBuildFailed,
        }
    }

    fn item_id(&self) -> String {
        format!(
            "{AUTHORITATIVE_GATE_NOTICE_PREFIX}{}:{}",
            self.attempt_id(),
            self.kind().item_suffix()
        )
    }

    pub fn text(&self) -> String {
        match self {
            Self::PreviewBuildFailed {
                output_tail,
                output_log,
                ..
            } => preview_build_failure_text(output_tail, output_log.as_deref()),
            _ => self.verdict_text(),
        }
    }

    fn verdict_text(&self) -> String {
        let jobs = match self {
            Self::Finished {
                jobs: Some(jobs), ..
            } => format!("\n\n**Jobs:** {}", finished_gate_jobs_label(jobs)),
            _ => String::new(),
        };
        match self {
            Self::PreviewBuildFailed { .. } => unreachable!("a preview build has no verdict"),
            Self::Started { .. } => "The authoritative gate started.".to_owned(),
            Self::Finished {
                elapsed,
                succeeded: true,
                app_size_advisories,
                app_work,
                ..
            } if app_size_advisories.is_empty() => match crate::gated_app_work_clause(app_work) {
                Some(clause) => format!(
                    "The authoritative gate passed for SeedDesk {clause} in {}.{jobs}",
                    gate_elapsed_label(*elapsed)
                ),
                None => format!(
                    "The authoritative gate succeeded in {}.{jobs}",
                    gate_elapsed_label(*elapsed)
                ),
            },
            Self::Finished {
                elapsed,
                succeeded: true,
                app_size_advisories,
                ..
            } => {
                let count = app_size_advisories.len();
                let noun = if count == 1 { "warning" } else { "warnings" };
                let hard_limit = app_artifact_hard_limit_label();
                let mut text = format!(
                    "Gate passed with {count} size {noun} in {}.{jobs}\n\n**Large app files:**",
                    gate_elapsed_label(*elapsed)
                );
                for advisory in app_size_advisories {
                    text.push_str(&format!(
                        "\n- `{}` is {} of the {hard_limit} per-app limit.",
                        advisory.application_id,
                        advisory.size_label()
                    ));
                }
                text
            }
            Self::Finished { host_unusable: true, elapsed, .. } => format!(
                "The authoritative gate stopped after {} because the host is unusable. Resolve the reported host condition, then run make check again; jobs that passed keep their proofs.{jobs}",
                gate_elapsed_label(*elapsed)
            ),
            Self::Finished {
                elapsed,
                succeeded: false,
                ..
            } => format!(
                "The authoritative gate did not succeed after {}.{jobs}",
                gate_elapsed_label(*elapsed)
            ),
        }
    }

    pub fn transcript_record(&self) -> TranscriptRecord {
        TranscriptRecord::Notice {
            item: self.item_id(),
            text: self.text(),
            at_unix_ms: None,
        }
    }
}

const PREVIEW_BUILD_FAILURE_LINES: usize = 8;
const PREVIEW_BUILD_FAILURE_BYTES: usize = 1200;

fn preview_build_failure_text(output_tail: &str, output_log: Option<&Path>) -> String {
    let mut text = "The preview could not be built, so Try this version cannot show this \
                    version yet. The accepted gate still stands: press Build preview to try \
                    again, or ask this chat to find out why it failed."
        .to_owned();
    let lines = output_tail
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    let mut quoted = lines[lines.len().saturating_sub(PREVIEW_BUILD_FAILURE_LINES)..].join("\n");
    if quoted.len() > PREVIEW_BUILD_FAILURE_BYTES {
        let mut start = quoted.len() - PREVIEW_BUILD_FAILURE_BYTES;
        while !quoted.is_char_boundary(start) {
            start += 1;
        }
        quoted = format!("…{}", &quoted[start..]);
    }
    if !quoted.is_empty() {
        text.push_str(&format!(
            "\n\n**Last output:**\n{}",
            crate::fence_outside_text(&quoted)
        ));
    }
    if let Some(log) = output_log {
        text.push_str(&format!(
            "\n\nThe complete output is in `{}`.",
            log.display()
        ));
    }
    text
}

#[derive(Clone, Debug, Default)]
pub struct BrokerBuildState {
    pub revision: u64,
    pub attestation: Option<BuildReceipt>,
    pub protected_artifacts: Option<Arc<ProtectedArtifactDirectory>>,
    /// The newest exact-commit diagnostic bundle. It is intentionally not an
    /// attestation and is never consulted by preview or merge code.
    pub lab_bundle: Option<(VmLabReceipt, Arc<ProtectedArtifactDirectory>)>,
    /// Queued UI-only transcript milestones awaiting host commit; bounded at admission, with
    /// classified attempts reserving both start and finish slots before launching a sandbox.
    pub gate_lifecycle: VecDeque<GateLifecycleEvent>,
    /// The sole running gate attempt (broker builds are serial); cleared completely when the
    /// attempt ends so no stale state can bleed into a later attempt.
    pub active: Option<ActiveGateAttempt>,
    pub last_finished: Option<super::parking::GateCompletion>,
    /// Bounded completions of attempts owned by a park (`detached == true`),
    /// kept beside `last_finished` so later attempts can never erase a parked
    /// attempt's recorded verdict.
    pub parked_finished: VecDeque<super::parking::GateCompletion>,
    /// Attempt whose shell client disconnected and finished unparked; its result remains owed to
    /// the agent until cleared by `inspect_gate`, `mark_done`, a newer client build, or Stop.
    pub owed_completion: Option<String>,
    /// Whether an accepted park is waiting for the turn that asked to end and
    /// be reaped. While true, client-initiated build requests are refused.
    pub parked_turn_finishing: bool,
    /// Consecutive failed authoritative gates since the last user message; intentionally outlives
    /// individual attempts and resets only on the next user message.
    pub failed_gates: u32,
}

impl BrokerBuildState {
    pub(super) fn record_finished(
        &mut self,
        completion: super::parking::GateCompletion,
        detached: bool,
        owed: bool,
    ) {
        if detached {
            if self.parked_finished.len() >= MAX_RETAINED_COMPLETIONS {
                self.parked_finished.pop_front();
            }
            self.parked_finished.push_back(completion.clone());
        }
        if owed {
            self.owed_completion = Some(completion.attempt_id.clone());
        }
        self.last_finished = Some(completion);
    }

    pub(super) fn completion(&self, attempt: &str) -> Option<&super::parking::GateCompletion> {
        self.last_finished
            .as_ref()
            .filter(|end| end.attempt_id == attempt)
            .or_else(|| {
                self.parked_finished
                    .iter()
                    .rev()
                    .find(|end| end.attempt_id == attempt)
            })
    }
}

/// Live build state projected to frontends; diagnostic builds intentionally leave `preview` empty
/// so projections never label them authoritative gates, whereas acceptance binds `preview` upfront.
#[derive(Clone, Debug)]
pub struct ActiveGateAttempt {
    pub(super) flake_gate: bool,
    /// True once the broker owns the attempt's wait — via explicit/implicit
    /// parking, unattended startup, or shell client disconnection.
    pub(super) detached: Arc<AtomicBool>,
    /// True when the attempt's shell client disconnected before receiving its
    /// status and no host park has adopted it yet. Cleared on host adoption so
    /// a parked wait and an owed unparked completion never double-deliver.
    pub(super) client_disconnected: Arc<AtomicBool>,
    /// When this chat's authenticated `make check` request entered the
    /// broker. One monotonic origin describes both lifecycle exclusion and
    /// the elapsed time shown by every frontend reading this chat.
    pub started_at: Instant,
    /// A display-only identity joining this attempt's two lifecycle bubbles.
    /// It grants no authority and never crosses into the gate sandbox.
    pub(super) attempt_id: String,
    pub(super) head_oid: Option<String>,
    pub(super) phase: &'static str,
    /// True while waiting in the host Test Worker Pool before the first job starts; stored
    /// separately from `phase` so UI headers never depend on matching phase strings.
    pub(super) queued: bool,
    pub(super) cancellation: Arc<AtomicU8>,
    /// Wakes the attempt's own wait when a cancellation is requested.
    pub(super) attention: Arc<seeddesk_wait::Signal>,
    pub(super) output: Arc<Mutex<crate::gate::BuildOutput>>,
    /// Preview scope classified from worktree Git paths before sandbox launch and immutable
    /// thereafter; `None` for diagnostics or pre-classification acceptance, so `Some` marks an
    /// authoritative gate.
    pub(super) preview: Option<PreviewScope>,
    /// What the range an acceptance gates is offered once it passes,
    /// classified with its preview; `None` for every other operation.
    pub(super) offer: Option<crate::gate::OfferReport>,
    /// Exact sandbox root and fixed role for the live build, once spawn made
    /// both PID and start time observable. This is transient measurement input
    /// and never part of a receipt or transcript.
    pub(super) process_role: Option<LiveProcessRole>,
    pub(crate) output_log: Option<PathBuf>,
    /// Diagnostic operation set once known; makes non-gate attempts parkable, labels what the
    /// parked wait awaited, and identifies what to re-run on restart.
    pub(super) diagnostic: Option<crate::gate::protocol::DiagnosticOperation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveProcessRole {
    pub role: ApplicationProcessRole,
    pub process: ObservedProcess,
}

/// What a frontend is told about the brokered build running right now, read
/// from the broker in one lock hold so its three parts describe one moment.
#[derive(Clone, Debug)]
pub struct RunningGate {
    pub flake_gate: bool,
    pub attempt_id: String,
    pub elapsed: Duration,
    pub preview: Option<PreviewScope>,
    pub process_role: Option<LiveProcessRole>,
    /// Whether the gate is waiting for shared host capacity instead of
    /// working. Its timer keeps running: the wait is part of how long the
    /// chat has been waiting for an answer.
    pub queued: bool,
    /// How many gates this chat has already failed since its last message,
    /// which is what this one began with rather than anything it has done.
    pub failures: u32,
    pub diagnostic: Option<crate::gate::protocol::DiagnosticOperation>,
}

/// One clean merge of canonical — or, for a child chat, of its parent's
/// branch — that an acceptance took while its gate ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalMerge {
    /// What was merged, as a sentence names it.
    pub source: String,
    pub incoming: String,
    /// The commit the gate gated before, and the merge it went on with.
    pub from: String,
    pub merged: String,
}

/// RAII guard for one authenticated build request; lives outside the sandbox so every early
/// return—including pre-Bubblewrap failures—clears the UI projection and lets a stopped chat
/// retire.
pub struct ActiveBrokerBuild {
    pub detached: Arc<AtomicBool>,
    pub client_disconnected: Arc<AtomicBool>,
    /// One cancellation response has been claimed; this owner still holds cleanup.
    client_cancellation_answered: AtomicBool,
    build_state: Arc<Mutex<BrokerBuildState>>,
    active_builds: Arc<AtomicUsize>,
    /// The same monotonic origin the attempt published, kept here so the
    /// finished run is measured by the clock a person watched rather than by
    /// a wall clock that can step under it.
    pub started_at: Instant,
    /// Where that origin falls on the wall clock, captured beside it. This is
    /// what locates the finished run in the repository's durable record; the
    /// length itself comes from `started_at`.
    pub(super) started_unix_ms: u64,
    pub attempt_id: String,
    pub timing: crate::gate::timing::BuildTiming,
    pub cancellation: Arc<AtomicU8>,
    pub attention: Arc<seeddesk_wait::Signal>,
    pub output: Arc<Mutex<crate::gate::BuildOutput>>,
    /// True if the attempt failed while the client awaited an answer; increments `failed_gates`
    /// under the same lock that clears `active` on drop so frontends never see both together, and
    /// leaves killed/refused runs uncounted.
    failed: AtomicBool,
    pub host_unusable: Arc<AtomicBool>,
    /// Set only after a successful gate has retained its exact proof and its
    /// result has reached the waiting client or its adopted broker wait. Every earlier
    /// return therefore produces the truthful non-success completion bubble.
    succeeded: AtomicBool,
    output_log: OnceLock<Arc<GateOutputLog>>,
    /// The gate's last word on its Test Jobs, read once its sandbox is gone,
    /// for the notice that closes the attempt.
    jobs: Mutex<Option<GateJobCounts>>,
    /// Whether this Full Repository run started from an exact committed
    /// snapshot, which is what lets the check history name its commit.
    committed_snapshot: AtomicBool,
    /// What a parked agent is told once canonical, or a child's parent
    /// branch, moved and this commit stopped merging into it, beside the
    /// optional parent branch that the completion's summary names.
    canonical_collision: OnceLock<(String, Option<String>)>,
    /// A preparation refusal needs its instruction before any bounded output
    /// tail, even when no sandbox or output log was started.
    preparation_refusal: OnceLock<String>,
    canonical_merges: Mutex<Vec<CanonicalMerge>>,
    /// How the sandbox's command ended, as a shell would report it: its exit
    /// code, or 128 plus the signal that ended it. A diagnostic's parked wait
    /// reports this, because a focused command's answer is its exit status.
    exit_code: OnceLock<i32>,
    app_work: OnceLock<Vec<crate::AppWorktreeWork>>,
}

impl ActiveBrokerBuild {
    pub fn begin(
        build_state: &Arc<Mutex<BrokerBuildState>>,
        active_builds: &Arc<AtomicUsize>,
    ) -> Result<Self> {
        Self::begin_inner(build_state, active_builds, false)
    }

    /// Admit a client-initiated gate, Flake Gate or diagnostic. Checked under
    /// `build_state` alongside `state.active` so no client build can slip in
    /// once a park has been accepted and waits for its turn to end.
    pub(super) fn begin_client(
        build_state: &Arc<Mutex<BrokerBuildState>>,
        active_builds: &Arc<AtomicUsize>,
    ) -> Result<Self> {
        Self::begin_inner(build_state, active_builds, true)
    }

    fn begin_inner(
        build_state: &Arc<Mutex<BrokerBuildState>>,
        active_builds: &Arc<AtomicUsize>,
        refuse_while_parked_turn_finishing: bool,
    ) -> Result<Self> {
        let mut state = build_state
            .lock()
            .map_err(|_| anyhow::anyhow!("Mutator build activity lock was poisoned"))?;
        if refuse_while_parked_turn_finishing {
            ensure!(
                !state.parked_turn_finishing,
                "{}",
                crate::host::runtime::parked_turn::PARKED_TURN_BUILD_REFUSAL
            );
        }
        ensure!(
            state.active.is_none(),
            "Mutator build broker tried to overlap build operations"
        );
        ensure!(
            active_builds
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "another brokered build or diagnostic is already running for this chat"
        );
        // How long a gate has run is shown to the person beside its estimate
        // and recorded as its duration: behaviour time.
        let started_at = seeddesk_core::clock::behaviour();
        let started_unix_ms = now_unix_ms();
        let attempt_id = uuid::Uuid::new_v4().simple().to_string();
        let cancellation = Arc::new(AtomicU8::new(0));
        let attention = Arc::new(seeddesk_wait::Signal::new());
        let output = Arc::new(Mutex::new(crate::gate::BuildOutput::default()));
        let detached = Arc::new(AtomicBool::new(false));
        let client_disconnected = Arc::new(AtomicBool::new(false));
        if refuse_while_parked_turn_finishing {
            // A newly started client build supersedes any older unacknowledged
            // client-disconnected completion.
            state.owed_completion = None;
        }
        state.active = Some(ActiveGateAttempt {
            flake_gate: false,
            detached: Arc::clone(&detached),
            client_disconnected: Arc::clone(&client_disconnected),
            started_at,
            attempt_id: attempt_id.clone(),
            head_oid: None,
            phase: "preparing",
            queued: false,
            cancellation: Arc::clone(&cancellation),
            attention: Arc::clone(&attention),
            output: Arc::clone(&output),
            preview: None,
            offer: None,
            process_role: None,
            output_log: None,
            diagnostic: None,
        });
        drop(state);
        crate::gate::GATE_ACTIVITY.notify();
        Ok(Self {
            detached,
            client_disconnected,
            client_cancellation_answered: AtomicBool::new(false),
            build_state: Arc::clone(build_state),
            active_builds: Arc::clone(active_builds),
            started_at,
            started_unix_ms,
            attempt_id,
            timing: crate::gate::timing::BuildTiming::default(),
            cancellation,
            attention,
            output,
            failed: AtomicBool::new(false),
            host_unusable: Arc::new(AtomicBool::new(false)),
            succeeded: AtomicBool::new(false),
            output_log: OnceLock::new(),
            jobs: Mutex::new(None),
            committed_snapshot: AtomicBool::new(false),
            canonical_collision: OnceLock::new(),
            preparation_refusal: OnceLock::new(),
            canonical_merges: Mutex::new(Vec::new()),
            exit_code: OnceLock::new(),
            app_work: OnceLock::new(),
        })
    }
}

impl ActiveBrokerBuild {
    pub fn broker_owns_wait(&self) -> bool {
        self.detached.load(Ordering::Acquire)
    }

    /// Transfers wait ownership to the broker on shell client disconnect; `detached` is already
    /// true for parked/unattended runs, keeping `client_disconnected` false for them.
    pub fn note_client_disconnected(&self) {
        if !self.detached.swap(true, Ordering::AcqRel) {
            self.client_disconnected.store(true, Ordering::Release);
            crate::gate::GATE_ACTIVITY.notify();
        }
    }

    pub fn cancelled(&self) -> bool {
        self.cancellation.load(Ordering::Acquire) == 1
    }

    pub fn client_cancellation_answered(&self) -> bool {
        self.client_cancellation_answered.load(Ordering::Acquire)
    }

    pub fn mark_client_cancellation_answered(&self) -> bool {
        !self
            .client_cancellation_answered
            .swap(true, Ordering::AcqRel)
    }

    pub fn is_queued(&self) -> bool {
        self.build_state.lock().ok().is_some_and(|state| {
            state
                .active
                .as_ref()
                .is_some_and(|active| active.attempt_id == self.attempt_id && active.queued)
        })
    }

    /// The broker itself is entering retained admission, before any gate can
    /// report its own queue state. Publish that boundary in one update.
    #[cfg(any(test, feature = "test-support"))]
    pub fn note_retained_admission(&self) {
        if let Ok(mut state) = self.build_state.lock() {
            if let Some(active) = state
                .active
                .as_mut()
                .filter(|active| active.attempt_id == self.attempt_id)
            {
                active.phase = GATE_PHASE_QUEUED;
                active.queued = true;
            }
        }
    }

    /// Fence cancellation before publishing any successful proof. A request
    /// either wins this transition or is told final publication already began.
    pub fn begin_finalization(&self) -> bool {
        self.cancellation
            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn note_committed_snapshot(&self) {
        self.committed_snapshot.store(true, Ordering::Release);
    }

    pub fn ran_committed_snapshot(&self) -> bool {
        self.committed_snapshot.load(Ordering::Acquire)
    }

    pub fn mark_flake_gate(&self) {
        let mut changed = false;
        if let Ok(mut state) = self.build_state.lock() {
            if let Some(active) = state.active.as_mut() {
                if !active.flake_gate {
                    active.flake_gate = true;
                    changed = true;
                }
            }
        }
        if changed {
            crate::gate::GATE_ACTIVITY.notify();
        }
    }

    /// Name the diagnostic this attempt runs. Only a diagnostic is named, and
    /// only once, before its sandbox starts.
    pub fn mark_diagnostic(&self, diagnostic: crate::gate::protocol::DiagnosticOperation) {
        let mut changed = false;
        if let Ok(mut state) = self.build_state.lock() {
            if let Some(active) = state
                .active
                .as_mut()
                .filter(|active| active.attempt_id == self.attempt_id)
            {
                if active.diagnostic.is_none() {
                    active.diagnostic = Some(diagnostic);
                    changed = true;
                }
            }
        }
        if changed {
            crate::gate::GATE_ACTIVITY.notify();
        }
    }

    pub fn note_exit_status(&self, status: std::process::ExitStatus) {
        use std::os::unix::process::ExitStatusExt;
        if let Some(code) = status
            .code()
            .or_else(|| status.signal().map(|signal| 128 + signal))
        {
            let _ = self.exit_code.set(code);
        }
    }

    pub fn note_phase(&self, phase: &'static str, head_oid: Option<&str>) {
        let mut changed = false;
        if let Ok(mut state) = self.build_state.lock() {
            if let Some(active) = state
                .active
                .as_mut()
                .filter(|active| active.attempt_id == self.attempt_id)
            {
                if active.phase != phase || active.queued {
                    changed = true;
                }
                active.phase = phase;
                active.queued = false;
                if let Some(head_oid) = head_oid {
                    if active.head_oid.as_deref() != Some(head_oid) {
                        active.head_oid = Some(head_oid.to_owned());
                        changed = true;
                    }
                }
            }
        }
        if changed {
            crate::gate::GATE_ACTIVITY.notify();
        }
    }

    /// Updates queued state from the gate itself; unlike other phases it is not broker-driven, so
    /// it only toggles between queued/running and never overwrites later broker phases.
    pub fn note_queued(&self, queued: bool) {
        let mut changed = false;
        if let Ok(mut state) = self.build_state.lock() {
            if let Some(active) = state
                .active
                .as_mut()
                .filter(|active| active.attempt_id == self.attempt_id)
                .filter(|active| {
                    active.phase == GATE_PHASE_RUNNING || active.phase == GATE_PHASE_QUEUED
                })
            {
                let next_phase = if queued {
                    GATE_PHASE_QUEUED
                } else {
                    GATE_PHASE_RUNNING
                };
                if active.queued != queued || active.phase != next_phase {
                    active.queued = queued;
                    active.phase = next_phase;
                    changed = true;
                }
            }
        }
        if changed {
            crate::gate::GATE_ACTIVITY.notify();
        }
    }

    /// Publish the exact sandbox process this attempt just spawned. A process
    /// that exits before `/proc` can identify it simply remains unattributed;
    /// measurement must never make a build fail.
    pub fn note_process(&self, pid: u32, role: ApplicationProcessRole) {
        let Some(start_ticks) = crate::vm_controller::process_start_ticks(pid) else {
            return;
        };
        let Ok(mut state) = self.build_state.lock() else {
            return;
        };
        let Some(active) = state
            .active
            .as_mut()
            .filter(|active| active.attempt_id == self.attempt_id)
        else {
            return;
        };
        active.process_role = Some(LiveProcessRole {
            role,
            process: ObservedProcess { pid, start_ticks },
        });
        drop(state);
        crate::gate::GATE_ACTIVITY.notify();
    }

    /// Binds the classified preview via the live guard so it can only reach a still-running attempt
    /// (never after drop) and rejects any attempt that already has a preview.
    pub fn bind_preview(&self, preview: PreviewScope) -> Result<()> {
        preview.validate()?;
        let mut state = self
            .build_state
            .lock()
            .map_err(|_| anyhow::anyhow!("Mutator build activity lock was poisoned"))?;
        let active = state
            .active
            .as_ref()
            .context("the authoritative gate attempt ended before its preview was classified")?;
        ensure!(
            active.attempt_id == self.attempt_id,
            "the authoritative gate guard does not match the active attempt"
        );
        ensure!(
            active.preview.is_none(),
            "one authoritative gate attempt cannot be given two previews"
        );
        ensure!(
            state.gate_lifecycle.len() <= MAX_PENDING_GATE_LIFECYCLE_EVENTS.saturating_sub(2),
            "this chat is still recording earlier authoritative gate milestones; retry the gate"
        );
        state
            .gate_lifecycle
            .try_reserve(2)
            .context("reserve authoritative gate lifecycle milestones")?;
        state.gate_lifecycle.push_back(GateLifecycleEvent::Started {
            attempt_id: self.attempt_id.clone(),
        });
        state
            .active
            .as_mut()
            .expect("the active gate was validated under this lock")
            .preview = Some(preview);
        drop(state);
        crate::gate::GATE_ACTIVITY.notify();
        Ok(())
    }

    pub fn note_jobs(&self, jobs: Option<GateJobCounts>) {
        if let Ok(mut noted) = self.jobs.lock() {
            *noted = jobs;
        }
    }

    /// Bind what this acceptance's range is offered once it passes, which
    /// `inspect_gate` reports while it runs and a parked wait names when it
    /// passes.
    pub fn bind_offer(&self, offer: crate::gate::OfferReport) {
        if let Ok(mut state) = self.build_state.lock() {
            if let Some(active) = state
                .active
                .as_mut()
                .filter(|active| active.attempt_id == self.attempt_id)
            {
                active.offer = Some(offer);
            }
        }
    }

    pub fn note_app_work(&self, work: Vec<crate::AppWorktreeWork>) {
        let _ = self.app_work.set(work);
    }

    pub fn note_failed(&self) {
        self.failed.store(true, Ordering::Release);
    }

    pub fn completed_successfully(&self) -> bool {
        self.succeeded.load(Ordering::Acquire)
    }

    /// Record successful final status for the waiting client or the adopted
    /// broker wait, after retaining the exact proof.
    pub fn note_succeeded(&self) {
        self.succeeded.store(true, Ordering::Release);
    }

    /// Give this attempt the log its output is retained in, and let
    /// inspection name where an agent reads it. An attempt has at most one.
    pub fn attach_output_log(&self, log: Arc<GateOutputLog>) {
        let path = log.agent_path().to_path_buf();
        if self.output_log.set(log).is_err() {
            return;
        }
        if let Ok(mut state) = self.build_state.lock() {
            if let Some(active) = state
                .active
                .as_mut()
                .filter(|active| active.attempt_id == self.attempt_id)
            {
                active.output_log = Some(path);
            }
        }
    }

    pub fn output_log(&self) -> Option<&Arc<GateOutputLog>> {
        self.output_log.get()
    }

    /// Records that canonical overtook this acceptance; `sentence` tells a parked agent what to do
    /// about the collision.
    pub fn note_canonical_collision(&self, sentence: String, source_label: Option<String>) {
        let _ = self.canonical_collision.set((sentence, source_label));
    }

    /// The gate goes on with `head_oid`: canonical, merged cleanly into the
    /// commit it started with, which is now the commit this attempt gates and
    /// may accept. Only the commit changes; the phase stays the gate's.
    pub fn note_canonical_merge(&self, merge: CanonicalMerge) {
        if let Ok(mut state) = self.build_state.lock() {
            if let Some(active) = state
                .active
                .as_mut()
                .filter(|active| active.attempt_id == self.attempt_id)
            {
                active.head_oid = Some(merge.merged.clone());
            }
        }
        if let Ok(mut output) = self.output.lock() {
            output.clear_diagnostics();
        }
        if let Ok(mut merges) = self.canonical_merges.lock() {
            merges.push(merge);
        }
        crate::gate::GATE_ACTIVITY.notify();
    }

    fn canonical_merge_sentence(&self) -> Option<String> {
        let merges = self.canonical_merges.lock().ok()?;
        let first = merges.first()?;
        let last = merges.last()?;
        let taken = merges
            .iter()
            .map(|merge| {
                format!(
                    "{} at {} ({} became {})",
                    merge.source,
                    crate::short_oid(&merge.incoming),
                    crate::short_oid(&merge.from),
                    crate::short_oid(&merge.merged)
                )
            })
            .collect::<Vec<_>>()
            .join(", then ");
        Some(format!(
            "While this gate ran, the work it would meet moved, merged cleanly and changed jobs it runs, so \
             Mutator merged it into this chat and the gate went on with the merge: {taken}. This chat's \
             branch now stands at {}, the commit this verdict is about, not at {}; work on from there.",
            last.merged,
            crate::short_oid(&first.from)
        ))
    }

    pub fn retain_broker_detail(&self, detail: &str) {
        if let Ok(mut output) = self.output.lock() {
            retain_output_tail(&mut output, detail.as_bytes());
        }
        crate::gate::GATE_ACTIVITY.notify();
        if let Some(log) = self.output_log.get() {
            log.record_detail(detail);
        }
    }

    pub fn note_preparation_refusal(&self, detail: &str) {
        let _ = self
            .preparation_refusal
            .set(crate::bounded_chat_control_text(
                detail,
                crate::gate::RECORDED_GATE_OUTCOME_BYTES.saturating_sub(1000),
            ));
        self.retain_broker_detail(detail);
    }
}

impl Drop for ActiveBrokerBuild {
    fn drop(&mut self) {
        if let Ok(mut state) = self.build_state.lock() {
            let flake_gate = state
                .active
                .as_ref()
                .is_some_and(|active| active.flake_gate);
            if let Some(active) = state.active.take() {
                debug_assert_eq!(active.attempt_id, self.attempt_id);
                let completion = super::parking::GateCompletion {
                    flake_gate: active.flake_gate,
                    attempt_id: self.attempt_id.clone(),
                    revision_oid: active.head_oid.clone(),
                    succeeded: self.completed_successfully(),
                    host_unusable: self.host_unusable.load(Ordering::Acquire),
                    elapsed_seconds: seeddesk_core::clock::behaviour_since(self.started_at)
                        .as_secs(),
                    output_tail: super::parking::output_tail(&active.output, 900),
                    source_attribution: active
                        .diagnostic
                        .as_ref()
                        .filter(|diagnostic| diagnostic.operation == "focused_command")
                        .and_then(|_| {
                            active
                                .output
                                .lock()
                                .ok()
                                .map(|output| output.source_receipts.report())
                        }),
                    preparation_refusal: self.preparation_refusal.get().cloned(),
                    canonical_collision: self
                        .canonical_collision
                        .get()
                        .map(|(sentence, _)| sentence.clone()),
                    canonical_collision_source: self
                        .canonical_collision
                        .get()
                        .and_then(|(_, source)| source.clone()),
                    canonical_merge: self.canonical_merge_sentence(),
                    diagnostic: active.diagnostic.clone(),
                    exit_code: self.exit_code.get().copied(),
                    offer: active
                        .offer
                        .as_ref()
                        .filter(|_| self.completed_successfully())
                        .map(crate::gate::OfferReport::closing),
                    output_log: active.output_log.clone(),
                };
                let preview_build = active
                    .diagnostic
                    .as_ref()
                    .and_then(crate::gate::protocol::DiagnosticOperation::kind)
                    == Some(crate::gate::protocol::BuildRequestKind::PreviewBuild);
                let owed = active.client_disconnected.load(Ordering::Acquire)
                    && !self.cancelled()
                    && !preview_build;
                state.record_finished(completion, active.detached.load(Ordering::Acquire), owed);
                if active.preview.is_some() {
                    let succeeded = self.succeeded.load(Ordering::Acquire);
                    let app_size_advisories = if succeeded {
                        state
                            .attestation
                            .as_ref()
                            .map(|receipt| receipt.app_size_advisories.clone())
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    debug_assert!(
                        state.gate_lifecycle.len() < MAX_PENDING_GATE_LIFECYCLE_EVENTS,
                        "binding a gate reserves its completion milestone"
                    );
                    state
                        .gate_lifecycle
                        .push_back(GateLifecycleEvent::Finished {
                            attempt_id: self.attempt_id.clone(),
                            elapsed: seeddesk_core::clock::behaviour_since(self.started_at),
                            succeeded,
                            host_unusable: self.host_unusable.load(Ordering::Acquire),
                            app_size_advisories,
                            jobs: self.jobs.lock().ok().and_then(|jobs| *jobs),
                            app_work: self.app_work.get().cloned().unwrap_or_default(),
                        });
                }
                // A stopped build was stopped on purpose; only a failure needs
                // saying. Builds run one at a time, so no gate holds a reserved
                // slot now; a notice that would not fit is only logged.
                if preview_build && !self.completed_successfully() && !self.cancelled() {
                    if state.gate_lifecycle.len() < MAX_PENDING_GATE_LIFECYCLE_EVENTS {
                        state
                            .gate_lifecycle
                            .push_back(GateLifecycleEvent::PreviewBuildFailed {
                                attempt_id: self.attempt_id.clone(),
                                output_tail: super::parking::output_tail(
                                    &active.output,
                                    PREVIEW_BUILD_FAILURE_BYTES * 2,
                                ),
                                output_log: active.output_log.clone(),
                            });
                    } else {
                        let _ = crate::diagnostic_line(format!(
                            "mutator_preview_build_failure_unreported attempt={}\n",
                            self.attempt_id
                        ));
                    }
                }
            }
            if self.failed.load(Ordering::Acquire) && !flake_gate {
                state.failed_gates = state.failed_gates.saturating_add(1);
            }
        }
        self.active_builds.fetch_sub(1, Ordering::AcqRel);
        crate::gate::GATE_ACTIVITY.notify();
    }
}

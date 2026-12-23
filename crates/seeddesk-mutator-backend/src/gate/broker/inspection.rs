//! Chat-scoped gate evidence, available independently of the build that
//! occupies the broker.

use super::state::{ActiveGateAttempt, BrokerBuildState};
use crate::gate::artifacts::types::BuildReceipt;
use crate::gate::protocol::{BuildRequestKind, DiagnosticOperation};
use crate::vm_bridge::{GateInspectionView, VmPortalOutcome, VmPortalReply};
use seeddesk_core::desktop_observation::ObservedProcess;
use seeddesk_core::repository_apps::PreviewScope;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, File},
    io::Read,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc, Mutex},
    time::{Duration, Instant},
};

pub(in crate::gate) const CANCELLATION_PENDING_NOTICE: &str =
    "Cancellation requested for this gate. Inspect it until cleanup finishes before starting another build.";

const MAX_PROCESSES: usize = 64;
const MAX_THREADS: usize = 256;
const INSPECTION_BUDGET: Duration = Duration::from_secs(4);
/// Threads one process's detail names; every thread still counts in its
/// wait channels.
const DETAIL_THREADS: usize = 64;
const SUMMARY_BUSIEST: usize = 5;
const SUMMARY_COMMANDS: usize = 6;
const SUMMARY_UNINTERRUPTIBLE: usize = 4;
const SUMMARY_UNINTERRUPTIBLE_WAITS: usize = 2;
const SUMMARY_WAITS: usize = 8;
const SUMMARY_OUTPUT_BYTES: usize = 1024;
const SUMMARY_COMMAND_BYTES: usize = 96;
const SUMMARY_NAME_BYTES: usize = 48;
// Compact (~1 KB) bounds for park confirmations: the agent ends its turn immediately, and the
// resuming wake delivers the full verdict, output, and offer.
pub(super) const PARK_OUTPUT_LINES: usize = 3;
const PARK_OUTPUT_BYTES: usize = 200;
const PARK_DESCRIBED_BYTES: usize = 128;
const PARK_OFFER_BYTES: usize = 160;

#[derive(Clone, Copy, Debug, Default)]
pub struct GateInspectionRequest<'a> {
    pub view: GateInspectionView,
    pub process_id: Option<u32>,
    pub commit: Option<&'a str>,
}

impl GateInspectionRequest<'static> {
    pub const PROCESSES: Self = Self {
        view: GateInspectionView::Processes,
        process_id: None,
        commit: None,
    };
}

#[derive(Debug)]
pub struct GateInspector {
    pub(super) state: Arc<Mutex<BrokerBuildState>>,
    pub(super) park_request: Mutex<Option<super::parking::ParkRequest>>,
    previous: Mutex<Option<Sample>>,
    pub(super) progress_evidence: Mutex<super::parking::ProgressEvidence>,
    /// The stall evidence and attempt a parked wake last reported, so that
    /// re-parking on unchanged evidence never wakes the agent again.
    pub(super) reported_stall: Mutex<Option<Value>>,
    /// Canonical checkout's shared VM image cache: gates waiting on provisioning are blocked on
    /// another checkout's builder, so builder progress is read here rather than from this worktree.
    shared_vm_cache: Option<PathBuf>,
    /// The shared state directory and this chat's identity, through which a
    /// reply names the chat's most recent retained gate output even when no
    /// attempt is running and none has finished since the host started.
    output_logs: Option<(PathBuf, String)>,
    remote_runs: Option<(PathBuf, String)>,
    worktree: Option<PathBuf>,
    /// The chat's workspace as its host last handed it to the broker, from
    /// which a reply with no gate running says what the range is offered.
    workspace: Option<Arc<Mutex<crate::ChatWorkspace>>>,
}

#[derive(Debug)]
struct Sample {
    attempt: String,
    at: Instant,
    counters: BTreeMap<(u32, u64), u64>,
}

/// One local process of the broker's child tree, read once and rendered by
/// either view. Heavyweight builds/tests/VMs run under `SDScheduler` and are
/// reported via `remote_runs`.
struct ProcessRecord {
    pid: u32,
    parent: u32,
    start_ticks: u64,
    state: String,
    cpu_ticks: u64,
    name: String,
    command: String,
    io: String,
    thread_waits: BTreeMap<String, usize>,
}

/// Query `SDScheduler` for live runs belonging to this chat's active attempt
/// (matching `attempt_id`, or `chat_id` when a request names no attempt).
/// Returns an empty observation without `truncated` when no daemon socket is
/// bound, so unit tests and offline hosts never report false staleness.
pub(super) fn remote_run_evidence(socket: &Path, chat: &str, attempt: &str) -> Value {
    use std::os::unix::fs::FileTypeExt;
    let is_socket =
        fs::symlink_metadata(socket).is_ok_and(|metadata| metadata.file_type().is_socket());
    if !is_socket {
        return json!({
            "runs": [],
            "requests": [],
            "truncated": false,
            "started_runs": 0,
            "finished_runs": 0,
        });
    }
    let Ok(status) = seeddesk_workflow::sdscheduler_ipc::status(socket, Duration::from_secs(2))
    else {
        return json!({
            "runs": [],
            "requests": [],
            "truncated": true,
            "started_runs": 0,
            "finished_runs": 0,
        });
    };
    let matches_request = |req_attempt: Option<&str>, req_chat: Option<&str>| match req_attempt {
        Some(req_id) if !req_id.is_empty() && !attempt.is_empty() => req_id == attempt,
        _ => req_chat == Some(chat),
    };
    let mut request_ids = BTreeSet::new();
    let mut active_requests = Vec::new();
    let mut started_runs: u64 = 0;
    let mut finished_runs: u64 = 0;
    let mut requests = Vec::new();
    for active in &status.active {
        if !matches_request(active.attempt_id.as_deref(), active.chat_id.as_deref()) {
            continue;
        }
        request_ids.insert(active.id);
        active_requests.push((active.id, active.cancelling));
        let running = active.jobs.get("running").copied().unwrap_or(0);
        let passed = active.jobs.get("passed").copied().unwrap_or(0);
        let failed = active.jobs.get("failed").copied().unwrap_or(0);
        started_runs += running + passed + failed;
        finished_runs += passed + failed;
        let mut req_entry = json!({
            "id": active.id,
            "state": "active",
            "phase": active.phase,
            "cancelling": active.cancelling,
            "preparing_runners": active.preparing_runners,
            "queue": active.queue,
            "priority": active.priority,
            "jobs": active.jobs,
        });
        if active.failed_checks > 0 {
            req_entry["failed_checks"] = json!(active.failed_checks);
        }
        requests.push(req_entry);
    }
    for waiting in &status.waiting {
        if !matches_request(waiting.attempt_id.as_deref(), waiting.chat_id.as_deref()) {
            continue;
        }
        request_ids.insert(waiting.id);
        requests.push(json!({
            "id": waiting.id,
            "state": "waiting",
            "queue": waiting.queue,
            "priority": waiting.priority,
            "jobs": waiting.jobs,
        }));
    }
    let followed_request_id = status
        .attempts
        .iter()
        .find(|record| !attempt.is_empty() && record.attempt_id == attempt)
        .and_then(|record| record.request_id);
    // Pull real per-job progress telemetry (log bytes/mtime, progress_unfinished,
    // cumulative cpu_seconds, failed_checks) from SDScheduler's requestStatus so
    // stall detection compares genuine work and failing jobs are named immediately.
    let mut job_details: std::collections::HashMap<(u64, String), Value> =
        std::collections::HashMap::new();
    let any_live_request = active_requests.iter().any(|(_, cancelling)| !cancelling);
    let mut failed_jobs = Vec::new();
    let mut cancelled_jobs: u64 = 0;
    let mut cancelled_jobs_already_excluded: u64 = 0;
    for &(req_id, cancelling) in &active_requests {
        if let Ok(detail) = seeddesk_workflow::sdscheduler_ipc::request_status(
            socket,
            req_id,
            Duration::from_secs(2),
        ) {
            if let Some(jobs) = detail.get("jobs").and_then(Value::as_array) {
                for entry in jobs {
                    if let Some(job_id) = entry.get("id").and_then(Value::as_str) {
                        job_details.insert((req_id, job_id.to_owned()), entry.clone());
                        if any_live_request && cancelling {
                            continue;
                        }
                        let state = entry
                            .get("state")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let fc = entry
                            .get("failed_checks")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let error = entry
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let stopped_on_cancellation = entry
                            .get("stopped_on_cancellation")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        // Exclude cancellation-stopped runs with no check failures unconditionally
                        // (including selective `stop_jobs(..., stop_admission=True)` stops where
                        // `cancelling` stays false while unaffected jobs drain).
                        if state == "failed"
                            && fc == 0
                            && (stopped_on_cancellation
                                || matches!(
                                    error,
                                    "Unit stopped on cancellation" | "cancelled before start"
                                ))
                        {
                            cancelled_jobs = cancelled_jobs.saturating_add(1);
                            if stopped_on_cancellation
                                || followed_request_id.is_some_and(|followed| followed != req_id)
                            {
                                cancelled_jobs_already_excluded =
                                    cancelled_jobs_already_excluded.saturating_add(1);
                            }
                            continue;
                        }
                        if state == "failed" || fc > 0 {
                            let mut failed_entry = json!({
                                "job": job_id,
                                "request": req_id,
                                "state": state,
                                "server": entry.get("runner").and_then(Value::as_str).unwrap_or_default(),
                            });
                            if let Some(run_id) = entry
                                .get("run_id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                failed_entry["run"] = json!(run_id);
                            }
                            if fc > 0 {
                                failed_entry["failed_checks"] = json!(fc);
                            }
                            if !error.is_empty() {
                                failed_entry["error"] = json!(clip(error, SUMMARY_COMMAND_BYTES));
                            }
                            failed_jobs.push(failed_entry);
                        }
                    }
                }
            }
        }
    }
    failed_jobs.sort_by(|a, b| {
        let a_running = a["state"].as_str() != Some("running");
        let b_running = b["state"].as_str() != Some("running");
        (a_running, a["job"].as_str(), a["request"].as_u64()).cmp(&(
            b_running,
            b["job"].as_str(),
            b["request"].as_u64(),
        ))
    });
    failed_jobs.truncate(16);
    let mut runs = Vec::new();
    for run in &status.runs {
        if !request_ids.contains(&run.request) {
            continue;
        }
        let detail = job_details.get(&(run.request, run.job.clone()));
        let mut progress = serde_json::Map::new();
        let mut run_failed_checks = 0_u64;
        if let Some(entry) = detail {
            if let Some(v) = entry.get("log_bytes").filter(|v| !v.is_null()) {
                progress.insert("size_bytes".to_owned(), v.clone());
            }
            if let Some(v) = entry.get("log_mtime").filter(|v| !v.is_null()) {
                progress.insert("modified_ns".to_owned(), v.clone());
            }
            if let Some(v) = entry.get("progress_unfinished").filter(|v| !v.is_null()) {
                progress.insert("progress_unfinished".to_owned(), v.clone());
            }
            if let Some(v) = entry.get("cpu_seconds").filter(|v| !v.is_null()) {
                progress.insert("cpu_seconds".to_owned(), v.clone());
            }
            run_failed_checks = entry
                .get("failed_checks")
                .and_then(Value::as_u64)
                .unwrap_or(0);
        }
        // Fall back to CPU > 0.05 only when an older daemon omits log counters. Never include
        // wall-clock `run.seconds` in `progress` or a deadlocked 0%-CPU job would appear to
        // advance.
        if progress.is_empty() {
            if let Some(cpu) = run.cpu.filter(|cpu| *cpu > 0.05) {
                progress.insert("cpu_active".to_owned(), json!((cpu * 10.0).round() / 10.0));
            }
        }
        let progress_value = if progress.is_empty() {
            Value::Null
        } else {
            Value::Object(progress)
        };
        let mut run_entry = json!({
            "run": run.run,
            "job": run.job,
            "request": run.request,
            "server": run.runner,
            "extra": run.extra,
            "seconds": run.seconds,
            "cpu": run.cpu,
            "ram": run.ram,
            "progress": progress_value,
        });
        if run_failed_checks > 0 {
            run_entry["failed_checks"] = json!(run_failed_checks);
        }
        runs.push(run_entry);
    }
    runs.sort_by(|a, b| a["run"].as_str().cmp(&b["run"].as_str()));
    let mut remote = json!({
        "runs": runs,
        "requests": requests,
        "truncated": false,
        "started_runs": started_runs,
        "finished_runs": finished_runs,
    });
    if !failed_jobs.is_empty() {
        remote["failed_jobs"] = Value::Array(failed_jobs);
    }
    if cancelled_jobs > 0 {
        remote["cancelled_jobs"] = json!(cancelled_jobs);
    }
    if cancelled_jobs_already_excluded > 0 {
        remote["cancelled_jobs_already_excluded"] = json!(cancelled_jobs_already_excluded);
    }
    remote
}

pub(super) fn parse_discovery_children(reader: impl Read) -> std::io::Result<Vec<u32>> {
    const LIMIT: usize = 16 * 1024;
    let mut bytes = Vec::new();
    reader.take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Err(std::io::Error::other("children list exceeds its bound"));
    }
    let text = std::str::from_utf8(&bytes).map_err(std::io::Error::other)?;
    text.split_whitespace()
        .map(|token| {
            token
                .parse::<u32>()
                .ok()
                .filter(|pid| *pid > 0)
                .ok_or_else(|| std::io::Error::other("invalid child identity"))
        })
        .collect()
}

impl GateInspector {
    pub fn new(state: Arc<Mutex<BrokerBuildState>>, shared_vm_cache: Option<PathBuf>) -> Self {
        Self {
            state,
            park_request: Mutex::new(None),
            previous: Mutex::new(None),
            progress_evidence: Mutex::new(super::parking::ProgressEvidence::default()),
            reported_stall: Mutex::new(None),
            shared_vm_cache,
            output_logs: None,
            remote_runs: None,
            worktree: None,
            workspace: None,
        }
    }

    pub fn with_workspace(mut self, workspace: Arc<Mutex<crate::ChatWorkspace>>) -> Self {
        self.workspace = Some(workspace);
        self
    }

    pub fn with_output_logs(mut self, shared_state_directory: PathBuf, chat: String) -> Self {
        self.output_logs = Some((shared_state_directory, chat));
        self
    }

    pub fn with_remote_runs(mut self, execution: PathBuf, chat: String) -> Self {
        self.remote_runs = Some((execution, chat));
        self
    }

    pub fn with_worktree(mut self, worktree: PathBuf) -> Self {
        self.worktree = Some(worktree);
        self
    }

    pub fn cancel(&self, attempt_id: &str) -> VmPortalReply {
        let Ok(state) = self.state.lock() else {
            return unavailable();
        };
        let Some(active) = state
            .active
            .as_ref()
            .filter(|active| active.attempt_id == attempt_id)
        else {
            return VmPortalReply::new(VmPortalOutcome::Refused,
                "That gate attempt is no longer active. Inspect the current gate before cancelling it.",
                json!({"attempt_id": attempt_id}));
        };
        let requested =
            active
                .cancellation
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);
        if requested.is_ok() {
            active.attention.notify();
        }
        match requested {
            Ok(_) | Err(1) => VmPortalReply::new(VmPortalOutcome::Ok,
                CANCELLATION_PENDING_NOTICE,
                json!({"attempt_id": attempt_id, "cancellation_requested": true})),
            Err(_) => VmPortalReply::new(VmPortalOutcome::Refused,
                "The gate has finished its cancellable work and is publishing its result. Inspect it for completion.",
                json!({"attempt_id": attempt_id, "phase": "finalizing"})),
        }
    }

    /// Reads the live attempt and retained proof under one lock so both reflect one moment. Must
    /// answer for a named `commit` even when `active: false`, so callers can distinguish an
    /// accepted commit from one that never ran.
    pub fn inspect(&self, request: &GateInspectionRequest<'_>) -> VmPortalReply {
        self.inspect_inner(request, true)
    }

    pub(super) fn inspect_for_observer(&self) -> VmPortalReply {
        self.inspect_inner(&GateInspectionRequest::PROCESSES, false)
    }

    fn inspect_inner(
        &self,
        request: &GateInspectionRequest<'_>,
        acknowledge_failures: bool,
    ) -> VmPortalReply {
        let (active, acceptance, attestation, finished_source, last_attempt) = match self
            .state
            .lock()
        {
            Ok(mut state) => {
                let active = state.active.clone();
                let acceptance = retained_acceptance(state.attestation.as_ref(), request.commit);
                let attestation = state.attestation.clone();
                let finished_source = state.last_finished.as_ref().and_then(|end| {
                    end.source_attribution.clone().map(|report| {
                        json!({
                            "attempt_id": end.attempt_id,
                            "revision_oid": end.revision_oid,
                            "source_attribution": if request.view == GateInspectionView::Summary {
                                crate::gate::focused_source::Receipts::compact_report(report)
                            } else {
                                report
                            },
                        })
                    })
                });
                let last_attempt = if active.is_none() {
                    if acknowledge_failures {
                        if let Some(end) = state.last_finished.as_ref() {
                            if state.owed_completion.as_deref() == Some(end.attempt_id.as_str()) {
                                state.owed_completion = None;
                            }
                        }
                    }
                    state.last_finished.as_ref().map(last_attempt_json)
                } else {
                    None
                };
                (
                    active,
                    acceptance,
                    attestation,
                    finished_source,
                    last_attempt,
                )
            }
            Err(_) => return unavailable(),
        };
        let Some(active) = active else {
            let latest_output_log = self
                .output_logs
                .as_ref()
                .and_then(|(shared, chat)| crate::latest_gate_log(shared, chat));
            // Inspected outside the state lock: it is Git reads, and a gate
            // starting meanwhile must not wait for them.
            let offer = self.workspace.as_ref().map(|workspace| {
                let workspace = workspace
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                crate::gate::OfferReport::inspect(&workspace, attestation.as_ref()).json()
            });
            return VmPortalReply::new(
                VmPortalOutcome::Ok,
                "No gate is running for this chat. retained_acceptance reports the durable proof this chat's broker still holds, which is a read and never offers, forces or refreshes Try or Merge. offer says what this chat's range is offered once a gate accepts it, and which paths decided that, from the inspection the window's own control comes from. latest_output_log names the complete retained output of this chat's most recent authoritative gate, if one is still retained. last_attempt reports the most recent finished gate or diagnostic attempt from this host session, including its outcome and retained output log.",
                json!({"active": false, "retained_acceptance": acceptance,
                    "last_attempt": last_attempt,
                    "last_diagnostic_source": finished_source,
                    "offer": offer, "latest_output_log": latest_output_log}),
            );
        };
        // The inspection's time slice is the broker's own budget: behaviour time.
        let began = seeddesk_core::clock::behaviour();
        let mut records = Vec::<ProcessRecord>::new();
        let mut requested = None;
        let mut counters = BTreeMap::new();
        let mut pending = VecDeque::new();
        if let Some(role) = &active.process_role {
            pending.push_back((role.process.clone(), None));
        }
        let mut seen = BTreeSet::new();
        let mut thread_count = 0;
        let mut truncated = false;
        let mut discovery_incomplete = active.process_role.is_none();
        while let Some((identity, parent)) = pending.pop_front() {
            if records.len() >= MAX_PROCESSES
                || seeddesk_core::clock::behaviour_since(began) >= INSPECTION_BUDGET
            {
                truncated = true;
                break;
            }
            if !seen.insert((identity.pid, identity.start_ticks)) {
                continue;
            }
            // Pin the proc directory itself so a recycled PID cannot redirect
            // later file reads to an unrelated process.
            let Ok(process_directory) = File::open(format!("/proc/{}", identity.pid)) else {
                discovery_incomplete = true;
                continue;
            };
            // descriptor-path: in-process this process reads below the /proc directory
            // it holds open
            let directory = format!("/proc/self/fd/{}", process_directory.as_raw_fd());
            let Ok(stat) = process_stat_at(Path::new(&format!("{directory}/stat"))) else {
                discovery_incomplete = true;
                continue;
            };
            if stat.start_ticks != identity.start_ticks
                || parent.is_some_and(|pid| stat.parent != pid)
            {
                discovery_incomplete = true;
                continue;
            }
            let detailed = request.process_id == Some(identity.pid);
            let mut threads = Vec::new();
            let mut unnamed_threads = 0_usize;
            let mut waits = BTreeMap::<String, usize>::new();
            match fs::read_dir(format!("{directory}/task")) {
                Ok(entries) => {
                    for entry in entries {
                        if thread_count >= MAX_THREADS
                            || seeddesk_core::clock::behaviour_since(began) >= INSPECTION_BUDGET
                        {
                            truncated = true;
                            break;
                        }
                        thread_count += 1;
                        let Ok(entry) = entry else {
                            discovery_incomplete = true;
                            continue;
                        };
                        let Some(tid) = entry
                            .file_name()
                            .to_str()
                            .and_then(|name| name.parse::<u32>().ok())
                            .filter(|pid| *pid > 0)
                        else {
                            discovery_incomplete = true;
                            continue;
                        };
                        let path = entry.path();
                        match File::open(path.join("children")).and_then(parse_discovery_children) {
                            Err(_) => {
                                discovery_incomplete = true;
                            }
                            Ok(children) => {
                                for pid in children {
                                    match process_stat_at(Path::new(&format!("/proc/{pid}/stat"))) {
                                        Ok(child) if child.parent == identity.pid => {
                                            if pending.len() < MAX_PROCESSES {
                                                pending.push_back((
                                                    ObservedProcess {
                                                        pid,
                                                        start_ticks: child.start_ticks,
                                                    },
                                                    Some(identity.pid),
                                                ));
                                            } else {
                                                truncated = true;
                                            }
                                        }
                                        _ => {
                                            discovery_incomplete = true;
                                        }
                                    }
                                }
                            }
                        }
                        let wait = bounded_text(&path.join("wchan"), 256).trim().to_owned();
                        *waits.entry(wait.clone()).or_default() += 1;
                        if detailed {
                            if threads.len() < DETAIL_THREADS {
                                threads.push(json!({
                                    "tid": tid,
                                    "name": bounded_text(&path.join("comm"), 128).trim(),
                                    "wait_channel": wait,
                                    "syscall": bounded_text(&path.join("syscall"), 512).trim(),
                                }));
                            } else {
                                unnamed_threads += 1;
                            }
                        }
                    }
                }
                Err(_) => {
                    discovery_incomplete = true;
                }
            }
            // A PID may disappear and be reused during any procfs read. Never
            // return evidence after its exact start identity has changed.
            match process_stat_at(Path::new(&format!("/proc/{}/stat", identity.pid))) {
                Ok(current) if current.start_ticks == identity.start_ticks => {}
                _ => {
                    discovery_incomplete = true;
                    continue;
                }
            }
            let name = bounded_text(Path::new(&format!("{directory}/comm")), 64)
                .trim()
                .to_owned();
            counters.insert((identity.pid, identity.start_ticks), stat.cpu_ticks);
            let io = bounded_text(Path::new(&format!("{directory}/io")), 2048);
            if detailed {
                requested = Some(json!({
                    "pid": identity.pid, "parent_pid": stat.parent, "start_ticks": identity.start_ticks,
                    "state": stat.state, "cpu_ticks": stat.cpu_ticks,
                    "command": bounded_text(Path::new(&format!("{directory}/cmdline")), 2048).replace('\0', " "),
                    "io": io,
                    "thread_wait_counts": waits, "threads": threads,
                    "threads_not_listed": unnamed_threads,
                }));
            }
            records.push(ProcessRecord {
                pid: identity.pid,
                parent: stat.parent,
                start_ticks: identity.start_ticks,
                state: stat.state,
                cpu_ticks: stat.cpu_ticks,
                name,
                command: bounded_text(Path::new(&format!("{directory}/cmdline")), 512)
                    .replace('\0', " "),
                io,
                thread_waits: waits,
            });
        }
        let unchanged = self.state.lock().ok().is_some_and(|state| {
            state
                .active
                .as_ref()
                .is_some_and(|current| current.attempt_id == active.attempt_id)
        });
        if !unchanged {
            return VmPortalReply::new(
                VmPortalOutcome::Ok,
                "That gate ended during inspection. Inspect again for the current state.",
                json!({"active": false, "attempt_id": active.attempt_id, "ended_during_inspection": true,
                    "retained_acceptance": acceptance}),
            );
        }
        let mut tree_incomplete = truncated;
        if let Some(role) = &active.process_role {
            match process_stat_at(Path::new(&format!("/proc/{}/stat", role.process.pid))) {
                Ok(current) if current.start_ticks == role.process.start_ticks => {}
                _ => {
                    records.clear();
                    counters.clear();
                    requested = None;
                    tree_incomplete = true;
                    discovery_incomplete = true;
                }
            }
        }
        let mut delta = Value::Null;
        let mut process_deltas = None;
        if let Ok(mut previous) = self.previous.lock() {
            if let Some(before) = previous
                .as_ref()
                .filter(|before| before.attempt == active.attempt_id)
            {
                let deltas = counters
                    .iter()
                    .filter_map(|(identity, value)| {
                        before
                            .counters
                            .get(identity)
                            .map(|old| (*identity, value.saturating_sub(*old)))
                    })
                    .collect::<BTreeMap<_, _>>();
                let advanced: u64 = deltas.values().sum();
                delta = json!({"sample_seconds": began.saturating_duration_since(before.at).as_secs_f64(), "surviving_process_cpu_ticks": advanced});
                process_deltas = Some(deltas);
            }
            *previous = Some(Sample {
                attempt: active.attempt_id.clone(),
                at: began,
                counters,
            });
        }
        let failure_diagnostics = active.output.lock().ok().map(|output| output.diagnostics());
        let source_attribution = active
            .diagnostic
            .as_ref()
            .filter(|diagnostic| diagnostic.operation == "focused_command")
            .and_then(|_| {
                active.output.lock().ok().map(|output| {
                    if request.view == GateInspectionView::Summary {
                        output.source_receipts.inspection_report()
                    } else {
                        output.source_receipts.report()
                    }
                })
            });
        let output = active.output.lock().ok().map(|output| {
            let bytes = &output.tail;
            String::from_utf8_lossy(&bytes.iter().copied().collect::<Vec<_>>()).into_owned()
        });
        let requested_process_observed = request
            .process_id
            .map(|pid| records.iter().any(|process| process.pid == pid));
        let shared_vm = may_wait_for_the_shared_vm_image(&active).then(|| {
            super::shared_vm::report(self.shared_vm_cache.as_deref(), crate::now_unix_ms())
        });
        let host_pressure = json!({
            "cpu": bounded_text(Path::new("/proc/pressure/cpu"), 1024),
            "memory": bounded_text(Path::new("/proc/pressure/memory"), 1024),
            "io": bounded_text(Path::new("/proc/pressure/io"), 1024),
        });
        let shared_state = self.workspace.as_ref().and_then(|workspace| {
            workspace.lock().ok().and_then(|workspace| {
                crate::shared_seeddesk_state_directory(&workspace.common_git_directory).ok()
            })
        });
        let job_progress =
            seeddesk_workflow::live_gate::observe(shared_state.as_deref(), &active.attempt_id);
        let queued = active.queued
            || job_progress
                .as_ref()
                .is_some_and(|progress| progress.queued);
        let mut data = json!({
            "failure_diagnostics": failure_diagnostics,
            "active": true, "attempt_id": active.attempt_id, "revision_oid": active.head_oid,
            "flake_gate": active.flake_gate,
            "gate": gate_label(&active),
            // Bounded diagnostic summary (the full command lives on line 1 of the retained log);
            // diagnostics accept nothing regardless of exit status and can be parked like a gate.
            "diagnostic": active.diagnostic.as_ref().map(|diagnostic| json!({
                "operation": diagnostic.operation,
                "vm_case": diagnostic.vm_case,
                "described": diagnostic.describe(),
            })),
            "preview": active.preview.as_ref().map(PreviewScope::label), "phase": active.phase,
            // What the range this acceptance gates is offered once it passes,
            // bounded like the rest of the summary; the processes view names
            // every path.
            "offer": active.offer.as_ref().map(crate::gate::OfferReport::compact_json),
            "elapsed_seconds": seeddesk_core::clock::behaviour_since(active.started_at).as_secs(),
            "queued": queued, "broker_owns_wait": active.detached.load(Ordering::Acquire),
            "updating": job_progress.as_ref().is_some_and(|progress| progress.updating),
            "preparing_workspace": job_progress.as_ref().is_some_and(|progress| progress.preparing_workspace),
            "cancellation_requested": active.cancellation.load(Ordering::Acquire) == 1,
            "clock_ticks_per_second": unsafe { libc::sysconf(libc::_SC_CLK_TCK) },
            "progress_since_previous_inspection": delta,
            "output_log": active.output_log,
            "requested_process_id": request.process_id,
            "requested_process_observed": requested_process_observed,
            "requested_process": requested,
            "truncated": tree_incomplete || discovery_incomplete,
            "job_progress": job_progress.as_ref().and_then(|progress| progress.jobs),
            "failed_checks": job_progress.as_ref().and_then(|progress| progress.failed_checks),
            "retained_acceptance": acceptance,
            "host_pressure": host_pressure,
        });
        // Ordinary gates carry no focused Cargo source report. Keep their
        // bounded inspection free of an empty diagnostic-only field.
        if let Some(source_attribution) = source_attribution {
            data["source_attribution"] = source_attribution;
        }
        if let Some((execution, chat)) = &self.remote_runs {
            data["remote_runs"] = remote_run_evidence(execution, chat, &active.attempt_id);
            if data["remote_runs"]["runs"]
                .as_array()
                .is_some_and(|runs| !runs.is_empty())
            {
                data["queued"] = json!(false);
            }
        }
        if let Some(shared) = shared_state.as_deref().or_else(|| {
            self.output_logs
                .as_ref()
                .map(|(shared, _)| shared.as_path())
        }) {
            // Avoid reading the host lock table on ordinary samples. Only the
            // exact kernel waiter can match, even if several gates are queued.
            let candidates: Vec<_> = records
                .iter()
                .filter(|p| {
                    p.thread_waits.keys().any(|w| w.contains("lock"))
                        || p.command.contains("test_jobs.py")
                })
                .map(|p| (p.pid, p.start_ticks))
                .collect();
            if let Some(slot) = super::scan_slot::report(shared, &candidates, crate::now_unix_ms())
            {
                if data["remote_runs"]["runs"]
                    .as_array()
                    .is_none_or(Vec::is_empty)
                {
                    data["queued"] = json!(true);
                }
                data["tree_check_scan_slot"] = slot;
            }
        }
        let message = match request.view {
            GateInspectionView::Processes => {
                data["view"] = json!("processes");
                data["offer"] = json!(active.offer.as_ref().map(crate::gate::OfferReport::json));
                data["output_tail"] = json!(output);
                if let Some(shared_vm) = shared_vm {
                    data["shared_vm_provisioning"] = shared_vm;
                }
                data["processes"] = records
                    .iter()
                    .map(|process| {
                        json!({
                            "pid": process.pid, "parent_pid": process.parent,
                            "start_ticks": process.start_ticks, "state": process.state,
                            "cpu_ticks": process.cpu_ticks, "command": process.command,
                            "io": process.io,
                            "thread_wait_counts": process.thread_waits,
                        })
                    })
                    .collect();
                data["evidence_limits"] = json!("Local procfs covers the broker child wrapper tree only; SDScheduler runs execute in remote_runs. Missing local entries can mean exit or denied access.");
                "Gate evidence for this chat, with SDScheduler runs and the local wrapper process tree. job_progress reports exact-attempt completed jobs when available; output_tail is recent output and output_log retains complete output. Pass a process_id from the local tree to inspect its thread wait channels and syscalls. Elapsed time and broker heartbeats alone do not prove progress or a hang."
            }
            GateInspectionView::Summary => {
                data["view"] = json!("summary");
                if let Some(remote) = data.get_mut("remote_runs") {
                    if let Some(runs) = remote["runs"].as_array_mut() {
                        let total = runs.len();
                        runs.sort_by_key(|run| run["failed_checks"].as_u64().unwrap_or(0) == 0);
                        runs.truncate(2);
                        for run in runs {
                            if let Some(server) = run["server"].as_str() {
                                run["server"] = json!(clip(server, SUMMARY_NAME_BYTES));
                            }
                        }
                        remote["total_runs"] = json!(total);
                    }
                    if let Some(failed) =
                        remote.get_mut("failed_jobs").and_then(Value::as_array_mut)
                    {
                        failed.truncate(8);
                        for entry in failed {
                            if let Some(server) = entry["server"].as_str() {
                                entry["server"] = json!(clip(server, SUMMARY_NAME_BYTES));
                            }
                        }
                    }
                }
                let remote_bytes = data
                    .get("remote_runs")
                    .map_or(0, |remote| remote.to_string().len() + 16);
                let tail_budget = SUMMARY_OUTPUT_BYTES.saturating_sub(remote_bytes).max(384);
                data["output_tail"] = json!(output
                    .as_deref()
                    .map(|output| summary_tail(output, tail_budget)));
                if let Some(shared_vm) = &shared_vm {
                    data["shared_vm_provisioning"] = super::shared_vm::summary(shared_vm);
                }
                data["process_summary"] = process_summary(&records, process_deltas.as_ref());
                data["evidence_limits"] = json!("Local procfs covers the broker child wrapper tree only; SDScheduler job execution is reported in remote_runs.");
                "This chat's gate. Compare SDScheduler remote_runs progress, job_progress and output growth; elapsed time and heartbeats prove neither progress nor a stall. Use view processes for local wrapper processes or process_id for threads. output_log retains the complete output."
            }
        };
        data["inspection_seconds"] =
            json!(seeddesk_core::clock::behaviour_since(began).as_secs_f64());
        if acknowledge_failures {
            if let Ok(mut evidence) = self.progress_evidence.lock() {
                evidence.acknowledge_inspected_failures(&data);
            }
        }
        let message = data["tree_check_scan_slot"]["summary"]
            .as_str()
            .unwrap_or(message)
            .to_owned();
        VmPortalReply::new(VmPortalOutcome::Ok, message, data)
    }

    pub(super) fn live_failure_counts(&self, attempt_id: &str) -> (u64, u64) {
        let shared_state = self.workspace.as_ref().and_then(|workspace| {
            workspace.lock().ok().and_then(|workspace| {
                crate::shared_seeddesk_state_directory(&workspace.common_git_directory).ok()
            })
        });
        let progress = seeddesk_workflow::live_gate::observe(shared_state.as_deref(), attempt_id);
        let raw_failed = progress
            .as_ref()
            .and_then(|progress| progress.jobs)
            .map_or(0, |jobs| u64::from(jobs.failed));
        let remote = self
            .remote_runs
            .as_ref()
            .map(|(execution, chat)| remote_run_evidence(execution, chat, attempt_id));
        let failed = super::parking::effective_failed_jobs_from(raw_failed, remote.as_ref());
        let checks = progress
            .as_ref()
            .and_then(|progress| progress.failed_checks)
            .map_or(0, u64::from);
        (failed, checks)
    }
}

/// What `active` is, as a person names it: either gate, or the diagnostic it
/// runs; `None` for an acceptance whose preview is not bound yet.
fn gate_label(active: &ActiveGateAttempt) -> Option<&'static str> {
    if active.flake_gate {
        Some("Flake Gate")
    } else if let Some(diagnostic) = &active.diagnostic {
        Some(diagnostic.title())
    } else {
        Some("Authoritative gate")
    }
}

/// Whether `active` can be waiting for the shared provisioned VM image, and
/// so whether its answers report what that image's builders published. An
/// attempt whose kind is not named yet keeps the report.
fn may_wait_for_the_shared_vm_image(active: &ActiveGateAttempt) -> bool {
    let kind = if active.flake_gate {
        Some(BuildRequestKind::FlakeGate)
    } else {
        active
            .diagnostic
            .as_ref()
            .and_then(DiagnosticOperation::kind)
    };
    kind.is_none_or(BuildRequestKind::may_boot_the_shared_vm_image)
}

/// Confirmation payload returned on an accepted park instead of an inspection; not actionable
/// evidence, as the agent must end its turn and await the wake carrying the verdict, output, and
/// offer.
pub(super) fn park_confirmation(active: &ActiveGateAttempt) -> Value {
    let output = super::parking::output_tail(&active.output, usize::MAX);
    json!({
        "parked": true,
        "attempt_id": active.attempt_id,
        "gate": gate_label(active),
        "described": active.diagnostic.as_ref()
            .map(|diagnostic| clip(&diagnostic.describe(), PARK_DESCRIBED_BYTES)),
        "revision_oid": active.head_oid,
        "phase": active.phase,
        "queued": active.queued,
        "elapsed_seconds": seeddesk_core::clock::behaviour_since(active.started_at).as_secs(),
        "output_log": active.output_log,
        "output_tail": last_lines(&summary_tail(&output, PARK_OUTPUT_BYTES), PARK_OUTPUT_LINES),
        "offer": active.offer.as_ref().map(|offer| json!({
            "offer": offer.offer.word(),
            "summary": clip(&offer.offer.summary(), PARK_OFFER_BYTES),
        })),
    })
}

fn last_lines(text: &str, count: usize) -> String {
    let lines = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

fn process_summary(records: &[ProcessRecord], deltas: Option<&BTreeMap<(u32, u64), u64>>) -> Value {
    let delta = |process: &ProcessRecord| {
        deltas.map(|deltas| {
            deltas
                .get(&(process.pid, process.start_ticks))
                .copied()
                .unwrap_or(0)
        })
    };
    let mut states = BTreeMap::<&str, usize>::new();
    let mut waits = BTreeMap::<&str, usize>::new();
    let mut commands = BTreeMap::<&str, (usize, u64, Option<u64>)>::new();
    for process in records {
        *states.entry(process.state.as_str()).or_default() += 1;
        for (wait, threads) in &process.thread_waits {
            *waits.entry(wait.as_str()).or_default() += threads;
        }
        let command = commands.entry(process.name.as_str()).or_default();
        command.0 += 1;
        command.1 = command.1.saturating_add(process.cpu_ticks);
        command.2 = delta(process).map(|ticks| command.2.unwrap_or(0).saturating_add(ticks));
    }
    let mut commands = commands.into_iter().collect::<Vec<_>>();
    commands.sort_by(|(_, left), (_, right)| {
        right
            .2
            .cmp(&left.2)
            .then(right.1.cmp(&left.1))
            .then(right.0.cmp(&left.0))
    });
    let mut busiest = records.iter().collect::<Vec<_>>();
    busiest.sort_by(|left, right| {
        delta(right)
            .cmp(&delta(left))
            .then(right.cpu_ticks.cmp(&left.cpu_ticks))
    });
    let mut waits = waits.into_iter().collect::<Vec<_>>();
    waits.sort_by(|(left_wait, left), (right_wait, right)| {
        right.cmp(left).then(left_wait.cmp(right_wait))
    });
    let uninterruptible = records
        .iter()
        .filter(|process| process.state == "D")
        .collect::<Vec<_>>();
    json!({
        "observed": records.len(),
        "states": states,
        "commands": commands.iter().take(SUMMARY_COMMANDS).map(|(name, (processes, ticks, since))| json!({
            "command": clip(name, SUMMARY_NAME_BYTES), "processes": processes, "cpu_ticks": ticks,
            "cpu_ticks_since_previous": since,
        })).collect::<Vec<_>>(),
        "omitted_commands": commands.len().saturating_sub(SUMMARY_COMMANDS),
        "busiest": busiest.iter().take(SUMMARY_BUSIEST).map(|process| json!({
            "pid": process.pid, "state": process.state, "command": short_command(process),
            "cpu_ticks": process.cpu_ticks, "cpu_ticks_since_previous": delta(process),
        })).collect::<Vec<_>>(),
        "uninterruptible": uninterruptible.iter().take(SUMMARY_UNINTERRUPTIBLE).map(|process| json!({
            "pid": process.pid, "command": short_command(process),
            "wait_channels": process.thread_waits.keys()
                .filter(|wait| !wait.is_empty() && *wait != "0").take(SUMMARY_UNINTERRUPTIBLE_WAITS)
                .map(|wait| clip(wait, SUMMARY_NAME_BYTES)).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "omitted_uninterruptible": uninterruptible.len().saturating_sub(SUMMARY_UNINTERRUPTIBLE),
        "thread_waits": waits.iter().take(SUMMARY_WAITS).map(|(wait, threads)| json!({
            "wait_channel": clip(wait, SUMMARY_NAME_BYTES), "threads": threads,
        })).collect::<Vec<_>>(),
        "omitted_wait_channels": waits.len().saturating_sub(SUMMARY_WAITS),
    })
}

fn short_command(process: &ProcessRecord) -> String {
    let command = process.command.trim();
    if command.is_empty() {
        return format!("[{}]", process.name);
    }
    let (program, arguments) = command.split_once(' ').unwrap_or((command, ""));
    let program = program.rsplit('/').next().unwrap_or(program);
    if arguments.is_empty() {
        clip(program, SUMMARY_COMMAND_BYTES)
    } else {
        clip(&format!("{program} {arguments}"), SUMMARY_COMMAND_BYTES)
    }
}

fn json_bytes(character: char) -> usize {
    match character {
        '"' | '\\' | '\n' | '\t' | '\r' | '\u{8}' | '\u{c}' => 2,
        character if u32::from(character) < 0x20 => 6,
        character => character.len_utf8(),
    }
}

pub(super) fn clip(text: &str, budget: usize) -> String {
    let mut used = 0;
    for (index, character) in text.char_indices() {
        used += json_bytes(character);
        if used > budget {
            let mut kept = 0;
            let end = text[..index]
                .char_indices()
                .find(|(_, character)| {
                    kept += json_bytes(*character);
                    kept > budget.saturating_sub('…'.len_utf8())
                })
                .map_or(index, |(end, _)| end);
            return format!("{}…", &text[..end]);
        }
    }
    text.to_owned()
}

/// The end of the gate's output, from a line start, without terminal control
/// sequences: escapes would make a short tail several times longer as JSON.
fn summary_tail(output: &str, maximum: usize) -> String {
    let mut from = output.len().saturating_sub(maximum.saturating_mul(4));
    while !output.is_char_boundary(from) {
        from += 1;
    }
    let mut text = String::new();
    let mut characters = output[from..].chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\u{1b}' => {
                // A CSI sequence runs to its final byte; any other escape is
                // one character long.
                if characters.next_if_eq(&'[').is_some() {
                    for next in characters.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&next) {
                            break;
                        }
                    }
                }
            }
            '\n' | '\t' => text.push(character),
            character if character.is_control() => {}
            character => text.push(character),
        }
    }
    let mut start = text.len();
    let mut used = 0;
    for (index, character) in text.char_indices().rev() {
        used += json_bytes(character);
        if used > maximum {
            break;
        }
        start = index;
    }
    let mut tail = &text[start..];
    if from > 0 || start > 0 {
        if let Some(line) = tail.find('\n').filter(|line| line + 1 < tail.len()) {
            tail = &tail[line + 1..];
        }
    }
    tail.to_owned()
}

/// Pure read of the broker's durable acceptance proof (its presence is the verdict, naming source,
/// runtime revision, and preview scope). Offers, forces, and refreshes nothing; Try and Merge rest
/// on the proof itself.
fn retained_acceptance(receipt: Option<&BuildReceipt>, requested: Option<&str>) -> Value {
    let Some(receipt) = receipt else {
        return json!({
            "accepted": false, "verdict": "none recorded",
            "requested_commit": requested,
            "stands_for_requested_commit": requested.map(|_| false),
            "detail": "This chat's broker holds no durable acceptance proof. Nothing here says a gate failed; an unfinished, cancelled and never-started gate all look the same.",
        });
    };
    let preview = PreviewScope::of_gate_selection(&receipt.selection);
    json!({
        "accepted": true, "verdict": "passed", "preview": preview.label(),
        "head_oid": receipt.head_oid,
        "runtime_head_oid": receipt.runtime_head_oid,
        "requested_commit": requested,
        "stands_for_requested_commit": requested.map(|commit| commit == receipt.head_oid),
        "detail": "The authoritative gate accepted this exact commit. Running make check for it again would find every job it ran proven and repeat nothing.",
    })
}

fn last_attempt_json(end: &super::parking::GateCompletion) -> Value {
    let operation = match &end.diagnostic {
        Some(diagnostic) => diagnostic.operation.as_str(),
        None if end.flake_gate => "flake_gate",
        None => "make_check",
    };
    let mut object = serde_json::Map::new();
    object.insert("attempt_id".to_owned(), json!(end.attempt_id));
    object.insert("operation".to_owned(), json!(operation));
    object.insert("revision_oid".to_owned(), json!(end.revision_oid));
    object.insert("succeeded".to_owned(), json!(end.succeeded));
    object.insert("elapsed_seconds".to_owned(), json!(end.elapsed_seconds));
    if let Some(exit_code) = end.exit_code {
        object.insert("exit_code".to_owned(), json!(exit_code));
    }
    if end.host_unusable {
        object.insert("host_unusable".to_owned(), json!(true));
    }
    if let Some(log) = &end.output_log {
        object.insert("output_log".to_owned(), json!(log));
    }
    if !end.output_tail.is_empty() {
        object.insert("output_tail".to_owned(), json!(end.output_tail));
    }
    if let Some(offer) = &end.offer {
        object.insert("offer".to_owned(), json!(offer));
    }
    if let Some(refusal) = &end.preparation_refusal {
        object.insert("preparation_refusal".to_owned(), json!(refusal));
    }
    if let Some(diagnostic) = &end.diagnostic {
        if let Some(command) = &diagnostic.command {
            object.insert("diagnostic_command".to_owned(), json!(command));
        }
        if let Some(vm_case) = &diagnostic.vm_case {
            object.insert("vm_case".to_owned(), json!(vm_case));
        }
    }
    Value::Object(object)
}

fn unavailable() -> VmPortalReply {
    VmPortalReply::new(
        VmPortalOutcome::Unavailable,
        "Gate inspection is unavailable in this chat host.",
        json!({}),
    )
}

pub(super) fn bounded_text(path: &Path, maximum: usize) -> String {
    let mut bytes = Vec::new();
    if let Ok(file) = File::open(path) {
        let _ = file.take(maximum as u64).read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

pub(super) struct ProcessStat {
    pub(super) parent: u32,
    pub(super) start_ticks: u64,
    pub(super) state: String,
    pub(super) cpu_ticks: u64,
}

pub(super) fn process_stat_at(path: &Path) -> std::io::Result<ProcessStat> {
    let mut value = String::new();
    File::open(path)?.take(4097).read_to_string(&mut value)?;
    if value.len() > 4096 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "process stat exceeds its bound",
        ));
    }
    parse_process_stat(&value)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid process stat"))
}

fn parse_process_stat(value: &str) -> Option<ProcessStat> {
    let fields = value
        .rsplit_once(") ")?
        .1
        .split_whitespace()
        .collect::<Vec<_>>();
    Some(ProcessStat {
        state: fields.first()?.to_string(),
        parent: fields.get(1)?.parse().ok()?,
        start_ticks: fields.get(19)?.parse().ok()?,
        cpu_ticks: fields
            .get(11)?
            .parse::<u64>()
            .ok()?
            .saturating_add(fields.get(12)?.parse().ok()?),
    })
}

#[cfg(test)]
mod tests {
    use super::super::state::ActiveBrokerBuild;
    use super::*;
    use std::{io::Write, sync::atomic::AtomicUsize};

    #[test]
    fn remote_log_evidence_is_scoped_to_the_owner_and_exact_active_attempt() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::UnixListener;
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("socket");
        let listener = UnixListener::bind(&socket).unwrap();
        let chat = "a".repeat(32);
        let other = "b".repeat(32);
        let chat_for_server = chat.clone();
        let other_for_server = other.clone();
        let worktree = format!("/worktrees/{chat}/worktree");
        let other_worktree = format!("/worktrees/{other}/worktree");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let reply = json!({
                "done": true,
                "protocol_version": 1,
                "slots": 3,
                "draining": false,
                "active": [
                    {
                        "id": 10,
                        "worktree": worktree,
                        "chat_id": chat_for_server,
                        "base": "abc",
                        "commit": "def",
                        "seconds": 12.0,
                        "extra_builds": 0,
                        "jobs": {"running": 1, "passed": 1, "waiting": 2},
                        "cancelling": false,
                        "home": "builder",
                        "priority": [0, 0],
                        "queue": "main"
                    },
                    {
                        "id": 11,
                        "worktree": other_worktree,
                        "chat_id": other_for_server,
                        "base": "abc",
                        "commit": "def",
                        "seconds": 5.0,
                        "extra_builds": 0,
                        "jobs": {"running": 1},
                        "cancelling": false,
                        "home": "builder",
                        "priority": [0, 0],
                        "queue": "main"
                    }
                ],
                "waiting": [],
                "queues": {},
                "runs": [
                    {
                        "request": 10,
                        "job": "tests-demo",
                        "run": "run-10",
                        "runner": "builder",
                        "extra": false,
                        "on_luck": false,
                        "seconds": 4.5,
                        "cpu": 1.2,
                        "ram": 4096
                    },
                    {
                        "request": 11,
                        "job": "tests-other",
                        "run": "run-11",
                        "runner": "builder",
                        "extra": false,
                        "on_luck": false,
                        "seconds": 2.0
                    }
                ],
                "machines": []
            });
            stream
                .write_all(format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes())
                .unwrap();
        });
        let evidence = remote_run_evidence(&socket, &chat, "attempt-1");
        server.join().unwrap();
        assert_eq!(evidence["truncated"], false);
        assert_eq!(evidence["started_runs"], 2);
        assert_eq!(evidence["finished_runs"], 1);
        assert_eq!(evidence["runs"].as_array().unwrap().len(), 1);
        assert_eq!(evidence["runs"][0]["server"], "builder");
        assert_eq!(evidence["runs"][0]["run"], "run-10");
        assert!(evidence["runs"][0]["progress"].is_object());
        assert_eq!(
            remote_run_evidence(&directory.path().join("missing"), &chat, "attempt-1")["truncated"],
            false
        );
    }

    #[test]
    fn cancellation_is_fenced_to_one_attempt_and_cannot_race_final_publication() {
        let state = Arc::new(Mutex::new(BrokerBuildState::default()));
        let count = Arc::new(AtomicUsize::new(0));
        let inspector = GateInspector::new(Arc::clone(&state), None);
        let first = ActiveBrokerBuild::begin(&state, &count).unwrap();
        let first_id = inspector.inspect(&GateInspectionRequest::default()).data["attempt_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(inspector.cancel(&first_id).outcome, VmPortalOutcome::Ok);
        assert!(first.cancelled());
        assert!(!first.begin_finalization());
        drop(first);
        let second = ActiveBrokerBuild::begin(&state, &count).unwrap();
        assert_eq!(
            inspector.cancel(&first_id).outcome,
            VmPortalOutcome::Refused
        );
        assert!(!second.cancelled());
        let second_id = inspector.inspect(&GateInspectionRequest::default()).data["attempt_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(second.begin_finalization());
        assert_eq!(
            inspector.cancel(&second_id).outcome,
            VmPortalOutcome::Refused
        );
        assert!(!second.cancelled());
    }

    /// A finished gate leaves no active attempt, so `active: false` alone
    /// cannot tell an accepted commit from one that never ran. The retained
    /// proof has to answer for a named commit in exactly that state.
    #[test]
    fn retained_acceptance_answers_for_a_named_commit_with_no_active_gate() {
        use seeddesk_core::repository_apps::GateScope;
        let state = Arc::new(Mutex::new(BrokerBuildState::default()));
        let inspector = GateInspector::new(Arc::clone(&state), None);
        let accepted = "a".repeat(40);
        let other = "b".repeat(40);

        let empty = inspector.inspect(&GateInspectionRequest {
            commit: Some(&accepted),
            ..GateInspectionRequest::default()
        });
        assert_eq!(empty.data["active"], false);
        assert_eq!(empty.data["retained_acceptance"]["accepted"], false);
        assert_eq!(
            empty.data["retained_acceptance"]["stands_for_requested_commit"],
            false
        );

        state.lock().unwrap().attestation = Some(BuildReceipt::gated(
            accepted.clone(),
            GateScope::apps(["file-explorer".to_owned()]).unwrap(),
        ));
        let reply = inspector.inspect(&GateInspectionRequest {
            commit: Some(&accepted),
            ..GateInspectionRequest::default()
        });
        let acceptance = &reply.data["retained_acceptance"];
        assert_eq!(reply.data["active"], false);
        assert_eq!(acceptance["accepted"], true);
        assert_eq!(acceptance["verdict"], "passed");
        assert_eq!(acceptance["head_oid"], accepted);
        assert_eq!(acceptance["runtime_head_oid"], accepted);
        assert_eq!(acceptance["preview"], "Apps: file-explorer");
        assert_eq!(acceptance["requested_commit"], accepted);
        assert_eq!(acceptance["stands_for_requested_commit"], true);
        assert_eq!(
            inspector
                .inspect(&GateInspectionRequest {
                    commit: Some(&other),
                    ..GateInspectionRequest::default()
                })
                .data["retained_acceptance"]["stands_for_requested_commit"],
            false
        );
        let unasked = inspector.inspect(&GateInspectionRequest::default());
        assert_eq!(unasked.data["retained_acceptance"]["accepted"], true);
        assert_eq!(
            unasked.data["retained_acceptance"]["stands_for_requested_commit"],
            Value::Null
        );

        // A running attempt reports both facts from the same lock hold.
        let active = ActiveBrokerBuild::begin(&state, &Arc::new(AtomicUsize::new(0))).unwrap();
        let running = inspector.inspect(&GateInspectionRequest {
            commit: Some(&accepted),
            ..GateInspectionRequest::default()
        });
        assert_eq!(running.data["active"], true);
        assert_eq!(
            running.data["retained_acceptance"]["stands_for_requested_commit"],
            true
        );
        drop(active);
    }

    fn worst_case_process(pid: u32) -> ProcessRecord {
        ProcessRecord {
            pid,
            parent: pid.saturating_sub(1),
            start_ticks: u64::MAX,
            state: if pid.is_multiple_of(3) { "D" } else { "S" }.to_owned(),
            cpu_ticks: u64::MAX / 2,
            name: format!("{:x<64}", pid % 40),
            command: format!("/{}/{pid} {}", "p".repeat(200), "\"".repeat(300)),
            io: "rchar: 1\n".repeat(200),
            thread_waits: (0..16)
                .map(|wait| (format!("{wait:w<256}"), usize::MAX / 1024))
                .collect(),
        }
    }

    /// Verifies the inspection summary stays near 10 KB under worst-case load: maxed process
    /// tree/wait channels, all log slots, quote/ANSI-escape output expansion, and shared VM builder
    /// records.
    #[test]
    fn a_summary_stays_small_however_large_the_gate_grows() {
        let cache = tempfile::tempdir().unwrap();
        let status = cache.path().join(super::super::shared_vm::STATUS_DIRECTORY);
        fs::create_dir_all(&status).unwrap();
        for builder in 0..10_u64 {
            let key = format!("{builder:0>64}");
            let updated = crate::now_unix_ms() - builder * 1000;
            seeddesk_atomic_file::write(
                status.join(format!("{key}.json")),
                serde_json::to_vec(&json!({
                    "schema": 1, "cache_key": key, "phase": "installing_packages",
                    "failure": "none", "started_unix_ms": updated - 60_000,
                    "phase_since_unix_ms": updated - 10_000, "updated_unix_ms": updated,
                    "progress_unix_ms": updated - 5_000, "deadline_unix_ms": updated + 3_600_000,
                    "store_observed": true, "resources_completed": u64::MAX,
                    "resources_total": null, "bytes_completed": u64::MAX, "bytes_total": null,
                    "origin_failures": u64::MAX, "origin_attempts": u64::MAX,
                    "unavailable": vec!["x".repeat(64); 8],
                }))
                .unwrap(),
            )
            .unwrap();
        }
        let state = Arc::new(Mutex::new(BrokerBuildState::default()));
        let chat = "c".repeat(32);
        let other = "d".repeat(32);
        let sds_runs: Vec<Value> = (0..32)
            .map(|run| {
                json!({
                    "request": 10,
                    "job": format!("job-{run}"),
                    "run": format!("{run:064x}"),
                    "runner": "s".repeat(255),
                    "extra": false,
                    "on_luck": false,
                    "seconds": 4.5,
                    "cpu": 1.2,
                    "ram": 4096
                })
            })
            .chain(std::iter::once(json!({
                "request": 11,
                "job": "private-other-job",
                "run": "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
                "runner": "private other",
                "extra": false,
                "on_luck": false,
                "seconds": 1.0,
                "cpu": 0.5,
                "ram": 1024
            })))
            .collect();
        let _sds = seeddesk_mutator_test_jobs::test_jobs::serve_test_sdscheduler_status(
            cache.path(),
            json!({
                "done": true,
                "protocol_version": 1,
                "slots": 4,
                "draining": false,
                "active": [
                    {
                        "id": 10,
                        "worktree": format!("/w/{chat}/SeedDesk"),
                        "chat_id": chat,
                        "base": "abc",
                        "commit": "def",
                        "seconds": 10.0,
                        "extra_builds": 0,
                        "jobs": {"running": 32},
                        "cancelling": false,
                        "home": "local",
                        "priority": [0, 0],
                        "queue": "main"
                    },
                    {
                        "id": 11,
                        "worktree": format!("/w/{other}/SeedDesk"),
                        "chat_id": other,
                        "base": "abc",
                        "commit": "def",
                        "seconds": 1.0,
                        "extra_builds": 0,
                        "jobs": {"running": 1},
                        "cancelling": false,
                        "home": "local",
                        "priority": [0, 0],
                        "queue": "main"
                    }
                ],
                "waiting": [],
                "queues": {},
                "runs": sds_runs,
                "machines": []
            }),
        );
        let socket = seeddesk_workflow::sdscheduler_ipc::repo_socket_path(cache.path());
        let inspector = GateInspector::new(Arc::clone(&state), Some(cache.path().to_path_buf()))
            .with_worktree(PathBuf::from("/w"))
            .with_remote_runs(socket, chat);
        let build = ActiveBrokerBuild::begin(&state, &Arc::new(AtomicUsize::new(0))).unwrap();
        build.note_phase("running", None);
        {
            let mut output = build.output.lock().unwrap();
            for _ in 0..4096 {
                crate::gate::retain_output_tail(
                    &mut output,
                    b"\x1b[1;31m\"\\\x01\"\\\"\\\x1b]0;title\x07\n",
                );
            }
        }
        let accepted = "a".repeat(40);
        let mut reply = inspector.inspect(&GateInspectionRequest {
            commit: Some(&accepted),
            ..GateInspectionRequest::default()
        });
        assert_eq!(reply.data["view"], "summary");
        assert!(reply.data.get("source_attribution").is_none());
        assert!(!reply.data.to_string().contains("private other"));
        assert_eq!(reply.data["remote_runs"]["total_runs"], 32);
        assert_eq!(
            reply.data["remote_runs"]["runs"].as_array().unwrap().len(),
            2
        );
        assert_eq!(reply.data["shared_vm_provisioning"]["builders_reported"], 6);
        let tail = reply.data["output_tail"].as_str().unwrap();
        assert!(!tail.is_empty() && json!(tail).to_string().len() <= SUMMARY_OUTPUT_BYTES + 2);
        assert!(
            !tail.chars().any(|c| c.is_control() && c != '\n'),
            "{tail:?}"
        );
        // The process sections an empty test tree leaves out, at their
        // largest.
        let records = (1..=MAX_PROCESSES as u32)
            .map(worst_case_process)
            .collect::<Vec<_>>();
        let deltas = records
            .iter()
            .map(|process| ((process.pid, process.start_ticks), u64::MAX / 4))
            .collect();
        reply.data["process_summary"] = process_summary(&records, Some(&deltas));
        reply.data["requested_process_id"] = json!(u32::MAX);
        reply.data["job_progress"] = json!({"pending": 100000, "running": 100000,
            "passed": 100000, "proven": 100000, "failed": 100000});
        reply.data["failed_checks"] = json!(u32::MAX);
        let bytes = serde_json::to_vec(&reply.data).unwrap().len() + reply.summary.len();
        assert!(bytes <= 10 * 1024, "{bytes} bytes: {}", reply.data);
        let summary = &reply.data["process_summary"];
        assert_eq!(summary["observed"], MAX_PROCESSES);
        assert_eq!(
            summary["busiest"].as_array().unwrap().len(),
            SUMMARY_BUSIEST
        );
        assert!(summary["omitted_uninterruptible"].as_u64().unwrap() > 0);
        drop(build);
    }

    /// Shared VM builder progress is reported only for attempts that can boot the image
    /// (authoritative gate, focused VM test, Full Repository diagnostic, or unnamed kind), never
    /// for Flake Gate, focused command, VM lab build, or fresh install.
    #[test]
    fn the_shared_vm_image_is_reported_only_beside_attempts_that_can_boot_it() {
        use crate::gate::protocol::{TestAllProfileMode, VmTestMode};
        let cache = tempfile::tempdir().unwrap();
        fs::create_dir_all(cache.path().join(super::super::shared_vm::STATUS_DIRECTORY)).unwrap();
        let diagnostic = |kind| DiagnosticOperation::new(kind, None, None, None).unwrap();
        type Mark = Box<dyn Fn(&ActiveBrokerBuild)>;
        let cases: [(&str, Mark, bool); 9] = [
            ("not named yet", Box::new(|_: &ActiveBrokerBuild| {}), true),
            (
                "authoritative gate",
                Box::new(|build: &ActiveBrokerBuild| {
                    build.bind_preview(PreviewScope::Bundle).unwrap();
                }),
                true,
            ),
            (
                "focused VM test",
                Box::new(move |build: &ActiveBrokerBuild| {
                    build.mark_diagnostic(diagnostic(BuildRequestKind::FocusedVm(
                        VmTestMode::Desktop,
                    )));
                }),
                true,
            ),
            (
                "Full Repository diagnostic",
                Box::new(move |build: &ActiveBrokerBuild| {
                    build.mark_diagnostic(diagnostic(BuildRequestKind::TestAllProfile(
                        TestAllProfileMode::Light,
                    )));
                }),
                true,
            ),
            (
                "Flake Gate",
                Box::new(|build: &ActiveBrokerBuild| build.mark_flake_gate()),
                false,
            ),
            (
                "focused command",
                Box::new(move |build: &ActiveBrokerBuild| {
                    build.mark_diagnostic(diagnostic(BuildRequestKind::FocusedCommand));
                }),
                false,
            ),
            (
                "VM lab build",
                Box::new(move |build: &ActiveBrokerBuild| {
                    build.mark_diagnostic(diagnostic(BuildRequestKind::VmLab {
                        fault_twins: false,
                    }));
                }),
                false,
            ),
            (
                "VM lab build with fault twins",
                Box::new(move |build: &ActiveBrokerBuild| {
                    build
                        .mark_diagnostic(diagnostic(BuildRequestKind::VmLab { fault_twins: true }));
                }),
                false,
            ),
            (
                "fresh install",
                Box::new(move |build: &ActiveBrokerBuild| {
                    build.mark_diagnostic(diagnostic(BuildRequestKind::FreshInstall));
                }),
                false,
            ),
        ];
        for (attempt, mark, reported) in cases {
            let state = Arc::new(Mutex::new(BrokerBuildState::default()));
            let inspector =
                GateInspector::new(Arc::clone(&state), Some(cache.path().to_path_buf()));
            let build = ActiveBrokerBuild::begin(&state, &Arc::new(AtomicUsize::new(0))).unwrap();
            mark(&build);
            build.note_phase("running", None);
            for request in [
                GateInspectionRequest::default(),
                GateInspectionRequest::PROCESSES,
            ] {
                let reply = inspector.inspect(&request);
                assert_eq!(reply.data["active"], true, "{attempt}: {reply:?}");
                assert_eq!(
                    reply.data.get("shared_vm_provisioning").is_some(),
                    reported,
                    "{attempt} ({:?}): {reply:?}",
                    request.view
                );
            }
            drop(build);
        }
    }

    #[test]
    fn a_summary_ranks_processes_by_their_work_since_the_previous_inspection() {
        let mut old = worst_case_process(1);
        old.cpu_ticks = 1_000_000;
        old.command = "/usr/bin/make check".to_owned();
        let mut working = worst_case_process(2);
        working.cpu_ticks = 10;
        working.name = "rustc".to_owned();
        working.command = format!("/toolchain/bin/rustc --crate-name {}", "x".repeat(200));
        let deltas = BTreeMap::from([((1, u64::MAX), 0), ((2, u64::MAX), 9)]);
        let summary = process_summary(&[old, working], Some(&deltas));
        assert_eq!(summary["busiest"][0]["pid"], 2);
        assert_eq!(summary["busiest"][0]["cpu_ticks_since_previous"], 9);
        let command = summary["busiest"][0]["command"].as_str().unwrap();
        assert!(command.starts_with("rustc --crate-name xxx"), "{command}");
        assert!(command.ends_with('…'), "{command}");
        assert!(command.len() <= SUMMARY_COMMAND_BYTES, "{command}");
        assert_eq!(summary["busiest"][1]["command"], "make check");
        assert_eq!(summary["commands"][0]["command"], "rustc");
        let first = process_summary(&[worst_case_process(3)], None);
        assert_eq!(first["busiest"][0]["cpu_ticks_since_previous"], Value::Null);
    }

    #[test]
    fn a_summary_tail_starts_at_a_line_and_drops_terminal_control() {
        assert_eq!(summary_tail("one\ntwo\nthree\n", 64), "one\ntwo\nthree\n");
        assert_eq!(summary_tail("one\ntwo\nthree\n", 9), "three\n");
        assert_eq!(
            summary_tail("\x1b[32mpassed\x1b[0m\r\n\x1b]0;t\x07next", 64),
            "passed\n]0;tnext"
        );
        // One long line is kept rather than cut down to nothing.
        assert_eq!(summary_tail(&"x".repeat(100), 10), "x".repeat(10));
        assert_eq!(summary_tail("é".repeat(100).as_str(), 9), "éééé");
        // Quotes count twice, as they will in the answer.
        assert_eq!(summary_tail(&"\"".repeat(100), 10), "\"".repeat(5));
    }

    #[test]
    fn clipped_text_fits_its_budget_as_json() {
        assert_eq!(clip("short", 96), "short");
        for text in [
            "x".repeat(200),
            "\"".repeat(200),
            "é".repeat(200),
            "\u{1}".repeat(200),
        ] {
            let clipped = clip(&text, 96);
            assert!(clipped.ends_with('…'));
            assert!(json!(clipped).to_string().len() <= 96 + 2, "{clipped:?}");
        }
    }

    #[test]
    fn gate_tools_need_no_vm_grant_and_reject_unbounded_raw_requests() {
        use crate::vm_bridge::{GateInspectionView, VmToolRequest};
        let state = Arc::new(Mutex::new(BrokerBuildState::default()));
        let count = Arc::new(AtomicUsize::new(0));
        let _active = ActiveBrokerBuild::begin(&state, &count).unwrap();
        let mut gateway = crate::vm_controller::VmGateway::new();
        gateway.gate_inspector = Some(Arc::new(GateInspector::new(state, None)));
        let status = gateway.answer(&VmToolRequest::InspectGate {
            process_id: None,
            commit: None,
            view: GateInspectionView::Summary,
            park: false,
        });
        assert_eq!(status.outcome, VmPortalOutcome::Ok);
        assert_eq!(status.data["active"], true);
        let attempt_id = status.data["attempt_id"].as_str().unwrap().to_owned();
        assert_eq!(
            gateway
                .answer(&VmToolRequest::CancelGate { attempt_id })
                .outcome,
            VmPortalOutcome::Ok
        );
        assert_eq!(
            gateway
                .answer(&VmToolRequest::CancelGate {
                    attempt_id: "x".repeat(33)
                })
                .outcome,
            VmPortalOutcome::Refused
        );
        assert_eq!(
            gateway
                .answer(&VmToolRequest::InspectGate {
                    process_id: Some(0),
                    commit: None,
                    view: GateInspectionView::Summary,
                    park: false,
                })
                .outcome,
            VmPortalOutcome::Refused
        );
        for arguments in [
            json!({"pid": 1}),
            json!({"process_id": -1}),
            json!({"process_id": 0}),
            json!({"process_id": 4294967296_u64}),
            json!({"commit": "A".repeat(40)}),
            json!({"commit": "a".repeat(39)}),
            json!({"commit": "a".repeat(41)}),
            json!({"commit": 1}),
            json!({"view": "full"}),
            json!({"view": 1}),
            json!({"open_paths_below": "target"}),
            json!({"park": "yes"}),
            json!({"park": 1}),
            json!({"park": null}),
        ] {
            assert!(crate::vm_bridge::parse_tool_call("inspect_gate", &arguments).is_err());
        }
        let parked =
            crate::vm_bridge::parse_tool_call("inspect_gate", &json!({"park": true})).unwrap();
        assert_eq!(
            parked,
            VmToolRequest::InspectGate {
                process_id: None,
                commit: None,
                view: GateInspectionView::Summary,
                park: true,
            }
        );
        // A plain inspection keeps the wire spelling it had before parking
        // could ride on it, and a park survives the portal's round trip.
        let plain =
            crate::vm_bridge::parse_tool_call("inspect_gate", &json!({"park": false})).unwrap();
        assert!(!serde_json::to_string(&plain).unwrap().contains("park"));
        assert_eq!(
            serde_json::from_str::<VmToolRequest>(&serde_json::to_string(&parked).unwrap())
                .unwrap(),
            parked
        );
        assert_eq!(
            crate::vm_bridge::parse_tool_call("inspect_gate", &json!({"commit": "a".repeat(40)}))
                .unwrap(),
            VmToolRequest::InspectGate {
                process_id: None,
                commit: Some("a".repeat(40)),
                view: GateInspectionView::Summary,
                park: false,
            }
        );
        assert_eq!(
            crate::vm_bridge::parse_tool_call("inspect_gate", &json!({"view": "processes"}))
                .unwrap(),
            VmToolRequest::InspectGate {
                process_id: None,
                commit: None,
                view: GateInspectionView::Processes,
                park: false,
            }
        );
        let refused = VmToolRequest::InspectGate {
            process_id: None,
            commit: Some("A".repeat(40)),
            view: GateInspectionView::Summary,
            park: false,
        };
        assert_eq!(gateway.answer(&refused).outcome, VmPortalOutcome::Refused);
        assert!(crate::vm_bridge::parse_tool_call(
            "cancel_gate",
            &json!({"attempt_id": "a".repeat(32), "pid": 1})
        )
        .is_err());
    }

    #[test]
    fn remote_run_evidence_surfaces_failing_jobs_and_prioritizes_them_in_summary() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("socket");
        let listener = UnixListener::bind(&socket).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = Arc::clone(&stop);
        let chat = "a".repeat(32);
        let chat_for_server = chat.clone();
        let server = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if server_stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(mut stream) = stream else {
                    break;
                };
                let mut line = String::new();
                let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                let reply = if req["command"] == "status" && req.get("id").is_some() {
                    json!({
                        "done": true,
                        "jobs": [
                            {"id": "aaa-ok-1", "state": "running", "runner": "local", "run_id": "run-1", "log_bytes": 10},
                            {"id": "aab-ok-2", "state": "running", "runner": "local", "run_id": "run-2", "log_bytes": 10},
                            {"id": "py-apps-catalog", "state": "running", "runner": "buildhost", "run_id": "run-zzz-fail", "log_bytes": 50, "failed_checks": 1}
                        ]
                    })
                } else {
                    json!({
                        "done": true,
                        "protocol_version": 1,
                        "slots": 4,
                        "draining": false,
                        "active": [{
                            "id": 931,
                            "worktree": format!("/w/{chat_for_server}/SeedDesk"),
                            "chat_id": chat_for_server,
                            "base": "abc", "commit": "def", "seconds": 10.0, "extra_builds": 0,
                            "jobs": {"running": 3, "passed": 1}, "cancelling": false,
                            "failed_checks": 1, "home": "local",
                            "priority": [0, 0], "queue": "main"
                        }],
                        "waiting": [], "queues": {},
                        "runs": [
                            {"request": 931, "job": "aaa-ok-1", "run": "run-1", "runner": "local", "extra": false, "on_luck": false, "seconds": 1.0},
                            {"request": 931, "job": "aab-ok-2", "run": "run-2", "runner": "local", "extra": false, "on_luck": false, "seconds": 1.0},
                            {"request": 931, "job": "py-apps-catalog", "run": "run-zzz-fail", "runner": "buildhost", "extra": false, "on_luck": false, "seconds": 1.0}
                        ],
                        "machines": []
                    })
                };
                let _ = stream
                    .write_all(format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes());
            }
        });

        let state = Arc::new(Mutex::new(BrokerBuildState::default()));
        let inspector = GateInspector::new(Arc::clone(&state), None)
            .with_worktree(PathBuf::from("/w"))
            .with_remote_runs(socket.clone(), chat);
        let _build = ActiveBrokerBuild::begin(&state, &Arc::new(AtomicUsize::new(0))).unwrap();
        let reply = inspector.inspect(&GateInspectionRequest::default());
        stop.store(true, Ordering::Release);
        let _ = std::os::unix::net::UnixStream::connect(&socket);
        server.join().unwrap();

        let failed_jobs = reply.data["remote_runs"]["failed_jobs"].as_array().unwrap();
        assert_eq!(failed_jobs.len(), 1);
        assert_eq!(failed_jobs[0]["job"], "py-apps-catalog");
        assert_eq!(failed_jobs[0]["run"], "run-zzz-fail");
        assert_eq!(failed_jobs[0]["failed_checks"], 1);
        let runs = reply.data["remote_runs"]["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(
            runs[0]["job"], "py-apps-catalog",
            "failing active run must sort ahead of healthy runs before summary truncation"
        );
    }

    #[test]
    fn remote_run_evidence_ignores_requests_naming_only_the_chat_folder() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::UnixListener;
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("socket");
        let listener = UnixListener::bind(&socket).unwrap();
        let chat = "a".repeat(32);
        let other = "b".repeat(32);
        let worktree = format!("/worktrees/chat-7-{chat}/SeedDesk");
        let other_for_server = other.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let reply = json!({
                "done": true,
                "protocol_version": 1,
                "slots": 3,
                "draining": false,
                "active": [
                    {
                        "id": 20,
                        "worktree": worktree,
                        "base": "abc",
                        "commit": "def",
                        "seconds": 12.0,
                        "extra_builds": 0,
                        "jobs": {"running": 1},
                        "cancelling": false,
                        "home": "builder",
                        "priority": [0, 0],
                        "queue": "main"
                    },
                    {
                        "id": 21,
                        "worktree": worktree,
                        "chat_id": other_for_server,
                        "base": "abc",
                        "commit": "def",
                        "seconds": 5.0,
                        "extra_builds": 0,
                        "jobs": {"running": 1},
                        "cancelling": false,
                        "home": "builder",
                        "priority": [0, 0],
                        "queue": "main"
                    }
                ],
                "waiting": [
                    {
                        "id": 22,
                        "worktree": worktree,
                        "jobs": 2,
                        "seconds": 3.0,
                        "priority": [0, 0],
                        "queue": "main"
                    }
                ],
                "queues": {},
                "runs": [
                    {
                        "request": 20,
                        "job": "tests-spoof",
                        "run": "run-20",
                        "runner": "builder",
                        "extra": false,
                        "on_luck": false,
                        "seconds": 2.0
                    }
                ],
                "machines": []
            });
            stream
                .write_all(format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes())
                .unwrap();
        });
        let evidence = remote_run_evidence(&socket, &chat, "attempt-1");
        server.join().unwrap();
        assert_eq!(evidence["truncated"], false);
        assert_eq!(evidence["started_runs"], 0);
        assert_eq!(evidence["finished_runs"], 0);
        assert!(evidence["requests"].as_array().unwrap().is_empty());
        assert!(evidence["runs"].as_array().unwrap().is_empty());
    }

    /// Selective mid-gate canonical-conflict stops (`stop_jobs(..., stop_admission=True)`) leave
    /// `cancelling: false` while unaffected jobs drain. Cancellation-stopped jobs with zero failed
    /// checks must be excluded from `failed_jobs`, counted accurately even past the 16-entry
    /// truncation cap, and preserved in `GateInspectionView::Summary`.
    #[test]
    fn remote_run_evidence_excludes_cancellation_stops_without_cancelling_flag_and_preserves_count_in_summary(
    ) {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicBool, Ordering};

        for already_excluded_by_daemon in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("socket");
            let listener = UnixListener::bind(&socket).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let server_stop = Arc::clone(&stop);
            let chat = "a".repeat(32);
            let chat_for_server = chat.clone();
            let server = std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if server_stop.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(mut stream) = stream else {
                        break;
                    };
                    let mut line = String::new();
                    let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                    let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                    let reply = if req["command"] == "status" && req.get("id").is_some() {
                        let mut jobs: Vec<Value> = (0..20)
                            .map(|idx| {
                                let mut entry = json!({
                                    "id": format!("stopped-job-{idx:02}"),
                                    "state": "failed",
                                    "runner": "buildhost",
                                    "run_id": format!("run-stop-{idx:02}"),
                                    "error": "Unit stopped on cancellation"
                                });
                                if already_excluded_by_daemon {
                                    entry["stopped_on_cancellation"] = json!(true);
                                }
                                entry
                            })
                            .collect();
                        jobs.push(json!({
                            "id": "draining-keep",
                            "state": "running",
                            "runner": "local",
                            "run_id": "run-keep",
                            "log_bytes": 128
                        }));
                        json!({"done": true, "jobs": jobs})
                    } else {
                        json!({
                            "done": true,
                            "protocol_version": 1,
                            "slots": 4,
                            "draining": false,
                            "active": [{
                                "id": 401,
                                "worktree": format!("/w/{chat_for_server}/SeedDesk"),
                                "chat_id": chat_for_server,
                                "base": "abc", "commit": "def", "seconds": 12.0, "extra_builds": 0,
                                "jobs": {"running": 1, "failed": 20},
                                "cancelling": false, "home": "local",
                                "priority": [0, 0], "queue": "main"
                            }],
                            "waiting": [], "queues": {},
                            "runs": [{
                                "request": 401, "job": "draining-keep", "run": "run-keep",
                                "runner": "local", "extra": false, "on_luck": false, "seconds": 4.0
                            }],
                            "machines": []
                        })
                    };
                    let _ = stream.write_all(
                        format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes(),
                    );
                }
            });

            let state = Arc::new(Mutex::new(BrokerBuildState::default()));
            let inspector = GateInspector::new(Arc::clone(&state), None)
                .with_worktree(PathBuf::from("/w"))
                .with_remote_runs(socket.clone(), chat);
            let _build = ActiveBrokerBuild::begin(&state, &Arc::new(AtomicUsize::new(0))).unwrap();
            let reply = inspector.inspect(&GateInspectionRequest::default());
            stop.store(true, Ordering::Release);
            let _ = std::os::unix::net::UnixStream::connect(&socket);
            server.join().unwrap();

            assert_eq!(reply.data["view"], "summary");
            let remote = &reply.data["remote_runs"];
            assert!(
                remote.get("failed_jobs").is_none(),
                "already_excluded={already_excluded_by_daemon}: {remote}"
            );
            assert_eq!(remote["cancelled_jobs"], 20);
            if already_excluded_by_daemon {
                assert_eq!(remote["cancelled_jobs_already_excluded"], 20);
                assert_eq!(
                    super::super::parking::effective_failed_jobs_from(0, Some(remote)),
                    0
                );
            } else {
                assert!(remote.get("cancelled_jobs_already_excluded").is_none());
                assert_eq!(
                    super::super::parking::effective_failed_jobs_from(20, Some(remote)),
                    0
                );
            }
        }
    }

    /// Real failures alongside cancellation-stopped jobs remain in `failed_jobs`, never double
    /// subtract when SDScheduler already excludes stopped jobs from `attempt.jobs.failed`, and
    /// ignore detached older requests' cancelled jobs when computing effective failure counts.
    #[test]
    fn remote_run_evidence_keeps_real_failures_alongside_cancellation_stops_without_double_subtraction(
    ) {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicBool, Ordering};

        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("socket");
        let listener = UnixListener::bind(&socket).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = Arc::clone(&stop);
        let chat = "b".repeat(32);
        let attempt = "c".repeat(32);
        let chat_for_server = chat.clone();
        let attempt_for_server = attempt.clone();
        let server = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if server_stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(mut stream) = stream else {
                    break;
                };
                let mut line = String::new();
                let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                let reply = if req["command"] == "status" && req.get("id") == Some(&json!(501)) {
                    // Detached older request from before a canonical refresh (old-daemon shape).
                    json!({
                        "done": true,
                        "jobs": [
                            {"id": "old-stopped-1", "state": "failed", "runner": "local", "error": "Unit stopped on cancellation"},
                            {"id": "old-stopped-2", "state": "failed", "runner": "local", "error": "Unit stopped on cancellation"}
                        ]
                    })
                } else if req["command"] == "status" && req.get("id") == Some(&json!(502)) {
                    // Followed request (new-daemon shape): 18 cancelled jobs + 1 real failed job
                    // + 1 cancelled job with failed_checks > 0 + 1 running job with failed_checks > 0.
                    let mut jobs: Vec<Value> = (0..18)
                        .map(|idx| {
                            json!({
                                "id": format!("stopped-{idx:02}"),
                                "state": "failed",
                                "runner": "buildhost",
                                "error": "Unit stopped on cancellation",
                                "stopped_on_cancellation": true
                            })
                        })
                        .collect();
                    jobs.push(json!({
                        "id": "real-compile-fail",
                        "state": "failed",
                        "runner": "buildhost",
                        "run_id": "run-real-1"
                    }));
                    jobs.push(json!({
                        "id": "stopped-after-test-fail",
                        "state": "failed",
                        "runner": "buildhost",
                        "run_id": "run-real-2",
                        "error": "Unit stopped on cancellation",
                        "failed_checks": 2
                    }));
                    jobs.push(json!({
                        "id": "draining-test-fail",
                        "state": "running",
                        "runner": "local",
                        "run_id": "run-real-3",
                        "failed_checks": 1
                    }));
                    json!({"done": true, "jobs": jobs})
                } else {
                    json!({
                        "done": true,
                        "protocol_version": 1,
                        "features": ["attempt_progress_v1"],
                        "slots": 4,
                        "draining": false,
                        "active": [
                            {
                                "id": 501,
                                "worktree": format!("/w/{chat_for_server}/SeedDesk"),
                                "chat_id": chat_for_server,
                                "attempt_id": attempt_for_server,
                                "base": "abc", "commit": "def", "seconds": 20.0, "extra_builds": 0,
                                "jobs": {"failed": 2},
                                "cancelling": false, "home": "local",
                                "priority": [0, 0], "queue": "main"
                            },
                            {
                                "id": 502,
                                "worktree": format!("/w/{chat_for_server}/SeedDesk"),
                                "chat_id": chat_for_server,
                                "attempt_id": attempt_for_server,
                                "base": "abc", "commit": "def", "seconds": 5.0, "extra_builds": 0,
                                "jobs": {"running": 1, "failed": 20},
                                "cancelling": false, "failed_checks": 3, "home": "local",
                                "priority": [0, 0], "queue": "main"
                            }
                        ],
                        "attempts": [{
                            "attempt_id": attempt_for_server,
                            "link": "live",
                            "request_id": 502,
                            "jobs": {"pending": 18, "running": 1, "passed": 0, "proven": 0, "failed": 2},
                            "failed_checks": 3
                        }],
                        "waiting": [], "queues": {},
                        "runs": [{
                            "request": 502, "job": "draining-test-fail", "run": "run-real-3",
                            "runner": "local", "extra": false, "on_luck": false, "seconds": 2.0
                        }],
                        "machines": []
                    })
                };
                let _ = stream
                    .write_all(format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes());
            }
        });

        let remote = remote_run_evidence(&socket, &chat, &attempt);
        stop.store(true, Ordering::Release);
        let _ = std::os::unix::net::UnixStream::connect(&socket);
        server.join().unwrap();

        assert_eq!(remote["cancelled_jobs"], 20);
        // 18 from followed request (stopped_on_cancellation: true) + 2 from non-followed req 501.
        assert_eq!(remote["cancelled_jobs_already_excluded"], 20);
        let failed_jobs = remote["failed_jobs"].as_array().unwrap();
        let names: Vec<&str> = failed_jobs
            .iter()
            .map(|entry| entry["job"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                "draining-test-fail",
                "real-compile-fail",
                "stopped-after-test-fail"
            ]
        );
        // With attempt.jobs.failed already excluding the 18 cancelled jobs (raw_failed == 2),
        // effective_failed must stay 2 and never subtract cancelled_jobs a second time.
        assert_eq!(
            super::super::parking::effective_failed_jobs_from(2, Some(&remote)),
            2
        );
    }
}

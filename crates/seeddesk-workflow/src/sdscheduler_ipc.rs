//! Unix-socket IPC client and CSV history reader for `SDScheduler`.
//!
//! `SDScheduler` serves newline-delimited JSON commands on a Unix domain socket
//! (by default `<common_git_dir>/seeddesk/sdscheduler/socket`, overridden by
//! `SDSCHEDULER_SOCKET`) and appends per-job measurements as CSV rows under
//! `<state_dir>/history/local/<job>.csv` and
//! `<state_dir>/history/server\`<address>\`/<job>.csv`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const SOCKET_ENV: &str = "SDSCHEDULER_SOCKET";
/// Environment variable overriding the host-only `SDScheduler` admin Unix socket path.
/// Never exposed inside any agent, gate, merge-manager, or asset-builder sandbox.
pub const ADMIN_SOCKET_ENV: &str = "SDSCHEDULER_ADMIN_SOCKET";
/// Environment variable carrying the caller's opaque gate/build attempt ID so
/// `SDScheduler` tags requests and brokers can cancel only their own attempt.
pub const ATTEMPT_ID_ENV: &str = "SEEDDESK_GATE_ATTEMPT_ID";
/// Environment variable naming the default request queue for a sandbox.
pub const QUEUE_ENV: &str = "SEEDDESK_SDSCHEDULER_QUEUE";
/// Environment variable naming the default priority tuple (e.g. `"0,100,-1"`) for a sandbox.
pub const PRIORITY_ENV: &str = "SEEDDESK_SDSCHEDULER_PRIORITY";
/// Environment variable naming the read-only per-chat standing JSON file that
/// clients re-read on every submission so mid-gate priority/queue changes apply
/// immediately to follow-up requests.
pub const STANDING_FILE_ENV: &str = "SEEDDESK_SDSCHEDULER_STANDING_FILE";
/// Environment variable carrying the owning Mutator chat's 32-hex identity.
pub const CHAT_ID_ENV: &str = "SEEDDESK_SDSCHEDULER_CHAT_ID";
/// Environment variable carrying the caller's request kind (`authoritative_gate`,
/// `flake_gate`, `merge_manager`, `app_build`, `flake_hunt`, `diagnostic`, `adhoc`).
pub const REQUEST_KIND_ENV: &str = "SEEDDESK_SDSCHEDULER_REQUEST_KIND";

pub const MAIN_QUEUE: &str = "main";
pub const SIDE_QUEUE: &str = "side";
/// Legacy queue field name (plus plural and ...Cpu variants) from before the queue rename; see
/// "Renamed queue fields" in docs/agents/reference/GATE_RESOURCE_SCHEDULING.md for removal
/// criteria.
pub const LEGACY_QUEUE_FIELD: &str = "canal";

pub const MAX_PRIORITY_DEPTH: usize = 32;
/// Slot 0 (app/subsystem tier) used by Mutator and SeedDesk gates.
pub const APP_TIER_MUTATOR: i64 = 0;
pub const TIER_HIGH_PRIORITY: i64 = 100;
/// Slot 1 tier for Merge Manager landings, Merge Manager repair chats, and new-commit app builds.
pub const TIER_MERGE_MANAGER: i64 = 50;
pub const TIER_NORMAL: i64 = 0;
/// Slot 1 tier for background unchanged asset repository rebuilds.
pub const TIER_APP_REBUILD: i64 = -50;
/// Slot 1 tier for the Release Gate's checks, which the person starts and
/// which wait behind every chat but ahead of the never-ending Flake Hunt.
pub const TIER_RELEASE_GATE: i64 = -150;
pub const TIER_FLAKE_HUNT: i64 = -200;
/// Slot 2+ rank for a chat that has no row in the working list (below every placed row).
pub const UNLISTED_ROW_RANK: i64 = -1_000_000_000;

/// Encode 0-based sidebar row as -(row + 1) so higher rows rank first and shorter prefixes ([..,
/// -1] == [.., -1, 0]) outrank descendants ([.., -1, -2]); unlisted falls to UNLISTED_ROW_RANK.
pub fn row_rank(row: Option<u32>) -> i64 {
    row.map_or(UNLISTED_ROW_RANK, |place| -(i64::from(place) + 1))
}

pub fn row_from_rank(rank: i64) -> Option<u64> {
    if rank < 0 && rank > UNLISTED_ROW_RANK {
        u64::try_from(rank.saturating_neg().saturating_sub(1)).ok()
    } else {
        None
    }
}

pub fn format_priority(parts: &[i64]) -> String {
    if parts.is_empty() {
        return "0".to_owned();
    }
    parts
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// Parse a priority tuple from `"a,b,c"`, `"[a, b, c]"`, `"42"`, or `"[]"`.
pub fn parse_priority(raw: &str) -> Option<Vec<i64>> {
    let mut text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if text.starts_with('[') {
        text = text.strip_prefix('[')?.strip_suffix(']')?.trim();
        if text.is_empty() {
            return Some(vec![0]);
        }
    }
    let mut out = Vec::new();
    for token in text.split(',') {
        let token = token.trim();
        if token.is_empty() || out.len() >= MAX_PRIORITY_DEPTH {
            return None;
        }
        out.push(token.parse::<i64>().ok()?);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

pub fn mutator_tier(priority: &[i64]) -> Option<i64> {
    let app = priority.first().copied().unwrap_or(0);
    (app == APP_TIER_MUTATOR).then(|| priority.get(1).copied().unwrap_or(0))
}

pub fn is_high_priority(priority: &[i64]) -> bool {
    mutator_tier(priority).is_some_and(|tier| tier >= TIER_HIGH_PRIORITY)
}

fn default_priority() -> Vec<i64> {
    vec![0]
}

fn deserialize_priority<'de, D>(deserializer: D) -> std::result::Result<Vec<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum WirePriority {
        Single(i64),
        Tuple(Vec<i64>),
    }
    match WirePriority::deserialize(deserializer)? {
        WirePriority::Single(value) => Ok(vec![value]),
        WirePriority::Tuple(values) => {
            if values.is_empty() {
                Ok(vec![0])
            } else {
                Ok(values)
            }
        }
    }
}

/// Subdirectory below `<common_git_dir>/seeddesk` holding `SDScheduler` state.
pub const STATE_SUBDIRECTORY: &str = "sdscheduler";
pub const SOCKET_NAME: &str = "socket";
/// Host-only admin subdirectory (`0700`) inside the `SDScheduler` state directory.
pub const ADMIN_SUBDIRECTORY: &str = "admin";
/// Subdirectory (`0700`) inside the `SDScheduler` state directory holding only a second name
/// (hard link) of the main socket, and nothing else, ever, because sandboxes show the whole folder.
pub const SANDBOX_SUBDIRECTORY: &str = "sandbox";
/// Host-only admin socket file name (`0600`) inside [`ADMIN_SUBDIRECTORY`].
pub const ADMIN_SOCKET_NAME: &str = "sdscheduler-admin.sock";
pub const HISTORY_SUBDIRECTORY: &str = "history";

/// Expected CSV header written by `sdscheduler/src/storage.cpp`.
pub const HISTORY_CSV_HEADER: &str =
    "timestamp_ms,cpu_avg_cores,ram_peak_bytes,ram_avg_bytes,disk_peak_bytes,duration_seconds,exit_status,dirty";
/// Legacy 7-column CSV header written before the `dirty` column was added.
pub const LEGACY_HISTORY_CSV_HEADER: &str =
    "timestamp_ms,cpu_avg_cores,ram_peak_bytes,ram_avg_bytes,disk_peak_bytes,duration_seconds,exit_status";
const INTERRUPTED_HISTORY_SUFFIX: &str = ",#interrupted";
const MAX_IPC_LINE_BYTES: u64 = 16 * 1024 * 1024;
const SERVER_HISTORY_PREFIX: &str = "server`";

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

pub fn state_dir(shared_state_directory: &Path) -> PathBuf {
    shared_state_directory.join(STATE_SUBDIRECTORY)
}

pub fn history_dir(shared_state_directory: &Path) -> PathBuf {
    state_dir(shared_state_directory).join(HISTORY_SUBDIRECTORY)
}

pub fn repo_socket_path(shared_state_directory: &Path) -> PathBuf {
    state_dir(shared_state_directory).join(SOCKET_NAME)
}

pub fn socket_path(shared_state_directory: &Path) -> PathBuf {
    if let Some(override_path) = std::env::var_os(SOCKET_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(override_path);
    }
    repo_socket_path(shared_state_directory)
}

pub fn repo_admin_socket_path(shared_state_directory: &Path) -> PathBuf {
    state_dir(shared_state_directory)
        .join(ADMIN_SUBDIRECTORY)
        .join(ADMIN_SOCKET_NAME)
}

/// Dedicated `<shared_state_directory>/sdscheduler/sandbox/socket` hard link; directory holds
/// nothing else because sandboxes bind it whole.
pub fn repo_sandbox_socket_path(shared_state_directory: &Path) -> PathBuf {
    state_dir(shared_state_directory)
        .join(SANDBOX_SUBDIRECTORY)
        .join(SOCKET_NAME)
}

pub fn admin_socket_path(shared_state_directory: &Path) -> PathBuf {
    if let Some(override_path) = std::env::var_os(ADMIN_SOCKET_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(override_path);
    }
    repo_admin_socket_path(shared_state_directory)
}

/// Where a guardian notes that the scheduler service ended.
fn service_stopped_note(shared_state_directory: &Path) -> PathBuf {
    state_dir(shared_state_directory).join("service-stopped.json")
}

/// Notes that `SDScheduler` is not running, for whoever next finds nothing
/// answering on its socket.
pub fn record_service_stopped(shared_state_directory: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(state_dir(shared_state_directory))?;
    let now = seeddesk_core::clock::wall_since_epoch().as_secs_f64();
    seeddesk_atomic_file::write(
        service_stopped_note(shared_state_directory),
        serde_json::to_vec(&json!({"schema": 1, "stopped_unix": now}))?,
    )?;
    Ok(())
}

/// Whether the service is noted as ended.
pub fn service_is_noted_stopped(shared_state_directory: &Path) -> bool {
    #[allow(clippy::disallowed_methods)]
    // host-open: SDScheduler's own folder in the shared state, which every sandbox masks or sees read-only
    let note = fs::read(service_stopped_note(shared_state_directory));
    note.ok()
        .and_then(|note| serde_json::from_slice::<Value>(&note).ok())
        .is_some_and(|note| note["stopped_unix"].is_number())
}

/// Takes the note away once the service has answered.
pub fn clear_service_stopped(shared_state_directory: &Path) {
    let _ = fs::remove_file(service_stopped_note(shared_state_directory));
}

/// The host-only admin socket path if it exists as a real Unix socket (never following symlinks).
pub fn existing_admin_socket(shared_state_directory: &Path) -> Option<PathBuf> {
    let path = admin_socket_path(shared_state_directory);
    fs::symlink_metadata(&path)
        .is_ok_and(|metadata| metadata.file_type().is_socket())
        .then_some(path)
}

pub fn is_listening(socket: &Path) -> bool {
    seeddesk_core::unix_socket::connect(socket).is_ok()
}

/// Send one JSON command line to `SDScheduler` and return the final `"done": true` reply.
pub fn ask(socket: &Path, message: &Value, timeout: Duration) -> Result<Value> {
    let mut stream = seeddesk_core::unix_socket::connect(socket)
        .with_context(|| format!("connect to SDScheduler socket {}", socket.display()))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let mut line = serde_json::to_string(message)?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .with_context(|| format!("write command to SDScheduler socket {}", socket.display()))?;
    let mut reader = BufReader::new(stream.take(MAX_IPC_LINE_BYTES));
    let mut response_line = String::new();
    let bytes = reader
        .read_line(&mut response_line)
        .with_context(|| format!("read reply from SDScheduler socket {}", socket.display()))?;
    ensure!(
        bytes > 0,
        "SDScheduler closed {} without replying",
        socket.display()
    );
    let reply: Value = serde_json::from_str(response_line.trim_end())
        .context("parse JSON reply from SDScheduler")?;
    if let Some(error) = reply.get("error").and_then(Value::as_str) {
        return Err(anyhow::Error::new(Refused(error.to_owned())));
    }
    Ok(reply)
}

/// SDScheduler answered a command with a refusal (its `error` field).
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "SDScheduler refused request: {}", self.0)
    }
}

impl std::error::Error for Refused {}

fn is_refusal(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<Refused>())
}

pub fn is_connection_absent(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            )
        })
    })
}

pub fn is_timeout(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            )
        })
    })
}

/// Typed snapshot returned by `{"command": "status"}` and `{"command": "subscribe"}`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct OverallStatus {
    pub protocol_version: u64,
    pub revision: u64,
    pub history_revision: u64,
    pub binary_sha256: Option<String>,
    pub features: Vec<String>,
    pub slots: u64,
    pub draining: bool,
    pub active: Vec<ActiveRequestStatus>,
    pub waiting: Vec<WaitingRequestStatus>,
    pub queues: BTreeMap<String, QueueStatus>,
    pub runs: Vec<RunningJobStatus>,
    pub machines: Vec<MachineStatus>,
    /// Every running gate attempt, and those released or ended a little while
    /// ago (`attempt_progress_v1`).
    pub attempts: Vec<AttemptStatus>,
}

/// Whether anybody still holds an attempt (`sdscheduler/src/attempts.hpp`).
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AttemptLink {
    /// Its holder (the running gate) keeps its connection open.
    #[default]
    Live,
    /// Its holder's connection closed before it said how the attempt ended.
    Detached,
    /// Its holder said how it ended.
    Ended,
    /// A word a later service may use: nobody this reader knows holds it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AttemptJobs {
    pub pending: u64,
    pub running: u64,
    pub passed: u64,
    pub proven: u64,
    pub failed: u64,
}

/// Single gate attempt record read by all gate displays: joins holder-reported state (phase,
/// earlier-proved jobs, judgement, forecast, end reason) with request-derived state (job counts,
/// queue, workspace prep, ETA, failures, repetition).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AttemptStatus {
    pub attempt_id: String,
    pub link: AttemptLink,
    pub request_kind: Option<String>,
    pub chat_id: Option<String>,
    pub worktree: Option<String>,
    pub started_unix_ms: u64,
    pub updated_unix_ms: u64,
    pub phase: Option<String>,
    pub queued: bool,
    pub preparing_workspace: bool,
    pub updating: bool,
    pub request_id: Option<u64>,
    pub jobs: Option<AttemptJobs>,
    pub eta_unix_ms: Option<u64>,
    pub failed_checks: Option<u64>,
    pub repetition: Option<u64>,
    pub repetitions: Option<u64>,
    pub outcome: Option<String>,
}

/// Per-runner wait code reported inside `ActiveRequestStatus::wait_reasons`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct QueuedJobWaitMachine {
    pub runner: String,
    pub code: String,
    pub blocker_job: Option<String>,
    pub target_runner: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct QueuedJobWaitReason {
    pub code: String,
    pub blocker_job: Option<String>,
    pub target_runner: Option<String>,
    pub machines: Vec<QueuedJobWaitMachine>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ActiveRequestStatus {
    pub id: u64,
    pub worktree: String,
    pub base: String,
    pub commit: String,
    pub seconds: f64,
    pub extra_builds: u64,
    pub jobs: BTreeMap<String, u64>,
    pub cancelling: bool,
    pub home: String,
    #[serde(
        default = "default_priority",
        deserialize_with = "deserialize_priority"
    )]
    pub priority: Vec<i64>,
    pub queue: String,
    pub phase: Option<String>,
    pub preparing_runners: Vec<String>,
    pub queued_jobs: Vec<String>,
    pub queued_job_kinds: BTreeMap<String, String>,
    pub wait_reasons: BTreeMap<String, QueuedJobWaitReason>,
    pub failed_checks: u64,
    pub remaining_seconds: Option<f64>,
    pub eta_unix_ms: Option<u64>,
    pub attempt_id: Option<String>,
    pub request_kind: Option<String>,
    pub chat_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct WaitingRequestStatus {
    pub id: u64,
    pub worktree: String,
    pub jobs: u64,
    pub seconds: f64,
    #[serde(
        default = "default_priority",
        deserialize_with = "deserialize_priority"
    )]
    pub priority: Vec<i64>,
    pub queue: String,
    pub queued_jobs: Vec<String>,
    pub queued_job_kinds: BTreeMap<String, String>,
    pub attempt_id: Option<String>,
    pub request_kind: Option<String>,
    pub chat_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct QueueStatus {
    pub active: u64,
    pub waiting: u64,
    pub cpu: f64,
    pub spent_core_seconds: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct RunningJobStatus {
    pub request: u64,
    pub job: String,
    pub base_job: Option<String>,
    pub history_key: Option<String>,
    pub kind: Option<String>,
    pub pass: Option<u64>,
    pub run: String,
    pub runner: String,
    pub extra: bool,
    pub on_luck: bool,
    pub seconds: f64,
    pub remaining: Option<f64>,
    pub cpu: Option<f64>,
    pub ram: Option<u64>,
    pub swap: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct MachineStatus {
    pub runner: String,
    pub running: u64,
    pub state: String,
    pub reason: Option<String>,
    pub login_url: Option<String>,
    pub arch: Option<String>,
    pub host_profile: Option<String>,
    pub backend: Option<String>,
    pub vm_jobs: Option<bool>,
    pub vm_reason: Option<String>,
    pub free: Option<MachineFreeResources>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct MachineFreeResources {
    pub cpu: f64,
    #[serde(rename = "cpuCount")]
    pub cpu_count: u64,
    #[serde(rename = "cpuLimit")]
    pub cpu_limit: Option<f64>,
    pub ram: u64,
    #[serde(rename = "ramTotal")]
    pub ram_total: Option<u64>,
    pub swap: u64,
    pub disks: BTreeMap<String, u64>,
    #[serde(rename = "diskTotal")]
    pub disk_total: BTreeMap<String, u64>,
}

/// One standing update for `{"command": "prioritize", "updates": [...]}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandingUpdate {
    pub id: u64,
    pub priority: Option<Vec<i64>>,
    pub queue: Option<String>,
}

impl Serialize for StandingUpdate {
    /// Names the queue under [`LEGACY_QUEUE_FIELD`] as well, which a service
    /// still running from before the rename reads.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("id", &self.id)?;
        if let Some(priority) = &self.priority {
            map.serialize_entry("priority", priority)?;
        }
        if let Some(queue) = &self.queue {
            map.serialize_entry("queue", queue)?;
            map.serialize_entry(LEGACY_QUEUE_FIELD, queue)?;
        }
        map.end()
    }
}

/// Renames the queue fields of a status from a service running from before the
/// rename (`LEGACY_QUEUE_FIELD` and its plural and `…Cpu` forms) to today's, so
/// its requests keep their queue until the Guardian replaces it.
fn adopt_legacy_queue_fields(value: &mut Value) {
    let rename = |object: &mut serde_json::Map<String, Value>, legacy: &str, current: &str| {
        if !object.contains_key(current) {
            if let Some(found) = object.remove(legacy) {
                object.insert(current.to_owned(), found);
            }
        }
    };
    match value {
        Value::Object(object) => {
            rename(object, &format!("{LEGACY_QUEUE_FIELD}s"), "queues");
            rename(object, LEGACY_QUEUE_FIELD, "queue");
            rename(object, &format!("{LEGACY_QUEUE_FIELD}Cpu"), "queueCpu");
            for key in ["active", "waiting", "reasons"] {
                if let Some(Value::Array(items)) = object.get_mut(key) {
                    items.iter_mut().for_each(adopt_legacy_queue_fields);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(adopt_legacy_queue_fields),
        _ => {}
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct WhyWaitingMachine {
    pub runner: String,
    pub home: bool,
    pub code: String,
    pub reason: String,
    pub blocker_job: Option<String>,
    pub target_runner: Option<String>,
    pub seconds: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct WhyWaitingEntry {
    pub request: u64,
    pub queue: Option<String>,
    #[serde(rename = "queueCpu")]
    pub queue_cpu: Option<f64>,
    pub home: Option<String>,
    pub code: String,
    pub reason: String,
    pub seconds: Option<f64>,
    pub machines: Vec<WhyWaitingMachine>,
}

pub fn status(socket: &Path, timeout: Duration) -> Result<OverallStatus> {
    let mut raw = ask(socket, &json!({"command": "status"}), timeout)?;
    adopt_legacy_queue_fields(&mut raw);
    let mut status: OverallStatus =
        serde_json::from_value(raw).context("decode SDScheduler status")?;
    adopt_requests_as_attempts(&mut status);
    Ok(status)
}

pub const ATTEMPT_PROGRESS_FEATURE: &str = "attempt_progress_v1";

/// Synthesize AttemptStatus entries from live requests for pre-attempt services so all readers
/// decode one shape; removable once Guardian replaces all services lacking ATTEMPT_PROGRESS_FEATURE
/// after Restart SeedDesk.
fn adopt_requests_as_attempts(status: &mut OverallStatus) {
    if status
        .features
        .iter()
        .any(|feature| feature == ATTEMPT_PROGRESS_FEATURE)
    {
        return;
    }
    let mut shown = std::collections::BTreeSet::new();
    let mut active: Vec<&ActiveRequestStatus> = status.active.iter().collect();
    active.sort_by_key(|request| std::cmp::Reverse(request.id));
    let mut attempts = Vec::new();
    for request in active {
        let Some(attempt) = request.attempt_id.as_ref() else {
            continue;
        };
        if !shown.insert(attempt.clone()) {
            continue;
        }
        let count = |state: &str| request.jobs.get(state).copied().unwrap_or(0);
        let queued = request.phase.as_deref() == Some("queued");
        attempts.push(AttemptStatus {
            attempt_id: attempt.clone(),
            request_kind: request.request_kind.clone(),
            chat_id: request.chat_id.clone(),
            worktree: Some(request.worktree.clone()),
            phase: request.phase.clone(),
            queued,
            preparing_workspace: !queued && !request.preparing_runners.is_empty(),
            request_id: Some(request.id),
            jobs: Some(AttemptJobs {
                pending: count("waiting").saturating_add(count("blocked")),
                running: count("running"),
                passed: count("passed"),
                proven: count("proven"),
                failed: count("failed"),
            }),
            eta_unix_ms: (!queued).then_some(request.eta_unix_ms).flatten(),
            failed_checks: Some(request.failed_checks).filter(|count| *count > 0),
            repetition: status
                .runs
                .iter()
                .filter(|run| run.request == request.id && !run.extra)
                .filter_map(|run| run.pass)
                .max(),
            ..AttemptStatus::default()
        });
    }
    let mut waiting: Vec<&WaitingRequestStatus> = status.waiting.iter().collect();
    waiting.sort_by_key(|request| std::cmp::Reverse(request.id));
    for request in waiting {
        let Some(attempt) = request.attempt_id.as_ref() else {
            continue;
        };
        if !shown.insert(attempt.clone()) {
            continue;
        }
        attempts.push(AttemptStatus {
            attempt_id: attempt.clone(),
            request_kind: request.request_kind.clone(),
            chat_id: request.chat_id.clone(),
            worktree: Some(request.worktree.clone()),
            phase: Some("queued".to_owned()),
            queued: true,
            request_id: Some(request.id),
            jobs: Some(AttemptJobs {
                pending: request.jobs,
                ..AttemptJobs::default()
            }),
            ..AttemptStatus::default()
        });
    }
    status.attempts = attempts;
}

/// One attempt's record, whether or not it still runs; `None` when
/// SDScheduler holds no attempt of that identity (it never opened, it was
/// forgotten, or the service predates attempts).
pub fn attempt_status(
    socket: &Path,
    attempt: &str,
    timeout: Duration,
) -> Result<Option<AttemptStatus>> {
    let reply = match ask(
        socket,
        &json!({"command": "attempt-status", "attempt_id": attempt}),
        timeout,
    ) {
        Ok(reply) => reply,
        // An unknown attempt, or a service from before attempts, refuses the
        // command: either way it holds no record of this attempt.
        Err(error) if is_refusal(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let Some(record) = reply.get("attempt") else {
        return Ok(None);
    };
    serde_json::from_value(record.clone())
        .map(Some)
        .context("decode SDScheduler attempt status")
}

pub fn request_status(socket: &Path, id: u64, timeout: Duration) -> Result<Value> {
    ask(socket, &json!({"command": "status", "id": id}), timeout)
}

/// Query status for the latest request tagged with `attempt_id`.
pub fn request_status_by_attempt_id(
    socket: &Path,
    attempt_id: &str,
    timeout: Duration,
) -> Result<Value> {
    ask(
        socket,
        &json!({"command": "status", "attempt_id": attempt_id}),
        timeout,
    )
}

/// Summary metrics for one job (overall or per runner) returned by `{"command": "job-stats"}`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct JobStatsSummary {
    pub runs: Option<u64>,
    pub seconds: Option<f64>,
    pub cpu_seconds: Option<f64>,
    pub peak: Option<u64>,
    pub average_cpus: Option<f64>,
    pub disk_peak: Option<u64>,
    pub mean_seconds: Option<f64>,
    pub max_seconds: Option<f64>,
    pub mean_average_cpus: Option<f64>,
    pub max_average_cpus: Option<f64>,
    pub mean_peak: Option<f64>,
    pub max_peak: Option<f64>,
    pub mean_disk_peak: Option<f64>,
    pub max_disk_peak: Option<f64>,
    pub at: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct JobStatsEntry {
    pub overall: Option<JobStatsSummary>,
    pub by_runner: BTreeMap<String, JobStatsSummary>,
    pub estimate_ram_peak_bytes: Option<i64>,
    pub estimate_disk_peak_bytes: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct JobStatsReply {
    pub unchanged: bool,
    pub history_revision: u64,
    pub jobs: BTreeMap<String, JobStatsEntry>,
}

/// Query aggregated per-job and per-runner measurements from `SDScheduler`'s in-memory `HistoryStore`.
pub fn job_stats(
    socket: &Path,
    since_history_revision: Option<u64>,
    timeout: Duration,
) -> Result<JobStatsReply> {
    let payload = match since_history_revision {
        Some(rev) if rev > 0 => {
            json!({"command": "job-stats", "since_history_revision": rev})
        }
        _ => json!({"command": "job-stats"}),
    };
    let raw = ask(socket, &payload, timeout)?;
    ensure!(
        raw.get("history_revision").is_some()
            && (raw.get("unchanged").is_some() || raw.get("jobs").is_some_and(Value::is_object)),
        "SDScheduler reply did not contain job-stats payload"
    );
    serde_json::from_value(raw).context("decode SDScheduler job-stats reply")
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct JobHistoryReply {
    pub job: String,
    pub history_revision: u64,
    pub rows: Vec<HistoryRow>,
}

/// Query all recorded runs for one job from `SDScheduler`'s in-memory `HistoryStore`.
pub fn job_history(socket: &Path, job: &str, timeout: Duration) -> Result<JobHistoryReply> {
    let raw = ask(socket, &json!({"command": "history", "job": job}), timeout)?;
    ensure!(
        raw.get("job").and_then(Value::as_str) == Some(job)
            && raw.get("rows").is_some_and(Value::is_array),
        "SDScheduler reply did not contain history rows for {job}"
    );
    serde_json::from_value(raw).context("decode SDScheduler job history reply")
}

/// Persistent push stream opened with `{"command": "subscribe"}`.
pub struct StatusSubscription {
    reader: BufReader<UnixStream>,
}

impl std::os::fd::AsFd for StatusSubscription {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.reader.get_ref().as_fd()
    }
}

impl StatusSubscription {
    /// Connect to `SDScheduler` and subscribe to coalesced `OverallStatus` push snapshots.
    pub fn connect(socket: &Path, timeout: Option<Duration>) -> Result<Self> {
        let mut stream = seeddesk_core::unix_socket::connect(socket)
            .with_context(|| format!("connect to SDScheduler socket {}", socket.display()))?;
        stream.set_write_timeout(timeout.or(Some(DEFAULT_TIMEOUT)))?;
        stream.set_read_timeout(timeout)?;
        stream
            .write_all(b"{\"command\":\"subscribe\"}\n")
            .with_context(|| format!("write subscribe command to {}", socket.display()))?;
        Ok(Self {
            reader: BufReader::new(stream),
        })
    }

    /// Whether a pushed snapshot (or part of one) already waits in this
    /// reader's buffer, which no readiness of the socket would announce.
    #[must_use]
    pub fn has_buffered(&self) -> bool {
        !self.reader.buffer().is_empty()
    }

    pub fn next_status(&mut self) -> Result<OverallStatus> {
        let mut line = String::new();
        let bytes = (&mut self.reader)
            .take(MAX_IPC_LINE_BYTES)
            .read_line(&mut line)
            .context("read pushed status snapshot from SDScheduler")?;
        ensure!(bytes > 0, "SDScheduler closed subscribe stream");
        let mut reply: Value = serde_json::from_str(line.trim_end())
            .context("parse pushed status JSON from SDScheduler")?;
        adopt_legacy_queue_fields(&mut reply);
        if let Some(error) = reply.get("error").and_then(Value::as_str) {
            bail!("SDScheduler subscribe error: {error}");
        }
        let mut status: OverallStatus =
            serde_json::from_value(reply).context("decode pushed SDScheduler OverallStatus")?;
        adopt_requests_as_attempts(&mut status);
        Ok(status)
    }
}

pub fn why_waiting(socket: &Path, job_id: &str, timeout: Duration) -> Result<Vec<WhyWaitingEntry>> {
    let raw = ask(
        socket,
        &json!({"command": "why-waiting", "job": job_id}),
        timeout,
    )?;
    let mut reasons = raw.get("reasons").cloned().unwrap_or_else(|| json!([]));
    adopt_legacy_queue_fields(&mut reasons);
    serde_json::from_value(reasons).context("decode SDScheduler why-waiting response")
}

pub fn prioritize_updates(
    socket: &Path,
    updates: &[StandingUpdate],
    timeout: Duration,
) -> Result<Value> {
    if updates.is_empty() {
        return Ok(json!({"done": true, "changed": [], "skipped": []}));
    }
    ask(
        socket,
        &json!({"command": "prioritize", "updates": updates}),
        timeout,
    )
}

/// Cancel a waiting or active request, waiting until its stopped jobs end.
pub fn cancel(socket: &Path, id: u64, timeout: Duration) -> Result<Value> {
    ask(socket, &json!({"command": "cancel", "id": id}), timeout)
}

/// Request immediate non-blocking cancellation of a waiting or active request.
/// Older daemons that ignore `"wait": false` still initiate cancellation before
/// any read timeout expires.
pub fn cancel_nowait(socket: &Path, id: u64, timeout: Duration) -> Result<Value> {
    ask(
        socket,
        &json!({"command": "cancel", "id": id, "wait": false}),
        timeout,
    )
}

/// Best-effort cancel non-cancelling active/waiting requests matching attempt_id (falling back to
/// worktree only when request or param lacks attempt_id); returns dispatched IDs, or empty if
/// SDScheduler is unreachable.
pub fn cancel_matching_requests(
    socket: &Path,
    worktree: &Path,
    attempt_id: Option<&str>,
    timeout: Duration,
) -> Vec<u64> {
    let Ok(overall) = status(socket, timeout) else {
        return Vec::new();
    };
    let canonical_target = fs::canonicalize(worktree).ok();
    let worktree_matches = |candidate: &str| {
        if candidate.is_empty() {
            return false;
        }
        let candidate_path = Path::new(candidate);
        if candidate_path == worktree {
            return true;
        }
        if let Some(target) = &canonical_target {
            if candidate_path == target.as_path() {
                return true;
            }
            if let Ok(canonical_candidate) = fs::canonicalize(candidate_path) {
                return canonical_candidate == *target;
            }
        }
        false
    };
    let request_matches =
        |req_attempt: Option<&str>, req_worktree: &str| match (req_attempt, attempt_id) {
            (Some(req_id), Some(target_id)) if !req_id.is_empty() && !target_id.is_empty() => {
                req_id == target_id
            }
            _ => worktree_matches(req_worktree),
        };

    let mut ids = Vec::new();
    for active in &overall.active {
        if !active.cancelling && request_matches(active.attempt_id.as_deref(), &active.worktree) {
            ids.push(active.id);
        }
    }
    for waiting in &overall.waiting {
        if request_matches(waiting.attempt_id.as_deref(), &waiting.worktree) {
            ids.push(waiting.id);
        }
    }
    let mut cancelled = Vec::new();
    for id in ids {
        if cancel_nowait(socket, id, timeout).is_ok() {
            cancelled.push(id);
        }
    }
    cancelled
}

/// Drain the `SDScheduler` service so it takes no new work and exits once
/// its running jobs have finished.
pub fn drain_service(socket: &Path, timeout: Duration) -> Result<Value> {
    ask(socket, &json!({"command": "drain"}), timeout)
}

pub fn drain_runner(socket: &Path, runner: &str, timeout: Duration) -> Result<Value> {
    ask(
        socket,
        &json!({"command": "drain", "runner": runner}),
        timeout,
    )
}

pub fn resume_runner(socket: &Path, runner: &str, timeout: Duration) -> Result<Value> {
    ask(
        socket,
        &json!({"command": "resume", "runner": runner}),
        timeout,
    )
}

pub fn reload(socket: &Path, timeout: Duration) -> Result<Value> {
    ask(socket, &json!({"command": "reload"}), timeout)
}

/// Read the bounded log tail for one job of a request.
pub fn read_log(
    socket: &Path,
    id: u64,
    job: &str,
    max_bytes: u64,
    timeout: Duration,
) -> Result<Value> {
    ask(
        socket,
        &json!({
            "command": "read-log",
            "id": id,
            "job": job,
            "max_bytes": max_bytes,
        }),
        timeout,
    )
}

/// Read one byte-offset window of a job's complete log (requires
/// `SDScheduler`'s `read_log_range` feature).
pub fn read_log_range(
    socket: &Path,
    id: u64,
    job: &str,
    offset: u64,
    max_bytes: u64,
    timeout: Duration,
) -> Result<Value> {
    ask(
        socket,
        &json!({
            "command": "read-log",
            "id": id,
            "job": job,
            "offset": offset,
            "max_bytes": max_bytes,
        }),
        timeout,
    )
}

/// Fetch a request job's retained VM/failure artifacts into `dest`: the
/// smallest files within `max_bytes` (`SDScheduler` brings at most 1 GiB),
/// with the reply naming the rest.
pub fn fetch_artifacts(
    socket: &Path,
    id: u64,
    job: &str,
    dest: &Path,
    max_bytes: u64,
    timeout: Duration,
) -> Result<Value> {
    ask(
        socket,
        &json!({
            "command": "fetch-artifacts",
            "id": id,
            "job": job,
            "dest": dest,
            "max_bytes": max_bytes,
        }),
        timeout,
    )
}

/// List recent active and ended requests known to `SDScheduler`, optionally
/// filtered by exact chat identity (`chat_id`).
pub fn recent_requests(
    socket: &Path,
    limit: usize,
    chat_id: Option<&str>,
    timeout: Duration,
) -> Result<Value> {
    let mut request = json!({
        "command": "recent-requests",
        "limit": limit,
    });
    if let Some(chat_id) = chat_id {
        request["chat_id"] = json!(chat_id);
    }
    ask(socket, &request, timeout)
}

/// How many passing Flake Gate runs `SDScheduler` holds of each flake key
/// (`flake-status` on its public socket): one line of `proofs_flake.txt`
/// per passing run, at most five, and five prove the key.
pub fn flake_passes(
    socket: &Path,
    keys: &[String],
    timeout: Duration,
) -> Result<BTreeMap<String, u32>> {
    let reply = ask(
        socket,
        &json!({"command": "flake-status", "keys": keys}),
        timeout,
    )?;
    let passes = reply
        .get("passes")
        .and_then(Value::as_object)
        .context("SDScheduler's flake-status reply names no passes")?;
    Ok(keys
        .iter()
        .map(|key| {
            let held = passes
                .get(key)
                .and_then(Value::as_u64)
                .and_then(|count| u32::try_from(count).ok())
                .unwrap_or(0);
            (key.clone(), held)
        })
        .collect())
}

/// A person's sign-off of a whole flake proof, through the host-only admin
/// socket: `SDScheduler` records the passing runs the key still lacks and
/// stops any queued or running Flake Gate run this settles.
pub fn sign_off_flake(admin_socket: &Path, key: &str, timeout: Duration) -> Result<Value> {
    ask(
        admin_socket,
        &json!({"command": "sign-off-flake", "key": key}),
        timeout,
    )
}

/// A person's sign-off of one Flake Gate run, through the host-only admin
/// socket: `SDScheduler` records one passing run of the key and stops any
/// queued or running run this settles.
pub fn sign_off_flake_run(admin_socket: &Path, key: &str, timeout: Duration) -> Result<Value> {
    ask(
        admin_socket,
        &json!({"command": "sign-off-flake-run", "key": key}),
        timeout,
    )
}

/// Record that an authoritative gate accepted an asset repository commit
/// alongside a SeedDesk commit through the host-only admin socket.
pub fn accept_repository(
    admin_socket: &Path,
    seeddesk: &str,
    repository: &str,
    commit: &str,
    apps: &[String],
    timeout: Duration,
) -> Result<Value> {
    ask(
        admin_socket,
        &json!({
            "command": "accept-repository",
            "seeddesk": seeddesk,
            "repository": repository,
            "commit": commit,
            "apps": apps,
        }),
        timeout,
    )
}

/// Record the first SeedDesk commit an asset repository commit built cleanly
/// against through the host-only admin socket.
pub fn record_first_build(
    admin_socket: &Path,
    seeddesk: &str,
    repository: &str,
    commit: &str,
    timeout: Duration,
) -> Result<Value> {
    ask(
        admin_socket,
        &json!({
            "command": "record-first-build",
            "seeddesk": seeddesk,
            "repository": repository,
            "commit": commit,
        }),
        timeout,
    )
}

/// One row from `<state_dir>/history/<runner>/<job>.csv` or `{"command": "history"}`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct HistoryRow {
    pub runner: String,
    pub timestamp_ms: Option<i64>,
    pub cpu_avg_cores: Option<f64>,
    pub ram_peak_bytes: Option<i64>,
    pub ram_avg_bytes: Option<i64>,
    pub disk_peak_bytes: Option<i64>,
    pub duration_seconds: Option<f64>,
    pub exit_status: Option<i32>,
    pub dirty: bool,
}

impl HistoryRow {
    pub fn passed(&self) -> bool {
        self.exit_status.is_none_or(|code| code == 0)
    }

    /// Plain outcome word compatible with SeedDesk's Test Jobs history UI.
    pub fn outcome(&self) -> &'static str {
        match self.exit_status {
            None | Some(0) => "passed",
            Some(78) => "host-unavailable",
            Some(130 | 143) => "stopped",
            Some(_) => "failed",
        }
    }
}

fn decode_runner_dir_name(name: &str) -> Option<String> {
    if name == "local" {
        return Some("local".to_owned());
    }
    if let Some(rest) = name.strip_prefix(SERVER_HISTORY_PREFIX) {
        if let Some(address) = rest.strip_suffix('`') {
            if !address.is_empty() {
                return Some(address.to_owned());
            }
        }
    }
    None
}

fn parse_optional_i64(field: &str) -> Option<i64> {
    let trimmed = field.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed.parse::<i64>().ok()
}

fn parse_optional_i32(field: &str) -> Option<i32> {
    let trimmed = field.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed.parse::<i32>().ok()
}

fn parse_optional_f64(field: &str) -> Option<f64> {
    let trimmed = field.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0)
}

/// Parse one CSV file written by `SDScheduler`'s `appendJobHistory`.
pub fn parse_history_csv(path: &Path, runner: &str) -> Result<Vec<HistoryRow>> {
    #[allow(clippy::disallowed_methods)]
    // host-open: SDScheduler's job history in the shared state, which every sandbox masks or sees read-only
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("open {}", path.display())),
    };
    let mut reader = BufReader::new(file);
    let mut header = String::new();
    let header_bytes = reader.read_line(&mut header)?;
    if header_bytes == 0 {
        return Ok(Vec::new());
    }
    let header_trimmed = header.trim_end_matches(['\r', '\n']);
    if header_trimmed != HISTORY_CSV_HEADER && header_trimmed != LEGACY_HISTORY_CSV_HEADER {
        if HISTORY_CSV_HEADER.starts_with(header_trimmed) {
            return Ok(Vec::new());
        }
        bail!(
            "invalid SDScheduler history CSV header in {}",
            path.display()
        );
    }
    let mut rows = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        let count = reader.read_line(&mut line)?;
        if count == 0 {
            break;
        }
        // Only parse complete newline-terminated rows, matching storage.cpp.
        if !line.ends_with('\n') {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty()
            || trimmed == ",,,,,,"
            || trimmed == ",,,,,,,"
            || trimmed.ends_with(INTERRUPTED_HISTORY_SUFFIX)
        {
            continue;
        }
        let fields: Vec<&str> = trimmed.split(',').collect();
        if fields.len() != 7 && fields.len() != 8 {
            continue;
        }
        let dirty = fields
            .get(7)
            .is_some_and(|flag| matches!(flag.trim(), "dirty" | "1"));
        rows.push(HistoryRow {
            runner: runner.to_owned(),
            timestamp_ms: parse_optional_i64(fields[0]),
            cpu_avg_cores: parse_optional_f64(fields[1]),
            ram_peak_bytes: parse_optional_i64(fields[2]),
            ram_avg_bytes: parse_optional_i64(fields[3]),
            disk_peak_bytes: parse_optional_i64(fields[4]),
            duration_seconds: parse_optional_f64(fields[5]),
            exit_status: parse_optional_i32(fields[6]),
            dirty,
        });
    }
    Ok(rows)
}

pub fn read_job_history(history_dir: &Path, job_id: &str) -> Result<Vec<HistoryRow>> {
    if job_id.is_empty() || job_id.contains('/') || job_id.contains('\0') {
        return Ok(Vec::new());
    }
    let entries = match fs::read_dir(history_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("read {}", history_dir.display())),
    };
    let mut rows = Vec::new();
    let filename = format!("{job_id}.csv");
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(runner) = decode_runner_dir_name(dir_name) else {
            continue;
        };
        let csv_path = path.join(&filename);
        if csv_path.is_file() {
            if let Ok(mut runner_rows) = parse_history_csv(&csv_path, &runner) {
                rows.append(&mut runner_rows);
            }
        }
    }
    rows.sort_by_key(|row| row.timestamp_ms.unwrap_or(0));
    Ok(rows)
}

/// Read all recorded runs across every job and runner under `history_dir`.
/// Returns `job_id -> runner -> Vec<HistoryRow>`.
pub fn read_all_history(
    history_dir: &Path,
) -> Result<BTreeMap<String, BTreeMap<String, Vec<HistoryRow>>>> {
    let mut by_job: BTreeMap<String, BTreeMap<String, Vec<HistoryRow>>> = BTreeMap::new();
    let entries = match fs::read_dir(history_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(by_job),
        Err(error) => return Err(error).with_context(|| format!("read {}", history_dir.display())),
    };
    for entry in entries.flatten() {
        let runner_dir = entry.path();
        if !runner_dir.is_dir() {
            continue;
        }
        let Some(dir_name) = runner_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(runner) = decode_runner_dir_name(dir_name) else {
            continue;
        };
        let Ok(files) = fs::read_dir(&runner_dir) else {
            continue;
        };
        for file in files.flatten() {
            let file_path = file.path();
            if file_path.extension().and_then(|e| e.to_str()) != Some("csv") || !file_path.is_file()
            {
                continue;
            }
            let Some(job_id) = file_path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Ok(rows) = parse_history_csv(&file_path, &runner) {
                if !rows.is_empty() {
                    by_job
                        .entry(job_id.to_owned())
                        .or_default()
                        .insert(runner.clone(), rows);
                }
            }
        }
    }
    Ok(by_job)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::thread;

    #[test]
    fn a_stopped_service_stays_noted_until_it_answers() {
        use std::os::unix::fs::PermissionsExt;
        let shared = tempfile::tempdir().unwrap();
        assert!(!service_is_noted_stopped(shared.path()));
        record_service_stopped(shared.path()).unwrap();
        assert!(service_is_noted_stopped(shared.path()));
        let mode = fs::metadata(state_dir(shared.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        record_service_stopped(shared.path()).unwrap();
        clear_service_stopped(shared.path());
        assert!(!service_is_noted_stopped(shared.path()));
        seeddesk_atomic_file::write(service_stopped_note(shared.path()), "not a note").unwrap();
        assert!(!service_is_noted_stopped(shared.path()));
    }

    #[test]
    fn parses_local_and_server_csv_history_skipping_interrupted_rows() {
        let dir = tempfile::tempdir().unwrap();
        let local_dir = dir.path().join("local");
        let server_dir = dir.path().join("server`buildhost@10.0.0.2`");
        fs::create_dir_all(&local_dir).unwrap();
        fs::create_dir_all(&server_dir).unwrap();
        seeddesk_atomic_file::write(
            local_dir.join("tests-demo.csv"),
            format!(
                "{HISTORY_CSV_HEADER}\n\
                 1700000000000,1.5,1048576,524288,4096,12.5,0,\n\
                 1700000001000,0.5,#interrupted\n\
                 1700000002000,2.0,2097152,1048576,,15.0,1,dirty\n"
            ),
        )
        .unwrap();
        seeddesk_atomic_file::write(
            server_dir.join("tests-demo.csv"),
            format!("{LEGACY_HISTORY_CSV_HEADER}\n1700000001500,3.0,3145728,2097152,8192,9.25,0\n"),
        )
        .unwrap();

        let rows = read_job_history(dir.path(), "tests-demo").unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].runner, "local");
        assert_eq!(rows[0].timestamp_ms, Some(1_700_000_000_000));
        assert!(rows[0].passed());
        assert!(!rows[0].dirty);
        assert_eq!(rows[1].runner, "buildhost@10.0.0.2");
        assert_eq!(rows[1].duration_seconds, Some(9.25));
        assert!(!rows[1].dirty);
        assert_eq!(rows[2].runner, "local");
        assert_eq!(rows[2].exit_status, Some(1));
        assert_eq!(rows[2].outcome(), "failed");
        assert!(rows[2].dirty);

        let all = read_all_history(dir.path()).unwrap();
        assert_eq!(all["tests-demo"]["local"].len(), 2);
        assert_eq!(all["tests-demo"]["buildhost@10.0.0.2"].len(), 1);
    }

    /// A service from before gate attempts lists none: its live requests
    /// naming an attempt stand for it, newest first, so every reader decodes
    /// the one shape; a service that lists its attempts is read as it is.
    #[test]
    fn a_service_from_before_attempts_shows_its_requests_as_attempts() {
        let older: Value = json!({
            "features": ["subscribe"],
            "active": [
                {"id": 4, "worktree": "/w", "attempt_id": "gate-1", "phase": "running",
                 "jobs": {"waiting": 2, "blocked": 1, "running": 1, "passed": 5, "proven": 3},
                 "eta_unix_ms": 90_000, "failed_checks": 2, "chat_id": "c"},
                {"id": 2, "worktree": "/w", "attempt_id": "gate-1", "phase": "running",
                 "jobs": {"passed": 1}},
                {"id": 5, "worktree": "/v", "phase": "running", "jobs": {"running": 1}},
            ],
            "waiting": [{"id": 6, "worktree": "/u", "attempt_id": "diag-1", "jobs": 3}],
            "runs": [{"request": 4, "pass": 2}, {"request": 4, "pass": 3, "extra": true}],
        });
        let mut status: OverallStatus = serde_json::from_value(older).unwrap();
        adopt_requests_as_attempts(&mut status);
        assert_eq!(status.attempts.len(), 2);
        let gate = &status.attempts[0];
        assert_eq!(gate.attempt_id, "gate-1");
        assert_eq!(
            gate.request_id,
            Some(4),
            "the newest request stands for its attempt"
        );
        assert_eq!(
            gate.jobs,
            Some(AttemptJobs {
                pending: 3,
                running: 1,
                passed: 5,
                proven: 3,
                failed: 0
            })
        );
        assert_eq!(gate.eta_unix_ms, Some(90_000));
        assert_eq!(gate.failed_checks, Some(2));
        assert_eq!(
            gate.repetition,
            Some(2),
            "an extra build's pass is no repetition"
        );
        let waiting = &status.attempts[1];
        assert!(waiting.queued);
        assert_eq!(waiting.jobs.unwrap().pending, 3);

        let current: Value = json!({
            "features": [ATTEMPT_PROGRESS_FEATURE],
            "active": [{"id": 4, "attempt_id": "gate-1", "jobs": {"passed": 5}}],
            "attempts": [],
        });
        let mut status: OverallStatus = serde_json::from_value(current).unwrap();
        adopt_requests_as_attempts(&mut status);
        assert!(status.attempts.is_empty(), "a listing service is believed");
    }

    #[test]
    fn ipc_status_and_prioritize_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("socket");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = thread::spawn(move || {
            let mut handled = 0;
            while handled < 2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    // `is_listening` connects and immediately closes.
                    continue;
                }
                let request: Value = serde_json::from_str(&line).unwrap();
                let reply = if handled == 0 {
                    assert_eq!(request["command"], "status");
                    json!({
                        "done": true,
                        "protocol_version": 1,
                        "slots": 3,
                        "draining": false,
                        "active": [],
                        "waiting": [],
                        "queues": {},
                        "runs": [],
                        "machines": [{
                            "runner": "local",
                            "running": 0,
                            "state": "online",
                            "free": {"cpu": 12.0, "cpuCount": 16, "ram": 1000, "swap": 0, "disks": {}}
                        }]
                    })
                } else {
                    assert_eq!(request["command"], "prioritize");
                    assert_eq!(request["updates"][0]["id"], 7);
                    assert_eq!(request["updates"][0]["priority"], json!([0, 100, -1]));
                    assert!(request["updates"][0].get("category").is_none());
                    // A service still running from before the rename reads the older field.
                    assert_eq!(request["updates"][0]["queue"], "main");
                    assert_eq!(request["updates"][0][LEGACY_QUEUE_FIELD], "main");
                    json!({"done": true, "changed": [{"id": 7}], "skipped": []})
                };
                stream
                    .write_all(format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes())
                    .unwrap();
                handled += 1;
            }
        });

        assert!(is_listening(&socket));
        let st = status(&socket, Duration::from_secs(2)).unwrap();
        assert_eq!(st.slots, 3);
        assert_eq!(st.machines.len(), 1);
        assert_eq!(st.machines[0].free.as_ref().unwrap().cpu_count, 16);

        let prio = prioritize_updates(
            &socket,
            &[StandingUpdate {
                id: 7,
                priority: Some(vec![
                    APP_TIER_MUTATOR,
                    TIER_HIGH_PRIORITY,
                    row_rank(Some(0)),
                ]),
                queue: Some("main".to_owned()),
            }],
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(prio["changed"][0]["id"], 7);
        server.join().unwrap();
    }

    #[test]
    fn a_service_from_before_the_rename_keeps_every_request_in_its_queue() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("socket");
        let listener = UnixListener::bind(&socket).unwrap();
        let legacy = LEGACY_QUEUE_FIELD;
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let mut reply = if request["command"] == "status" {
                    json!({"done": true, "protocol_version": 1, "active": [{"id": 1}], "waiting": [{"id": 2}]})
                } else {
                    assert_eq!(request["command"], "why-waiting");
                    json!({"done": true, "reasons": [{"request": 2}]})
                };
                if request["command"] == "status" {
                    reply["active"][0][legacy] = json!("side");
                    reply["waiting"][0][legacy] = json!("main");
                    reply[format!("{legacy}s")] =
                        json!({"side": {"active": 1, "waiting": 0, "cpu": 2.0}});
                } else {
                    reply["reasons"][0][legacy] = json!("side");
                    reply["reasons"][0][format!("{legacy}Cpu")] = json!(3.5);
                }
                stream
                    .write_all(format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes())
                    .unwrap();
            }
        });

        let st = status(&socket, Duration::from_secs(2)).unwrap();
        assert_eq!(st.active[0].queue, "side");
        assert_eq!(st.waiting[0].queue, "main");
        assert_eq!(st.queues["side"].active, 1);
        let reasons = why_waiting(&socket, "tests-a", Duration::from_secs(2)).unwrap();
        assert_eq!(reasons[0].queue.as_deref(), Some("side"));
        assert_eq!(reasons[0].queue_cpu, Some(3.5));
        server.join().unwrap();

        // Today's service names the queue under today's field alone, which decides.
        let mut current = json!({"active": [{"id": 1, "queue": "main"}], "queues": {}});
        current["active"][0][legacy] = json!("side");
        adopt_legacy_queue_fields(&mut current);
        assert_eq!(current["active"][0]["queue"], "main");
    }

    #[test]
    fn a_standing_update_names_its_queue_under_both_fields_and_omits_what_it_leaves() {
        let moved = serde_json::to_value(StandingUpdate {
            id: 3,
            priority: None,
            queue: Some(SIDE_QUEUE.to_owned()),
        })
        .unwrap();
        let mut expected = json!({"id": 3, "queue": "side"});
        expected[LEGACY_QUEUE_FIELD] = json!("side");
        assert_eq!(moved, expected);
        let ranked = serde_json::to_value(StandingUpdate {
            id: 4,
            priority: Some(vec![0, 0, -2]),
            queue: None,
        })
        .unwrap();
        assert_eq!(ranked, json!({"id": 4, "priority": [0, 0, -2]}));
    }

    #[test]
    fn priority_tuple_parsing_formatting_and_serde() {
        assert_eq!(parse_priority("0,100,-1"), Some(vec![0, 100, -1]));
        assert_eq!(parse_priority("[0, 100, -1]"), Some(vec![0, 100, -1]));
        assert_eq!(parse_priority("42"), Some(vec![42]));
        assert_eq!(parse_priority("[]"), Some(vec![0]));
        assert_eq!(parse_priority(""), None);
        assert_eq!(parse_priority("1,,2"), None);
        assert_eq!(format_priority(&[0, 100, -1]), "0,100,-1");
        assert_eq!(format_priority(&[]), "0");
        assert_eq!(row_rank(Some(0)), -1);
        assert_eq!(row_rank(Some(18)), -19);
        assert_eq!(row_rank(None), UNLISTED_ROW_RANK);
        assert_eq!(row_from_rank(-1), Some(0));
        assert_eq!(row_from_rank(-19), Some(18));
        assert_eq!(row_from_rank(0), None);
        assert_eq!(row_from_rank(UNLISTED_ROW_RANK), None);
        assert!(is_high_priority(&[0, TIER_HIGH_PRIORITY, -1]));
        assert!(!is_high_priority(&[0, TIER_NORMAL, -1]));
        assert!(!is_high_priority(&[1, TIER_HIGH_PRIORITY]));
        let array_req: ActiveRequestStatus =
            serde_json::from_value(json!({"id": 1, "priority": [0, 100, -1]})).unwrap();
        assert_eq!(array_req.priority, vec![0, 100, -1]);
        let scalar_req: ActiveRequestStatus =
            serde_json::from_value(json!({"id": 2, "priority": 42})).unwrap();
        assert_eq!(scalar_req.priority, vec![42]);
    }

    #[test]
    fn cancel_matching_requests_uses_attempt_id_and_worktree_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let target_wt = dir.path().join("chat-worktree");
        let other_wt = dir.path().join("other-worktree");
        fs::create_dir_all(&target_wt).unwrap();
        fs::create_dir_all(&other_wt).unwrap();
        let socket = dir.path().join("socket");
        let listener = UnixListener::bind(&socket).unwrap();
        let wt_str = target_wt.to_string_lossy().into_owned();
        let other_str = other_wt.to_string_lossy().into_owned();
        let server = thread::spawn(move || {
            let mut cancelled: Vec<(u64, Value)> = Vec::new();
            // 1 status + 2 expected cancels (id 10 by attempt_id, id 12 by legacy worktree fallback)
            for idx in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                let reply = if idx == 0 {
                    assert_eq!(req["command"], "status");
                    json!({
                        "done": true,
                        "protocol_version": 1,
                        "slots": 4,
                        "draining": false,
                        "active": [
                            {"id": 10, "worktree": wt_str, "attempt_id": "attempt-target", "cancelling": false},
                            {"id": 11, "worktree": wt_str, "attempt_id": "attempt-other", "cancelling": false},
                            {"id": 12, "worktree": wt_str, "cancelling": false},
                            {"id": 13, "worktree": wt_str, "attempt_id": "attempt-target", "cancelling": true},
                            {"id": 14, "worktree": other_str, "cancelling": false}
                        ],
                        "waiting": [
                            {"id": 15, "worktree": other_str, "attempt_id": "attempt-other"}
                        ],
                        "queues": {},
                        "runs": [],
                        "machines": []
                    })
                } else {
                    assert_eq!(req["command"], "cancel");
                    assert_eq!(req["wait"], false);
                    let id = req["id"].as_u64().unwrap();
                    cancelled.push((id, req));
                    json!({"done": true, "id": id, "state": "cancelling", "cancelling": true})
                };
                stream
                    .write_all(format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes())
                    .unwrap();
            }
            cancelled
        });

        let cancelled_ids = cancel_matching_requests(
            &socket,
            &target_wt,
            Some("attempt-target"),
            Duration::from_secs(2),
        );
        assert_eq!(cancelled_ids, vec![10, 12]);
        let received = server.join().unwrap();
        assert_eq!(received.len(), 2);
        assert_eq!(received[0].0, 10);
        assert_eq!(received[1].0, 12);
    }

    #[test]
    fn ipc_job_stats_history_attempt_status_and_subscribe_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("socket");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = thread::spawn(move || {
            for idx in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                match idx {
                    0 => {
                        assert_eq!(req["command"], "job-stats");
                        assert!(req.get("since_history_revision").is_none());
                        let reply = json!({
                            "done": true,
                            "unchanged": false,
                            "history_revision": 7,
                            "jobs": {
                                "tests-core": {
                                    "overall": {"runs": 3, "seconds": 12.5, "peak": 1024, "disk_peak": 512},
                                    "by_runner": {
                                        "local": {"runs": 3, "seconds": 12.5, "peak": 1024}
                                    },
                                    "estimate_ram_peak_bytes": 1024,
                                    "estimate_disk_peak_bytes": 512
                                }
                            }
                        });
                        stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
                    }
                    1 => {
                        assert_eq!(req["command"], "job-stats");
                        assert_eq!(req["since_history_revision"], 7);
                        let reply = json!({
                            "done": true,
                            "unchanged": true,
                            "history_revision": 7
                        });
                        stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
                    }
                    2 => {
                        assert_eq!(req["command"], "history");
                        assert_eq!(req["job"], "tests-core");
                        let reply = json!({
                            "done": true,
                            "job": "tests-core",
                            "history_revision": 7,
                            "rows": [{
                                "runner": "local",
                                "timestamp_ms": 1700000000000_i64,
                                "cpu_avg_cores": 2.0,
                                "ram_peak_bytes": 1024,
                                "ram_avg_bytes": 512,
                                "disk_peak_bytes": 256,
                                "duration_seconds": 12.5,
                                "exit_status": 0,
                                "dirty": false
                            }]
                        });
                        stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
                    }
                    3 => {
                        assert_eq!(req["command"], "status");
                        assert_eq!(req["attempt_id"], "attempt-xyz");
                        let reply = json!({
                            "done": true,
                            "id": 44,
                            "state": "passed",
                            "attempt_id": "attempt-xyz",
                            "request_kind": "authoritative_gate"
                        });
                        stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
                    }
                    _ => {
                        assert_eq!(req["command"], "subscribe");
                        let snap1 = json!({
                            "done": true,
                            "protocol_version": 1,
                            "revision": 10,
                            "history_revision": 7,
                            "features": ["job_stats", "history", "subscribe", "wait_reasons", "attempt_status"],
                            "slots": 3,
                            "draining": false,
                            "active": [],
                            "waiting": [],
                            "queues": {},
                            "runs": [],
                            "machines": []
                        });
                        let snap2 = json!({
                            "done": true,
                            "protocol_version": 1,
                            "revision": 11,
                            "history_revision": 8,
                            "features": ["job_stats", "history", "subscribe", "wait_reasons", "attempt_status"],
                            "slots": 3,
                            "draining": false,
                            "active": [],
                            "waiting": [],
                            "queues": {},
                            "runs": [{
                                "request": 44,
                                "job": "tests-core",
                                "pass": 2,
                                "run": "r1",
                                "runner": "local",
                                "seconds": 1.0
                            }],
                            "machines": []
                        });
                        stream
                            .write_all(format!("{snap1}\n{snap2}\n").as_bytes())
                            .unwrap();
                    }
                }
            }
        });

        let full = job_stats(&socket, None, Duration::from_secs(2)).unwrap();
        assert!(!full.unchanged);
        assert_eq!(full.history_revision, 7);
        assert_eq!(full.jobs["tests-core"].estimate_ram_peak_bytes, Some(1024));
        assert_eq!(
            full.jobs["tests-core"].by_runner["local"].seconds,
            Some(12.5)
        );

        let same = job_stats(&socket, Some(7), Duration::from_secs(2)).unwrap();
        assert!(same.unchanged);
        assert_eq!(same.history_revision, 7);

        let hist = job_history(&socket, "tests-core", Duration::from_secs(2)).unwrap();
        assert_eq!(hist.job, "tests-core");
        assert_eq!(hist.rows.len(), 1);
        assert_eq!(hist.rows[0].runner, "local");
        assert_eq!(hist.rows[0].ram_peak_bytes, Some(1024));

        let by_attempt =
            request_status_by_attempt_id(&socket, "attempt-xyz", Duration::from_secs(2)).unwrap();
        assert_eq!(by_attempt["id"], 44);
        assert_eq!(by_attempt["request_kind"], "authoritative_gate");

        let mut sub = StatusSubscription::connect(&socket, Some(Duration::from_secs(2))).unwrap();
        let s1 = sub.next_status().unwrap();
        assert_eq!(s1.revision, 10);
        assert_eq!(s1.history_revision, 7);
        assert!(s1.features.iter().any(|f| f == "subscribe"));
        let s2 = sub.next_status().unwrap();
        assert_eq!(s2.revision, 11);
        assert_eq!(s2.runs.len(), 1);
        assert_eq!(s2.runs[0].pass, Some(2));
        assert!(sub.next_status().is_err(), "EOF after server closes stream");
        server.join().unwrap();
    }

    #[test]
    fn ipc_admin_socket_paths_and_proof_mutations_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("seeddesk");
        let admin_path = repo_admin_socket_path(&shared);
        assert_eq!(
            admin_path,
            shared.join("sdscheduler/admin/sdscheduler-admin.sock")
        );
        assert!(existing_admin_socket(&shared).is_none());

        fs::create_dir_all(admin_path.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&admin_path).unwrap();
        let server = thread::spawn(move || {
            for idx in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                let reply = match idx {
                    0 => {
                        assert_eq!(req["command"], "sign-off-flake");
                        assert_eq!(req["key"], "a".repeat(64));
                        json!({"done": true, "signed_off": true, "passes": 5, "stopped_queued": 1, "stopped_running": 1})
                    }
                    1 => {
                        assert_eq!(req["command"], "sign-off-flake-run");
                        assert_eq!(req["key"], "a".repeat(64));
                        json!({"done": true, "signed_off": true, "passes": 1, "stopped_queued": 0, "stopped_running": 0})
                    }
                    2 => {
                        assert_eq!(req["command"], "accept-repository");
                        assert_eq!(req["repository"], "my-apps");
                        assert_eq!(req["apps"], json!(["clock"]));
                        json!({"done": true, "recorded": 1})
                    }
                    _ => {
                        assert_eq!(req["command"], "record-first-build");
                        assert_eq!(req["repository"], "my-apps");
                        json!({"done": true, "recorded": true})
                    }
                };
                stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
            }
        });

        let key = "a".repeat(64);
        let commit = "b".repeat(40);
        let r1 = sign_off_flake(&admin_path, &key, Duration::from_secs(2)).unwrap();
        assert_eq!(r1["signed_off"], true);
        let r2 = sign_off_flake_run(&admin_path, &key, Duration::from_secs(2)).unwrap();
        assert_eq!(r2["passes"], 1);
        let r3 = accept_repository(
            &admin_path,
            &commit,
            "my-apps",
            &commit,
            &["clock".to_owned()],
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(r3["recorded"], 1);
        let r4 = record_first_build(
            &admin_path,
            &commit,
            "my-apps",
            &commit,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(r4["recorded"], true);
        server.join().unwrap();
    }

    #[test]
    fn flake_passes_reads_each_keys_count_and_zero_for_keys_it_holds_none_of() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("sds.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["command"], "flake-status");
            assert_eq!(req["keys"], json!(["a".repeat(64), "b".repeat(64)]));
            let reply = json!({"done": true, "passes": {"a".repeat(64): 3}});
            stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
        });
        let passes = flake_passes(
            &socket,
            &["a".repeat(64), "b".repeat(64)],
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(passes["a".repeat(64).as_str()], 3);
        assert_eq!(passes["b".repeat(64).as_str()], 0);
        server.join().unwrap();
    }

    /// SDScheduler's sockets lie below the checkout's `.git`, whose path
    /// alone can be longer than a socket address holds: the client reaches
    /// them there, and an absent one still reads as absent.
    #[test]
    fn a_socket_below_a_long_folder_is_asked_and_an_absent_one_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("d".repeat(60)).join("e".repeat(60));
        fs::create_dir_all(&folder).unwrap();
        let socket = folder.join(SOCKET_NAME);
        assert!(socket.as_os_str().len() > 108);
        let missing_err = status(&folder.join("absent"), Duration::from_secs(1)).unwrap_err();
        assert!(is_connection_absent(&missing_err), "{missing_err:#}");
        assert!(!is_listening(&socket));

        let listener = seeddesk_core::unix_socket::bind(&socket).unwrap();
        let server = thread::spawn(move || {
            // The listening probe, then one command.
            drop(listener.accept().unwrap());
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["command"], "status");
            stream.write_all(b"{\"done\":true}\n").unwrap();
        });
        assert!(is_listening(&socket));
        let reply = ask(
            &socket,
            &json!({"command": "status"}),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(reply["done"], true);
        server.join().unwrap();
    }

    #[test]
    fn drain_service_binary_sha256_and_error_classification() {
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent.sock");
        let missing_err = status(&missing, Duration::from_secs(1)).unwrap_err();
        assert!(is_connection_absent(&missing_err));
        assert!(!is_timeout(&missing_err));

        let socket = dir.path().join("sds.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s1, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(s1.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["command"], "status");
            s1.write_all(
                br#"{"done":true,"protocol_version":1,"binary_sha256":"deadbeef","features":["binary_identity"]}"#,
            )
            .unwrap();
            s1.write_all(b"\n").unwrap();

            let (mut s2, _) = listener.accept().unwrap();
            line.clear();
            BufReader::new(s2.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["command"], "drain");
            assert!(req.get("runner").is_none());
            s2.write_all(b"{\"done\":true,\"running\":0}\n").unwrap();

            // 3. silent socket triggers timeout
            let (s3, _) = listener.accept().unwrap();
            s3
        });

        let st = status(&socket, Duration::from_secs(2)).unwrap();
        assert_eq!(st.binary_sha256.as_deref(), Some("deadbeef"));
        let dr = drain_service(&socket, Duration::from_secs(2)).unwrap();
        assert_eq!(dr["running"], 0);
        let timeout_err = status(&socket, Duration::from_millis(50)).unwrap_err();
        assert!(is_timeout(&timeout_err), "{timeout_err:#}");
        assert!(!is_connection_absent(&timeout_err));
        let _keep = server.join().unwrap();
    }

    #[test]
    fn deserializes_adhoc_history_key_kind_and_queued_job_kinds_with_legacy_defaults() {
        let modern: OverallStatus = serde_json::from_value(json!({
            "protocol_version": 1,
            "active": [{
                "id": 1,
                "queued_jobs": ["fresh-install-run"],
                "queued_job_kinds": {"fresh-install-run": "vm"}
            }],
            "waiting": [{
                "id": 2,
                "jobs": 1,
                "queued_jobs": ["vm-lab-setup"],
                "queued_job_kinds": {"vm-lab-setup": "build"}
            }],
            "runs": [{
                "request": 1,
                "job": "fresh-install-run",
                "history_key": "adhoc:fresh-install-arch-run-uninstall",
                "kind": "vm",
                "run": "r-1",
                "runner": "local",
                "seconds": 30.0
            }]
        }))
        .unwrap();
        assert_eq!(
            modern.active[0]
                .queued_job_kinds
                .get("fresh-install-run")
                .map(String::as_str),
            Some("vm")
        );
        assert_eq!(
            modern.waiting[0]
                .queued_job_kinds
                .get("vm-lab-setup")
                .map(String::as_str),
            Some("build")
        );
        assert_eq!(
            modern.runs[0].history_key.as_deref(),
            Some("adhoc:fresh-install-arch-run-uninstall")
        );
        assert_eq!(modern.runs[0].kind.as_deref(), Some("vm"));

        let legacy: OverallStatus = serde_json::from_value(json!({
            "protocol_version": 1,
            "runs": [{
                "request": 1,
                "job": "tests-core",
                "run": "r-2",
                "runner": "local",
                "seconds": 5.0
            }]
        }))
        .unwrap();
        assert_eq!(legacy.runs[0].history_key, None);
        assert_eq!(legacy.runs[0].kind, None);
    }
}

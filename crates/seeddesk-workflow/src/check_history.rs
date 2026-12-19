//! The repository's permanent record of which checks every authoritative gate
//! ran, and how each check execution that did not pass ended.
//!
//! A gate runs in a sandbox that reaches nothing outside its own checkout, so
//! its coordinator leaves only a per-attempt summary beside its trace,
//! `.artifacts/gate-progress/<attempt>/checks.json`, written by
//! `scripts/check_observation.py`. Whoever launched the gate — a chat's build
//! broker or the merge-manager daemon — calls [`record`] once the attempt has
//! ended, and the summary becomes records in `<git common dir>/seeddesk/
//! check-history/`, which outlives every worktree and is readable from inside
//! a chat. `scripts/check_history.py` reads it, and `docs/agents/reference/TESTING.md`
//! describes both.
//!
//! Everything recorded is a raw fact about one attempt, never a judgment: the
//! Test Jobs it ran and why each one ran, the identities of the checks it
//! ran, how each failing execution ended and in which lane, what the
//! admission-control lane decided, and what the gate knew about its host. A
//! flake, a cascade or a real catch is something a reader concludes from many
//! attempts together. Records are content-free — job and check identities,
//! lane names written in code, counts, times and commit object names — and
//! never carry command lines, output or host paths. The one path a record may
//! carry is why a job ran: the tracked file inside the repository whose
//! `tjm.json` entry named it, so that what a group or a hub file costs in gate
//! time is a question over this history.
//!
//! Observation only. No gate, preview classification, merge-manager
//! classification or other decision may read this history: which jobs a gate
//! runs never depends on it. Recording is best effort, and a history that
//! cannot be written is reported by the caller and changes nothing about the
//! gate.
//!
//! The Mutator's builds of asset repositories' apps, which run the job gate
//! over a repository's apps without being gates, are recorded here as well,
//! under a source of their own and as they go rather than once they ended:
//! [`builds`] says how.
//!
//! Layout below [`DIRECTORY_NAME`]:
//!
//! - `<YYYY-MM>.jsonl` (UTC month of the attempt's end): one `run` record per
//!   attempt, followed by one `failure` record per failing execution and one
//!   `job` record per Test Job a job gate had to run: its kind, how it ended,
//!   how long it took, and why it was pending — the changed file that named
//!   it and the group it came through, the job that pulled it in, or a changed
//!   definition — and what it cost the machine besides time: its memory peak,
//!   what its own cgroup read and wrote on the physical drives with the I/O
//!   operations and I/O stall that took, and for a VM job what each guest it
//!   booted wrote to each drive by QEMU's own counters, with the flushes it
//!   asked for, and whether it took its outputs from another checkout's
//!   build instead of producing them. A counter nobody could read is
//!   absent, never zero. A run
//!   record names what the gate set out to run as its
//!   `scope`: `full` for every job, `jobs` for only what was pending. A gate
//!   from before the job gate recorded its route instead, `full` for its
//!   complete route. A job gate's run record also keeps how its own estimate
//!   of its remaining time moved, as `estimates`: at most [`MAX_ESTIMATES`]
//!   samples spread over its life, each the seconds since the attempt's
//!   first event and the seconds it said remained (null while it had no
//!   estimate), beside the seconds its last event came at; null where the
//!   gate said none. Each record is one bounded `write` on an `O_APPEND`
//!   descriptor, so concurrent gates append without a lock.
//! - `sets/<sha256>.txt`: one executed set, as the hashes of its chunks, one
//!   per line. A run record names it as `executed_set`.
//! - `chunks/<sha256>.txt`: the identities of one container — a harness
//!   module, a Rust package or a VM mode — one per line. A set of some twenty
//!   thousand names changes a container at a time, so each distinct chunk and
//!   each distinct set is stored once under the hash of its own content.
//! - `costs.json`: how long each check took in the newest attempt that passed
//!   a complete run of every check cleanly, replaced as a whole. Durations are
//!   never kept per run; a job gate keeps each job's own in the Test Worker
//!   Pool.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use seeddesk_core::digest::hex;

pub const DIRECTORY_NAME: &str = "check-history";
pub const SCHEMA: u32 = 1;
const SETS: &str = "sets";
const CHUNKS: &str = "chunks";
const COSTS: &str = "costs.json";

const MAX_OBSERVATION_BYTES: u64 = 32 * 1024 * 1024;
const MAX_RECORD_BYTES: usize = 64 * 1024;
const MAX_IDENTITY_BYTES: usize = 1024;
const MAX_EXECUTED: usize = 200_000;
const MAX_FAILURES: usize = 4096;
const MAX_FAILED_STEPS: usize = 64;
const MAX_LANE_BYTES: usize = 256;
const TIERS: [&str; 4] = ["harness", "root", "app", "vm"];
const OUTCOMES: [&str; 2] = ["failed", "interrupted"];
const SELECTION_REASONS: [&str; 4] = ["new", "changed", "contract", "other"];
const VERDICTS: [&str; 4] = ["qualified", "failed", "not-attempted", "unqualifiable"];
const COMPARISONS: [&str; 3] = ["managed", "canonical", "other"];
const HOST_UNAVAILABLE: [&str; 3] = [
    "reported-by-task",
    "detected-by-scheduler",
    "launch-refused",
];
/// What `scripts/check_observation.py` says about a job gate's Test Jobs.
const MAX_JOBS: usize = 4096;
const MAX_JOB_BYTES: usize = 96;
const MAX_REASONS: usize = 32;
const MAX_REASON_TEXT_BYTES: usize = 256;
/// What one job record may carry of the guests a VM job booted
/// (`MAX_VM_RUNS`, `MAX_VM_DRIVES` and `MAX_VM_CASES` in
/// `scripts/check_observation.py`), so a record stays one bounded write.
const MAX_VM_RUNS: usize = 8;
const MAX_VM_DRIVES: usize = 8;
const MAX_VM_CASES: usize = 32;
const MAX_DRIVE_NAME_BYTES: usize = 64;
const VM_UNOBSERVED: [&str; 2] = ["exited", "unanswered"];
/// How many of a gate's estimates of its remaining time one run record keeps
/// (`MAX_ESTIMATES` in `scripts/check_observation.py`).
const MAX_ESTIMATES: usize = 64;
/// Longer than any gate runs: an offset or an estimate past it is not one
/// (`MAX_ESTIMATE_SECONDS` in `scripts/check_observation.py`).
const MAX_ESTIMATE_SECONDS: f64 = 10_000_000.0;
/// What a gate set out to run, as a run record names it. A run of every job
/// is the one whose executed set is the reference for what exists at HEAD.
const SCOPES: [&str; 2] = ["full", "jobs"];
const JOB_KINDS: [&str; 5] = ["build", "check", "format", "tests", "vm"];
const JOB_OUTCOMES: [&str; 7] = [
    "passed",
    "failed",
    "proven",
    "not-run",
    "interrupted",
    "skipped",
    "host-unavailable",
];
const REASON_KINDS: [&str; 11] = [
    "file",
    "pulled",
    "new",
    "definition",
    "dependency",
    "canonical",
    "handed-over",
    "every-job",
    "installation",
    "compiler",
    "host-needs",
];

mod builds;
mod jobs;
mod recovery;

pub use builds::{
    BuildEnd, BuildReason, BuildRecorder, BuildStart, Handover, BUILD_SOURCE, MAX_REASON_BYTES,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source<'a> {
    Chat { chat: &'a str },
    MergeManager,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The gate passed and its launcher accepted the result.
    Passed,
    /// The gate ran to its end and did not pass, or its launcher rejected it.
    Failed,
    /// A person stopped this exact attempt.
    Cancelled,
    /// The gate was stopped before it answered, for example because the
    /// process hosting it was stopping.
    Interrupted,
    /// The launcher's own bound on the whole gate ran out.
    TimedOut,
    /// The launcher could not run the gate at all.
    Error,
}

impl Verdict {
    fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::TimedOut => "timed-out",
            Self::Error => "error",
        }
    }
}

/// What the launcher knows about one attempt; the rest comes from the gate's
/// own summary.
#[derive(Clone, Copy, Debug)]
pub struct Run<'a> {
    pub source: Source<'a>,
    /// The attempt's gate-progress identity, which also names its summary.
    pub attempt: &'a str,
    pub commit: &'a str,
    pub base: Option<&'a str>,
    pub started_unix_ms: u64,
    pub ended_unix_ms: u64,
    pub verdict: Verdict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub checks_run: Option<usize>,
    pub failures: usize,
    pub jobs: usize,
}

#[derive(Deserialize)]
struct Observed {
    schema: u32,
    attempt: String,
    exit_status: Option<i64>,
    signal: Option<i64>,
    complete: bool,
    #[serde(default)]
    recovered_from_trace: bool,
    /// What the gate set out to run: `full`, every job (a Full Repository
    /// run, or a gate from before the job gate that took its complete route),
    /// or `jobs`, only what was pending. Anything else is recorded as unknown.
    #[serde(default)]
    scope: Option<String>,
    resumed: bool,
    executed: Vec<String>,
    skipped: u64,
    unidentified: u64,
    failures: Vec<ObservedFailure>,
    failures_dropped: u64,
    failed_steps: Vec<String>,
    qualification: Option<ObservedQualification>,
    host: ObservedHost,
    #[serde(default)]
    durations: Option<BTreeMap<String, (f64, u64)>>,
    /// A job gate's Test Jobs; absent from a gate from before the job gate.
    #[serde(default)]
    jobs: Option<ObservedJobs>,
    /// Remaining-time estimates; omitted if unpublished or recovered from a trace (whose end is
    /// when the writer stopped, not when the gate ended).
    #[serde(default)]
    estimates: Option<ObservedEstimates>,
}

/// A job gate's estimates of its remaining time, as
/// `scripts/check_observation.py` thins them.
#[derive(Deserialize, serde::Serialize)]
struct ObservedEstimates {
    /// Seconds since the attempt's first event, and the seconds the gate
    /// said remained then, or none while it could not say; oldest first.
    samples: Vec<(f64, Option<f64>)>,
    /// Seconds since the attempt's first event at which its last came.
    seconds: f64,
}

#[derive(Deserialize)]
struct ObservedJobs {
    /// Changed jobs another gate had already proved when this one planned.
    proven_earlier: u64,
    /// Every job the gate had to run, in the order it planned them.
    ran: Vec<ObservedJob>,
    dropped: u64,
}

#[derive(Deserialize)]
struct ObservedJob {
    job: String,
    kind: String,
    outcome: String,
    seconds: Option<f64>,
    reasons: Vec<ObservedReason>,
    reasons_dropped: u64,
    /// The most unreclaimable memory the job was seen to use.
    #[serde(default)]
    memory_peak_bytes: Option<u64>,
    #[serde(default)]
    io: Option<ObservedIo>,
    #[serde(default)]
    vm_runs: Vec<ObservedVmRun>,
    /// Guests past what one record keeps, or whose records were not valid.
    #[serde(default)]
    vm_runs_dropped: u64,
    /// Whether the run took its outputs from another checkout's build
    /// instead of producing them; none where the gate did not say.
    #[serde(default)]
    restored: Option<bool>,
}

/// One job cgroup's counters (the scheduler's `IoUsage`).
#[derive(Clone, Default, Deserialize, serde::Serialize, PartialEq)]
struct ObservedIo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    written_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read_operations: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    write_operations: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    io_some_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    io_full_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dirty_bytes: Option<u64>,
}

/// One QEMU process a VM job ran, as `tests/vm/vm_acceptance/drive_writes.py`
/// records it: the VM mode and the cases it ran, and each drive's counters,
/// or why they could not be read.
#[derive(Clone, Deserialize, serde::Serialize, PartialEq)]
struct ObservedVmRun {
    mode: String,
    cases: Vec<String>,
    incarnation: Option<u64>,
    drives: Option<Vec<ObservedDrive>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unobserved: Option<String>,
}

#[derive(Clone, Deserialize, serde::Serialize, PartialEq)]
struct ObservedDrive {
    drive: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    written_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read_operations: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    write_operations: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    flush_operations: Option<u64>,
}

/// One reason a job was pending, as SDScheduler's `plan` states it (`scripts/gate_plan.py`).
#[derive(Deserialize, serde::Serialize, PartialEq)]
struct ObservedReason {
    kind: String,
    /// The changed file that named the job, or the job that pulled it in or
    /// whose definition changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subject: Option<String>,
    /// The group the file named it through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    change: Option<String>,
}

#[derive(Deserialize)]
struct ObservedFailure {
    check: String,
    outcome: String,
    lane: String,
    qualification: bool,
    repetition: Option<u64>,
    #[serde(default)]
    attempted: Option<u64>,
    #[serde(default)]
    passed: Option<u64>,
    changed_in_range: Option<bool>,
    offset_seconds: f64,
}

#[derive(Deserialize)]
struct ObservedQualification {
    comparison: String,
    repairs: bool,
    selected: BTreeMap<String, u64>,
    verdicts: BTreeMap<String, u64>,
}

#[derive(Deserialize)]
struct ObservedHost {
    oom_kills: Option<u64>,
    free_bytes: Option<u64>,
    unavailable: Option<String>,
}

enum Observation {
    Absent,
    Invalid(&'static str),
    Valid(Box<Observed>),
}

/// Appends an ended attempt from worktree's summary to shared_state_directory; still writes a run
/// record when the summary is missing or unreadable.
pub fn record(worktree: &Path, shared_state_directory: &Path, run: &Run<'_>) -> Result<Recorded> {
    validate_run(run)?;
    let directory = history_directory(shared_state_directory)?;
    let observation = read_observation(worktree, run.attempt);
    let run_key = run_key(run);
    let (observation_state, observed) = match &observation {
        Observation::Absent => ("absent", None),
        Observation::Invalid(_) => ("invalid", None),
        Observation::Valid(observed) if observed.complete => ("complete", Some(observed.as_ref())),
        Observation::Valid(observed) => ("partial", Some(observed.as_ref())),
    };
    let executed_set = observed
        .map(|observed| store_set(&directory, &observed.executed))
        .transpose()?;
    let chat = match run.source {
        Source::Chat { chat } => Some(chat),
        Source::MergeManager => None,
    };
    let source = source_name(run.source);
    let host_unavailable = observed.and_then(|observed| observed.host.unavailable.as_deref());
    let record = json!({
        "schema": SCHEMA,
        "record": "run",
        "run": run_key,
        "source": source,
        "chat": chat,
        "attempt": run.attempt,
        "commit": run.commit,
        "base": run.base,
        "scope": observed
            .and_then(|observed| observed.scope.as_deref())
            .filter(|scope| SCOPES.contains(scope)),
        "jobs": observed.and_then(|observed| observed.jobs.as_ref()).map(job_summary),
        "estimates": observed.and_then(|observed| observed.estimates.as_ref()),
        "started_unix_ms": run.started_unix_ms,
        "ended_unix_ms": run.ended_unix_ms,
        "verdict": run.verdict.as_str(),
        "cancelled": run.verdict == Verdict::Cancelled,
        "host_unusable": host_unavailable.is_some(),
        "resumed": observed.is_some_and(|observed| observed.resumed),
        "observation": observation_state,
        "recovered_from_trace": observed.is_some_and(|observed| observed.recovered_from_trace),
        "observation_problem": match &observation {
            Observation::Invalid(problem) => Some(*problem),
            _ => None,
        },
        "exit_status": observed.and_then(|observed| observed.exit_status),
        "signal": observed.and_then(|observed| observed.signal),
        "checks_run": observed.map(|observed| observed.executed.len()),
        "executed_set": executed_set,
        "skipped": observed.map(|observed| observed.skipped),
        "unidentified": observed.map(|observed| observed.unidentified),
        "failures": observed.map(|observed| observed.failures.len()),
        "failures_dropped": observed.map(|observed| observed.failures_dropped),
        "failed_steps": observed.map(|observed| &observed.failed_steps),
        "qualification": observed.and_then(|observed| observed.qualification.as_ref()).map(|q| json!({
            "comparison": q.comparison,
            "repairs": q.repairs,
            "selected": q.selected,
            "verdicts": q.verdicts,
        })),
        "host": observed.map(|observed| json!({
            "oom_kills": observed.host.oom_kills,
            "free_bytes": observed.host.free_bytes,
            "unavailable": host_unavailable,
        })),
    });
    let mut lines = vec![encode(&record)?];
    for (sequence, failure) in observed
        .map(|observed| observed.failures.as_slice())
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        lines.push(encode(&json!({
            "schema": SCHEMA,
            "record": "failure",
            "run": run_key,
            "source": source,
            "chat": chat,
            "attempt": run.attempt,
            "commit": run.commit,
            "sequence": sequence,
            "check": failure.check,
            "outcome": failure.outcome,
            "lane": failure.lane,
            "qualification": failure.qualification,
            "repetition": failure.repetition,
            "attempted": failure.attempted,
            "passed": failure.passed,
            "changed_in_range": failure.changed_in_range,
            "offset_seconds": failure.offset_seconds,
        }))?);
    }
    let failures = lines.len() - 1;
    for (sequence, job) in observed
        .and_then(|observed| observed.jobs.as_ref())
        .map(|jobs| jobs.ran.as_slice())
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        let line = job_line(job, |vm_runs, dropped| {
            json!({
                "schema": SCHEMA,
                "record": "job",
                "run": run_key,
                "source": source,
                "chat": chat,
                "attempt": run.attempt,
                "commit": run.commit,
                "sequence": sequence,
                "job": job.job,
                "kind": job.kind,
                "outcome": job.outcome,
                "seconds": job.seconds,
                "memory_peak_bytes": job.memory_peak_bytes,
                "io": job.io,
                "vm_runs": vm_runs,
                "vm_runs_dropped": dropped,
                "restored": job.restored,
                "reasons": job.reasons,
                "reasons_dropped": job.reasons_dropped,
            })
        })?;
        lines.push(line);
    }
    append(&directory.join(month_file(run.ended_unix_ms)), &lines)?;
    if let Some(observed) = observed {
        // Only an observation of a whole run of every check carries
        // durations: `scripts/job_trace.py` keeps them for nothing else.
        if run.verdict == Verdict::Passed && observed.complete && !observed.resumed {
            if let Some(durations) = &observed.durations {
                replace(
                    &directory.join(COSTS),
                    &serde_json::to_vec(&json!({
                        "schema": SCHEMA,
                        "run": run_key,
                        "commit": run.commit,
                        "ended_unix_ms": run.ended_unix_ms,
                        "checks": durations,
                    }))?,
                )?;
            }
        }
    }
    Ok(Recorded {
        checks_run: observed.map(|observed| observed.executed.len()),
        failures,
        jobs: lines.len() - 1 - failures,
    })
}

/// vm_runs are unbounded in size, so drop them on record-size overflow rather than losing the job
/// record.
fn job_line(job: &ObservedJob, record: impl Fn(&[ObservedVmRun], u64) -> Value) -> Result<Vec<u8>> {
    encode(&record(&job.vm_runs, job.vm_runs_dropped)).or_else(|_| {
        encode(&record(
            &[],
            job.vm_runs_dropped.saturating_add(job.vm_runs.len() as u64),
        ))
    })
}

fn job_summary(jobs: &ObservedJobs) -> Value {
    let outcome = |name: &str| jobs.ran.iter().filter(|job| job.outcome == name).count();
    json!({
        "ran": jobs.ran.len(),
        "passed": outcome("passed"),
        "failed": outcome("failed"),
        "proven": outcome("proven"),
        "not_run": outcome("not-run"),
        "interrupted": outcome("interrupted"),
        "skipped": outcome("skipped"),
        "host_unavailable": outcome("host-unavailable"),
        "proven_earlier": jobs.proven_earlier,
        "dropped": jobs.dropped,
    })
}

#[must_use]
pub fn history_path(shared_state_directory: &Path) -> PathBuf {
    shared_state_directory.join(DIRECTORY_NAME)
}

fn history_directory(shared_state_directory: &Path) -> Result<PathBuf> {
    let directory = history_path(shared_state_directory);
    create_real_directory(&directory)?;
    Ok(directory)
}

fn create_real_directory(directory: &Path) -> Result<()> {
    match fs::create_dir(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("create the check history {}", directory.display()))
        }
    }
    let metadata = fs::symlink_metadata(directory)
        .with_context(|| format!("inspect the check history {}", directory.display()))?;
    ensure!(
        metadata.is_dir(),
        "the check history {} is not a real directory",
        directory.display()
    );
    Ok(())
}

fn source_name(source: Source<'_>) -> &'static str {
    match source {
        Source::Chat { .. } => "chat",
        Source::MergeManager => "merge-manager",
    }
}

fn run_key(run: &Run<'_>) -> String {
    format!("{}:{}", source_name(run.source), run.attempt)
}

fn validate_run(run: &Run<'_>) -> Result<()> {
    ensure!(
        valid_attempt(run.attempt),
        "a check history run needs a valid attempt identity"
    );
    ensure!(
        valid_object_name(run.commit),
        "a check history run needs an exact commit"
    );
    ensure!(
        run.base.is_none_or(valid_object_name),
        "a check history run's base must be an exact commit"
    );
    if let Source::Chat { chat } = run.source {
        ensure!(
            chat.len() == 32
                && chat
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "a chat's check history run needs its exact identity"
        );
    }
    Ok(())
}

fn valid_attempt(attempt: &str) -> bool {
    !attempt.is_empty()
        && attempt.len() <= 80
        && attempt.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

fn valid_object_name(name: &str) -> bool {
    matches!(name.len(), 40 | 64)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_identity(identity: &str) -> bool {
    identity.len() <= MAX_IDENTITY_BYTES
        && identity.bytes().all(|byte| byte.is_ascii_graphic())
        && identity
            .split_once(':')
            .is_some_and(|(tier, body)| TIERS.contains(&tier) && !body.is_empty())
}

fn valid_job(job: &str) -> bool {
    job.len() <= MAX_JOB_BYTES
        && job.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// A reason's subject, group or change: bounded printable ASCII. A subject
/// that is a file is a path inside the repository, never one that leaves it.
fn valid_reason_text(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_REASON_TEXT_BYTES
        && text
            .bytes()
            .all(|byte| (b' '..=b'~').contains(&byte) && byte != b'\\')
        && !text.starts_with('/')
        && !text.split('/').any(|part| part == "..")
}

fn valid_reason(reason: &ObservedReason) -> bool {
    REASON_KINDS.contains(&reason.kind.as_str())
        && [&reason.subject, &reason.group, &reason.change]
            .into_iter()
            .flatten()
            .all(|text| valid_reason_text(text))
}

fn valid_jobs(jobs: &ObservedJobs) -> bool {
    jobs.ran.len() <= MAX_JOBS
        && jobs.proven_earlier <= MAX_JOBS as u64
        && jobs.ran.iter().all(|job| {
            valid_job(&job.job)
                && JOB_KINDS.contains(&job.kind.as_str())
                && JOB_OUTCOMES.contains(&job.outcome.as_str())
                && job
                    .seconds
                    .is_none_or(|seconds| seconds.is_finite() && seconds >= 0.0)
                && job.reasons.len() <= MAX_REASONS
                && job.reasons.iter().all(valid_reason)
                && job.vm_runs.len() <= MAX_VM_RUNS
                && job.vm_runs.iter().all(valid_vm_run)
        })
}

fn valid_vm_name(name: &str) -> bool {
    name.len() <= MAX_JOB_BYTES
        && name.split(['-', '_']).all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// A QEMU drive name: a plain identifier, never a path.
fn valid_drive_name(name: &str) -> bool {
    name.len() <= MAX_DRIVE_NAME_BYTES
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

fn valid_vm_run(run: &ObservedVmRun) -> bool {
    valid_vm_name(&run.mode)
        && run.cases.len() <= MAX_VM_CASES
        && run.cases.iter().all(|case| valid_vm_name(case))
        && match (&run.drives, run.unobserved.as_deref()) {
            (Some(drives), None) => {
                drives.len() <= MAX_VM_DRIVES
                    && drives.iter().all(|drive| valid_drive_name(&drive.drive))
            }
            (None, Some(reason)) => VM_UNOBSERVED.contains(&reason),
            _ => false,
        }
}

fn valid_lane(lane: &str) -> bool {
    lane.len() <= MAX_LANE_BYTES
        && lane
            .bytes()
            .all(|byte| (b' '..=b'~').contains(&byte) && byte != b'/' && byte != b'\\')
}

/// The part of an identity naming what its checks are built and run as one
/// unit of: a harness module, a Rust package, or a VM mode.
fn container(identity: &str) -> &str {
    let Some((tier, body)) = identity.split_once(':') else {
        return identity;
    };
    let end = match tier {
        "harness" => body.find('.'),
        "vm" => body.find('/'),
        _ => body.find("::"),
    }
    .unwrap_or(body.len());
    &identity[..tier.len() + 1 + end]
}

fn read_observation(worktree: &Path, attempt: &str) -> Observation {
    let bytes = match crate::gate_outputs::read(
        worktree,
        &crate::gate_outputs::checks(attempt),
        MAX_OBSERVATION_BYTES,
    ) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return recovery::read(worktree, attempt);
        }
        Err(error) if error.kind() == ErrorKind::InvalidInput => {
            return Observation::Invalid("not a regular file");
        }
        Err(_) => return Observation::Invalid("unreadable"),
    };
    if bytes.len() as u64 > MAX_OBSERVATION_BYTES {
        return Observation::Invalid("oversized");
    }
    let Ok(mut observed) = serde_json::from_slice::<Observed>(&bytes) else {
        return Observation::Invalid("malformed");
    };
    match validate_observation(&mut observed, attempt) {
        Ok(()) => Observation::Valid(Box::new(observed)),
        Err(problem) => Observation::Invalid(problem),
    }
}

fn validate_observation(observed: &mut Observed, attempt: &str) -> Result<(), &'static str> {
    if observed.schema != SCHEMA {
        return Err("unknown schema");
    }
    if observed.attempt != attempt {
        return Err("another attempt's summary");
    }
    if observed.executed.len() > MAX_EXECUTED
        || !observed
            .executed
            .iter()
            .all(|identity| valid_identity(identity))
    {
        return Err("invalid executed set");
    }
    observed.executed.sort_unstable();
    observed.executed.dedup();
    if observed.failures.len() > MAX_FAILURES
        || !observed.failures.iter().all(|failure| {
            valid_identity(&failure.check)
                && OUTCOMES.contains(&failure.outcome.as_str())
                && valid_lane(&failure.lane)
                && failure.offset_seconds.is_finite()
                && failure.offset_seconds >= 0.0
        })
    {
        return Err("invalid failure");
    }
    if observed.failed_steps.len() > MAX_FAILED_STEPS
        || !observed.failed_steps.iter().all(|step| valid_lane(step))
    {
        return Err("invalid failed step");
    }
    if let Some(qualification) = &observed.qualification {
        if !COMPARISONS.contains(&qualification.comparison.as_str())
            || !qualification
                .selected
                .keys()
                .all(|reason| SELECTION_REASONS.contains(&reason.as_str()))
            || !qualification
                .verdicts
                .keys()
                .all(|verdict| VERDICTS.contains(&verdict.as_str()))
        {
            return Err("invalid qualification");
        }
    }
    if observed
        .host
        .unavailable
        .as_deref()
        .is_some_and(|reason| !HOST_UNAVAILABLE.contains(&reason))
    {
        return Err("invalid host fact");
    }
    if let Some(durations) = &observed.durations {
        if durations.len() > MAX_EXECUTED
            || !durations.iter().all(|(identity, (seconds, _))| {
                valid_identity(identity) && seconds.is_finite() && *seconds >= 0.0
            })
        {
            return Err("invalid durations");
        }
    }
    if observed.jobs.as_ref().is_some_and(|jobs| !valid_jobs(jobs)) {
        return Err("invalid jobs");
    }
    // Estimates say how a gate's forecast moved and nothing about what it
    // ran, so a trajectory that cannot be one is left out rather than costing
    // the attempt every other fact it observed.
    if observed
        .estimates
        .as_ref()
        .is_some_and(|estimates| !valid_estimates(estimates))
    {
        observed.estimates = None;
    }
    Ok(())
}

fn valid_estimates(estimates: &ObservedEstimates) -> bool {
    let seconds = |value: f64| value.is_finite() && (0.0..=MAX_ESTIMATE_SECONDS).contains(&value);
    seconds(estimates.seconds)
        && estimates.samples.len() <= MAX_ESTIMATES
        && estimates.samples.iter().all(|(offset, remaining)| {
            seconds(*offset) && *offset <= estimates.seconds && remaining.is_none_or(seconds)
        })
        && estimates
            .samples
            .windows(2)
            .all(|pair| pair[0].0 <= pair[1].0)
}

fn encode(record: &Value) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(record).context("encode a check history record")?;
    ensure!(
        line.len() < MAX_RECORD_BYTES,
        "a check history record encodes to more than {MAX_RECORD_BYTES} bytes"
    );
    line.push(b'\n');
    Ok(line)
}

/// Concurrent gates rely on single-write atomicity over O_APPEND without a lock.
fn append(path: &Path, lines: &[Vec<u8>]) -> Result<()> {
    #[allow(clippy::disallowed_methods)]
    // host-open: the check history in the shared state, which every sandbox masks or sees read-only
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("open the check history {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "the check history {} is not a regular file",
        path.display()
    );
    for line in lines {
        let written = file
            .write(line)
            .with_context(|| format!("append to the check history {}", path.display()))?;
        if written != line.len() {
            bail!(
                "the check history {} took only part of a record",
                path.display()
            );
        }
    }
    Ok(())
}

fn store_set(directory: &Path, identities: &[String]) -> Result<String> {
    let mut containers = BTreeMap::<&str, BTreeSet<&str>>::new();
    for identity in identities {
        containers
            .entry(container(identity))
            .or_default()
            .insert(identity);
    }
    let chunks = directory.join(CHUNKS);
    let sets = directory.join(SETS);
    create_real_directory(&chunks)?;
    create_real_directory(&sets)?;
    let mut manifest = String::new();
    for members in containers.values() {
        let mut content = String::new();
        for identity in members {
            content.push_str(identity);
            content.push('\n');
        }
        manifest.push_str(&store_content(&chunks, content.as_bytes())?);
        manifest.push('\n');
    }
    store_content(&sets, manifest.as_bytes())
}

fn store_content(directory: &Path, content: &[u8]) -> Result<String> {
    let hash = hex(Sha256::digest(content));
    let path = directory.join(format!("{hash}.txt"));
    if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0) {
        return Ok(hash);
    }
    replace(&path, content)?;
    Ok(hash)
}

fn replace(path: &Path, content: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("a check history file has no parent")?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("record"),
        uuid::Uuid::new_v4().simple()
    ));
    let written = (|| -> Result<()> {
        #[allow(clippy::disallowed_methods)]
        // host-open: O_CREAT | O_EXCL makes a new file and never opens one put there, so it cannot wait
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)?;
        // Intentionally unsynced to avoid per-chunk journal commits; empty files are rewritten and
        // partial JSONL lines skipped.
        file.write_all(content)?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written.with_context(|| format!("write the check history file {}", path.display()))
}

/// `YYYY-MM.jsonl` for the UTC month containing `unix_ms`.
fn month_file(unix_ms: u64) -> String {
    // Days to a civil date, after Howard Hinnant's `civil_from_days`.
    let days = i64::try_from(unix_ms / 86_400_000).unwrap_or(i64::MAX / 2) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}.jsonl")
}

/// Every record of the history, oldest month first, for readers and tests.
/// A line that is not a complete record is skipped, never guessed at.
pub fn read_records(shared_state_directory: &Path) -> Result<Vec<Value>> {
    let directory = history_path(shared_state_directory);
    let mut months = match fs::read_dir(&directory) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "jsonl")
            })
            .collect::<Vec<_>>(),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    months.sort();
    let mut records = Vec::new();
    for month in months {
        let mut text = String::new();
        #[allow(clippy::disallowed_methods)]
        // host-open: the check history in the shared state, which every sandbox masks or sees read-only
        File::open(&month)?.read_to_string(&mut text)?;
        records.extend(
            text.lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|record| record["schema"] == SCHEMA),
        );
    }
    Ok(records)
}

pub fn read_set(shared_state_directory: &Path, set: &str) -> Result<BTreeSet<String>> {
    let directory = history_path(shared_state_directory);
    #[allow(clippy::disallowed_methods)]
    // host-open: the check history in the shared state, which every sandbox masks or sees read-only
    let manifest = fs::read_to_string(directory.join(SETS).join(format!("{set}.txt")))?;
    let mut identities = BTreeSet::new();
    for chunk in manifest.lines() {
        ensure!(
            chunk.len() == 64 && chunk.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "a stored set names something that is not a chunk"
        );
        #[allow(clippy::disallowed_methods)]
        // host-open: the check history in the shared state, which every sandbox masks or sees read-only
        let content = fs::read_to_string(directory.join(CHUNKS).join(format!("{chunk}.txt")))?;
        identities.extend(content.lines().map(str::to_owned));
    }
    Ok(identities)
}

#[cfg(test)]
mod tests;

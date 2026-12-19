//! Live observation of a running gate, read from the one record
//! `SDScheduler` keeps of it.
//!
//! Every gate attempt (authoritative gate, Flake Gate, the merge manager's
//! validation) holds an attempt in `SDScheduler` while it runs
//! (`sdscheduler/src/attempts.hpp`): the gate reports what only it knows (its
//! phase before, between and after its requests, the request it follows, the
//! jobs an earlier gate proved, the passes it judged failed after all, its
//! forecast while it takes newer code, how it ended), and the scheduler joins
//! that with what the followed request shows (job counts, queue standing,
//! workspace preparation, finish estimate, failed checks, repetition). This
//! module only decodes that record; it combines no second source.
//!
//! Attempt identities correlate observational evidence only; nothing here
//! attests acceptance or selects work.

use std::{path::Path, time::Duration};

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::gate_outputs;
use crate::sdscheduler_ipc::{self, AttemptJobs, AttemptLink, AttemptStatus, OverallStatus};

pub const ATTEMPT_ENV: &str = "SEEDDESK_GATE_PROGRESS_ATTEMPT";
/// Environment variable carrying when the attempt began, in Unix
/// milliseconds, as its launcher measured it; the gate names it when it opens
/// its attempt, so the attempt's elapsed time covers the whole attempt.
pub const ATTEMPT_STARTED_ENV: &str = "SEEDDESK_GATE_ATTEMPT_STARTED_UNIX_MS";

const MAX_GATE_JOBS: u32 = 100_000;
const MAX_FLAKE_STATE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PHASE_CHARS: usize = 256;
const MAX_REPETITION: u32 = 1000;
const IPC_TIMEOUT: Duration = Duration::from_millis(250);
/// How long the closing notice may wait for an attempt's last word: it asks
/// once, after the gate ended, from a thread nothing else waits on.
const LAST_WORD_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateJobCounts {
    /// Pending jobs this gate has not started. After a failure, jobs that
    /// will no longer start remain here.
    pub pending: u32,
    pub running: u32,
    pub passed: u32,
    /// Jobs whose inputs changed but another gate had already proved them.
    pub proven: u32,
    pub failed: u32,
}

impl GateJobCounts {
    #[must_use]
    pub fn is_plausible(&self) -> bool {
        [
            self.pending,
            self.running,
            self.passed,
            self.proven,
            self.failed,
        ]
        .iter()
        .all(|count| *count <= MAX_GATE_JOBS)
    }

    /// Every job this gate runs, whatever state it is in. Jobs another gate
    /// proved are not among them.
    #[must_use]
    pub fn to_run(&self) -> u32 {
        self.pending
            .saturating_add(self.running)
            .saturating_add(self.passed)
            .saturating_add(self.failed)
    }

    #[must_use]
    pub fn of_attempt(jobs: &AttemptJobs) -> Option<Self> {
        let count = |value: u64| u32::try_from(value).ok();
        let counts = Self {
            pending: count(jobs.pending)?,
            running: count(jobs.running)?,
            passed: count(jobs.passed)?,
            proven: count(jobs.proven)?,
            failed: count(jobs.failed)?,
        };
        counts.is_plausible().then_some(counts)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveRepetition {
    /// Which repetition this is, counting from one.
    pub index: u32,
    pub of: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveGateState {
    /// The counts and finish forecast a replacement plan during a code update.
    pub updating: bool,
    pub queued: bool,
    pub preparing_workspace: bool,
    pub request_id: Option<u64>,
    pub finish_unix_ms: Option<u64>,
    /// Failing checks observed while the attempt continues running.
    pub failed_checks: Option<u32>,
    /// Current phase name (`planning`, `queued`, `preparing_workspace`,
    /// `running`, `updating_canonical`, `hand_over`, `lint_prepass`,
    /// `finished`, ...).
    pub phase: Option<String>,
    pub repetition: Option<LiveRepetition>,
    pub jobs: Option<GateJobCounts>,
    pub started_unix_ms: Option<u64>,
    /// Whether the gate still holds its attempt: false once it ended, or once
    /// its connection to `SDScheduler` closed without saying how it ended.
    pub held: bool,
    pub outcome: Option<String>,
}

impl LiveGateState {
    /// What one attempt record shows; every field is bounded and validated.
    #[must_use]
    pub fn of_attempt(attempt: &AttemptStatus) -> Self {
        let failed_checks = attempt
            .failed_checks
            .and_then(|count| u32::try_from(count).ok())
            .filter(|count| *count <= MAX_GATE_JOBS);
        let of = attempt
            .repetitions
            .and_then(|count| u32::try_from(count).ok());
        Self {
            updating: attempt.updating,
            queued: attempt.queued,
            preparing_workspace: attempt.preparing_workspace,
            request_id: attempt.request_id,
            finish_unix_ms: (!attempt.queued)
                .then_some(attempt.eta_unix_ms)
                .flatten()
                .filter(|eta| *eta > 0),
            failed_checks: failed_checks.filter(|count| *count > 0),
            phase: sanitize_phase(attempt.phase.clone()),
            repetition: sanitize_repetition(
                attempt
                    .repetition
                    .and_then(|index| u32::try_from(index).ok()),
                of,
            ),
            jobs: attempt.jobs.as_ref().and_then(GateJobCounts::of_attempt),
            started_unix_ms: Some(attempt.started_unix_ms).filter(|started| *started > 0),
            held: attempt.link == AttemptLink::Live,
            outcome: sanitize_phase(attempt.outcome.clone()),
        }
    }
}

/// What a running Flake Gate's own record says: the check it repeats and
/// how often. Where its runs stand is its attempt's record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlakeRecord {
    pub check: Option<String>,
    pub required_repetitions: u32,
}

#[must_use]
pub fn manager_attempt(oid: &str, attempt: u32) -> String {
    format!("{oid}-{attempt}")
}

#[must_use]
pub fn manager_stage_attempt(oid: &str, attempt: u32, stage: &str) -> String {
    format!("merge-manager:{oid}:{attempt}:{stage}")
}

fn read_bounded(root: &Path, name: &gate_outputs::Name, limit: u64) -> Result<Vec<u8>> {
    let bytes = gate_outputs::read(root, name, limit)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "gate observation exceeds its read limit"
    );
    Ok(bytes)
}

fn sanitize_phase(phase: Option<String>) -> Option<String> {
    phase.filter(|phase| {
        !phase.is_empty()
            && phase.chars().count() <= MAX_PHASE_CHARS
            && !phase.chars().any(char::is_control)
    })
}

fn sanitize_repetition(index: Option<u32>, of: Option<u32>) -> Option<LiveRepetition> {
    index
        .filter(|index| (1..=MAX_REPETITION).contains(index))
        .map(|index| LiveRepetition {
            index,
            of: of.filter(|of| (index..=MAX_REPETITION).contains(of)),
        })
}

fn try_overall_status(shared_state: &Path) -> Option<OverallStatus> {
    let socket = sdscheduler_ipc::socket_path(shared_state);
    if !socket.exists() {
        return None;
    }
    sdscheduler_ipc::status(&socket, IPC_TIMEOUT).ok()
}

#[must_use]
pub fn attempt_in<'a>(overall: &'a OverallStatus, attempt: &str) -> Option<&'a AttemptStatus> {
    overall
        .attempts
        .iter()
        .find(|record| record.attempt_id == attempt)
}

#[must_use]
pub fn observe_in(overall: &OverallStatus, attempt: &str) -> Option<LiveGateState> {
    attempt_in(overall, attempt).map(LiveGateState::of_attempt)
}

/// Observe one gate attempt by asking `SDScheduler` once. `None` while the
/// attempt has not opened yet (its gate still prepares) or `SDScheduler`
/// cannot be asked.
#[must_use]
pub fn observe(shared_state: Option<&Path>, attempt: &str) -> Option<LiveGateState> {
    let overall = try_overall_status(shared_state?)?;
    observe_in(&overall, attempt)
}

/// The final job counts of `attempt`, as `SDScheduler` keeps them for a
/// while after it ended. A forecast made while the gate took newer code is
/// no count of its own jobs.
#[must_use]
pub fn last_jobs(shared_state: Option<&Path>, attempt: &str) -> Option<GateJobCounts> {
    let socket = sdscheduler_ipc::socket_path(shared_state?);
    if !socket.exists() {
        return None;
    }
    match sdscheduler_ipc::attempt_status(&socket, attempt, LAST_WORD_TIMEOUT) {
        Ok(Some(record)) if !record.updating => {
            record.jobs.as_ref().and_then(GateJobCounts::of_attempt)
        }
        Ok(Some(_)) | Err(_) => None,
        // Backwards-compatibility fallback for older SDScheduler versions that track requests
        // without attempts.
        Ok(None) => {
            let reply =
                sdscheduler_ipc::request_status_by_attempt_id(&socket, attempt, LAST_WORD_TIMEOUT)
                    .ok()?;
            let mut counts = GateJobCounts::default();
            for entry in reply.get("jobs")?.as_array()? {
                match entry.get("state").and_then(Value::as_str) {
                    Some("waiting" | "blocked" | "skipped" | "not-run") => counts.pending += 1,
                    Some("running") => counts.running += 1,
                    Some("passed") => counts.passed += 1,
                    Some("proven") => counts.proven += 1,
                    Some("failed") => counts.failed += 1,
                    _ => {}
                }
            }
            counts.is_plausible().then_some(counts)
        }
    }
}

/// The record `.artifacts/flake-gate/state.json` of a Flake Gate running for
/// `expected_head` (any head when `None`), while it says it runs.
#[must_use]
pub fn flake_record(worktree: &Path, expected_head: Option<&str>) -> Option<FlakeRecord> {
    let state_doc: Value = read_bounded(
        worktree,
        &gate_outputs::flake_state(),
        MAX_FLAKE_STATE_BYTES,
    )
    .ok()
    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    .filter(|doc: &Value| {
        expected_head.is_none_or(|head| doc.get("head").and_then(Value::as_str) == Some(head))
    })?;
    let running = state_doc.get("running").and_then(Value::as_object)?;
    Some(FlakeRecord {
        check: running
            .get("check")
            .and_then(Value::as_str)
            .map(|text| text.chars().take(240).collect::<String>()),
        required_repetitions: state_doc
            .get("required_repetitions")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v >= 1 && *v <= MAX_REPETITION)
            .unwrap_or(5),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn status_with(attempts: Value) -> OverallStatus {
        serde_json::from_value(json!({"attempts": attempts})).unwrap()
    }

    #[test]
    fn an_attempt_record_reads_as_it_was_reported() {
        let attempt = manager_attempt(&"b".repeat(40), 7);
        let overall = status_with(json!([{
            "attempt_id": attempt, "link": "live", "started_unix_ms": 1000u64,
            "updated_unix_ms": 2000u64, "phase": "running", "queued": false,
            "preparing_workspace": true, "updating": false, "request_id": 42u64,
            "jobs": {"pending": 9, "running": 2, "passed": 7, "proven": 14, "failed": 1},
            "eta_unix_ms": 90_000u64, "failed_checks": 3u64, "repetition": 2u64,
            "repetitions": 5u64,
        }]));
        let state = observe_in(&overall, &attempt).unwrap();
        assert_eq!(state.phase.as_deref(), Some("running"));
        assert!(state.preparing_workspace);
        assert!(state.held);
        assert_eq!(state.request_id, Some(42));
        assert_eq!(state.started_unix_ms, Some(1000));
        assert_eq!(state.finish_unix_ms, Some(90_000));
        assert_eq!(state.failed_checks, Some(3));
        assert_eq!(
            state.repetition,
            Some(LiveRepetition {
                index: 2,
                of: Some(5)
            })
        );
        assert_eq!(
            state.jobs,
            Some(GateJobCounts {
                pending: 9,
                running: 2,
                passed: 7,
                proven: 14,
                failed: 1
            })
        );
        assert_eq!(observe_in(&overall, "another-attempt"), None);
    }

    #[test]
    fn a_queued_or_ended_attempt_names_no_finish_and_says_who_holds_it() {
        let overall = status_with(json!([
            {"attempt_id": "queued-1", "link": "live", "queued": true,
             "phase": "queued", "eta_unix_ms": 90_000u64,
             "jobs": {"pending": 3}},
            {"attempt_id": "gone-1", "link": "detached", "phase": "running"},
            {"attempt_id": "done-1", "link": "ended", "phase": "finished",
             "outcome": "passed", "jobs": {"passed": 3}},
        ]));
        let queued = observe_in(&overall, "queued-1").unwrap();
        assert!(queued.queued);
        assert_eq!(queued.finish_unix_ms, None);
        assert_eq!(queued.jobs.unwrap().pending, 3);
        assert!(!observe_in(&overall, "gone-1").unwrap().held);
        let done = observe_in(&overall, "done-1").unwrap();
        assert!(!done.held);
        assert_eq!(done.outcome.as_deref(), Some("passed"));
        assert_eq!(done.jobs.unwrap().passed, 3);
    }

    #[test]
    fn implausible_attempt_fields_are_dropped() {
        let overall = status_with(json!([{
            "attempt_id": "wild-1", "phase": "x".repeat(400),
            "jobs": {"pending": 5_000_000u64}, "repetition": 2000u64,
            "failed_checks": 0u64,
        }]));
        let state = observe_in(&overall, "wild-1").unwrap();
        assert_eq!(state.phase, None);
        assert_eq!(state.jobs, None);
        assert_eq!(state.repetition, None);
        assert_eq!(state.failed_checks, None);
    }

    /// The closing notice reads an attempt's final counts from its record, a
    /// forecast never, and from a service from before attempts its request.
    #[test]
    fn the_last_word_on_an_attempts_jobs_is_its_record() {
        use std::io::{BufRead, BufReader, Write};
        let shared = tempfile::tempdir().unwrap();
        let socket = sdscheduler_ipc::socket_path(shared.path());
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let replies = [
            json!({"done": true, "attempt": {"attempt_id": "a", "link": "ended",
                   "jobs": {"passed": 7, "proven": 2}}}),
            json!({"done": true, "attempt": {"attempt_id": "a", "link": "detached",
                   "updating": true, "jobs": {"pending": 9}}}),
            json!({"error": "Unknown command attempt-status"}),
            json!({"done": true, "jobs": [{"state": "passed"}, {"state": "failed"},
                   {"state": "not-run"}]}),
        ];
        let server = std::thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut request)
                    .unwrap();
                writeln!(stream, "{reply}").unwrap();
            }
        });
        assert_eq!(
            last_jobs(Some(shared.path()), "a"),
            Some(GateJobCounts {
                passed: 7,
                proven: 2,
                ..GateJobCounts::default()
            })
        );
        assert_eq!(
            last_jobs(Some(shared.path()), "a"),
            None,
            "a forecast is no count of the gate's own jobs"
        );
        assert_eq!(
            last_jobs(Some(shared.path()), "a"),
            Some(GateJobCounts {
                pending: 1,
                passed: 1,
                failed: 1,
                ..GateJobCounts::default()
            }),
            "a service from before attempts is read by its request"
        );
        server.join().unwrap();
    }

    #[allow(clippy::disallowed_methods)] // gate-output: writes a test fixture
    fn write_flake_state(root: &Path, document: &Value) {
        let path = gate_outputs::fixture_path(root, &gate_outputs::flake_state());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, serde_json::to_vec(document).unwrap()).unwrap();
    }

    #[test]
    fn a_flake_gate_record_names_the_check_it_repeats_for_its_own_commit() {
        let root = tempfile::tempdir().unwrap();
        let head = "c".repeat(40);
        assert_eq!(flake_record(root.path(), Some(&head)), None);
        write_flake_state(
            root.path(),
            &json!({
                "head": head, "attempt": "flake-1", "required_repetitions": 5,
                "running": {"phase": "running", "check": "tests-a::flaky",
                            "repetition": 4, "queued": true, "request_id": 9},
            }),
        );
        assert_eq!(
            flake_record(root.path(), Some(&head)),
            Some(FlakeRecord {
                check: Some("tests-a::flaky".to_owned()),
                required_repetitions: 5,
            })
        );
        assert_eq!(flake_record(root.path(), Some(&"d".repeat(40))), None);
        write_flake_state(root.path(), &json!({"head": head, "running": null}));
        assert_eq!(flake_record(root.path(), Some(&head)), None);
    }

    fn make_pipe(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let named = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `named` is a valid NUL-terminated path for this call.
        assert_eq!(unsafe { libc::mkfifo(named.as_ptr(), 0o600) }, 0);
    }

    #[test]
    #[allow(clippy::disallowed_methods)] // gate-output: writes a test fixture
    fn a_pipe_at_the_flake_record_reads_as_no_record() {
        let root = tempfile::tempdir().unwrap();
        make_pipe(&gate_outputs::fixture_path(
            root.path(),
            &gate_outputs::flake_state(),
        ));
        assert_eq!(flake_record(root.path(), None), None);
    }
}

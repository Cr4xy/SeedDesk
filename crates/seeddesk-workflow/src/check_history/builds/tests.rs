//! A build's records over a temporary history and a trace the test writes as
//! the build script would, event by event; every moment is one the test
//! names.

use std::path::Path;

use serde_json::{json, Value};

use super::super::tests::assert_json_fields;
use super::*;

const SEEDDESK: &str = "1111111111111111111111111111111111111111";
const CLONE: &str = "3333333333333333333333333333333333333333";
const EARLIER_CLONE: &str = "4444444444444444444444444444444444444444";
// `2026-10-04 11:47:50 UTC`.
const STARTED: u64 = 1_791_114_470_000;

fn repository() -> RepositoryName {
    RepositoryName::parse("our-apps").unwrap()
}

fn empty_trace(directory: &Path) -> PathBuf {
    let path = directory.join("events.jsonl");
    seeddesk_atomic_file::write(&path, b"").unwrap();
    path
}

fn planned(job: &str, kind: &str, apps: &[&str]) -> Value {
    let reasons = apps
        .iter()
        .map(|app| json!({"kind": "installation", "subject": app}))
        .collect::<Vec<_>>();
    json!({"event": "job_planned", "at": 1.0, "job": job, "kind": kind, "reasons": reasons, "reasons_dropped": 0})
}

fn start<'a>(reasons: &'a [BuildReason<'a>], repository: &'a RepositoryName) -> BuildStart<'a> {
    BuildStart {
        attempt: "0123456789abcdef0123456789abcdef",
        repository,
        commit: SEEDDESK,
        repository_commit: CLONE,
        reasons,
        started_unix_ms: STARTED,
    }
}

fn kinds(records: &[Value]) -> Vec<String> {
    records
        .iter()
        .map(|record| {
            let job = record["job"]
                .as_str()
                .map_or(String::new(), |job| format!(" {job}"));
            format!("{}{job}", record["record"].as_str().unwrap())
        })
        .collect()
}

struct BuildFixture {
    _directory: tempfile::TempDir,
    shared: tempfile::TempDir,
    trace: PathBuf,
    recorder: BuildRecorder,
}

impl BuildFixture {
    fn start(reasons: &[BuildReason<'_>]) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        let trace = empty_trace(directory.path());
        let repository = repository();
        let recorder =
            BuildRecorder::start(shared.path(), &start(reasons, &repository), &trace).unwrap();
        Self {
            _directory: directory,
            shared,
            trace,
            recorder,
        }
    }

    fn emit_text(&self, text: &str) {
        let mut file = OpenOptions::new().append(true).open(&self.trace).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    fn emit(&self, events: &[Value]) {
        for event in events {
            self.emit_text(&format!("{event}\n"));
        }
    }

    fn observe(&mut self, offset_ms: u64) -> Vec<Value> {
        self.recorder.observe(STARTED + offset_ms).unwrap();
        self.records()
    }

    fn end(
        self,
        verdict: Verdict,
        handover: Option<Handover>,
        reason: Option<&str>,
        offset_ms: u64,
    ) -> Vec<Value> {
        self.recorder
            .end(&BuildEnd {
                verdict,
                handover,
                reason,
                ended_unix_ms: STARTED + offset_ms,
            })
            .unwrap();
        read_records(self.shared.path()).unwrap()
    }

    fn records(&self) -> Vec<Value> {
        read_records(self.shared.path()).unwrap()
    }
}

#[test]
fn a_build_is_recorded_as_it_starts_and_each_job_as_it_starts_and_ends() {
    let mut fixture = BuildFixture::start(&[BuildReason::RepositoryMoved {
        from: EARLIER_CLONE,
    }]);

    let [started] = fixture.records().try_into().unwrap();
    assert_eq!(
        started,
        json!({
            "schema": 1,
            "record": "started",
            "run": "app-repository-build:0123456789abcdef0123456789abcdef",
            "source": "app-repository-build",
            "repository": "our-apps",
            "attempt": "0123456789abcdef0123456789abcdef",
            "commit": SEEDDESK,
            "repository_commit": CLONE,
            "reasons": [{"kind": "repository-moved", "from": EARLIER_CLONE}],
            "started_unix_ms": STARTED,
        })
    );

    fixture.emit(&[
        json!({"event": "job_plan", "at": 1.0, "proven_earlier": 0}),
        planned("build-app-clock", "build", &["clock"]),
        planned("check-app-clock", "check", &["clock"]),
        planned("check-app-dial", "check", &["dial"]),
        json!({"event": "job_finished", "at": 1.0, "job": "check-app-clock", "outcome": "proven"}),
        json!({"event": "jobs", "at": 1.0, "key": "gate", "pending": 2}),
    ]);
    let after_plan = fixture.observe(1_000);
    assert_eq!(kinds(&after_plan), ["started", "job check-app-clock"]);
    assert_json_fields(
        &after_plan[1],
        json!({
            "outcome": "proven", "seconds": null, "sequence": 1,
            "ended_unix_ms": STARTED + 1_000,
            "reasons": [{"kind": "installation", "subject": "clock"}],
        }),
    );

    assert_eq!(fixture.observe(60_000).len(), 2);

    fixture.emit(&[json!({"event": "job_started", "at": 61.0, "job": "build-app-clock"})]);
    let compiling = fixture.observe(61_000);
    assert_eq!(
        kinds(&compiling),
        [
            "started",
            "job check-app-clock",
            "job-started build-app-clock"
        ],
        "a job that started is on record before it ends"
    );
    assert_json_fields(
        &compiling[2],
        json!({"kind": "build", "sequence": 0, "started_unix_ms": STARTED + 61_000}),
    );

    fixture.emit(&[
        json!({"event": "job_measured", "at": 300.0, "job": "build-app-clock", "vm_runs_dropped": 0,
               "memory_peak_bytes": 1_048_576, "io": {"written_bytes": 4096}, "restored": false}),
        json!({"event": "job_finished", "at": 300.0, "job": "build-app-clock", "outcome": "passed",
               "seconds": 239.5}),
    ]);
    let built = fixture.observe(300_000);
    assert_json_fields(
        &built[3],
        json!({
            "record": "job", "source": "app-repository-build", "repository": "our-apps",
            "job": "build-app-clock", "outcome": "passed", "seconds": 239.5,
            "memory_peak_bytes": 1_048_576, "io": {"written_bytes": 4096},
            "restored": false, "reasons": [{"kind": "installation", "subject": "clock"}],
        }),
    );

    let ended = fixture.end(Verdict::Failed, Some(Handover::Settled), None, 301_000);
    assert_eq!(
        kinds(&ended),
        [
            "started",
            "job check-app-clock",
            "job-started build-app-clock",
            "job build-app-clock",
            "job check-app-dial",
            "run"
        ]
    );
    assert_eq!(ended[4]["outcome"], "not-run");
    assert_eq!(
        ended[5],
        json!({
            "schema": 1,
            "record": "run",
            "run": "app-repository-build:0123456789abcdef0123456789abcdef",
            "source": "app-repository-build",
            "repository": "our-apps",
            "attempt": "0123456789abcdef0123456789abcdef",
            "commit": SEEDDESK,
            "repository_commit": CLONE,
            "jobs": {"ran": 3, "passed": 1, "failed": 0, "proven": 1, "not_run": 1,
                     "interrupted": 0, "skipped": 0, "host_unavailable": 0,
                     "proven_earlier": 0, "dropped": 0},
            "started_unix_ms": STARTED,
            "ended_unix_ms": STARTED + 301_000,
            "verdict": "failed",
            "handover": "settled",
            "reason": null,
        })
    );
}

#[test]
fn a_job_running_as_the_build_ends_is_interrupted_and_a_build_without_a_trace_still_ends() {
    let fixture = BuildFixture::start(&[BuildReason::FirstBuild]);
    fixture.emit(&[
        planned("build-app-clock", "build", &["clock"]),
        json!({"event": "job_started", "at": 2.0, "job": "build-app-clock"}),
    ]);
    let interrupted = fixture.end(
        Verdict::Interrupted,
        None,
        Some("the build was stopped"),
        5_000,
    );
    assert_eq!(
        kinds(&interrupted),
        [
            "started",
            "job-started build-app-clock",
            "job build-app-clock",
            "run"
        ]
    );
    assert_eq!(interrupted[0]["reasons"], json!([{"kind": "first-build"}]));
    assert_eq!(interrupted[2]["outcome"], "interrupted");
    assert_json_fields(
        &interrupted[3],
        json!({"verdict": "interrupted", "handover": null, "reason": "the build was stopped"}),
    );
    assert_eq!(interrupted[3]["jobs"]["interrupted"], 1);

    // A build that came to no verdict before it planned anything.
    // Why it wrote no result is kept, within its bound and cut at a
    // character: the log saying so is overwritten by the next build.
    let said = format!(
        "the build ended with status 2 and no result\n{}",
        "é".repeat(MAX_REASON_BYTES)
    );
    let [started, run] = BuildFixture::start(&[BuildReason::Retry])
        .end(Verdict::Error, None, Some(&said), 1_000)
        .try_into()
        .unwrap();
    assert_eq!(started["reasons"], json!([{"kind": "retry"}]));
    assert_json_fields(&run, json!({"verdict": "error", "jobs": null}));
    let reason = run["reason"].as_str().unwrap();
    assert!(reason.len() <= MAX_REASON_BYTES, "{}", reason.len());
    assert!(
        reason.starts_with("the build ended with status 2 and no result\né"),
        "{reason}"
    );
    assert!(reason.ends_with("é …"), "it says it was cut");
}

#[test]
fn an_event_is_read_once_it_is_whole_and_an_overlong_line_is_skipped() {
    let mut fixture = BuildFixture::start(&[BuildReason::FirstBuild]);
    fixture.emit(&[planned("build-app-clock", "build", &["clock"])]);
    let started = json!({"event": "job_started", "at": 2.0, "job": "build-app-clock"}).to_string();
    let (head, tail) = started.split_at(started.len() / 2);
    fixture.emit_text(head);
    assert_eq!(kinds(&fixture.observe(1_000)), ["started"]);
    fixture.emit_text(&format!("{tail}\n"));
    assert_eq!(
        kinds(&fixture.observe(2_000)),
        ["started", "job-started build-app-clock"]
    );

    // A line longer than any event the writer emits, written in pieces, is
    // no event, and the one after it still is.
    let finished = json!({"event": "job_finished", "at": 3.0, "job": "build-app-clock",
                          "outcome": "passed", "seconds": 1.0, "padding": "x".repeat(MAX_EVENT_BYTES)})
    .to_string();
    let (head, tail) = finished.split_at(MAX_EVENT_BYTES / 2);
    fixture.emit_text(head);
    fixture.observe(3_000);
    fixture.emit_text(&format!("{tail}\n"));
    assert_eq!(fixture.observe(4_000).len(), 2);
    fixture.emit(&[
        json!({"event": "job_finished", "at": 4.0, "job": "build-app-clock", "outcome": "failed",
               "seconds": 2.0}),
    ]);
    let records = fixture.observe(5_000);
    assert_json_fields(&records[2], json!({"outcome": "failed", "seconds": 2.0}));
}

#[test]
fn a_build_names_exact_commits_a_valid_attempt_and_a_regular_trace_or_records_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let shared = tempfile::tempdir().unwrap();
    let trace = empty_trace(directory.path());
    let repository = repository();
    let reasons = [BuildReason::FirstBuild];
    let refused = |start: &BuildStart<'_>, trace: &Path| {
        BuildRecorder::start(shared.path(), start, trace).is_err()
    };
    assert!(refused(
        &BuildStart {
            attempt: "../elsewhere",
            ..start(&reasons, &repository)
        },
        &trace
    ));
    assert!(refused(
        &BuildStart {
            commit: "HEAD",
            ..start(&reasons, &repository)
        },
        &trace
    ));
    assert!(refused(
        &BuildStart {
            repository_commit: "main",
            ..start(&reasons, &repository)
        },
        &trace
    ));
    let moved = [BuildReason::SeedDeskMoved {
        from: "origin/main",
    }];
    assert!(refused(&start(&moved, &repository), &trace));
    let link = directory.path().join("link.jsonl");
    std::os::unix::fs::symlink(&trace, &link).unwrap();
    assert!(
        refused(&start(&reasons, &repository), &link),
        "the trace is opened where it is named, never through a link"
    );
    assert!(refused(
        &start(&reasons, &repository),
        &directory.path().join("missing.jsonl")
    ));
    assert!(read_records(shared.path()).unwrap().is_empty());
}

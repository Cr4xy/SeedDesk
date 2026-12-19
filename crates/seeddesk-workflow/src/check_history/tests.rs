use std::{collections::BTreeSet, fs, path::Path, thread};

use serde_json::{json, Value};

use super::*;

/// The per-attempt summary the gate's coordinator writes
/// (`gate_outputs::checks`).
const OBSERVATION_FILE: &str = "checks.json";

fn repository() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the package lies two directories below the repository")
}

const CHAT: &str = "0123456789abcdef0123456789abcdef";
const COMMIT: &str = "1111111111111111111111111111111111111111";
const BASE: &str = "2222222222222222222222222222222222222222";
// `2026-09-18 12:00:00 UTC`.
const ENDED: u64 = 1_789_732_800_000;

fn run(attempt: &str, verdict: Verdict) -> Run<'_> {
    Run {
        source: Source::Chat { chat: CHAT },
        attempt,
        commit: COMMIT,
        base: Some(BASE),
        started_unix_ms: ENDED - 60_000,
        ended_unix_ms: ENDED,
        verdict,
    }
}

fn summary(attempt: &str) -> Value {
    json!({
        "schema": 1,
        "attempt": attempt,
        "scope": "full",
        "exit_status": 0,
        "signal": null,
        "complete": true,
        "resumed": false,
        "executed": [
            "vm:full/idle-lock",
            "root:seeddesk::tests::a",
            "harness:test_x.Tests.test_y",
            "root:seeddesk::tests::b",
            "root:seeddesk::tests::a",
        ],
        "skipped": 2,
        "unidentified": 0,
        "failures": [],
        "failures_dropped": 0,
        "failed_steps": [],
        "qualification": null,
        "host": {"oom_kills": 0, "free_bytes": 1024, "unavailable": null},
    })
}

#[track_caller]
pub(super) fn assert_json_fields(actual: &Value, expected: Value) {
    for (field, want) in expected.as_object().expect("expected fields object") {
        assert_eq!(actual[field], *want, "field {field} in {actual}");
    }
}

struct HistoryFixture {
    worktree: tempfile::TempDir,
    shared: tempfile::TempDir,
}

impl HistoryFixture {
    fn new() -> Self {
        Self {
            worktree: tempfile::tempdir().unwrap(),
            shared: tempfile::tempdir().unwrap(),
        }
    }

    fn progress_dir(&self, attempt: &str) -> PathBuf {
        self.worktree
            .path()
            .join(".artifacts/gate-progress")
            .join(attempt)
    }

    fn write_summary(&self, attempt: &str, document: &Value) {
        let directory = self.progress_dir(attempt);
        fs::create_dir_all(&directory).unwrap();
        seeddesk_atomic_file::write(
            directory.join(OBSERVATION_FILE),
            serde_json::to_vec(document).unwrap(),
        )
        .unwrap();
    }

    fn record_run(&self, run: &Run<'_>) -> Result<Recorded> {
        record(self.worktree.path(), self.shared.path(), run)
    }

    fn record_chat(&self, attempt: &str, verdict: Verdict) -> Recorded {
        self.record_run(&run(attempt, verdict)).unwrap()
    }

    fn write_and_record(&self, attempt: &str, document: &Value, verdict: Verdict) -> Recorded {
        self.write_summary(attempt, document);
        self.record_chat(attempt, verdict)
    }

    fn records(&self) -> Vec<Value> {
        read_records(self.shared.path()).unwrap()
    }

    fn last_record(&self) -> Value {
        self.records().pop().unwrap()
    }

    fn costs_path(&self) -> PathBuf {
        history_path(self.shared.path()).join(COSTS)
    }

    fn read_costs(&self) -> Value {
        serde_json::from_slice(&fs::read(self.costs_path()).unwrap()).unwrap()
    }
}

#[test]
fn a_passing_full_run_records_its_executed_set_once_and_the_costs_it_measured() {
    let fixture = HistoryFixture::new();
    let mut first = summary("first");
    first["durations"] =
        json!({"root:seeddesk::tests::a": [1.5, 2], "vm:full/idle-lock": [90.0, 1]});
    let recorded = fixture.write_and_record("first", &first, Verdict::Passed);
    assert_eq!(
        recorded,
        Recorded {
            checks_run: Some(4),
            failures: 0,
            jobs: 0,
        }
    );
    let history = fixture.records();
    assert_eq!(history.len(), 1);
    let entry = &history[0];
    // A gate records the jobs it ran and what it set out to run, never a
    // route; this summary ran every check and observed no jobs.
    assert!(entry.get("route").is_none());
    assert_json_fields(
        entry,
        json!({
            "record": "run", "run": "chat:first", "source": "chat", "chat": CHAT,
            "commit": COMMIT, "base": BASE, "scope": "full", "jobs": null,
            "verdict": "passed", "cancelled": false, "host_unusable": false,
            "observation": "complete", "checks_run": 4, "skipped": 2,
        }),
    );
    let set = entry["executed_set"].as_str().unwrap();
    assert_eq!(
        read_set(fixture.shared.path(), set).unwrap(),
        BTreeSet::from(
            [
                "harness:test_x.Tests.test_y",
                "root:seeddesk::tests::a",
                "root:seeddesk::tests::b",
                "vm:full/idle-lock",
            ]
            .map(str::to_owned)
        )
    );
    let costs = fixture.read_costs();
    assert_eq!(costs["run"], "chat:first");
    assert_eq!(costs["checks"]["vm:full/idle-lock"], json!([90.0, 1]));

    // The same set from another attempt is referenced, not stored again, and
    // one container's change stores that container's chunk and nothing else.
    fixture.write_and_record("second", &summary("second"), Verdict::Passed);
    let mut third = summary("third");
    third["executed"]
        .as_array_mut()
        .unwrap()
        .push(json!("root:seeddesk::tests::c"));
    fixture.write_and_record("third", &third, Verdict::Passed);
    let history = fixture.records();
    assert_eq!(history[1]["executed_set"], set);
    assert_ne!(history[2]["executed_set"], set);
    let count = |name| {
        fs::read_dir(history_path(fixture.shared.path()).join(name))
            .unwrap()
            .count()
    };
    assert_eq!(count(SETS), 2);
    assert_eq!(count(CHUNKS), 4);
    // Without measured durations the previous costs stand.
    assert_eq!(fixture.read_costs()["run"], "chat:first");
}

#[test]
fn a_failing_run_is_followed_by_one_record_per_failure_with_its_raw_facts() {
    let fixture = HistoryFixture::new();
    let mut document = summary("failing");
    document["exit_status"] = json!(1);
    document["durations"] = json!({"root:seeddesk::tests::a": [1.0, 1]});
    document["failures"] = json!([
        {"check": "root:seeddesk::tests::a", "outcome": "failed",
         "lane": "complete non-VM work > Rust tests seeddesk", "qualification": false,
         "repetition": null, "changed_in_range": true, "offset_seconds": 12.5},
        {"check": "root:seeddesk::tests::b", "outcome": "interrupted",
         "lane": "complete non-VM work > Rust tests seeddesk", "qualification": false,
         "repetition": null, "changed_in_range": false, "offset_seconds": 12.6},
        {"check": "harness:test_x.Tests.test_y", "outcome": "failed",
         "lane": "admission qualification", "qualification": true, "repetition": null,
         "attempted": 25, "passed": 1, "changed_in_range": true, "offset_seconds": 40.0},
    ]);
    document["failed_steps"] = json!(["complete non-VM work > root Clippy > Cargo clippy"]);
    document["qualification"] = json!({
        "comparison": "managed", "repairs": false,
        "selected": {"new": 1, "changed": 1, "contract": 0, "other": 0},
        "verdicts": {"qualified": 1, "failed": 1, "not-attempted": 0, "unqualifiable": 0},
    });
    let recorded = fixture.write_and_record("failing", &document, Verdict::Failed);
    assert_eq!(recorded.failures, 3);
    let history = fixture.records();
    assert_eq!(history.len(), 4);
    assert_json_fields(
        &history[0],
        json!({
            "verdict": "failed", "exit_status": 1, "failures": 3,
            "failed_steps": ["complete non-VM work > root Clippy > Cargo clippy"],
        }),
    );
    assert_eq!(history[0]["qualification"]["verdicts"]["failed"], 1);
    for (sequence, failure) in history[1..].iter().enumerate() {
        assert_json_fields(
            failure,
            json!({
                "record": "failure", "run": "chat:failing", "commit": COMMIT, "sequence": sequence,
            }),
        );
    }
    assert_json_fields(
        &history[1],
        json!({"outcome": "failed", "changed_in_range": true}),
    );
    // A test still running when its binary died is not a failing test.
    assert_json_fields(
        &history[2],
        json!({"outcome": "interrupted", "check": "root:seeddesk::tests::b"}),
    );
    // A qualification repetition keeps what its twenty-five runs established.
    assert_json_fields(
        &history[3],
        json!({"qualification": true, "attempted": 25, "passed": 1}),
    );
    // Only a clean passing run of every check measures what checks cost.
    assert!(!fixture.costs_path().exists());
}

#[test]
fn compiler_and_host_needs_reasons_survive_summary_and_trace_ingestion() {
    let reasons = json!([
        {"kind": "compiler", "change": "1.90.0 to 1.91.0"},
        {"kind": "host-needs", "change": "+git, -pkg-config"},
    ]);
    let mut trace = jobs::JobTrace::default();
    let _ = trace.observe(&json!({
        "event": "job_planned", "job": "build-fixture", "kind": "build",
        "reasons": reasons, "reasons_dropped": 0,
    }));
    let (_, planned, _) = trace.planned_jobs().next().unwrap();
    assert_eq!(serde_json::to_value(&planned.reasons).unwrap(), reasons);
    assert_eq!(planned.reasons_dropped, 0);

    let fixture = HistoryFixture::new();
    let mut document = summary("environment-reasons");
    document["jobs"] = json!({
        "proven_earlier": 0, "dropped": 0,
        "ran": [{"job": "build-fixture", "kind": "build", "outcome": "passed",
                 "seconds": 1.0, "reasons": reasons, "reasons_dropped": 0}],
    });
    assert_eq!(
        fixture
            .write_and_record("environment-reasons", &document, Verdict::Passed)
            .jobs,
        1,
    );
    let history = fixture.records();
    assert_json_fields(
        &history[1],
        json!({"reasons": reasons, "reasons_dropped": 0}),
    );
}

#[test]
fn a_job_gate_records_every_job_it_ran_and_why_instead_of_a_route() {
    let fixture = HistoryFixture::new();
    let with_jobs = |attempt: &str, reasons: Value| {
        let mut document = summary(attempt);
        document["exit_status"] = json!(1);
        document["jobs"] = json!({
            "proven_earlier": 5,
            "ran": [
                {"job": "build-rust-root", "kind": "build", "outcome": "passed", "seconds": 42.5,
                 "reasons": [{"kind": "pulled", "subject": "tests-root-lib-seeddesk"}],
                 "reasons_dropped": 0},
                {"job": "tests-root-lib-seeddesk", "kind": "tests", "outcome": "failed",
                 "seconds": 3.0, "reasons": reasons, "reasons_dropped": 7},
                {"job": "vm-desktop-appearance", "kind": "vm", "outcome": "not-run",
                 "seconds": null, "reasons": [{"kind": "definition"}], "reasons_dropped": 0},
            ],
            "dropped": 0,
        });
        document
    };
    let named = json!([
        {"kind": "file", "subject": "src/lib.rs", "group": "root-library", "change": "changed"},
        {"kind": "file", "subject": "src/gate_history.rs", "change": "changed"},
    ]);
    let recorded =
        fixture.write_and_record("jobs", &with_jobs("jobs", named.clone()), Verdict::Failed);
    assert_eq!(recorded.jobs, 3);
    let history = fixture.records();
    assert_eq!(history.len(), 4);
    assert_eq!(
        history[0]["jobs"],
        json!({"ran": 3, "passed": 1, "failed": 1, "proven": 0, "not_run": 1,
               "interrupted": 0, "skipped": 0, "host_unavailable": 0, "proven_earlier": 5, "dropped": 0})
    );
    assert!(history[0].get("route").is_none());
    for (sequence, job) in history[1..].iter().enumerate() {
        assert_json_fields(
            job,
            json!({
                "record": "job", "run": "chat:jobs", "chat": CHAT,
                "commit": COMMIT, "sequence": sequence,
            }),
        );
    }
    assert_json_fields(
        &history[2],
        json!({
            "job": "tests-root-lib-seeddesk", "outcome": "failed",
            "reasons": named, "reasons_dropped": 7,
        }),
    );
    assert_eq!(history[3]["reasons"], json!([{"kind": "definition"}]));
    // A summary from before the gate measured anything says nothing of it,
    // and the record keeps that as absent rather than zero.
    assert_json_fields(
        &history[1],
        json!({"memory_peak_bytes": null, "io": null, "vm_runs": [], "restored": null}),
    );

    let run_document = json!({"mode": "full", "cases": ["idle-lock"], "incarnation": 1,
                              "drives": [{"drive": "virtio0", "written_bytes": 4096,
                                          "flush_operations": 3}]});
    let mut measured = with_jobs("measured", named.clone());
    measured["jobs"]["ran"][0]["memory_peak_bytes"] = json!(3_221_225_472_u64);
    measured["jobs"]["ran"][0]["io"] = json!({"written_bytes": 7_000_000, "io_full_ms": 4});
    measured["jobs"]["ran"][0]["vm_runs"] = json!([run_document]);
    measured["jobs"]["ran"][0]["vm_runs_dropped"] = json!(2);
    measured["jobs"]["ran"][0]["restored"] = json!(true);
    measured["jobs"]["ran"][1]["restored"] = json!(false);
    fixture.write_and_record("measured", &measured, Verdict::Failed);
    let history = fixture.records();
    assert_json_fields(
        &history[history.len() - 3],
        json!({
            "run": "chat:measured", "memory_peak_bytes": 3_221_225_472_u64,
            "io": {"written_bytes": 7_000_000, "io_full_ms": 4},
            "vm_runs": [run_document], "vm_runs_dropped": 2, "restored": true,
        }),
    );
    assert_eq!(history[history.len() - 2]["restored"], false);

    // A guest record that names anything but a mode, a case or a drive
    // makes the summary untrustworthy, exactly as a stray reason does.
    for (attempt, vm_run) in [
        (
            "drive-path",
            json!({"mode": "full", "cases": [], "incarnation": 1,
                   "drives": [{"drive": "/dev/sda"}]}),
        ),
        (
            "case-path",
            json!({"mode": "full", "cases": ["../outside"], "incarnation": 1, "drives": []}),
        ),
        (
            "unexplained",
            json!({"mode": "full", "cases": [], "incarnation": 1, "drives": null}),
        ),
    ] {
        let mut document = with_jobs(attempt, named.clone());
        document["jobs"]["ran"][0]["vm_runs"] = json!([vm_run]);
        fixture.write_and_record(attempt, &document, Verdict::Failed);
        assert_json_fields(
            &fixture.last_record(),
            json!({"run": format!("chat:{attempt}"), "observation_problem": "invalid jobs"}),
        );
    }

    // Nothing that names a place outside the repository, and nothing a job
    // gate could not have said, becomes a record: the whole summary is then
    // untrustworthy, and the attempt is still a run.
    for (attempt, reason) in [
        (
            "absolute",
            json!({"kind": "file", "subject": "/home/someone/notes.txt"}),
        ),
        (
            "escaping",
            json!({"kind": "file", "subject": "src/../../outside"}),
        ),
        ("unknown", json!({"kind": "a-guess"})),
    ] {
        fixture.write_and_record(
            attempt,
            &with_jobs(attempt, json!([reason])),
            Verdict::Failed,
        );
        assert_json_fields(
            &fixture.last_record(),
            json!({
                "run": format!("chat:{attempt}"),
                "observation": "invalid",
                "observation_problem": "invalid jobs",
            }),
        );
    }
}

#[test]
fn an_attempt_whose_summary_is_missing_or_untrustworthy_is_still_a_run() {
    let fixture = HistoryFixture::new();
    fixture.record_chat("missing", Verdict::Cancelled);
    let mut path_shaped = summary("path-shaped");
    path_shaped["failed_steps"] = json!(["/home/somebody/checkout"]);
    fixture.write_and_record("path-shaped", &path_shaped, Verdict::Failed);
    fixture.write_and_record("other", &summary("someone-else"), Verdict::Failed);
    let mut spaced = summary("spaced");
    spaced["executed"] = json!(["root:seeddesk::a test with spaces"]);
    fixture.write_and_record("spaced", &spaced, Verdict::Failed);
    let history = fixture.records();
    assert_eq!(history.len(), 4);
    assert_json_fields(
        &history[0],
        json!({
            "observation": "absent", "verdict": "cancelled", "cancelled": true,
            "executed_set": null, "checks_run": null,
        }),
    );
    for entry in &history[1..] {
        assert_json_fields(
            entry,
            json!({"observation": "invalid", "executed_set": null}),
        );
    }
    assert_eq!(history[1]["observation_problem"], "invalid failed step");
    assert_eq!(
        history[2]["observation_problem"],
        "another attempt's summary"
    );
    assert!(
        !fs::read_to_string(history_path(fixture.shared.path()).join(month_file(ENDED)))
            .unwrap()
            .contains("/home/")
    );
}

#[test]
fn a_job_gate_keeps_how_its_estimate_moved_and_drops_only_a_trajectory_that_cannot_be_one() {
    let fixture = HistoryFixture::new();
    let trajectory =
        json!({"samples": [[2.5, null], [10.0, 300.0], [95.5, 12.5]], "seconds": 120.0});
    let mut estimated = summary("estimated");
    estimated["estimates"] = trajectory.clone();
    fixture.write_and_record("estimated", &estimated, Verdict::Passed);
    fixture.write_and_record("silent", &summary("silent"), Verdict::Passed);
    let history = fixture.records();
    assert_eq!(history[0]["estimates"], trajectory);
    assert_eq!(
        history[1]["estimates"],
        Value::Null,
        "a gate that published no estimate keeps none"
    );

    let many: Vec<Value> = (0..=MAX_ESTIMATES)
        .map(|index| json!([index, 1.0]))
        .collect();
    for (attempt, estimates) in [
        ("too-many", json!({"samples": many, "seconds": 1000.0})),
        (
            "after-the-end",
            json!({"samples": [[130.0, 1.0]], "seconds": 120.0}),
        ),
        (
            "backwards",
            json!({"samples": [[50.0, 1.0], [40.0, 1.0]], "seconds": 120.0}),
        ),
        (
            "negative",
            json!({"samples": [[10.0, -5.0]], "seconds": 120.0}),
        ),
        (
            "endless",
            json!({"samples": [[10.0, 1.0e12]], "seconds": 120.0}),
        ),
    ] {
        let mut document = summary(attempt);
        document["estimates"] = estimates;
        fixture.write_and_record(attempt, &document, Verdict::Passed);
        assert_json_fields(
            &fixture.last_record(),
            json!({
                "run": format!("chat:{attempt}"), "estimates": null,
                "observation": "complete", "checks_run": 4,
            }),
        );
    }
}

#[test]
fn the_host_facts_and_the_merge_managers_attempt_are_recorded_as_given() {
    let fixture = HistoryFixture::new();
    let attempt = format!("{COMMIT}-7");
    let mut document = summary(&attempt);
    document["host"] = json!({"oom_kills": 3, "free_bytes": 0, "unavailable": "reported-by-task"});
    document["resumed"] = json!(true);
    fixture.write_summary(&attempt, &document);
    fixture
        .record_run(&Run {
            source: Source::MergeManager,
            base: None,
            ..run(&attempt, Verdict::TimedOut)
        })
        .unwrap();
    assert_json_fields(
        &fixture.records()[0],
        json!({
            "source": "merge-manager", "chat": null,
            "run": format!("merge-manager:{attempt}"), "verdict": "timed-out",
            "resumed": true, "host_unusable": true,
            "host": {"oom_kills": 3, "free_bytes": 0, "unavailable": "reported-by-task"},
        }),
    );
}

#[test]
fn the_run_names_what_its_gate_set_out_to_run() {
    let fixture = HistoryFixture::new();
    // A Full Repository run, or a complete route before the job gate, ran
    // every job; a job gate ran only what was pending. Anything else, an
    // older gate's focused route included, is recorded as unknown.
    for (index, (given, recorded)) in [
        (json!("full"), json!("full")),
        (json!("jobs"), json!("jobs")),
        (json!("apps paint"), Value::Null),
        (json!("mutator"), Value::Null),
        (Value::Null, Value::Null),
    ]
    .into_iter()
    .enumerate()
    {
        let attempt = format!("{COMMIT}-{index}");
        let mut document = summary(&attempt);
        document["scope"] = given;
        fixture.write_and_record(&attempt, &document, Verdict::Passed);
        assert_eq!(fixture.records()[index]["scope"], recorded);
    }
    let attempt = format!("{COMMIT}-absent");
    let mut document = summary(&attempt);
    document.as_object_mut().unwrap().remove("scope");
    fixture.write_and_record(&attempt, &document, Verdict::Passed);
    assert_json_fields(
        &fixture.last_record(),
        json!({"scope": null, "observation": "complete"}),
    );
}

#[test]
fn concurrent_attempts_append_whole_records_without_a_lock() {
    let fixture = HistoryFixture::new();
    const ATTEMPTS: usize = 8;
    const FAILURES: usize = 200;
    for index in 0..ATTEMPTS {
        let attempt = format!("concurrent-{index}");
        let mut document = summary(&attempt);
        document["failures"] = Value::Array(
            (0..FAILURES)
                .map(|failure| {
                    json!({"check": format!("root:seeddesk::tests::t{failure}"),
                           "outcome": "failed", "lane": "x".repeat(200),
                           "qualification": false, "repetition": null,
                           "changed_in_range": null, "offset_seconds": 1.0})
                })
                .collect(),
        );
        fixture.write_summary(&attempt, &document);
    }
    let barrier = std::sync::Barrier::new(ATTEMPTS);
    thread::scope(|scope| {
        for index in 0..ATTEMPTS {
            let (fixture, barrier) = (&fixture, &barrier);
            scope.spawn(move || {
                let attempt = format!("concurrent-{index}");
                barrier.wait();
                fixture.record_chat(&attempt, Verdict::Failed);
            });
        }
    });
    let text =
        fs::read_to_string(history_path(fixture.shared.path()).join(month_file(ENDED))).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), ATTEMPTS * (1 + FAILURES));
    let parsed: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("every line is one whole record"))
        .collect();
    for index in 0..ATTEMPTS {
        let key = format!("chat:concurrent-{index}");
        let mine: Vec<&Value> = parsed
            .iter()
            .filter(|record| record["run"] == key)
            .collect();
        assert_eq!(mine.len(), 1 + FAILURES);
        assert_eq!(mine[0]["record"], "run");
        let sequences: Vec<u64> = mine[1..]
            .iter()
            .map(|record| record["sequence"].as_u64().unwrap())
            .collect();
        assert_eq!(sequences, (0..FAILURES as u64).collect::<Vec<_>>());
    }
}

#[test]
fn a_history_that_cannot_be_written_is_an_error_and_leaves_the_summary_alone() {
    let fixture = HistoryFixture::new();
    fixture.write_summary("blocked", &summary("blocked"));
    let history = history_path(fixture.shared.path());
    seeddesk_atomic_file::write(&history, b"not a directory").unwrap();
    assert!(fixture
        .record_run(&run("blocked", Verdict::Passed))
        .is_err());
    assert_eq!(fs::read(&history).unwrap(), b"not a directory");
    assert!(fixture
        .progress_dir("blocked")
        .join(OBSERVATION_FILE)
        .is_file());
    assert!(record(
        fixture.worktree.path(),
        &fixture.shared.path().join("absent/deeper"),
        &run("blocked", Verdict::Passed),
    )
    .is_err());
}

#[test]
fn a_run_names_exactly_one_attempt_and_commit() {
    let fixture = HistoryFixture::new();
    for bad in [
        Run {
            attempt: "../escape",
            ..run("x", Verdict::Passed)
        },
        Run {
            commit: "HEAD",
            ..run("x", Verdict::Passed)
        },
        Run {
            source: Source::Chat { chat: "chat-7" },
            ..run("x", Verdict::Passed)
        },
    ] {
        assert!(fixture.record_run(&bad).is_err());
    }
    assert!(!history_path(fixture.shared.path()).exists());
}

#[test]
fn records_are_filed_by_the_utc_month_the_attempt_ended_in() {
    assert_eq!(month_file(0), "1970-01.jsonl");
    assert_eq!(month_file(ENDED), "2026-09.jsonl");
    // `2024-02-29 23:59:59.999` and the next millisecond.
    assert_eq!(month_file(1_709_251_199_999), "2024-02.jsonl");
    assert_eq!(month_file(1_709_251_200_000), "2024-03.jsonl");
    // `2026-12-31 23:59:59.999` and the next millisecond.
    assert_eq!(month_file(1_798_761_599_999), "2026-12.jsonl");
    assert_eq!(month_file(1_798_761_600_000), "2027-01.jsonl");
}

#[test]
fn a_container_is_what_one_identity_is_built_and_run_with() {
    assert_eq!(container("harness:test_x.Tests.test_y"), "harness:test_x");
    assert_eq!(
        container("root:seeddesk-mutator::a::b"),
        "root:seeddesk-mutator"
    );
    assert_eq!(container("app:calculator::tests::t"), "app:calculator");
    assert_eq!(container("vm:full/idle-lock"), "vm:full");
}

#[test]
fn a_force_killed_writer_keeps_the_live_collectors_facts_for_both_launchers() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;

    let history = HistoryFixture::new();
    let directory = history.progress_dir("killed");
    fs::create_dir_all(&directory).unwrap();
    // The real emitters write the trace. Obtain the live collector's answer
    // on stdout, then kill the writer before any checks.json can be saved.
    let fixture = r#"
import json, os, signal, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import job_trace as p
import check_observation as c
directory = Path(os.environ[p.DIRECTORY_ENV])
trace = directory / 'events.jsonl'
staged = directory / 'events.jsonl.partial'
staged.write_bytes(b'')
staged.replace(trace)
p.emit('start', key='gate', name='gate', kind='setup')
lane = p.start('ordinary')
cargo = p.start('Cargo test 0123456789abcdef', parent=lane)
suite = p.start('Rust tests fixture', parent=cargo)
for name, outcome in [('passes', 'passed'), ('fails', 'failed'), ('skips', 'skipped')]:
    node = p.start(name, parent=suite, check='root:fixture::' + name)
    p.finish(node, outcome in ('passed', 'skipped'), outcome)
# Repeated starts of the same node must be paired in order, not overwritten.
node = p.start('repeated', parent=suite, check='root:fixture::repeated', repetition=1)
p.start('repeated', parent=suite, check='root:fixture::repeated', repetition=2)
p.finish(node, True, 'passed')
p.start('unnamed', parent=suite, kind='tests')
p.finish(suite, False)
p.finish(cargo, False)
clippy = p.start('Cargo clippy fedcba9876543210', parent=lane)
p.finish(clippy, False)
p.emit('reused', key='previous', resumed=True)
p.emit('host_unavailable', reason='reported-by-task')
p.start('pending vm', parent=lane, check='vm:full/pending', repetition=3)
# A job gate's jobs: one finished, one still running when the writer died.
p.emit('job_plan', proven_earlier=2)
p.emit('job_planned', job='build-fixture', kind='build',
       reasons=[{'kind': 'pulled', 'subject': 'tests-fixture'}], reasons_dropped=0)
p.emit('job_planned', job='tests-fixture', kind='tests',
       reasons=[{'kind': 'file', 'subject': 'src/lib.rs', 'group': 'root-library', 'change': 'changed'},
                {'kind': 'file', 'subject': '/outside/the/repository', 'change': 'changed'}],
       reasons_dropped=3)
p.emit('job_started', job='build-fixture')
p.emit('job_vm_run', job='build-fixture', run={'mode': 'full', 'cases': ['idle-lock'], 'incarnation': 1,
       'drives': [{'drive': 'virtio0', 'written_bytes': 4096, 'write_operations': 2, 'flush_operations': 1}]})
p.emit('job_vm_run', job='build-fixture', run={'mode': 'full', 'cases': [], 'incarnation': 2, 'drives': None,
       'unobserved': 'exited'})
p.emit('job_vm_run', job='build-fixture', run={'mode': 'full', 'cases': ['../x'], 'incarnation': 3, 'drives': []})
p.emit('job_measured', job='build-fixture', memory_peak_bytes=1048576, vm_runs_dropped=1, restored=True,
       io={'written_bytes': 8192, 'write_operations': 3, 'io_some_ms': 12, 'unknown': 5})
p.emit('job_finished', job='build-fixture', outcome='passed', seconds=4.25)
p.emit('job_started', job='tests-fixture')
# The gate's own estimates: one it could give, then one it withdrew.
p.estimate(42.0)
p.estimate(None)
collector = c.Collector()
for line in trace.read_bytes().splitlines():
    collector.observe(json.loads(line))
document = collector.document(attempt='live', scope='full', exit_status=None, signal=None,
    truncated=True, host={'oom_kills': None, 'free_bytes': None}, durations=False)
print(json.dumps(document), flush=True)
# Even valid JSON without its terminating newline is an incomplete append.
with trace.open('ab') as output:
    output.write(json.dumps({'event':'finish', 'at':collector.last + 1, 'key':node, 'success':True}).encode())
os.kill(os.getpid(), signal.SIGKILL)
"#;
    let mut command = Command::new("/usr/bin/python3");
    command
        .args(["-I", "-B", "-c", fixture])
        .arg(repository().join("scripts"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("SEEDDESK_GATE_") {
            command.env_remove(key);
        }
    }
    let output = command
        .env("SEEDDESK_GATE_PROGRESS_DIRECTORY", &directory)
        .output()
        .unwrap();
    assert_eq!(
        output.status.signal(),
        Some(libc::SIGKILL),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!directory.join(OBSERVATION_FILE).exists());
    let live: Value = serde_json::from_slice(&output.stdout).unwrap();
    history.write_and_record("live", &live, Verdict::Cancelled);
    let expected = history.records();
    for source in [Source::Chat { chat: CHAT }, Source::MergeManager] {
        let recovered_shared = tempfile::tempdir().unwrap();
        record(
            history.worktree.path(),
            recovered_shared.path(),
            &Run {
                source,
                ..run("killed", Verdict::Interrupted)
            },
        )
        .unwrap();
        let recovered = read_records(recovered_shared.path()).unwrap();
        assert_eq!(recovered.len(), expected.len());
        for field in [
            "checks_run",
            "executed_set",
            "failures",
            "failures_dropped",
            "skipped",
            "unidentified",
            "failed_steps",
            "qualification",
            "host",
            "host_unusable",
            "resumed",
            "jobs",
        ] {
            assert_eq!(recovered[0][field], expected[0][field], "{field}");
        }
        assert_json_fields(
            &recovered[0],
            json!({
                "observation": "partial", "recovered_from_trace": true,
                "estimates": null, "verdict": "interrupted",
                "checks_run": 4, "failures": 3,
            }),
        );
        let facts =
            |entries: &[Value]| {
                entries.iter().skip(1).filter(|entry| entry["record"] == "failure").map(|entry| {
                (format!("{}:{}", entry["check"], entry["qualification"]), json!({
                    "outcome": entry["outcome"], "lane": entry["lane"],
                    "repetition": entry["repetition"], "changed": entry["changed_in_range"],
                    "attempted": entry["attempted"], "passed": entry["passed"],
                    "offset": entry["offset_seconds"],
                }))
            }).collect::<BTreeMap<_, _>>()
            };
        assert_eq!(facts(&recovered), facts(&expected));
        let jobs = |entries: &[Value]| {
            entries
                .iter()
                .filter(|entry| entry["record"] == "job")
                .map(|entry| {
                    json!([
                        entry["job"],
                        entry["kind"],
                        entry["outcome"],
                        entry["seconds"],
                        entry["reasons"],
                        entry["reasons_dropped"],
                        entry["memory_peak_bytes"],
                        entry["io"],
                        entry["vm_runs"],
                        entry["vm_runs_dropped"],
                        entry["restored"]
                    ])
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(jobs(&recovered), jobs(&expected));
        assert_eq!(
            jobs(&expected),
            [
                json!(["build-fixture", "build", "passed", 4.25,
                       [{"kind": "pulled", "subject": "tests-fixture"}], 0, 1_048_576,
                       {"written_bytes": 8192, "write_operations": 3, "io_some_ms": 12},
                       [{"mode": "full", "cases": ["idle-lock"], "incarnation": 1,
                         "drives": [{"drive": "virtio0", "written_bytes": 4096,
                                     "write_operations": 2, "flush_operations": 1}]},
                        {"mode": "full", "cases": [], "incarnation": 2, "drives": null,
                         "unobserved": "exited"}], 2, true]),
                json!(["tests-fixture", "tests", "interrupted", null,
                       [{"kind": "file", "subject": "src/lib.rs", "group": "root-library",
                         "change": "changed"}], 4, null, null, [], 0, null]),
            ]
        );
        assert_eq!(recovered[0]["jobs"]["proven_earlier"], 2);
        assert!(!history_path(recovered_shared.path()).join(COSTS).exists());
    }
    let estimates = &expected[0]["estimates"];
    let samples = estimates["samples"].as_array().unwrap();
    assert_eq!(samples.len(), 2);
    assert_eq!(samples[0][1], 42.0);
    assert_eq!(samples[1][1], Value::Null);
    assert!(samples[0][0].as_f64().unwrap() <= samples[1][0].as_f64().unwrap());
    assert!(samples[1][0].as_f64().unwrap() <= estimates["seconds"].as_f64().unwrap());
    // Recovery is read-only, even when two launchers consume the same fixture.
    assert!(!directory.join(OBSERVATION_FILE).exists());
}

#[test]
fn recovery_keeps_complete_records_around_damage_and_respects_its_byte_bound() {
    let prefix = concat!(
        "{\"event\":\"start\",\"at\":10,\"key\":\"gate\"}\n",
        "{\"event\":\"start\",\"at\":11,\"key\":\"a\",\"parent\":\"gate\",\"name\":\"a\",\"check\":\"root:fixture::a\"}\n",
        "invalid record\n",
        "{\"event\":\"finish\",\"at\":12,\"key\":\"a\",\"outcome\":\"failed\"}\n",
    );
    let fixture = HistoryFixture::new();
    let directory = fixture.progress_dir("bounded");
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("events.jsonl");
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt builds the fixture before anything reads it
    let mut file = File::create(&path).unwrap();
    file.write_all(prefix.as_bytes()).unwrap();
    // A sparse oversized tail is bounded without reading it into memory.
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(32 * 1024 * 1024)).unwrap();
    file.write_all(
        b"\n{\"event\":\"start\",\"at\":13,\"key\":\"b\",\"check\":\"root:fixture::outside\"}\n",
    )
    .unwrap();
    fixture.record_chat("bounded", Verdict::Cancelled);
    let history = fixture.records();
    assert_json_fields(
        &history[0],
        json!({"checks_run": 1, "observation": "partial"}),
    );
    assert_json_fields(
        &history[1],
        json!({"check": "root:fixture::a", "outcome": "failed", "offset_seconds": 2.0}),
    );
}

#[test]
fn a_summary_takes_precedence_and_recovery_never_borrows_another_attempt() {
    let fixture = HistoryFixture::new();
    fixture.write_summary("finished", &summary("finished"));
    seeddesk_atomic_file::write(
        fixture.progress_dir("finished").join("events.jsonl"),
        b"bad trace\n",
    )
    .unwrap();
    fixture.record_chat("finished", Verdict::Passed);
    fixture.record_chat("different", Verdict::Cancelled);
    let history = fixture.records();
    assert_json_fields(
        &history[0],
        json!({"observation": "complete", "recovered_from_trace": false}),
    );
    assert_eq!(history[1]["observation"], "absent");
    // A present but invalid summary keeps its explicit problem; it is not
    // silently replaced with another interpretation of the trace.
    fixture.write_and_record("finished", &summary("wrong"), Verdict::Failed);
    assert_json_fields(
        &fixture.records()[2],
        json!({"observation": "invalid", "observation_problem": "another attempt's summary"}),
    );
}

/// The gate's code writes its summary, so the manager reads it without
/// waiting on a pipe and without following a link anywhere in its path.
#[test]
fn a_summary_that_is_no_regular_file_is_invalid_without_waiting_on_it() {
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    let fixture = HistoryFixture::new();
    let kinds = ["pipe", "directory", "link", "linked-folder"];
    for (index, kind) in kinds.iter().enumerate() {
        let attempt = format!("{COMMIT}-{index}");
        let directory = fixture.progress_dir(&attempt);
        let path = directory.join(OBSERVATION_FILE);
        match *kind {
            "pipe" => {
                fs::create_dir_all(&directory).unwrap();
                let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
                // SAFETY: `path` is a valid NUL-terminated path for this call.
                assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
            }
            "directory" => fs::create_dir_all(&path).unwrap(),
            "link" => {
                fs::create_dir_all(&directory).unwrap();
                let elsewhere = fixture.worktree.path().join("elsewhere.json");
                seeddesk_atomic_file::write(
                    &elsewhere,
                    serde_json::to_vec(&summary(&attempt)).unwrap(),
                )
                .unwrap();
                symlink(&elsewhere, &path).unwrap();
            }
            _ => {
                let real = fixture.worktree.path().join("real-progress");
                fs::create_dir_all(&real).unwrap();
                seeddesk_atomic_file::write(
                    real.join(OBSERVATION_FILE),
                    serde_json::to_vec(&summary(&attempt)).unwrap(),
                )
                .unwrap();
                fs::create_dir_all(directory.parent().unwrap()).unwrap();
                symlink(&real, &directory).unwrap();
            }
        }
        fixture
            .record_run(&Run {
                source: Source::MergeManager,
                base: None,
                ..run(&attempt, Verdict::Passed)
            })
            .unwrap();
    }
    let records = fixture.records();
    assert_eq!(records.len(), kinds.len());
    for (record, problem) in records.iter().zip([
        "not a regular file",
        "not a regular file",
        "unreadable",
        "unreadable",
    ]) {
        assert_json_fields(
            record,
            json!({"observation": "invalid", "observation_problem": problem}),
        );
    }
}

#[test]
fn recovery_refuses_nonregular_traces_without_following_or_waiting_on_them() {
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    let fixture = HistoryFixture::new();
    for attempt in ["symlink", "directory", "fifo"] {
        let directory = fixture.progress_dir(attempt);
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("events.jsonl");
        match attempt {
            "symlink" => symlink("missing", &path).unwrap(),
            "directory" => fs::create_dir(&path).unwrap(),
            _ => {
                let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
            }
        }
        fixture.record_chat(attempt, Verdict::Cancelled);
    }
    for entry in fixture.records() {
        assert_json_fields(
            &entry,
            json!({"observation": "invalid", "checks_run": null}),
        );
    }
}

#[test]
fn keep_going_job_outcomes_preserve_the_whole_observation() {
    let mut value = summary("diagnostic");
    value["jobs"] = json!({"proven_earlier":0, "dropped":0, "ran":[
        {"job":"skipped-job", "kind":"tests", "outcome":"skipped", "seconds":null, "reasons":[], "reasons_dropped":0},
        {"job":"host-job", "kind":"vm", "outcome":"host-unavailable", "seconds":2.5, "reasons":[], "reasons_dropped":0}
    ]});
    let mut observed: Observed = serde_json::from_value(value).unwrap();
    validate_observation(&mut observed, "diagnostic").unwrap();
    assert_eq!(observed.jobs.as_ref().unwrap().ran.len(), 2);
    assert_eq!(observed.jobs.as_ref().unwrap().ran[1].seconds, Some(2.5));
    let totals = job_summary(observed.jobs.as_ref().unwrap());
    assert_eq!(totals["skipped"], 1);
    assert_eq!(totals["host_unavailable"], 1);
}

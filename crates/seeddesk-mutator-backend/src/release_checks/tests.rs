use super::*;

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OLD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn check(repeatable: bool) -> Check {
    parse_checks(
        format!(
            r#"{{"schema": 1, "checks": [{{"id": "probe", "name": {{"en": "Probe", "de": "Sonde"}},
                "description": {{"en": "A probe."}}, "repeatable": {repeatable},
                "steps": [["true"]]}}]}}"#
        )
        .as_bytes(),
    )
    .unwrap()
    .remove(0)
}

fn run(id: u64, state: &str, commit: &str) -> String {
    format!(
        r#"{{"schema": 1, "run_id": "20261214T000000Z-probe-{id:06x}", "check": "probe",
            "commit": "{commit}", "runs": 1, "state": "{state}", "requested_unix_ms": {id},
            "started_unix_ms": {id}, "finished_unix_ms": null, "supervisor_pid": null,
            "detail": null, "attempts": [{{"number": 1, "state": "{state}", "steps": [
                {{"command": ["make", "x"], "exit_code": 2, "log": "run-1-step-1.log",
                  "artifacts": null, "failures": ["job: FAILED: boom"]}}]}}]}}"#
    )
}

fn runs(records: &[(u64, &str, &str)]) -> Vec<Run> {
    records
        .iter()
        .map(|(id, state, commit)| serde_json::from_str(&run(*id, state, commit)).unwrap())
        .collect()
}

#[test]
fn a_check_reads_its_name_and_description_in_the_language_or_in_english() {
    let check = check(true);
    assert_eq!(check.name("de"), "Sonde");
    assert_eq!(check.name("fr"), "Probe");
    assert_eq!(check.description("de"), "A probe.");
    assert!(check.repeatable);
}

#[test]
fn a_checks_file_is_refused_for_a_newer_schema_or_a_bad_id() {
    let newer = r#"{"schema": 2, "checks": []}"#;
    assert!(parse_checks(newer.as_bytes()).is_err());
    let bad = r#"{"schema": 1, "checks": [{"id": "Bad Id", "name": {"en": "x"}}]}"#;
    assert!(parse_checks(bad.as_bytes()).is_err());
    let nameless =
        r#"{"schema": 1, "checks": [{"id": "x", "name": {"de": "nur"}, "description": {}}]}"#;
    assert!(parse_checks(nameless.as_bytes()).is_err());
    // A field the supervisor would refuse is refused here too.
    let misspelled = r#"{"schema": 1, "checks": [{"id": "x", "name": {"en": "X"},
        "description": {"en": "X."}, "step": [["true"]]}]}"#;
    assert!(parse_checks(misspelled.as_bytes()).is_err());
}

#[test]
fn the_colour_follows_the_last_run_that_passed_or_failed() {
    let check = check(false);
    assert_eq!(standing(&check, &[], Some(HEAD)).colour, Colour::Grey);
    let cancelled = runs(&[(1, "cancelled", HEAD), (0, "interrupted", HEAD)]);
    assert_eq!(
        standing(&check, &cancelled, Some(HEAD)).colour,
        Colour::Grey
    );
    let green = runs(&[(2, "cancelled", OLD), (1, "passed", HEAD)]);
    assert_eq!(standing(&check, &green, Some(HEAD)).colour, Colour::Green);
    let yellow = runs(&[(1, "passed", OLD)]);
    assert_eq!(standing(&check, &yellow, Some(HEAD)).colour, Colour::Yellow);
    let red_old = runs(&[(2, "failed", OLD)]);
    let standing_red = standing(&check, &red_old, Some(HEAD));
    assert_eq!(standing_red.colour, Colour::Red);
    assert_eq!(
        standing_red.last.unwrap().failed_step().unwrap().failures,
        ["job: FAILED: boom"]
    );
    let head_pass_overrides_old_fail = runs(&[(3, "passed", HEAD), (2, "failed", OLD)]);
    assert_eq!(
        standing(&check, &head_pass_overrides_old_fail, Some(HEAD)).colour,
        Colour::Green
    );
}

#[test]
fn both_pass_and_failure_on_canonical_head_turn_orange_and_track_all_failures() {
    let check = check(true);
    let pass_then_fail = runs(&[
        (3, "failed", HEAD),
        (2, "passed", HEAD),
        (1, "failed", HEAD),
    ]);
    let standing = standing(&check, &pass_then_fail, Some(HEAD));
    assert_eq!(standing.colour, Colour::Orange);
    assert_eq!(
        standing.head_counts,
        CommitCounts {
            passed: 1,
            failed: 2,
        }
    );
    assert_eq!(standing.failed_on_head.len(), 2);
    assert_eq!(
        standing
            .last_failed_on_head
            .as_ref()
            .unwrap()
            .requested_unix_ms,
        3
    );

    let fail_then_pass = runs(&[(4, "passed", HEAD), (2, "failed", HEAD)]);
    let standing2 = super::standing(&check, &fail_then_pass, Some(HEAD));
    assert_eq!(standing2.colour, Colour::Orange);
    assert_eq!(
        standing2
            .last_failed_on_head
            .as_ref()
            .unwrap()
            .requested_unix_ms,
        2
    );
}

#[test]
fn a_mixed_multi_attempt_run_and_pruned_stats_yield_orange_and_cross_commit_history() {
    let check = check(true);
    let mixed_json = format!(
        r#"{{"schema": 1, "run_id": "20261214T000000Z-probe-00000a", "check": "probe",
            "commit": "{HEAD}", "runs": 3, "state": "failed", "requested_unix_ms": 10,
            "started_unix_ms": 10, "finished_unix_ms": 20, "supervisor_pid": null,
            "detail": null, "attempts": [
                {{"number": 1, "state": "passed", "steps": []}},
                {{"number": 2, "state": "failed", "steps": []}},
                {{"number": 3, "state": "passed", "steps": []}}
            ]}}"#
    );
    let mixed: Run = serde_json::from_str(&mixed_json).unwrap();
    let standing = standing(&check, &[mixed], Some(HEAD));
    assert_eq!(standing.colour, Colour::Orange);
    assert_eq!(
        standing.head_counts,
        CommitCounts {
            passed: 2,
            failed: 1,
        }
    );
    assert!(standing.recent_history[0].mixed);

    // Pruned passes on HEAD combined with a live failure stay Orange.
    let mut many = (1..=18)
        .rev()
        .map(|id| {
            let commit = if id <= 10 { OLD } else { HEAD };
            serde_json::from_str::<Run>(&run(
                id,
                if id == 18 { "failed" } else { "passed" },
                commit,
            ))
            .unwrap()
        })
        .collect::<Vec<_>>();
    many.insert(
        0,
        serde_json::from_str(&run(19, "cancelled", HEAD)).unwrap(),
    );
    let standing_pruned = standing_with_details(
        &check,
        &many,
        Some(HEAD),
        CommitCounts {
            passed: 5,
            failed: 0,
        },
        LoopStatus::default(),
    );
    assert_eq!(standing_pruned.colour, Colour::Orange);
    assert_eq!(standing_pruned.head_counts.passed, 12);
    assert_eq!(standing_pruned.head_counts.failed, 1);
    assert_eq!(standing_pruned.recent_history.len(), RECENT_HISTORY_LIMIT);
    assert!(!standing_pruned.recent_history[0].on_canonical);
    assert!(standing_pruned.recent_history.last().unwrap().on_canonical);
    assert_eq!(
        standing_pruned.recent_history.last().unwrap().state,
        RunState::Failed
    );
}

#[test]
fn dead_loop_supervisor_reconciles_to_stopped_and_clears_loop_want() {
    let home = tempfile::tempdir().unwrap();
    write_loop_want(home.path(), "probe", true).unwrap();
    let state = LoopStateRecord {
        schema: LOOP_SCHEMA,
        check: "probe".to_owned(),
        supervisor_pid: Some(i32::MAX),
        continuous: true,
        state: "backoff".to_owned(),
        consecutive_failures: 2,
        backoff_seconds: 120,
        next_run_unix_ms: Some(9_999_999),
        active_run_id: None,
        last_run_id: None,
        last_commit: Some(HEAD.to_owned()),
        updated_unix_ms: 1,
        detail: None,
    };
    seeddesk_atomic_file::write(
        loop_state_path(home.path(), "probe"),
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();
    let status = read_and_reconcile_loop(home.path(), "probe", None);
    assert_eq!(status.phase, LoopPhase::Off);
    assert!(!status.enabled);
    assert!(!read_loop_want_record(home.path(), "probe").unwrap().enabled);
    assert_eq!(
        read_loop_state_record(home.path(), "probe").unwrap().state,
        "stopped"
    );
}

#[test]
fn pruned_stats_are_read_for_matching_check_and_commit() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join(STATS_DIRECTORY)).unwrap();
    seeddesk_atomic_file::write(
        stats_path(home.path(), "probe"),
        format!(
            r#"{{"schema": 1, "check": "probe", "pruned": {{"{HEAD}": {{"passed": 7, "failed": 2}}}}}}"#
        ),
    )
    .unwrap();
    assert_eq!(
        read_pruned_counts_for_commit(home.path(), "probe", HEAD),
        CommitCounts {
            passed: 7,
            failed: 2,
        }
    );
    assert_eq!(
        read_pruned_counts_for_commit(home.path(), "probe", OLD),
        CommitCounts::default()
    );
}

#[test]
fn a_run_under_way_stands_beside_the_colour_it_does_not_change() {
    let records = runs(&[(2, "running", HEAD), (1, "passed", OLD)]);
    let standing = standing(&check(true), &records, Some(HEAD));
    assert_eq!(standing.colour, Colour::Yellow);
    assert_eq!(standing.active.unwrap().state, RunState::Running);
}

#[test]
fn the_runs_are_read_newest_first_and_a_record_in_the_wrong_place_is_left_out() {
    let home = tempfile::tempdir().unwrap();
    for (id, state) in [(1, "passed"), (3, "failed"), (2, "cancelled")] {
        let directory = home
            .path()
            .join(RUNS_DIRECTORY)
            .join(format!("20261214T000000Z-probe-{id:06x}"));
        fs::create_dir_all(&directory).unwrap();
        seeddesk_atomic_file::write(directory.join(RECORD_FILE), run(id, state, HEAD)).unwrap();
    }
    let elsewhere = home.path().join(RUNS_DIRECTORY).join("another-name");
    fs::create_dir_all(&elsewhere).unwrap();
    seeddesk_atomic_file::write(elsewhere.join(RECORD_FILE), run(9, "passed", HEAD)).unwrap();
    let read = read_runs(home.path()).unwrap();
    assert_eq!(
        read.iter()
            .map(|run| run.requested_unix_ms)
            .collect::<Vec<_>>(),
        [3, 2, 1]
    );
    assert!(read_runs(&home.path().join("missing")).unwrap().is_empty());
}

#[test]
fn a_run_whose_supervisor_is_gone_is_recorded_as_interrupted() {
    let home = tempfile::tempdir().unwrap();
    let id = "20261214T000000Z-probe-000001";
    let directory = home.path().join(RUNS_DIRECTORY).join(id);
    fs::create_dir_all(&directory).unwrap();
    seeddesk_atomic_file::write(directory.join(RECORD_FILE), run(1, "running", HEAD)).unwrap();
    assert_eq!(
        record_interrupted(home.path(), id).unwrap(),
        Some(RunState::Interrupted)
    );
    // A record no longer under way is left as it stands.
    assert_eq!(record_interrupted(home.path(), id).unwrap(), None);
    let (read,) = <[Run; 1]>::try_from(read_runs(home.path()).unwrap())
        .map(|[run]| (run,))
        .unwrap();
    assert_eq!(read.state, RunState::Interrupted);
    assert!(read.finished_unix_ms.is_some());
    assert!(read.detail.unwrap().contains("supervisor ended"));
    assert!(!live_supervisor(i32::MAX, "probe"));
    // This test's own process is no supervisor of any check.
    assert!(!live_supervisor(
        i32::try_from(std::process::id()).unwrap(),
        "probe"
    ));
}

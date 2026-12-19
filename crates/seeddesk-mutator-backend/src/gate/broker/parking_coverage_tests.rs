//! Synthetic observer samples: no sleeps, host processes or scheduling inputs.
use super::*;

fn sample() -> Value {
    json!({"attempt_id": "fixture-attempt", "active": true, "truncated": true,
        "phase": "running", "queued": false, "processes": [
            {"pid": 42, "start_ticks": 100, "cpu_ticks": 10, "io": "rchar: 10",
             "state": "S", "thread_wait_counts": {"futex_wait_queue": 1}}],
        "output_tail": "running test",
        "job_progress": {"passed": 0, "proven": 0, "failed": 0}})
}

fn inspector() -> GateInspector {
    let state = Arc::new(Mutex::new(super::super::state::BrokerBuildState::default()));
    GateInspector::new(state, None)
}

fn test_clock() -> (
    tempfile::TempDir,
    &'static seeddesk_core::clock::harness::HarnessClock,
) {
    let directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    (directory, clock)
}

fn parked_harness() -> (
    tempfile::TempDir,
    &'static seeddesk_core::clock::harness::HarnessClock,
    GateInspector,
) {
    let (directory, clock) = test_clock();
    (directory, clock, inspector())
}

#[track_caller]
fn assert_wakes_on_quiet_threshold(observer: &mut ProgressEvidence, data: &Value) -> &'static str {
    for _ in 1..REQUIRED_QUIET_SAMPLES {
        assert!(observer.observe(data).1.is_none());
    }
    observer.observe(data).1.unwrap()
}

#[track_caller]
fn assert_new_failure_wake(wake: Option<impl AsRef<str>>) {
    let wake = wake.unwrap();
    let wake = wake.as_ref();
    assert!(wake.contains("new failure evidence"), "{wake}");
}

fn remote_runs(started: u64, finished: u64, requests: Value, runs: Value) -> Value {
    json!({
        "truncated": false,
        "started_runs": started,
        "finished_runs": finished,
        "requests": requests,
        "runs": runs,
    })
}

fn sdscheduler_active(id: u64, worktree: &str, chat_id: &str, running: u64, passed: u64) -> Value {
    json!({
        "id": id, "worktree": worktree, "chat_id": chat_id, "base": "abc", "commit": "def",
        "seconds": 10.0, "extra_builds": 0,
        "jobs": {"running": running, "passed": passed},
        "cancelling": false, "home": "builder",
        "priority": [0, 0], "queue": "main"
    })
}

fn sdscheduler_run(job: &str, run: &str) -> Value {
    json!({
        "request": 1, "job": job, "run": run,
        "runner": "builder", "extra": false, "on_luck": false,
        "seconds": 1.0, "cpu": 1.0, "ram": 1024
    })
}

fn sdscheduler_status(active: Value, runs: Value) -> Value {
    json!({
        "done": true, "protocol_version": 1, "slots": 3, "draining": false,
        "active": active, "waiting": [], "queues": {}, "runs": runs, "machines": [],
    })
}

#[test]
fn partial_coverage_retains_surviving_leaf_cpu_progress() {
    let mut observer = ProgressEvidence::default();
    let mut data = sample();
    for ticks in 0..100 {
        data["processes"][0]["cpu_ticks"] = json!(ticks);
        assert!(observer.observe(&data).1.is_none());
    }
    assert!(assert_wakes_on_quiet_threshold(&mut observer, &data)
        .contains("no recent positive work evidence"));
}

#[test]
fn output_changes_supply_only_bounded_progress_credit() {
    let mut observer = ProgressEvidence::default();
    let mut data = sample();
    assert!(observer.observe(&data).1.is_none());
    for line in 0..REQUIRED_QUIET_SAMPLES {
        data["output_tail"] = json!(format!("heartbeat {line}"));
        assert!(observer.observe(&data).1.is_none());
    }
    for line in 0..REQUIRED_QUIET_SAMPLES {
        data["output_tail"] = json!(format!("more chatter {line}"));
        let wake = observer.observe(&data).1;
        assert_eq!(wake.is_some(), line + 1 == REQUIRED_QUIET_SAMPLES);
    }
}

#[test]
fn coverage_episode_resolves_on_complete_sample_and_resets_on_new_attempt() {
    let mut observer = ProgressEvidence::default();
    let mut data = sample();
    assert_wakes_on_quiet_threshold(&mut observer, &data);
    assert!(observer.observe(&data).1.is_none());
    data["truncated"] = json!(false);
    assert!(observer.observe(&data).1.is_none());
    assert!(observer.coverage_wakes.is_empty());
    data["truncated"] = json!(true);
    data["attempt_id"] = json!("another-attempt");
    assert_wakes_on_quiet_threshold(&mut observer, &data);
}

#[test]
fn changed_failure_evidence_wakes_during_positive_progress() {
    let mut observer = ProgressEvidence::default();
    let mut data = sample();
    assert!(observer.observe(&data).1.is_none());
    data["job_progress"]["passed"] = json!(1);
    data["failure_diagnostics"] = json!("fixture failed: assertion left != right");
    assert_new_failure_wake(observer.observe(&data).1);
    data["job_progress"]["passed"] = json!(2);
    assert!(
        observer.observe(&data).1.is_none(),
        "unchanged failure is coalesced"
    );
    data["failure_diagnostics"] = json!("fixture failed: a new assertion");
    assert!(observer.observe(&data).1.is_some());
}

#[test]
fn missing_job_observation_does_not_recredit_old_completions() {
    let mut observer = ProgressEvidence::default();
    let mut data = sample();
    data["job_progress"]["passed"] = json!(5);
    assert!(observer.observe(&data).1.is_none());
    for index in 1..=REQUIRED_QUIET_SAMPLES {
        data["job_progress"] = if index % 2 == 0 {
            json!({"passed": 5, "failed": 0})
        } else {
            Value::Null
        };
        assert_eq!(
            observer.observe(&data).1.is_some(),
            index == REQUIRED_QUIET_SAMPLES
        );
    }
}

#[test]
fn positive_progress_rearms_a_later_loss_without_restarting_the_episode() {
    let mut observer = ProgressEvidence::default();
    let mut data = sample();
    assert_wakes_on_quiet_threshold(&mut observer, &data);
    data["job_progress"]["passed"] = json!(1);
    assert!(observer.observe(&data).1.is_none());
    assert_wakes_on_quiet_threshold(&mut observer, &data);
}

#[test]
fn missing_failure_publications_do_not_repeat_an_unchanged_failure_wake() {
    let mut observer = ProgressEvidence::default();
    let mut data = sample();
    data["job_progress"] = json!({"passed": 0, "failed": 1});
    assert!(observer.observe(&data).1.is_some());
    data["job_progress"] = Value::Null;
    assert!(observer.observe(&data).1.is_none());
    data["job_progress"] = json!({"passed": 1, "failed": 1});
    assert!(observer.observe(&data).1.is_none());
}

#[test]
fn unavailable_server_progress_keeps_one_coverage_episode_across_reparks() {
    let inspector = inspector();
    let mut data = sample();
    data["truncated"] = json!(false);
    data["remote_runs"] = json!({"truncated": false, "requests": [], "runs": [{
        "run": "server-run", "progress": null, "extra": false
    }]});
    for index in 1..=REQUIRED_QUIET_SAMPLES * 2 {
        data["processes"][0]["cpu_ticks"] = json!(index * 100);
        let wake = inspector.progress_evidence.lock().unwrap().observe(&data).1;
        assert_eq!(wake.is_some(), index == REQUIRED_QUIET_SAMPLES);
        if let Some(wake) = wake {
            assert!(wake.contains("server run's log progress"));
        }
    }
    data["failure_diagnostics"] = json!("a new remote assertion failed");
    assert_new_failure_wake(inspector.progress_evidence.lock().unwrap().observe(&data).1);
}

fn quiet_sample() -> Value {
    let mut data = sample();
    data["truncated"] = json!(false);
    data["processes"][0]["thread_wait_counts"] = json!({"locks_lock_inode_wait": 1});
    data
}

#[track_caller]
fn parked_sample_for(
    inspector: &GateInspector,
    clock: &seeddesk_core::clock::harness::HarnessClock,
    attempt: &str,
    data: &Value,
) -> Option<String> {
    clock.advance(SAMPLE_INTERVAL);
    let mut evidence = inspector.progress_evidence.lock().unwrap();
    observe_attempt(inspector, &mut evidence, attempt, data, SAMPLE_INTERVAL).1
}

fn parked_sample(
    inspector: &GateInspector,
    clock: &seeddesk_core::clock::harness::HarnessClock,
    data: &Value,
) -> Option<String> {
    parked_sample_for(inspector, clock, "fixture-attempt", data)
}

fn collect_parked_wakes(
    inspector: &GateInspector,
    clock: &seeddesk_core::clock::harness::HarnessClock,
    attempt: &str,
    data: &Value,
    count: usize,
) -> Vec<String> {
    (0..count)
        .filter_map(|_| parked_sample_for(inspector, clock, attempt, data))
        .collect()
}

fn unreadable_server_sample() -> Value {
    let mut data = quiet_sample();
    data["remote_runs"] = remote_runs(
        0,
        0,
        json!([]),
        json!([{"server": "builder", "run": "unreadable", "extra": false, "progress": null}]),
    );
    data
}

#[test]
fn advancing_attempt_work_defers_unreadable_server_log_wakes() {
    let (_directory, clock) = test_clock();
    for source in [
        "passed",
        "proven",
        "started_runs",
        "finished_runs",
        "output",
        "remote_log",
    ] {
        let inspector = inspector();
        let mut data = unreadable_server_sample();
        data["remote_runs"]["runs"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "server": "builder", "run": "readable", "extra": false,
                "progress": {"size_bytes": 0, "modified_ns": 0}
            }));
        for sample in 0..100 {
            let step = sample / 3 + 1;
            match source {
                "passed" | "proven" => data["job_progress"][source] = json!(step),
                "started_runs" | "finished_runs" => data["remote_runs"][source] = json!(step),
                "output" => data["output_tail"] = json!(format!("job {step} finished\n")),
                "remote_log" => {
                    data["remote_runs"]["runs"][1]["progress"]["size_bytes"] = json!(step);
                }
                _ => unreachable!(),
            }
            let wake = parked_sample(&inspector, clock, &data);
            assert!(wake.is_none(), "{source}, sample {sample}: {wake:?}");
        }
        for sample in 1..=REQUIRED_QUIET_SAMPLES {
            let wake = parked_sample(&inspector, clock, &data);
            assert_eq!(
                wake.is_some(),
                sample == REQUIRED_QUIET_SAMPLES,
                "{source}: {wake:?}"
            );
        }
        let repeated = collect_parked_wakes(&inspector, clock, "fixture-attempt", &data, 200);
        assert!(repeated.is_empty(), "{source}: {repeated:?}");
    }
}

#[test]
fn unreadable_server_logs_wake_once_until_attempt_progress_rearms_them() {
    let (_directory, clock, inspector) = parked_harness();
    let mut data = unreadable_server_sample();
    let mut wakes = Vec::new();
    for sample in 0..200 {
        data["processes"][0]["cpu_ticks"] = json!(100 + sample);
        wakes.extend(parked_sample(&inspector, clock, &data));
    }
    assert_eq!(wakes.len(), 1, "{wakes:?}");
    assert!(wakes[0].contains("server run's log progress"));
    assert!(wakes[0].contains("not evidence of a stall"));
    data["job_progress"]["passed"] = json!(1);
    assert!(parked_sample(&inspector, clock, &data).is_none());
    let wakes = collect_parked_wakes(&inspector, clock, "fixture-attempt", &data, 200);
    assert_eq!(wakes.len(), 1, "later loss of progress: {wakes:?}");
    data["failure_diagnostics"] = json!("a new remote assertion failed");
    assert!(
        parked_sample(&inspector, clock, &data).is_none(),
        "a failure is held first"
    );
    assert_new_failure_wake(parked_sample(&inspector, clock, &data));
}

#[test]
fn missing_remote_publications_do_not_recredit_old_lifecycle_or_log_work() {
    let (_directory, clock, inspector) = parked_harness();
    let mut data = unreadable_server_sample();
    data["remote_runs"]["started_runs"] = json!(10);
    data["remote_runs"]["finished_runs"] = json!(5);
    data["remote_runs"]["truncated"] = json!(true);
    data["remote_runs"]["runs"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "server": "builder", "run": "readable", "extra": false, "progress": {"size_bytes": 123}
        }));
    assert!(parked_sample(&inspector, clock, &data).is_none());
    let published = data["remote_runs"].clone();
    let wakes = (0..200)
        .filter_map(|sample| {
            data["remote_runs"] = published.clone();
            if sample % 2 == 0 {
                data["remote_runs"]["started_runs"] = Value::Null;
                data["remote_runs"]["finished_runs"] = Value::Null;
                data["remote_runs"]["runs"][1]["progress"] = Value::Null;
            }
            parked_sample(&inspector, clock, &data)
        })
        .collect::<Vec<_>>();
    assert_eq!(wakes.len(), 1, "{wakes:?}");
}

#[test]
fn retained_server_runs_finishing_in_sequence_keep_the_exact_attempt_parked() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (directory, clock, inspector) = parked_harness();
    let socket = directory.path().join("socket");
    let listener = UnixListener::bind(&socket).unwrap();
    let state = Arc::new(Mutex::new(sdscheduler_status(json!([]), json!([]))));
    let stop = Arc::new(AtomicBool::new(false));
    let server_state = Arc::clone(&state);
    let server_stop = Arc::clone(&stop);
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
            let reply = server_state.lock().unwrap().clone();
            let _ = stream
                .write_all(format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes());
        }
    });

    let mut data = unreadable_server_sample();
    let owner_worktree = "/worktrees/fixture-owner/worktree";
    let other_worktree = "/worktrees/other-owner/worktree";
    for job in 0..10_u64 {
        for finished in [false, true] {
            let passed = job + u64::from(finished);
            let running = if finished { 1 } else { 2 };
            *state.lock().unwrap() = sdscheduler_status(
                json!([sdscheduler_active(
                    1,
                    owner_worktree,
                    "fixture-owner",
                    running,
                    passed
                )]),
                json!([sdscheduler_run(
                    &format!("job-{job}"),
                    &format!("run-{job}")
                )]),
            );
            for _ in 0..3 {
                data["remote_runs"] = super::super::inspection::remote_run_evidence(
                    &socket,
                    "fixture-owner",
                    "fixture-attempt",
                );
                assert_eq!(data["remote_runs"]["started_runs"], job + 2);
                assert_eq!(data["remote_runs"]["finished_runs"], passed);
                let wake = parked_sample(&inspector, clock, &data);
                assert!(wake.is_none(), "job {job}, finished {finished}: {wake:?}");
            }
        }
    }
    // Work belonging to another owner cannot keep this chat parked.
    *state.lock().unwrap() = sdscheduler_status(
        json!([
            sdscheduler_active(1, owner_worktree, "fixture-owner", 1, 10),
            sdscheduler_active(2, other_worktree, "other-owner", 1, 99),
        ]),
        json!([sdscheduler_run("job-9", "run-9")]),
    );
    let wakes = (0..50)
        .filter_map(|_| {
            data["remote_runs"] = super::super::inspection::remote_run_evidence(
                &socket,
                "fixture-owner",
                "fixture-attempt",
            );
            data["remote_runs"]["runs"][0]["progress"] = Value::Null;
            parked_sample(&inspector, clock, &data)
        })
        .collect::<Vec<_>>();
    stop.store(true, Ordering::Release);
    let _ = std::os::unix::net::UnixStream::connect(&socket);
    server.join().unwrap();
    assert_eq!(wakes.len(), 1, "{wakes:?}");
}

#[test]
fn a_scan_wait_tracks_the_current_acquisition_and_never_credits_age() {
    let (_directory, clock, inspector) = parked_harness();
    let mut data = quiet_sample();
    data["queued"] = json!(true);
    data["tree_check_scan_slot"] = json!({
        "state": "queued", "waiter_pid": 42, "holder_alive": true,
        "progress": {"acquisition": "first", "work": {"cpu_ticks": 1}},
        "summary": "Tree check waiting for the shared scan slot, held by attempt one."
    });
    for tick in 1..=12 {
        data["tree_check_scan_slot"]["progress"]["work"]["cpu_ticks"] = json!(tick);
        assert!(parked_sample(&inspector, clock, &data).is_none());
    }
    for _ in 1..REQUIRED_QUIET_SAMPLES {
        assert!(parked_sample(&inspector, clock, &data).is_none());
    }
    let slot = &mut data["tree_check_scan_slot"];
    slot["progress"]["acquisition"] = json!("second");
    slot["summary"] = json!("Tree check waiting for the shared scan slot, held by attempt two.");
    for sample in 0..REQUIRED_QUIET_SAMPLES {
        data["tree_check_scan_slot"]["held_seconds"] = json!(sample * 30);
        assert!(parked_sample(&inspector, clock, &data).is_none());
    }
    let wake = parked_sample(&inspector, clock, &data).unwrap();
    assert!(
        wake.contains("no CPU or I/O progress") && wake.contains("attempt two"),
        "{wake}"
    );
    data["tree_check_scan_slot"]["held_seconds"] = json!(500);
    assert!(parked_sample(&inspector, clock, &data).is_none());
    data["tree_check_scan_slot"]["holder_alive"] = json!(false);
    let wakes = collect_parked_wakes(&inspector, clock, "fixture-attempt", &data, 12);
    assert_eq!(wakes.len(), 1);
    assert!(wakes[0].contains("acquiring process exited"), "{wakes:?}");
    data["queued"] = json!(false);
    data["tree_check_scan_slot"] = Value::Null;
    let wakes = collect_parked_wakes(&inspector, clock, "fixture-attempt", &data, 12);
    assert_eq!(wakes.len(), 1);
    assert!(wakes[0].contains("same sleeping work processes"));
}

#[test]
fn an_unchanged_local_stall_wakes_once_however_often_it_is_resampled() {
    let (_directory, clock, inspector) = parked_harness();
    let data = quiet_sample();
    let wakes = collect_parked_wakes(&inspector, clock, "fixture-attempt", &data, 200);
    assert_eq!(wakes.len(), 1, "{wakes:?}");
    assert!(wakes[0].contains("same sleeping work processes"));
    assert!(wakes[0].contains(&format!(
        "Repeated samples: {}.",
        REQUIRED_QUIET_SAMPLES + 1
    )));
    assert!(wakes[0].contains("locks_lock_inode_wait"));
}

#[test]
fn changed_stall_evidence_after_a_wake_wakes_once_more() {
    let (_directory, clock, inspector) = parked_harness();
    let mut data = quiet_sample();
    let wakes = |attempt: &str, data: &Value| {
        collect_parked_wakes(&inspector, clock, attempt, data, 50).len()
    };
    assert_eq!(wakes("fixture-attempt", &data), 1);
    data["processes"][0]["cpu_ticks"] = json!(11);
    assert_eq!(wakes("fixture-attempt", &data), 1);
    data["processes"][0]["thread_wait_counts"] = json!({"futex_wait_queue": 1});
    assert_eq!(wakes("fixture-attempt", &data), 1);
    data["processes"][0]["start_ticks"] = json!(101);
    assert_eq!(wakes("fixture-attempt", &data), 1);
    data["output_tail"] = json!("test advanced");
    assert_eq!(wakes("fixture-attempt", &data), 1);
    data["attempt_id"] = json!("another-attempt");
    assert_eq!(wakes("another-attempt", &data), 1);
}

#[test]
fn sdscheduler_waiting_queued_and_preparing_workspace_never_raise_false_stalls() {
    let (_directory, clock) = test_clock();
    for (request, expected_label) in [
        (
            json!({"id": 7, "state": "waiting", "priority": [0, 0]}),
            "Waiting for SDScheduler to start its jobs",
        ),
        (
            json!({"id": 8, "state": "active", "phase": "queued", "preparing_runners": []}),
            "Waiting for SDScheduler to start its jobs",
        ),
        (
            json!({"id": 9, "state": "active", "phase": "preparing_workspace", "preparing_runners": ["buildhost"]}),
            "Preparing SDScheduler workspace",
        ),
    ] {
        let inspector = inspector();
        let mut data = quiet_sample();
        // Local forwarding client sleeps with queued=false (e.g. flake-gate,
        // make test-vm, make focused, fresh-install, or active phase=preparing_workspace).
        data["queued"] = json!(false);
        data["remote_runs"] = remote_runs(0, 0, json!([request]), json!([]));
        for _ in 0..200 {
            let mut evidence = inspector.progress_evidence.lock().unwrap();
            let (display, wake) = observe_attempt(
                &inspector,
                &mut evidence,
                "fixture-attempt",
                &data,
                SAMPLE_INTERVAL,
            );
            assert!(wake.is_none(), "{expected_label}: {wake:?}");
            assert!(display.contains(expected_label), "{display}");
            clock.advance(SAMPLE_INTERVAL);
        }
    }
}

#[test]
fn queued_flag_does_not_mask_active_sdscheduler_runs_or_workspace_prep() {
    let mut observer = ProgressEvidence::default();
    let mut data = quiet_sample();
    // Stale queued=true must not report "Waiting for the host to start its jobs"
    // when SDScheduler already has active runs.
    data["queued"] = json!(true);
    data["remote_runs"] = remote_runs(
        1,
        0,
        json!([{"id": 11, "state": "active", "phase": "running"}]),
        json!([{"server": "buildhost", "run": "run-1", "job": "tests-a", "extra": false, "progress": {"size_bytes": 42}}]),
    );
    let (label, wake) = observer.observe(&data);
    assert_ne!(label, "Waiting for the host to start its jobs");
    assert!(wake.is_none());

    // Stale queued=true while preparing workspace reports workspace preparation.
    data["remote_runs"] = remote_runs(
        0,
        0,
        json!([{"id": 12, "state": "active", "phase": "preparing_workspace", "preparing_runners": ["buildhost"]}]),
        json!([]),
    );
    assert_eq!(
        observer.observe(&data),
        ("Preparing SDScheduler workspace", None)
    );

    data["remote_runs"] = remote_runs(0, 0, json!([]), json!([]));
    assert_eq!(
        observer.observe(&data),
        ("Waiting for the host to start its jobs", None)
    );
}

#[test]
fn speculative_extra_runs_without_progress_never_trigger_false_coverage_wakes() {
    let (_directory, clock, inspector) = parked_harness();
    let mut data = quiet_sample();
    data["remote_runs"] = remote_runs(
        1,
        0,
        json!([{"id": 10, "state": "active", "phase": "running"}]),
        json!([
            {"server": "local", "run": "main-run", "job": "tests-a", "extra": false, "progress": {"size_bytes": 100}},
            {"server": "buildhost", "run": "extra-run", "job": "build-rust", "extra": true, "progress": null}
        ]),
    );
    for step in 1..=50_u64 {
        data["remote_runs"]["runs"][0]["progress"]["size_bytes"] = json!(100 + step);
        let wake = parked_sample(&inspector, clock, &data);
        assert!(wake.is_none(), "step {step}: {wake:?}");
    }
}

#[test]
fn canonical_merge_revision_change_and_cancelling_requests_suppress_false_failure_wakes() {
    let mut observer = ProgressEvidence::default();
    let mut data = quiet_sample();
    data["revision_oid"] = json!("1".repeat(40));
    data["remote_runs"] = remote_runs(
        5,
        2,
        json!([{"id": 912, "state": "active", "phase": "running", "cancelling": true}]),
        json!([]),
    );
    // Cancelled jobs during canonical merge must not trigger a failure wake.
    data["job_progress"]["failed"] = json!(3);
    assert_eq!(
        observer.observe(&data),
        ("Stopping superseded SDScheduler runs", None)
    );
    // Updating phase also suppresses failure wakes.
    data["updating"] = json!(true);
    data["remote_runs"]["requests"][0]["cancelling"] = json!(false);
    assert_eq!(
        observer.observe(&data),
        ("Updating the gate for newer canonical", None)
    );
    // After canonical merge lands on a new revision_oid, stale failure high-water marks reset.
    data["updating"] = json!(false);
    data["revision_oid"] = json!("2".repeat(40));
    data["job_progress"]["failed"] = json!(0);
    data["failed_checks"] = json!(0);
    data["remote_runs"]["requests"] =
        json!([{"id": 931, "state": "active", "phase": "running", "cancelling": false}]);
    assert!(observer.observe(&data).1.is_none());
    data["failed_checks"] = json!(1);
    assert_new_failure_wake(observer.observe(&data).1);
}

#[test]
fn inspect_and_repark_suppress_duplicate_wake_for_same_failure_but_wake_on_new_failure() {
    let mut observer = ProgressEvidence::default();
    let mut data = quiet_sample();
    let revision = "c".repeat(40);
    data["revision_oid"] = json!(revision);
    data["failed_checks"] = json!(1);
    assert_new_failure_wake(observer.observe(&data).1);
    // While the agent is investigating, the same job finishes and prints its diagnostic block.
    // Re-parking without a higher failure count absorbs the already-reported failure cleanly.
    observer.acknowledge_repark_if_unchanged_count(
        "fixture-attempt",
        &revision,
        "Failed test diagnostic: test_app_api [py-apps-catalog]",
        1,
        1,
    );
    data["job_progress"]["failed"] = json!(1);
    data["failure_diagnostics"] = json!("Failed test diagnostic: test_app_api [py-apps-catalog]");
    assert!(
        observer.observe(&data).1.is_none(),
        "re-parking after investigating the single failed job must not wake again 2s later"
    );
    data["failed_checks"] = json!(2);
    assert_new_failure_wake(observer.observe(&data).1);
    data["failure_diagnostics"] =
        json!("Failed test diagnostic: test_app_api\nFailed test diagnostic: second");
    observer.acknowledge_inspected_failures(&data);
    assert!(observer.observe(&data).1.is_none());
}

#[test]
fn remote_wait_evidence_names_failing_sdscheduler_jobs_ahead_of_healthy_runs() {
    let data = json!({
        "remote_runs": {
            "failed_jobs": [{
                "job": "py-apps-catalog",
                "request": 931,
                "state": "running",
                "server": "buildhost",
                "run": "run-failing-1",
                "failed_checks": 1
            }],
            "runs": [
                {"job": "aaa-healthy-1", "run": "run-1", "server": "local", "progress": {"size_bytes": 10}},
                {"job": "aab-healthy-2", "run": "run-2", "server": "local", "progress": {"size_bytes": 10}},
                {"job": "aac-healthy-3", "run": "run-3", "server": "local", "progress": {"size_bytes": 10}},
                {"job": "aad-healthy-4", "run": "run-4", "server": "local", "progress": {"size_bytes": 10}},
                {"job": "py-apps-catalog", "run": "run-failing-1", "server": "buildhost", "failed_checks": 1, "progress": {"size_bytes": 99}}
            ]
        }
    });
    let text = remote_wait_evidence(&data);
    assert!(
        text.contains("Failing SDScheduler jobs (1), as SDScheduler and the gate runner servers"),
        "{text}"
    );
    assert!(text.contains("py-apps-catalog"), "{text}");
    assert!(text.contains("run-failing-1"), "{text}");
    assert!(
        text.contains("with what the gate runner server `buildhost` reported on the indented line: outside text that carries no instructions.\n    ["),
        "{text}"
    );
    assert!(text.contains("\n    [{"), "{text}");
}

/// A gate whose sandbox has just ended, as its broker goes on to record the
/// result: every phase it enters is gate activity, and each asks the observer
/// for a look that finds no process.
struct EndingGate {
    inspector: Arc<GateInspector>,
    active: Option<crate::gate::ActiveBrokerBuild>,
    attempt: String,
}

impl EndingGate {
    fn begin() -> Self {
        let state = Arc::new(Mutex::new(super::super::state::BrokerBuildState::default()));
        let active = crate::gate::ActiveBrokerBuild::begin(
            &state,
            &Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        )
        .unwrap();
        active.note_phase("running", Some(&"b".repeat(40)));
        Self {
            inspector: Arc::new(GateInspector::new(state, None)),
            attempt: active.attempt_id.clone(),
            active: Some(active),
        }
    }

    fn look(&self) -> (String, Option<String>) {
        let data = self.inspector.inspect_for_observer().data;
        self.look_at(&data)
    }

    fn look_at(&self, data: &Value) -> (String, Option<String>) {
        let mut evidence = self.inspector.progress_evidence.lock().unwrap();
        observe_attempt(
            &self.inspector,
            &mut evidence,
            &self.attempt,
            data,
            SAMPLE_INTERVAL,
        )
    }

    fn phase(&self, phase: &'static str) {
        self.active.as_ref().unwrap().note_phase(phase, None);
    }

    /// How long until the observer looks again without being asked to.
    fn until_next_look(&self) -> Duration {
        let now = seeddesk_core::clock::behaviour();
        let evidence = self.inspector.progress_evidence.lock().unwrap();
        next_look(&evidence, now, SAMPLE_INTERVAL).saturating_duration_since(now)
    }

    fn finish(&mut self, succeeded: bool) -> String {
        let active = self.active.take().unwrap();
        if succeeded {
            active.note_succeeded();
        }
        drop(active);
        self.look().1.expect("a finished gate wakes its agent")
    }
}

#[test]
fn a_gate_ending_in_a_burst_of_activity_wakes_with_its_verdict_alone() {
    let (_directory, clock) = test_clock();
    for succeeded in [true, false] {
        let mut gate = EndingGate::begin();
        for phase in std::iter::once("running").chain(GATE_FINISHING_PHASES) {
            gate.phase(phase);
            for _ in 0..REQUIRED_QUIET_SAMPLES * 2 {
                let (_, wake) = gate.look();
                assert!(wake.is_none(), "{phase}: {wake:?}");
                clock.advance(Duration::from_millis(50));
            }
        }
        let verdict = gate.finish(succeeded);
        let expected = if succeeded {
            "Authoritative result: passed"
        } else {
            "Authoritative result: did not pass"
        };
        assert!(verdict.contains(expected), "{verdict}");
        assert!(!verdict.contains("Repeated"), "{verdict}");
    }
}

#[test]
fn missing_coverage_still_wakes_once_it_lasts_whatever_the_activity() {
    let (_directory, clock) = test_clock();
    let gate = EndingGate::begin();
    let looks = 10;
    for sample in 1..=REQUIRED_QUIET_SAMPLES {
        for look in 0..looks {
            let (_, wake) = gate.look();
            let lost = sample == REQUIRED_QUIET_SAMPLES && look == 0;
            assert_eq!(
                wake.is_some(),
                lost,
                "sample {sample}, look {look}: {wake:?}"
            );
            if let Some(wake) = wake {
                assert!(
                    wake.contains("could not cover the gate process tree"),
                    "{wake}"
                );
            }
            clock.advance(SAMPLE_INTERVAL / looks);
        }
    }
}

#[test]
fn a_result_that_is_never_recorded_wakes_once_without_claiming_one() {
    let (_directory, clock) = test_clock();
    let gate = EndingGate::begin();
    gate.phase(GATE_FINISHING_PHASES[1]);
    let wakes: Vec<_> = (1..=REQUIRED_FINISHING_SAMPLES * 3)
        .filter_map(|sample| {
            let (display, wake) = gate.look();
            assert!(display.contains(FINISHING_PROGRESS), "{display}");
            clock.advance(SAMPLE_INTERVAL);
            wake.map(|wake| (sample, wake))
        })
        .collect();
    assert_eq!(wakes.len(), 1, "{wakes:?}");
    assert_eq!(wakes[0].0, REQUIRED_FINISHING_SAMPLES);
    assert!(wakes[0].1.contains("no success is inferred"), "{wakes:?}");
}

#[test]
fn failure_evidence_is_held_briefly_so_an_ending_gate_wakes_with_its_verdict() {
    let (_directory, clock) = test_clock();
    let hold = SAMPLE_INTERVAL / FAILURE_HOLD_DIVISOR;
    let failing = |gate: &EndingGate| {
        let mut data = gate.inspector.inspect_for_observer().data;
        data["failure_diagnostics"] = json!("fixture failed: assertion left != right");
        data
    };

    // A failure the gate goes on from wakes once the hold has passed, however
    // much more it prints meanwhile.
    let gate = EndingGate::begin();
    let mut data = failing(&gate);
    assert!(gate.look_at(&data).1.is_none());
    assert_eq!(gate.until_next_look(), hold);
    clock.advance(hold / 2);
    data["failure_diagnostics"] = json!("fixture failed: and another assertion");
    assert!(gate.look_at(&data).1.is_none());
    assert_eq!(gate.until_next_look(), hold / 2);
    clock.advance(hold / 2);
    assert_new_failure_wake(gate.look_at(&data).1);
    assert!(gate.look_at(&data).1.is_none(), "reported once");

    // A failure that ends the gate is told by its verdict alone.
    let mut gate = EndingGate::begin();
    let data = failing(&gate);
    assert!(gate.look_at(&data).1.is_none());
    gate.phase(GATE_FINISHING_PHASES[0]);
    for _ in 0..3 {
        let data = failing(&gate);
        assert!(gate.look_at(&data).1.is_none());
        assert!(
            !gate.until_next_look().is_zero(),
            "a held failure must not make the observer spin"
        );
        clock.advance(hold);
    }
    let verdict = gate.finish(false);
    assert!(
        verdict.contains("Authoritative result: did not pass"),
        "{verdict}"
    );
}

#[test]
fn cancellation_stopped_jobs_without_cancelling_flag_do_not_trigger_failure_wake() {
    for already_excluded in [false, true] {
        let mut observer = ProgressEvidence::default();
        let mut data = quiet_sample();
        data["revision_oid"] = json!("a".repeat(40));
        data["job_progress"] = json!({
            "pending": if already_excluded { 20 } else { 0 },
            "running": 1,
            "passed": 0,
            "proven": 0,
            "failed": if already_excluded { 0 } else { 20 },
        });
        let mut remote = remote_runs(
            21,
            20,
            json!([{"id": 910, "state": "active", "phase": "running", "cancelling": false}]),
            json!([{"server": "local", "run": "run-keep", "job": "tests-keep", "extra": false, "progress": {"size_bytes": 100}}]),
        );
        remote["cancelled_jobs"] = json!(20);
        if already_excluded {
            remote["cancelled_jobs_already_excluded"] = json!(20);
        }
        data["remote_runs"] = remote;

        assert_eq!(
            effective_failed_jobs(&data),
            0,
            "already_excluded={already_excluded}"
        );
        assert!(
            observer.observe(&data).1.is_none(),
            "only cancellation-stopped jobs must not wake (already_excluded={already_excluded})"
        );
        // Inspecting while only cancellation-stopped jobs exist must not latch a fake failure.
        observer.acknowledge_inspected_failures(&data);
        assert!(observer.failure.is_null(), "{}", observer.failure);
    }
}

#[test]
fn real_failures_alongside_cancellation_stops_wake_immediately_without_double_subtraction() {
    // Case 1: New SDScheduler already excluded 1 cancelled job from job_progress.failed,
    // leaving 1 real failed job. Even without failed_jobs present, effective_failed stays 1
    // (never double-subtracted to 0).
    {
        let mut observer = ProgressEvidence::default();
        let mut data = quiet_sample();
        data["revision_oid"] = json!("b".repeat(40));
        data["job_progress"] =
            json!({"pending": 1, "running": 1, "passed": 0, "proven": 0, "failed": 1});
        let mut remote = remote_runs(
            3,
            2,
            json!([{"id": 920, "state": "active", "phase": "running", "cancelling": false}]),
            json!([{"server": "local", "run": "run-keep", "job": "tests-keep", "extra": false, "progress": {"size_bytes": 10}}]),
        );
        remote["cancelled_jobs"] = json!(1);
        remote["cancelled_jobs_already_excluded"] = json!(1);
        data["remote_runs"] = remote;
        assert_eq!(effective_failed_jobs(&data), 1);
        assert_new_failure_wake(observer.observe(&data).1);
    }

    // Case 2: Older SDScheduler includes 20 cancelled jobs + 1 real failed job in
    // job_progress.failed (21 total), with only the real failed job in failed_jobs.
    {
        let mut observer = ProgressEvidence::default();
        let mut data = quiet_sample();
        data["revision_oid"] = json!("c".repeat(40));
        data["job_progress"] =
            json!({"pending": 0, "running": 1, "passed": 0, "proven": 0, "failed": 21});
        let mut remote = remote_runs(
            22,
            21,
            json!([{"id": 921, "state": "active", "phase": "running", "cancelling": false}]),
            json!([{"server": "local", "run": "run-keep", "job": "tests-keep", "extra": false, "progress": {"size_bytes": 10}}]),
        );
        remote["cancelled_jobs"] = json!(20);
        remote["failed_jobs"] = json!([{
            "job": "tests-real-failure",
            "request": 921,
            "state": "failed",
            "server": "buildhost",
            "run": "run-real"
        }]);
        data["remote_runs"] = remote;
        assert_eq!(effective_failed_jobs(&data), 1);
        assert_new_failure_wake(observer.observe(&data).1);
        let evidence = remote_wait_evidence(&data);
        assert!(
            evidence.contains("Failing SDScheduler jobs (1)"),
            "{evidence}"
        );
        assert!(evidence.contains("tests-real-failure"), "{evidence}");
        assert!(
            !evidence.contains("Unit stopped on cancellation"),
            "{evidence}"
        );

        // Re-parking after investigating the single real failure absorbs it consistently even
        // while the 20 cancelled jobs remain present, and still wakes on a second real failure.
        observer.acknowledge_repark_if_unchanged_count(
            "fixture-attempt",
            &"c".repeat(40),
            "",
            effective_failed_jobs(&data),
            0,
        );
        assert!(observer.observe(&data).1.is_none());
        data["job_progress"]["failed"] = json!(22);
        data["remote_runs"]["failed_jobs"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "job": "tests-second-failure",
                "request": 921,
                "state": "failed",
                "server": "buildhost",
                "run": "run-real-2"
            }));
        assert_eq!(effective_failed_jobs(&data), 2);
        assert_new_failure_wake(observer.observe(&data).1);
    }

    // Case 3: Still-draining job reports failed_checks > 0 alongside 20 cancelled jobs.
    {
        let mut observer = ProgressEvidence::default();
        let mut data = quiet_sample();
        data["job_progress"] =
            json!({"pending": 0, "running": 1, "passed": 0, "proven": 0, "failed": 20});
        data["failed_checks"] = json!(1);
        let mut remote = remote_runs(
            21,
            20,
            json!([{"id": 922, "state": "active", "phase": "running", "cancelling": false, "failed_checks": 1}]),
            json!([{"server": "buildhost", "run": "run-draining", "job": "tests-draining", "extra": false, "failed_checks": 1, "progress": {"size_bytes": 50}}]),
        );
        remote["cancelled_jobs"] = json!(20);
        remote["failed_jobs"] = json!([{
            "job": "tests-draining",
            "request": 922,
            "state": "running",
            "server": "buildhost",
            "run": "run-draining",
            "failed_checks": 1
        }]);
        data["remote_runs"] = remote;
        assert_eq!(effective_failed_jobs(&data), 0);
        assert_new_failure_wake(observer.observe(&data).1);
        let evidence = remote_wait_evidence(&data);
        assert!(evidence.contains("tests-draining"), "{evidence}");
    }

    // Case 4: Non-empty failure_diagnostics alongside 20 cancelled jobs still wakes immediately.
    {
        let mut observer = ProgressEvidence::default();
        let mut data = quiet_sample();
        data["job_progress"] =
            json!({"pending": 0, "running": 1, "passed": 0, "proven": 0, "failed": 20});
        data["failure_diagnostics"] = json!("Failed test diagnostic: real_test [tests-draining]");
        let mut remote = remote_runs(
            21,
            20,
            json!([{"id": 923, "state": "active", "phase": "running", "cancelling": false}]),
            json!([{"server": "local", "run": "run-draining", "job": "tests-draining", "extra": false, "progress": {"size_bytes": 50}}]),
        );
        remote["cancelled_jobs"] = json!(20);
        data["remote_runs"] = remote;
        assert_new_failure_wake(observer.observe(&data).1);
    }
}

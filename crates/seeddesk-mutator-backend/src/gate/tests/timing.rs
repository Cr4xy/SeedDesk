use super::*;
use crate::gate::timing::{monotonic_ns, record_client, Outcome};

#[test]
fn failed_build_records_only_stages_that_ran_and_never_a_successful_duration() {
    let (_temporary, repository) = test_repository();
    commit_repo_file(
        &repository,
        "Makefile",
        "check:\n\t@exit 7\n",
        "failing fixture",
    );
    let workspace = ChatWorkspace::create(&repository, 1770).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 1770).unwrap();
    let (status, _, _) = run_broker_acceptance(&broker);
    assert!(!std::process::ExitStatus::from_raw(status).success());
    drop(broker);
    let timing = read_latest_broker_timing(&workspace);
    assert_eq!(timing["outcome"], "failed");
    let stages = &timing["stages"];
    assert_eq!(stages["sandbox_execution"]["outcome"], "failed");
    assert_eq!(stages["proof_persistence"]["outcome"], "skipped");
    assert_eq!(stages["validation"]["start_ns"], serde_json::Value::Null);
    assert!(
        stages["preparation"]["end_ns"].as_u64().unwrap()
            <= stages["sandbox_setup"]["start_ns"].as_u64().unwrap()
    );
    assert!(!workspace.build_proof_path.exists());
}

#[test]
fn admission_wait_is_separate_from_profile_work_and_creates_no_acceptance() {
    let (_temporary, repository) = test_repository();
    let scripts = repository.join("scripts");
    for (name, contents) in [
        (
            "build-timing.sh",
            include_str!("../../../../../scripts/build-timing.sh"),
        ),
        (
            "build_timing.py",
            include_str!("../../../../../scripts/build_timing.py"),
        ),
        (
            "atomic_file.py",
            include_str!("../../../../../scripts/atomic_file.py"),
        ),
        (
            "test-all-profile.sh",
            include_str!("../../../../../scripts/test-all-profile.sh"),
        ),
        ("test-all.sh", "#!/bin/sh\nset -eu\n"),
    ] {
        write_executable_script(&scripts.join(name), contents);
    }
    seeddesk_atomic_file::write(
        repository.join("Makefile"),
        "test-all-profile:\n\t@./scripts/test-all-profile.sh\n",
    )
    .unwrap();
    run_git(&repository, &["add", "Makefile", "scripts"]);
    run_git(
        &repository,
        &["commit", "-q", "-m", "bounded queued profile fixture"],
    );
    let workspace = ChatWorkspace::create(&repository, 1771).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 1771).unwrap();
    // Hold an earlier connection in authentication, before any gate starts.
    // Active duplicate gates are refused; only admission has a queue now.
    let fixture_budget = TEST_LOADED_PROCESS_DEADLINE.saturating_mul(3);
    let client_budget = fixture_budget.saturating_mul(2);
    let mut first = UnixStream::connect(&broker.access().socket_path).unwrap();
    first.set_read_timeout(Some(client_budget)).unwrap();
    let access = broker.access().clone();
    let client_root = workspace.path.clone();
    let (ready, connected) = crate::events::mpsc::channel();
    let second = thread::spawn(move || {
        let start = monotonic_ns();
        let mut stream = UnixStream::connect(&access.socket_path).unwrap();
        let connection = monotonic_ns();
        stream.set_read_timeout(Some(client_budget)).unwrap();
        stream
            .write_all(&build_broker_request(
                &access.credential,
                BuildRequestKind::TestAllProfile(TestAllProfileMode::Light),
            ))
            .unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        ready.send(()).unwrap();
        let mut identity = None;
        let status = crate::gate::protocol::relay_build_frames_observed(
            &mut stream,
            Vec::new(),
            Vec::new(),
            &mut identity,
            &mut false,
        )
        .unwrap();
        let end = monotonic_ns();
        assert!(std::process::ExitStatus::from_raw(status).success());
        let identity = identity.unwrap();
        record_client(
            &client_root,
            &identity,
            start,
            connection,
            end,
            Outcome::Succeeded,
        );
        (start, end, identity)
    });
    connected
        .recv_timeout(TEST_LOADED_PROCESS_DEADLINE)
        .unwrap();
    // The later connection is in; the earlier one now ends its
    // authentication, which is what the later one's admission waits behind.
    let released = monotonic_ns();
    first.write_all(b"invalid request\n").unwrap();
    first.shutdown(std::net::Shutdown::Write).unwrap();
    assert!(relay_build_frames(&mut first, Vec::new(), Vec::new()).is_err());
    let (start, end, identity) = second.join().unwrap();
    assert!(
        identity.admitted_ns >= released,
        "the later connection was taken as admitted before the earlier one let it in"
    );
    drop(broker);
    let timing = read_latest_broker_timing(&workspace);
    assert_eq!(timing["identity"]["attempt"], identity.attempt);
    assert_eq!(timing["outcome"], "succeeded");
    assert_eq!(timing["stages"]["proof_persistence"]["outcome"], "skipped");
    assert!(timing["stages"].get("duration_history").is_none());
    assert_eq!(timing["stages"]["validation"]["outcome"], "skipped");
    assert!(!workspace.build_proof_path.exists());
    let script: serde_json::Value = serde_json::from_slice(
        &fs::read(
            workspace
                .path
                .join(".artifacts/build-timings/latest-script.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(script["attempt"], identity.attempt);
    let gate_start = script["stages"]["gate"]["start_ns"].as_u64().unwrap();
    let gate_end = script["stages"]["gate"]["end_ns"].as_u64().unwrap();
    assert!(identity.admitted_ns <= gate_start && gate_start <= gate_end && gate_end <= end);
    eprintln!(
        "BUILD_TIMING_FIXTURE {}",
        serde_json::json!({
            "client_seconds": (end - start) as f64 / 1e9,
            "queue_connect_seconds": (identity.admitted_ns - start) as f64 / 1e9,
            "gate_seconds": (gate_end - gate_start) as f64 / 1e9,
            "active_outside_gate_seconds": ((gate_start - identity.admitted_ns) + (end - gate_end)) as f64 / 1e9,
            "workload": "mock profile queued behind the authentication of an earlier rejected connection, empty gate",
            "provenance": timing["provenance_at_start"],
            "fixture_targets_initially_absent": true,
            "not_a_repository_gate_or_speed_comparison": true,
        })
    );
}

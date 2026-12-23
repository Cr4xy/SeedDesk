use super::*;

const FAKE_EXAMPLE_APP_OUTPUTS: &str = r#"mkdir -p target/release target/seeddesk-app-preview-catalog/seeddesk-app-catalog
printf app >target/release/seeddesk-app-example-app # atomic-write: exempt read after the fixture gate exits
chmod 0500 target/release/seeddesk-app-example-app
printf '{"schema":CATALOG_SCHEMA,"build_id":"fixture","applications":[]}' >target/seeddesk-app-preview-catalog/seeddesk-app-catalog/catalog.json # atomic-write: exempt read after the fixture gate exits"#;

#[track_caller]
fn install_fake_example_app_gate(
    repository: &Path,
    preamble: &str,
    epilogue: &str,
    makefile: &str,
    commit_message: &str,
) {
    let mut script = String::from("#!/bin/sh\nset -eu\n");
    if !preamble.is_empty() {
        script.push_str(preamble);
        script.push('\n');
    }
    script.push_str(FAKE_EXAMPLE_APP_OUTPUTS);
    script.push('\n');
    if !epilogue.is_empty() {
        script.push_str(epilogue);
        script.push('\n');
    }
    install_fake_gate_script(
        repository,
        "fake-app-build.sh",
        &script,
        makefile,
        commit_message,
    );
}

struct RefreshGateFixture {
    _temporary: TempDir,
    workspace: ChatWorkspace,
    head: String,
    broker: ChatBuildBroker,
    inspector: Arc<crate::gate::GateInspector>,
    client: thread::JoinHandle<(i32, Vec<u8>, Vec<u8>)>,
    deadline: Instant,
    attempt: String,
    canonical_head: String,
}

#[track_caller]
fn start_refresh_gate(chat_id: u64, mode: &str, create_chat_store: bool) -> RefreshGateFixture {
    let (temporary, repository) = test_repository();
    seeddesk_atomic_file::write(repository.join("refresh-gate.py"), REFRESH_STAND_IN).unwrap();
    seeddesk_atomic_file::write(
        repository.join("Makefile"),
        format!("check:\n\t@python3 -B refresh-gate.py {mode}\n"),
    )
    .unwrap();
    run_git(&repository, &["add", "Makefile", "refresh-gate.py"]);
    run_git(&repository, &["commit", "-q", "-m", "refresh fixture"]);
    let workspace = ChatWorkspace::create(&repository, chat_id).unwrap();
    let head = commit_repo_file(&workspace.path, "README.md", "the chat's notes\n", "notes");
    if create_chat_store {
        let shared =
            crate::shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
        fs::create_dir_all(shared.join("mutator-chats")).unwrap();
    }
    let broker = ChatBuildBroker::start(&workspace, chat_id).unwrap();
    let inspector = broker.vm_gateway().gate_inspector.clone().unwrap();
    let client = spawn_broker_client(
        &broker,
        AuthenticatedBuildRequest::plain(BuildRequestKind::Acceptance),
    );
    let deadline =
        seeddesk_test_seal::hang_guard::deadline(test_budget(TEST_LOADED_PROCESS_DEADLINE));
    let attempt = started_attempt(&inspector, deadline, "refresh-gate-ready");
    let canonical_head = commit_repo_file(
        &repository,
        "canonical.txt",
        "landed\n",
        "canonical lands while the gate runs",
    );
    RefreshGateFixture {
        _temporary: temporary,
        workspace,
        head,
        broker,
        inspector,
        client,
        deadline,
        attempt,
        canonical_head,
    }
}

fn started_attempt(
    inspector: &crate::gate::GateInspector,
    deadline: std::time::Instant,
    ready: &str,
) -> String {
    let inspect = || inspector.inspect(&crate::gate::GateInspectionRequest::PROCESSES);
    let mut attempt = None;
    await_gate_activity(
        deadline,
        || {
            let evidence = inspect();
            if evidence.data["output_tail"]
                .as_str()
                .is_some_and(|tail| tail.contains(ready))
            {
                attempt = Some(evidence.data["attempt_id"].as_str().unwrap().to_owned());
            }
            attempt.is_some()
        },
        || format!("the stand-in gate did not start: {}", inspect().data),
    );
    attempt.unwrap()
}

#[test]
fn parking_broker_keeps_flake_and_authoritative_gates_after_client_exit_and_preserves_each_result()
{
    use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
    for kind in [BuildRequestKind::Acceptance, BuildRequestKind::FlakeGate] {
        for outcome in ["success", "failure", "mixed", "cancel", "host"] {
            let (_temporary, repository) = test_repository();
            install_fake_example_app_gate(
                &repository,
                r#"mkdir -p target
mkfifo target/parking-release
echo parking-gate-ready
release=$(cat target/parking-release)
if [ "$release" = mixed ]; then echo "FAILED: tests-device could not run here: capability fixture-device is broken. Other jobs continue."; echo "FAILED: parking-fixture-failed"; exit 1; fi
if [ "$release" = failure ]; then echo parking-fixture-failed >&2; exit 9; fi
if [ "$release" = host ]; then echo "SeedDesk host unusable: fixture disk exhausted" >&2; exit 78; fi"#,
                "echo parking-fixture-completed",
                "check flake-gate:\n\t./fake-app-build.sh\n",
                "parked gate fixture",
            );
            let workspace = ChatWorkspace::create(&repository, 1876).unwrap();
            commit_example_app_change(&workspace);
            let broker = ChatBuildBroker::start(&workspace, 1876).unwrap();
            let inspector = broker.vm_gateway().gate_inspector.clone().unwrap();
            let client = send_broker_request(&broker, kind, None);
            let deadline =
                seeddesk_test_seal::hang_guard::deadline(test_budget(TEST_LOADED_PROCESS_DEADLINE));
            let attempt = started_attempt(&inspector, deadline, "parking-gate-ready");
            let (request, tool) = request_park_adoption(&inspector, &attempt, deadline);
            assert_eq!(request.flake_gate, kind == BuildRequestKind::FlakeGate);
            inspector.adopt(&request).unwrap();
            // The provider's entire tool tree, including the make check client,
            // disappears in production once the turn that parked is over.
            drop(client);
            request
                .reply
                .try_send(VmPortalReply::new(
                    VmPortalOutcome::Ok,
                    "parked",
                    serde_json::json!({}),
                ))
                .unwrap();
            assert_eq!(tool.join().unwrap().outcome, VmPortalOutcome::Ok);
            assert!(broker.build_in_progress());
            assert_eq!(
                inspector
                    .inspect(&crate::gate::GateInspectionRequest::default())
                    .data["broker_owns_wait"],
                true
            );
            if outcome == "cancel" {
                assert_eq!(
                    inspector.cancel(&"f".repeat(32)).outcome,
                    VmPortalOutcome::Refused
                );
                assert_eq!(inspector.cancel(&attempt).outcome, VmPortalOutcome::Ok);
            } else {
                // The fixture reads its FIFO to the end, so it sees the
                // whole release and never a name without its content (flake
                // hunt report #0017).
                release_stand_in_gate(&workspace.path.join("target/parking-release"), outcome);
            }
            wait_broker_idle_with(&broker, deadline, || {
                format!(
                    "parked gate failed to clean up: {}",
                    inspector
                        .inspect(&crate::gate::GateInspectionRequest::PROCESSES)
                        .data
                )
            });
            let end = inspector.completion(&attempt).unwrap();
            assert_eq!(end.succeeded, outcome == "success", "{outcome}: {end:?}");
            assert_eq!(
                broker.build_state().attestation.is_some(),
                outcome == "success" && kind == BuildRequestKind::Acceptance
            );
            // Resumed-agent wake contract: failures hand over evidence to read, while passes report
            // the verdict (plus the person's offer for acceptance) and intentionally omit the
            // gate's redundant closing output.
            let wake = crate::gate::parking::completion_wake(&end);
            assert_eq!(end.host_unusable, outcome == "host");
            if kind == BuildRequestKind::FlakeGate {
                assert!(end.flake_gate);
                assert!(wake.contains("Flake Gate"), "{wake}");
                assert!(!wake.contains("Authoritative result: passed"), "{wake}");
                if outcome == "success" {
                    assert!(wake.contains("Run make check next"), "{wake}");
                }
            } else if outcome == "host" {
                assert!(wake.contains("host unusable"), "{wake}");
                assert!(!wake.contains("did not pass"), "{wake}");
                let shared =
                    shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
                assert!(seeddesk_workflow::check_history::read_records(&shared)
                    .unwrap()
                    .is_empty());
            } else if outcome == "failure" || outcome == "mixed" {
                assert!(end.output_tail.contains("parking-fixture-failed"));
                assert!(wake.contains("did not pass"), "{wake}");
                assert!(wake.contains("parking-fixture-failed"), "{wake}");
            } else if outcome == "success" {
                assert!(end.output_tail.contains("parking-fixture-completed"));
                assert!(wake.contains("Authoritative result: passed"), "{wake}");
                assert!(!wake.contains("parking-fixture-completed"), "{wake}");
                let (verdict, offer) = wake
                    .split_once('\n')
                    .unwrap_or_else(|| panic!("a passed acceptance names its offer: {wake}"));
                assert!(verdict.ends_with("Cleanup has finished."), "{wake}");
                assert!(offer.starts_with("This chat now offers, for "), "{wake}");
                assert!(offer.contains("Try this version"), "{wake}");
            }
            // Parking reaped the client, and with it any file its output was
            // redirected into. The broker's retained log goes on receiving what
            // the gate prints afterwards and closes with this attempt's result.
            let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
            let log = read_gate_log(&workspace, &attempt);
            assert!(log.contains("parking-gate-ready"), "{log}");
            let printed_after_parking = match outcome {
                "success" => "parking-fixture-completed",
                "failure" | "mixed" => "parking-fixture-failed",
                _ => "parking-gate-ready",
            };
            assert!(log.contains(printed_after_parking), "{outcome}: {log}");
            let footer = read_gate_log_footer(&log, outcome);
            let expected = match outcome {
                "success" => "passed",
                "failure" | "mixed" => "failed",
                "host" => "host_unusable",
                _ => "cancelled",
            };
            assert_eq!(footer["result"], expected, "{outcome}: {footer}");
            // The resumed agent is pointed at that log, since its own copy of the
            // output went with the reaped client.
            assert_eq!(
                retained_gate_log(&shared, &workspace.identity, &attempt),
                Some(agent_gate_log_path(
                    &shared,
                    &gate_log_name(&workspace.identity, &attempt)
                ))
            );
        }
    }
}

/// Guards unattended gate recovery after a restart leaves no verdict: runs with no client, prevents
/// overlapping gates for the chat, and records its verdict where parked gates read it.
#[test]
fn an_unattended_gate_runs_without_a_client_and_records_its_own_verdict() {
    for kind in [BuildRequestKind::Acceptance, BuildRequestKind::FlakeGate] {
        let (_temporary, repository) = test_repository();
        install_fake_example_app_gate(
            &repository,
            r#"mkdir -p target
mkfifo target/unattended-release
echo unattended-gate-ready
cat target/unattended-release >/dev/null"#,
            "echo unattended-fixture-completed",
            "check flake-gate:\n\t./fake-app-build.sh\n",
            "unattended gate fixture",
        );
        let workspace = ChatWorkspace::create(&repository, 1877).unwrap();
        commit_example_app_change(&workspace);
        let broker = ChatBuildBroker::start(&workspace, 1877).unwrap();
        let inspector = broker.vm_gateway().gate_inspector.clone().unwrap();
        assert!(broker
            .start_unattended(AuthenticatedBuildRequest::plain(BuildRequestKind::VmLab {
                fault_twins: false
            }))
            .is_err());
        let attempt = broker
            .start_unattended(AuthenticatedBuildRequest::plain(kind))
            .unwrap();
        assert_eq!(broker.active_gate().unwrap().attempt_id, attempt);
        assert_eq!(
            inspector
                .inspect(&crate::gate::GateInspectionRequest::default())
                .data["broker_owns_wait"],
            true
        );
        let deadline =
            seeddesk_test_seal::hang_guard::deadline(test_budget(TEST_LOADED_PROCESS_DEADLINE));
        started_attempt(&inspector, deadline, "unattended-gate-ready");
        // One gate per chat, whoever asks for the second.
        assert!(broker
            .start_unattended(AuthenticatedBuildRequest::plain(kind))
            .is_err());
        let mut client = send_broker_request(&broker, kind, None);
        let mut refusal = Vec::new();
        client.read_to_end(&mut refusal).unwrap();
        assert!(
            String::from_utf8_lossy(&refusal).contains("A gate is already running"),
            "{}",
            String::from_utf8_lossy(&refusal)
        );
        assert_eq!(broker.active_gate().unwrap().attempt_id, attempt);
        release_stand_in_gate(&workspace.path.join("target/unattended-release"), "success");
        wait_broker_idle_with(&broker, deadline, || {
            format!(
                "unattended gate failed to finish: {}",
                inspector
                    .inspect(&crate::gate::GateInspectionRequest::PROCESSES)
                    .data
            )
        });
        let end = inspector.completion(&attempt).unwrap();
        assert!(end.succeeded, "{end:?}");
        assert_eq!(end.flake_gate, kind == BuildRequestKind::FlakeGate);
        assert_eq!(
            broker.build_state().attestation.is_some(),
            kind == BuildRequestKind::Acceptance
        );
        let log = read_gate_log(&workspace, &attempt);
        assert!(log.contains("unattended-fixture-completed"), "{log}");
    }
}

/// Sandbox visibility invariant: sibling chats read a gate's retained log beside the transcripts
/// with no consent card or grant, cannot modify it, and the originating agent is told its path.
#[test]
fn a_gates_retained_output_is_read_from_a_sibling_chat_and_names_its_attempt() {
    let (_temporary, repository) = test_repository();
    install_fake_example_app_gate(
        &repository,
        "",
        "echo retained-gate-line\necho retained-gate-warning >&2",
        "check:\n\t./fake-app-build.sh\n",
        "add fake app build",
    );
    let workspace = ChatWorkspace::create(&repository, 1931).unwrap();
    let head = commit_example_app_change(&workspace);

    let broker = ChatBuildBroker::start(&workspace, 1931).unwrap();
    let (raw_status, stdout, stderr) = run_broker_acceptance(&broker);
    assert_broker_success(raw_status, &stdout, &stderr);
    let stdout = String::from_utf8_lossy(&stdout).into_owned();
    // The log is closed once the attempt retires, just after its client was
    // answered.
    wait_broker_idle(&broker, "the gate did not retire");
    let attempt = broker
        .build_state()
        .last_finished
        .as_ref()
        .unwrap()
        .attempt_id
        .clone();
    drop(broker);
    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    let name = gate_log_name(&workspace.identity, &attempt);
    let agent_path = agent_gate_log_path(&shared, &name);
    assert_eq!(
        latest_gate_log(&shared, &workspace.identity),
        Some(agent_path.clone())
    );
    assert!(
        stdout.contains(&agent_path.display().to_string()),
        "the agent running make check is told where its output is retained: {stdout}"
    );
    assert!(
        stdout.contains(&format!("This chat now offers, for {}", &head[..12]))
            && stdout.contains("Try this version, previewing the application example-app"),
        "an accepted gate closes with what the person is now offered: {stdout}"
    );

    let log = read_gate_log(&workspace, &attempt);
    let lines = log.lines().collect::<Vec<_>>();
    let header = parse_gate_log_marker(lines[0], GATE_LOG_HEADER_MARKER);
    assert_eq!(header["chat"], workspace.identity.as_str());
    assert_eq!(header["attempt"], attempt.as_str());
    assert_eq!(header["commit"], head.as_str());
    assert_eq!(header["gate"], "Authoritative gate");
    assert_eq!(
        header["preview"],
        serde_json::json!({"preview": "registry", "application_ids": ["example-app"]}),
        "the header names what this gate hands over for Try"
    );
    assert_eq!(
        header["offer"]["offer"], "try",
        "the header names what this range is offered once accepted: {header}"
    );
    assert_eq!(header["offer"]["preview"], header["preview"]);
    assert_eq!(header["offer"]["head_oid"], head.as_str());
    assert_eq!(
        header["gate_progress"],
        workspace
            .path
            .join(".artifacts/gate-progress")
            .join(&attempt)
            .display()
            .to_string()
    );
    assert!(log.contains("retained-gate-line\n"), "{log}");
    assert!(log.contains("retained-gate-warning\n"), "{log}");
    assert!(log.contains("This chat now offers, for"), "{log}");
    assert!(
        !log.contains("is retained, read-only for every chat"),
        "the log holds the gate's output, not the broker's pointer to it"
    );
    let footer = parse_gate_log_marker(lines[lines.len() - 1], GATE_LOG_FOOTER_MARKER);
    assert_eq!(footer["result"], "passed");
    assert_eq!(footer["make_exit"], "exit status: 0");

    let sibling = ChatWorkspace::create(&repository, 1932).unwrap();
    assert!(
        run_sandboxed_until_success(
            &sibling,
            "/bin/sh",
            &[
                "-c",
                "grep -q retained-gate-warning \"$SEEDDESK_MUTATOR_CHAT_LOGS/$0\"",
                &name
            ]
        ),
        "a sibling chat reads another chat's gate output beside its transcript"
    );
    assert!(
        !run_sandboxed(
            &sibling,
            "/bin/sh",
            &[
                "-c",
                "printf tampered >> \"$SEEDDESK_MUTATOR_CHAT_LOGS/$0\"", // atomic-write: exempt a write the sandbox must refuse; nothing reads it
                &name
            ]
        ),
        "no chat can change another chat's evidence"
    );
    let directory = shared.join(GATE_LOG_DIRECTORY_NAME);
    assert!(
        !run_sandboxed(
            &sibling,
            "/usr/bin/test",
            &["-e", directory.to_str().unwrap()]
        ),
        "the broker's directory is reachable only through the view"
    );
    assert!(!fs::read_to_string(directory.join(&name))
        .unwrap()
        .contains("tampered"));
}

/// After the sandbox exits, check history records both the gate's job/check summary (with why each
/// job ran) and broker-only metadata (chat, exact commit/base, and outcome).
#[test]
fn a_brokered_attempt_reaches_the_check_history_with_its_failures() {
    let (_temporary, repository) = test_repository();
    install_fake_gate_script(
        &repository,
        "fake-app-build.sh",
        r#"#!/bin/sh
set -eu
directory=".artifacts/gate-progress/$SEEDDESK_GATE_PROGRESS_ATTEMPT"
mkdir -p "$directory"
printf '{"schema":1,"attempt":"%s","scope":"jobs","exit_status":1,"signal":null,"complete":true,"resumed":false,"executed":["app:example-app::tests::passes","app:example-app::tests::fails"],"skipped":0,"unidentified":0,"failures":[{"check":"app:example-app::tests::fails","outcome":"failed","lane":"affected repository application gates","qualification":false,"repetition":null,"changed_in_range":true,"offset_seconds":3.5}],"failures_dropped":0,"failed_steps":[],"qualification":null,"host":{"oom_kills":0,"free_bytes":1,"unavailable":null},"jobs":{"proven_earlier":1,"ran":[{"job":"tests-app-example-app","kind":"tests","outcome":"failed","seconds":3.5,"reasons":[{"kind":"file","subject":"apps/example-app/src/main.rs","change":"changed"}],"reasons_dropped":0},{"job":"check-app-example-app","kind":"check","outcome":"not-run","seconds":null,"reasons":[{"kind":"file","subject":"apps/example-app/src/main.rs","change":"changed","group":"example-app"}],"reasons_dropped":0}],"dropped":0}}' "$SEEDDESK_GATE_PROGRESS_ATTEMPT" >"$directory/checks.json" # atomic-write: exempt read after the fixture gate exits
echo the fixture gate fails >&2
exit 1
"#,
        "check:\n\t./fake-app-build.sh\n",
        "add fake app build",
    );
    let workspace = ChatWorkspace::create(&repository, 1933).unwrap();
    let head = commit_example_app_change(&workspace);

    let broker = ChatBuildBroker::start(&workspace, 1933).unwrap();
    let (raw_status, _stdout, _stderr) = run_broker_acceptance(&broker);
    assert!(!std::process::ExitStatus::from_raw(raw_status).success());
    wait_broker_idle(&broker, "the gate did not retire");
    let attempt = broker
        .build_state()
        .last_finished
        .as_ref()
        .unwrap()
        .attempt_id
        .clone();
    drop(broker);

    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    let records = seeddesk_workflow::check_history::read_records(&shared).unwrap();
    assert_eq!(records.len(), 4, "{records:#?}");
    let run = &records[0];
    assert_eq!(run["record"], "run");
    assert_eq!(run["run"], format!("chat:{attempt}"));
    assert_eq!(run["chat"], workspace.identity.as_str());
    assert_eq!(run["commit"], head.as_str());
    assert_eq!(run["base"], workspace.base_oid.as_str());
    assert!(
        run.get("route").is_none(),
        "a job gate takes no route, so none is recorded"
    );
    assert_eq!(run["scope"], "jobs", "it ran only what was pending");
    assert_eq!(
        run["jobs"],
        serde_json::json!({
            "ran": 2, "passed": 0, "failed": 1, "proven": 0, "not_run": 1,
            "interrupted": 0, "skipped": 0, "host_unavailable": 0,
            "proven_earlier": 1, "dropped": 0
        })
    );
    assert_eq!(run["verdict"], "failed");
    assert_eq!(run["observation"], "complete");
    assert_eq!(run["checks_run"], 2);
    assert_eq!(
        seeddesk_workflow::check_history::read_set(&shared, run["executed_set"].as_str().unwrap())
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        [
            "app:example-app::tests::fails",
            "app:example-app::tests::passes"
        ]
    );
    let failure = &records[1];
    assert_eq!(failure["record"], "failure");
    assert_eq!(failure["run"], run["run"]);
    assert_eq!(failure["check"], "app:example-app::tests::fails");
    assert_eq!(failure["outcome"], "failed");
    assert_eq!(failure["changed_in_range"], true);
    // One record per job the gate had to run, saying why it ran: the
    // changed file whose entry named it, and the group it came through.
    let [failed, unstarted] = [&records[2], &records[3]];
    assert_eq!(failed["record"], "job");
    assert_eq!(failed["run"], run["run"]);
    assert_eq!(failed["job"], "tests-app-example-app");
    assert_eq!(failed["outcome"], "failed");
    assert_eq!(failed["seconds"], 3.5);
    assert_eq!(
        failed["reasons"],
        serde_json::json!([{
            "kind": "file", "subject": "apps/example-app/src/main.rs", "change": "changed"
        }])
    );
    assert_eq!(unstarted["job"], "check-app-example-app");
    assert_eq!(unstarted["outcome"], "not-run");
    assert_eq!(unstarted["reasons"][0]["group"], "example-app");
}

/// Committed Full Repository runs are kept in check history under the gate's scope as the reference
/// for that commit, whereas uncommitted worktree runs name no commit and are not kept.
#[test]
fn a_committed_full_repository_run_reaches_the_check_history_and_an_uncommitted_one_does_not() {
    let (_temporary, repository) = test_repository();
    install_fake_gate_script(
        &repository,
        "fake-full-run.sh",
        r#"#!/bin/sh
set -eu
directory=".artifacts/gate-progress/$SEEDDESK_GATE_PROGRESS_ATTEMPT"
mkdir -p "$directory"
printf '{"schema":1,"attempt":"%s","scope":"full","exit_status":0,"signal":null,"complete":true,"resumed":false,"executed":["harness:test_x.Tests.test_y"],"skipped":0,"unidentified":0,"failures":[],"failures_dropped":0,"failed_steps":[],"qualification":null,"host":{"oom_kills":0,"free_bytes":1,"unavailable":null}}' "$SEEDDESK_GATE_PROGRESS_ATTEMPT" >"$directory/checks.json" # atomic-write: exempt read after the fixture gate exits
"#,
        "test-all-profile:\n\t./fake-full-run.sh\n",
        "add fake full run",
    );
    let workspace = ChatWorkspace::create(&repository, 1934).unwrap();
    let head = crate::test_git::git_head(&workspace.path);
    let broker = ChatBuildBroker::start(&workspace, 1934).unwrap();
    let run_once = || {
        let (raw_status, stdout, stderr) = run_broker_request(
            &broker,
            AuthenticatedBuildRequest::plain(BuildRequestKind::TestAllProfile(
                TestAllProfileMode::Light,
            )),
        );
        assert_broker_success(raw_status, &stdout, &stderr);
        wait_broker_idle(&broker, "the run did not retire");
    };
    run_once();
    seeddesk_atomic_file::write(workspace.path.join("uncommitted.txt"), "not committed\n").unwrap();
    run_once();
    drop(broker);

    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    let records = seeddesk_workflow::check_history::read_records(&shared).unwrap();
    assert_eq!(records.len(), 1, "{records:#?}");
    let run = &records[0];
    assert_eq!(run["record"], "run");
    assert_eq!(run["commit"], head.as_str());
    assert_eq!(run["scope"], "full");
    assert_eq!(run["verdict"], "passed");
    assert_eq!(run["observation"], "complete");
}

#[test]
fn app_only_brokered_build_runs_without_an_artifact_handoff() {
    let (_temporary, repository) = test_repository();
    install_fake_example_app_gate(
        &repository,
        r#"test "${SEEDDESK_BACKGROUND_WORK_MINIMUM_NICE:-}" = 10
test "$(/usr/bin/nice)" -ge "$SEEDDESK_BACKGROUND_WORK_MINIMUM_NICE"
test "$(/usr/bin/setsid /bin/sh -c /usr/bin/nice)" -ge "$SEEDDESK_BACKGROUND_WORK_MINIMUM_NICE"
if env | grep '^SEEDDESK_ARTIFACT_' >/dev/null; then
echo app-only-build-received-artifact-handoff >&2
exit 72
fi"#,
        "echo direct-app-gate",
        "check:\n\t./fake-app-build.sh\n",
        "add fake app build",
    );

    let workspace = ChatWorkspace::create(&repository, 76).unwrap();
    let head_oid = commit_example_app_change(&workspace);
    let broker = ChatBuildBroker::start(&workspace, 76).unwrap();
    let (raw_status, stdout, stderr) = run_broker_acceptance(&broker);
    assert_broker_success(raw_status, &stdout, &stderr);
    assert!(String::from_utf8_lossy(&stdout).contains("direct-app-gate"));
    let state = broker.build_state();
    assert_eq!(
        state.attestation.as_ref(),
        Some(
            &BuildReceipt::gated(
                &head_oid,
                GateScope::apps(["example-app".to_owned()]).unwrap()
            )
            .with_contract_key(Some(seeddesk_desktop_contract::current()))
        )
    );
    validate_protected_artifacts(state.protected_artifacts.as_ref().unwrap(), false).unwrap();
    drop(broker);
    let timing = read_latest_broker_timing(&workspace);
    assert_eq!(timing["outcome"], "succeeded");
    assert_eq!(
        timing["stages"]["proof_persistence"]["outcome"],
        "succeeded"
    );
    assert_eq!(timing["stages"]["artifact_retention"]["outcome"], "skipped");
    assert!(
        timing["stages"]["proof_persistence"]["end_ns"]
            .as_u64()
            .unwrap()
            <= timing["stages"]["completion"]["start_ns"].as_u64().unwrap()
    );
}

/// Typed `profile` and `keep_going` options reach `make check` and mark the attempt observed
/// without altering attestation (receipt, protected artifacts, or recorded timing).
#[test]
fn acceptance_options_reach_the_sandbox_without_changing_attestation() {
    let (_temporary, repository) = test_repository();
    install_fake_example_app_gate(
        &repository,
        r#"test "${GATE_PROFILE:-}" = 1
test "${KEEP_GOING:-}" = 1
# A job gate keeps no checklist to resume, so none is mounted.
test -z "${SEEDDESK_GATE_CHECKPOINT_DIRECTORY+x}${SEEDDESK_GATE_CHECKPOINT_STANDING+x}""#,
        "echo observed-app-gate",
        "check:\n\tGATE_PROFILE=\"$(GATE_PROFILE)\" KEEP_GOING=\"$(KEEP_GOING)\" ./fake-app-build.sh\n",
        "add fake app build",
    );

    let workspace = ChatWorkspace::create(&repository, 77).unwrap();
    let head_oid = commit_example_app_change(&workspace);
    let broker = ChatBuildBroker::start(&workspace, 77).unwrap();
    let (raw_status, stdout, stderr) = run_broker_request(
        &broker,
        AuthenticatedBuildRequest {
            profile: true,
            keep_going: true,
            ..AuthenticatedBuildRequest::plain(BuildRequestKind::Acceptance)
        },
    );
    assert_broker_success(raw_status, &stdout, &stderr);
    let stdout = String::from_utf8_lossy(&stdout).into_owned();
    assert!(stdout.contains("observed-app-gate"), "{stdout}");
    assert!(
        stdout.contains("GATE_PROFILE=1 changes nothing this authoritative gate runs"),
        "{stdout}"
    );
    let state = broker.build_state();
    assert_eq!(
        state.attestation.as_ref(),
        Some(
            &BuildReceipt::gated(
                &head_oid,
                GateScope::apps(["example-app".to_owned()]).unwrap()
            )
            .with_contract_key(Some(seeddesk_desktop_contract::current()))
        )
    );
    drop(broker);
    let timing = read_latest_broker_timing(&workspace);
    assert_eq!(timing["identity"]["operation"], "acceptance");
    assert_eq!(timing["observed"], "light");
    assert_eq!(timing["outcome"], "succeeded");
}

/// `make test-all-profile KEEP_GOING=1 VM_KEEP_GOING=1` in a chat: both options reach the job
/// runner, and the summary and failed jobs' logs it keeps are in the chat's own worktree, at the
/// path the run printed.
#[test]
fn a_full_repository_diagnostic_keeps_going_and_leaves_its_records_in_the_worktree() {
    let (_temporary, repository) = test_repository();
    write_executable_script(
        &repository.join("scripts/test-all-profile.sh"),
        include_str!("../../../../../scripts/test-all-profile.sh"),
    );
    // Stands in for the job runner, whose own records test_test_job_gate.py covers.
    write_executable_script(
        &repository.join("scripts/test-all.sh"),
        r#"#!/usr/bin/python3
import json, pathlib, sys
records = pathlib.Path.cwd() / ".artifacts/test-jobs/full-repository/fixture"
jobs = []
for job in ("first", "second"):
    folder = records / job
    folder.mkdir(parents=True)
    with open(folder / "output.log", "x") as log:
        log.write(job + " failed on its own\n")
    jobs.append({"job": job, "state": "failed", "record_directory": str(folder)})
with open(records / "summary.json", "x") as summary:
    json.dump({"state": "failed", "arguments": sys.argv[1:], "jobs": jobs}, summary)
print(f"SUMMARY={records}/summary.json")
sys.exit(1)
"#,
    );
    write_repo_file(
        &repository,
        "Makefile",
        "test-all-profile:\n\t@KEEP_GOING=\"$(KEEP_GOING)\" VM_KEEP_GOING=\"$(VM_KEEP_GOING)\" ./scripts/test-all-profile.sh\n",
    );
    run_git(&repository, &["add", "Makefile", "scripts"]);
    run_git(
        &repository,
        &["commit", "-q", "-m", "two failing jobs fixture"],
    );
    let workspace = ChatWorkspace::create(&repository, 1772).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 1772).unwrap();
    let (raw_status, stdout, stderr) = run_broker_request(
        &broker,
        AuthenticatedBuildRequest {
            keep_going: true,
            vm_keep_going: true,
            ..AuthenticatedBuildRequest::plain(BuildRequestKind::TestAllProfile(
                TestAllProfileMode::Light,
            ))
        },
    );
    let stdout = String::from_utf8_lossy(&stdout).into_owned();
    assert!(
        !std::process::ExitStatus::from_raw(raw_status).success(),
        "{stdout}"
    );
    let summary = stdout
        .lines()
        .find_map(|line| line.strip_prefix("SUMMARY="))
        .unwrap_or_else(|| panic!("{stdout}; {}", String::from_utf8_lossy(&stderr)));
    assert!(Path::new(summary).starts_with(&workspace.path), "{summary}");
    let summary: serde_json::Value = serde_json::from_slice(&fs::read(summary).unwrap()).unwrap();
    assert_eq!(
        summary["arguments"],
        serde_json::json!([
            "--full-repository",
            "--profile=light",
            "--keep-going",
            "--vm-keep-going"
        ])
    );
    let jobs = summary["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 2);
    for job in jobs {
        let log = Path::new(job["record_directory"].as_str().unwrap()).join("output.log");
        assert!(fs::read_to_string(log)
            .unwrap()
            .contains("failed on its own"));
    }
    assert_no_broker_acceptance(&broker, &workspace);
}

/// Markdown-only changes still run applicable Test Jobs, tell the agent to hand nothing over, and
/// retain a documentation receipt offering Merge documentation and never Try.
#[test]
fn a_markdown_only_revision_runs_its_gate_and_is_accepted_as_documentation() {
    let (_temporary, repository) = test_repository();
    commit_repo_file(
        &repository,
        "Makefile",
        "check:\n\t@echo documentation gate ran with hand-over \"$$SEEDDESK_GATE_HAND_OVER\"\n",
        "documentation gate marker",
    );

    let workspace = ChatWorkspace::create(&repository, 1760).unwrap();
    let head = commit_repo_file(
        &workspace.path,
        "README.md",
        "documentation only\n",
        "documentation",
    );
    assert_eq!(
        prepare_brokered_vm_lab_build(&workspace, false).unwrap(),
        (head.clone(), PreviewScope::Bundle, Default::default()),
        "a Markdown-only commit with no copied baseline to carry over still gets a complete diagnostic VM bundle"
    );

    let broker = ChatBuildBroker::start(&workspace, 1760).unwrap();
    let (raw_status, stdout, stderr) = run_broker_acceptance(&broker);
    assert_broker_success(raw_status, &stdout, &stderr);
    assert!(
        String::from_utf8_lossy(&stdout).contains("documentation gate ran with hand-over none"),
        "{}",
        String::from_utf8_lossy(&stdout)
    );
    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    assert!(
        latest_gate_log(&shared, &workspace.identity).is_some(),
        "the gate that ran retains its output like any other"
    );

    let state = broker.build_state();
    let receipt = state.attestation.as_ref().unwrap();
    assert_eq!(receipt.head_oid, head);
    assert!(receipt.selection.is_no_gate());
    assert_eq!(state.failed_gates, 0);
    assert_eq!(
        fs::read_dir(state.protected_artifacts.as_ref().unwrap().pinned_path())
            .unwrap()
            .count(),
        1,
        "a documentation acceptance retains no pretend build outputs"
    );
}

#[test]
fn a_conflicted_revision_is_refused_before_a_gate_starts_and_runs_once_it_is_merged() {
    let (_temporary, repository) = test_repository();
    commit_repo_file(
        &repository,
        "Makefile",
        "check:\n\t@touch .gate-ran\n\t@exit 91\n",
        "failing build marker",
    );

    let workspace = ChatWorkspace::create(&repository, 1762).unwrap();
    let canonical_head = commit_repo_file(
        &repository,
        "src/compositor.rs",
        "// canonical rewrite\n",
        "canonical rewrite",
    );
    commit_file(
        &workspace.path,
        "src/compositor.rs",
        "// chat rewrite\n",
        "chat rewrite",
    );

    let broker = ChatBuildBroker::start(&workspace, 1762).unwrap();
    let (raw_status, stdout, stderr) = run_broker_acceptance(&broker);
    assert_eq!(
        std::process::ExitStatus::from_raw(raw_status).code(),
        Some(1),
        "stdout={:?}; stderr={:?}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    let refusal = String::from_utf8_lossy(&stderr).into_owned();
    assert!(
        refusal.contains("The authoritative gate refused this commit"),
        "stderr={refusal:?}"
    );
    assert!(refusal.contains("src/compositor.rs"), "stderr={refusal:?}");
    assert!(
        refusal.contains(&format!("git merge {canonical_head}")),
        "stderr={refusal:?}"
    );
    assert!(
        !workspace.path.join(".gate-ran").exists(),
        "a refused revision must not start the gate it was refused for"
    );
    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    assert_eq!(
        latest_gate_log(&shared, &workspace.identity),
        None,
        "a refusal ran no gate, so it retains no gate output"
    );
    // A refusal records no proof, route, or lifecycle bubble (only the turn's failure count), and
    // answers the client before retirement so the count must be read after broker idle.
    wait_broker_idle(&broker, "the refused attempt did not retire");
    let state = broker.build_state();
    assert!(state.attestation.is_none());
    assert!(state.protected_artifacts.is_none());
    assert!(state.gate_lifecycle.is_empty());
    assert_eq!(state.failed_gates, 1);
    assert!(state.active.is_none());

    // Finishing the merge the refusal asked for is what lets the gate run:
    // here the ordinary `make check` reaches the Makefile and fails on its
    // own terms rather than being refused again.
    assert!(!test_git_status(&workspace.path, &["merge", "--no-edit", &canonical_head]).unwrap());
    commit_file(
        &workspace.path,
        "src/compositor.rs",
        "// canonical rewrite\n// chat rewrite\n",
        "resolve the merge",
    );

    let (raw_status, stdout, stderr) = run_broker_acceptance(&broker);
    let stderr = String::from_utf8_lossy(&stderr).into_owned();
    assert!(
        !std::process::ExitStatus::from_raw(raw_status).success(),
        "the fixture's own build fails; stdout={:?}; stderr={stderr:?}",
        String::from_utf8_lossy(&stdout)
    );
    assert!(stderr.contains("Error 91"), "stderr={stderr:?}");
    assert!(!stderr.contains("refused this commit"), "stderr={stderr:?}");
    assert!(
        workspace.path.join(".gate-ran").exists(),
        "a merged revision reaches the gate it was refused for"
    );
    wait_broker_idle(&broker, "the gate did not retire");
    let log = latest_gate_log(&shared, &workspace.identity)
        .and_then(|path| path.file_name().map(ToOwned::to_owned))
        .map(|name| fs::read_to_string(shared.join(GATE_LOG_DIRECTORY_NAME).join(name)).unwrap())
        .expect("the gate that ran retains its output");
    assert!(log.contains("Error 91"), "{log}");
    assert!(
        log.lines()
            .last()
            .is_some_and(|line| line.starts_with(GATE_LOG_FOOTER_MARKER)
                && line.contains("\"result\":\"failed\"")),
        "{log}"
    );
}

/// Refusals measure only against landed canonical, not unlanded integration: forcing chats to clear
/// integration collisions would widen their routes and contaminate previews across chats; the merge
/// manager resolves those instead.
#[test]
fn a_revision_that_collides_only_with_the_integration_is_still_gated() {
    let (_temporary, repository) = test_repository();
    commit_repo_file(
        &repository,
        "Makefile",
        "check:\n\t@touch .gate-ran\n\t@exit 91\n",
        "failing build marker",
    );

    let workspace = ChatWorkspace::create(&repository, 1763).unwrap();
    let integration = commit_repo_file(
        &repository,
        "src/compositor.rs",
        "// unlanded proposal rewrite\n",
        "an approved proposal the manager is carrying",
    );
    run_git(&repository, &["reset", "-q", "--hard", "HEAD~1"]);
    run_git(
        &repository,
        &["update-ref", INTEGRATION_REFERENCE, &integration],
    );
    let head = commit_repo_file(
        &workspace.path,
        "src/compositor.rs",
        "// chat rewrite\n",
        "chat rewrite",
    );
    // Through the same reader the gate's own forecast uses, so a fixture that
    // published the reference wrongly fails here rather than quietly proving
    // that a chat colliding with nothing is gated.
    let (source, incoming) = incoming_merge_target(&repository).unwrap();
    assert_eq!(source, MergeSource::Integration);
    assert_eq!(incoming, integration);
    assert!(
        !forecast_incoming_merge(&repository, &head, source, &incoming)
            .unwrap()
            .conflicts
            .is_empty(),
        "the fixture must actually collide with the integration"
    );

    let broker = ChatBuildBroker::start(&workspace, 1763).unwrap();
    let (raw_status, stdout, stderr) = run_broker_acceptance(&broker);
    let stderr = String::from_utf8_lossy(&stderr).into_owned();
    assert!(
        !std::process::ExitStatus::from_raw(raw_status).success(),
        "the fixture's own build fails; stdout={:?}; stderr={stderr:?}",
        String::from_utf8_lossy(&stdout)
    );
    assert!(stderr.contains("Error 91"), "stderr={stderr:?}");
    assert!(!stderr.contains("refused this commit"), "stderr={stderr:?}");
    assert!(
        workspace.path.join(".gate-ran").exists(),
        "only a collision with what has landed refuses the gate"
    );
}

/// If canonical overtakes a running gate and causes a conflict, the broker tells the gate to stop
/// affected jobs and refuses after exit; post-check canonical moves are caught by the final check
/// before acceptance.
#[test]
fn a_revision_canonical_overtakes_while_its_gate_runs_is_refused_with_the_merge_to_make() {
    assert_overtaken_gate_names_source(false);
}

#[test]
fn a_revision_a_parent_overtakes_while_its_childs_gate_runs_names_the_parent_branch() {
    assert_overtaken_gate_names_source(true);
}

/// Stand-in gate for canonical refresh: waits via inotify (never time) for the broker's merge
/// offer, optionally dirties the worktree so the broker must decline, and finishes with HEAD as
/// left.
const REFRESH_STAND_IN: &str = r#"import ctypes, json, os, pathlib, subprocess, sys
refresh = pathlib.Path(os.environ["SEEDDESK_GATE_CANONICAL_REFRESH"])
refresh.mkdir(parents=True, exist_ok=True)
libc = ctypes.CDLL(None, use_errno=True)
events = libc.inotify_init1(os.O_CLOEXEC)
assert events >= 0 and libc.inotify_add_watch(events, bytes(refresh), 0x88) >= 0
def await_file(name):
    while not (refresh / name).exists():
        os.read(events, 4096)
    return json.loads((refresh / name).read_text())
def publish(path, document):
    staged = pathlib.Path(str(path) + ".staged")
    staged.write_text(json.dumps(document)) # atomic-write: exempt staged sibling; os.replace publishes it whole
    os.replace(staged, path)
print("refresh-gate-ready", flush=True)
offer = await_file("offer.json")
dirty = sys.argv[1] == "decline"
if dirty:
    pathlib.Path("scratch.txt").write_text("the agent's edit\n") # atomic-write: exempt read only by git status, after this
publish(refresh / "answer.json", {"schema": 1, "sequence": offer["sequence"], "head": offer["head"], "incoming": offer["incoming"], "answer": "merge", "jobs": ["fixture-job"]})
outcome = await_file("outcome.json")
if dirty:
    os.remove("scratch.txt")
publish(pathlib.Path(".artifacts/refresh-outcome.json"), dict(outcome, refresh=str(refresh)))
if sys.argv[1] == "hold":
    print("refresh-gate-holding", flush=True) # Output is what wakes the test's wait.
    await_file("checked.json")
head = subprocess.run(["git", "rev-parse", "HEAD"], capture_output=True, text=True, check=True).stdout.strip()
print("refresh-gate-passed-at " + head, flush=True)
"#;

/// When canonical advances cleanly mid-gate, the broker offers the merge to affected gates and
/// accepts the resulting merge commit if the worktree is clean, or declines and accepts the
/// original commit if dirty.
#[test]
fn a_gate_takes_a_clean_canonical_merge_and_its_acceptance_is_for_the_merge() {
    for merge in [true, false] {
        // A Markdown-only range: canonical's work never joins it, so the
        // merge leaves its preview what it was.
        let RefreshGateFixture {
            _temporary,
            workspace,
            head,
            broker,
            inspector,
            client,
            deadline,
            attempt,
            canonical_head,
        } = start_refresh_gate(1766, if merge { "merge" } else { "decline" }, false);
        let (raw_status, stdout, stderr) = client.join().unwrap();
        let stdout = String::from_utf8_lossy(&stdout).into_owned();
        let stderr = String::from_utf8_lossy(&stderr).into_owned();
        assert!(
            std::process::ExitStatus::from_raw(raw_status).success(),
            "merge={merge}; stdout={stdout:?}; stderr={stderr:?}"
        );
        let now = git_head(&workspace.path);
        assert!(
            stdout.contains(&format!("refresh-gate-passed-at {now}")),
            "the gate went on with the commit the chat stands at: {stdout:?}"
        );
        let outcome: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(workspace.path.join(".artifacts/refresh-outcome.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(outcome["sequence"], 1);
        wait_broker_idle_with(&broker, deadline, || "the gate did not retire".to_owned());
        let state = broker.build_state();
        let receipt = state.attestation.as_ref().unwrap();
        let end = inspector.completion(&attempt).unwrap();
        assert!(end.succeeded);
        if merge {
            assert_eq!(outcome["outcome"], "merged", "{outcome}");
            assert_eq!(outcome["head"], now.as_str());
            assert_merge_parents(&workspace.path, &head, &canonical_head);
            assert_eq!(receipt.head_oid, now, "the acceptance is for the merge");
            assert_eq!(end.revision_oid.as_deref(), Some(now.as_str()));
            let note = end.canonical_merge.as_deref().unwrap();
            assert!(note.contains(&now), "{note}");
            assert!(note.contains(crate::short_oid(&head)), "{note}");
            assert!(note.contains(crate::short_oid(&canonical_head)), "{note}");
            assert!(
                crate::gate::parking::completion_wake(&end).contains(note),
                "a parked agent learns its branch moved"
            );
            let range = workspace.inspect().unwrap();
            assert_eq!(range.changed_paths, vec!["README.md".to_owned()]);
        } else {
            assert_eq!(outcome["outcome"], "declined", "{outcome}");
            assert!(
                outcome["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("uncommitted")),
                "{outcome}"
            );
            assert_eq!(now, head, "a declined merge leaves the branch alone");
            assert_eq!(receipt.head_oid, head);
            assert_eq!(end.canonical_merge, None);
        }
        assert!(
            !workspace
                .path
                .join(".artifacts/gate-canonical")
                .join(format!("{attempt}-refresh"))
                .exists(),
            "the exchange is gone with the attempt"
        );
    }
}

/// Because the scheduler rejects registrations whose commit differs from the immutable attempt, the
/// broker publishes the merged successor attempt before notifying the gate so the launcher
/// authenticates it while rejecting the original.
#[test]
fn a_merge_goes_on_under_a_successor_the_scheduler_s_reader_authenticates() {
    let RefreshGateFixture {
        _temporary,
        workspace,
        broker: _broker,
        client,
        deadline,
        attempt,
        ..
    } = start_refresh_gate(1767, "hold", true);
    let outcome_path = workspace.path.join(".artifacts/refresh-outcome.json");
    await_gate_activity(
        deadline,
        || outcome_path.exists(),
        || "the broker never told the gate how the merge ended".to_owned(),
    );
    let outcome: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&outcome_path).unwrap()).unwrap();
    assert_eq!(outcome["outcome"], "merged", "{outcome}");
    let successor = outcome["attempt"]
        .as_str()
        .unwrap_or_else(|| panic!("the outcome names no attempt for the merge: {outcome}"));
    assert_eq!(successor, attempt);
    assert!(outcome["head"].as_str().is_some_and(|h| h.len() == 40));

    // Release the gate before judging, so a failure leaves nothing running.
    seeddesk_atomic_file::write(
        Path::new(outcome["refresh"].as_str().unwrap()).join("checked.json"),
        "{}",
    )
    .unwrap();
    let (raw_status, stdout, stderr) = client.join().unwrap();
    assert_broker_success(raw_status, &stdout, &stderr);
}

fn assert_overtaken_gate_names_source(child: bool) {
    for while_running in [true, false] {
        let (_temporary, repository) = test_repository();
        // The stand-in gate passes whatever happens: once the broker's
        // request reaches it, or once the test lets it finish. Only the
        // broker can turn it into a refusal.
        install_fake_gate_script(
            &repository,
            "canonical-gate.sh",
            r#"#!/bin/sh
set -eu
test -n "${SEEDDESK_GATE_CANONICAL_COLLISION:-}"
mkfifo .finish-gate
echo canonical-gate-ready
cat .finish-gate >/dev/null
if [ -e "$SEEDDESK_GATE_CANONICAL_COLLISION" ]; then cp "$SEEDDESK_GATE_CANONICAL_COLLISION" .seen-request; fi
echo canonical-gate-passed
"#,
            "check:\n\t@./canonical-gate.sh\n",
            "canonical watch fixture",
        );

        let parent = child.then(|| ChatWorkspace::create(&repository, 1765).unwrap());
        let incoming_path = parent
            .as_ref()
            .map_or(repository.as_path(), |parent| parent.path.as_path());
        let mut workspace = ChatWorkspace::create(&repository, 1764).unwrap();
        if let Some(parent) = &parent {
            workspace.base_branch = parent.branch.clone();
        }
        commit_file(
            &workspace.path,
            "src/compositor.rs",
            "// chat rewrite\n",
            "chat rewrite",
        );
        let head = crate::test_git::git_head(&workspace.path);

        let broker = ChatBuildBroker::start(&workspace, 1764).unwrap();
        let inspector = broker.vm_gateway().gate_inspector.clone().unwrap();
        let client = spawn_broker_client(
            &broker,
            AuthenticatedBuildRequest::plain(BuildRequestKind::Acceptance),
        );
        let deadline =
            seeddesk_test_seal::hang_guard::deadline(test_budget(TEST_LOADED_PROCESS_DEADLINE));
        let attempt = started_attempt(&inspector, deadline, "canonical-gate-ready");
        let canonical_head = commit_repo_file(
            incoming_path,
            "src/compositor.rs",
            "// canonical rewrite\n",
            "canonical rewrite lands while the gate runs",
        );
        if while_running {
            // The broker writes its request before it says so in the gate's
            // output; the stand-in finishes once that has happened.
            await_gate_activity(
                deadline,
                || {
                    inspector
                        .inspect(&crate::gate::GateInspectionRequest::PROCESSES)
                        .data["output_tail"]
                        .as_str()
                        .is_some_and(|tail| tail.contains("this commit no longer merges into it"))
                },
                || "the broker never told the gate that canonical overtook it".to_owned(),
            );
        }
        release_stand_in_gate(&workspace.path.join(".finish-gate"), "");
        let (raw_status, stdout, stderr) = client.join().unwrap();
        let stdout = String::from_utf8_lossy(&stdout).into_owned();
        let stderr = String::from_utf8_lossy(&stderr).into_owned();
        assert_eq!(
            std::process::ExitStatus::from_raw(raw_status).code(),
            Some(1),
            "while_running={while_running}; stdout={stdout:?}; stderr={stderr:?}"
        );
        assert!(stdout.contains("canonical-gate-passed"), "{stdout:?}");
        assert!(
            stderr.contains("The authoritative gate did not accept this commit"),
            "{stderr:?}"
        );
        assert!(
            stderr.contains(&format!("git merge {canonical_head}")),
            "{stderr:?}"
        );
        assert!(stderr.contains("src/compositor.rs"), "{stderr:?}");
        assert!(
            stderr.contains("Every job this gate passed keeps its proof"),
            "{stderr:?}"
        );
        if while_running {
            assert!(
                stdout.contains("while this gate ran, and this commit no longer merges into it"),
                "{stdout:?}"
            );
            let request: serde_json::Value = serde_json::from_str(
                &fs::read_to_string(workspace.path.join(".seen-request")).unwrap(),
            )
            .unwrap();
            assert_eq!(request["schema"], 1);
            assert_eq!(
                request
                    .get("source_label")
                    .and_then(serde_json::Value::as_str),
                parent.as_ref().map(|parent| parent.branch.as_str())
            );
            assert_eq!(request["head"], head.as_str());
            assert_eq!(request["incoming"], canonical_head.as_str());
            assert_eq!(
                request["conflicts"],
                serde_json::json!(["src/compositor.rs"])
            );
            assert_eq!(request["conflict_count"], 1);
            let tree = request["merged_tree"].as_str().unwrap();
            assert_eq!(
                test_git_stdout(&workspace.path, &["cat-file", "-t", tree])
                    .unwrap()
                    .trim(),
                "tree"
            );
        }
        wait_broker_idle_with(&broker, deadline, || {
            "the overtaken gate did not retire".to_owned()
        });
        let state = broker.build_state();
        assert!(
            state.attestation.is_none(),
            "an overtaken commit is never accepted"
        );
        assert_eq!(state.failed_gates, 1);
        // A parked agent wakes to the merge it has to make, ahead of the
        // gate's output, and the request is gone with the attempt.
        let end = inspector.completion(&attempt).unwrap();
        assert!(!end.succeeded);
        let collision = end.canonical_collision.as_deref().unwrap();
        assert!(
            collision.contains(&format!("`git merge {canonical_head}`")),
            "{collision}"
        );
        assert!(collision.contains("src/compositor.rs"), "{collision}");
        assert_eq!(
            end.canonical_collision_source.as_deref(),
            parent.as_ref().map(|parent| parent.branch.as_str())
        );
        let wake = crate::gate::parking::completion_wake(&end);
        if let Some(parent) = &parent {
            assert!(
                wake.contains(&format!(
                    "did not pass, because your parent chat's branch `{}` moved while it ran",
                    parent.branch
                )),
                "{wake}"
            );
            assert!(
                collision.contains(&format!(
                    "Merge `{canonical_head}` from your parent's branch"
                )),
                "{collision}"
            );
            assert!(!wake.contains("canonical moved"), "{wake}");
            let forecast = refresh_incoming_merge_forecast(&workspace, &head, None)
                .unwrap()
                .unwrap();
            let refusal = merge_conflict_refusal(&forecast, &workspace.base_branch).unwrap();
            assert!(
                refusal.contains(&format!("your parent chat's branch `{}`", parent.branch)),
                "{refusal}"
            );
            assert!(
                refusal.contains(&format!("git merge {canonical_head}")),
                "{refusal}"
            );
            let status = merge_conflict_status_clause(&forecast, &workspace.base_branch).unwrap();
            assert!(
                status.contains(&format!("your parent chat's branch `{}`", parent.branch)),
                "{status}"
            );
        } else {
            assert!(
                wake.contains("did not pass, because a base branch moved while it ran"),
                "{wake}"
            );
        }
        assert!(
            wake.contains(&format!("Cleanup has finished.\n{collision}\n")),
            "{wake}"
        );
        assert!(!workspace
            .path
            .join(".artifacts/gate-canonical")
            .join(format!("{attempt}.json"))
            .exists());
    }
}

#[test]
fn brokered_profile_runs_dirty_source_without_creating_acceptance_evidence() {
    let (_temporary, repository) = test_repository();
    let scripts = repository.join("scripts");
    write_executable_script(
        &scripts.join("test-all-profile.sh"),
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/test-all-profile.sh"
        )),
    );
    seeddesk_atomic_file::write(
        scripts.join("source-fingerprint.sh"),
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/source-fingerprint.sh"
        )),
    )
    .unwrap();
    write_executable_script(
        &scripts.join("test-all.sh"),
        r#"#!/bin/sh
set -eu
test "$#" = 2
test "$1" = --full-repository
test "$2" = --profile=light
test "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE:-}" = 1
test "${SEEDDESK_ISOLATED_VALIDATION:-}" = 1
# Every job once, ignoring proofs and writing none: the diagnostic is shown
# neither the shared proof store nor any checklist.
test -z "${SEEDDESK_PROOF_STORE+x}"
test -z "${SEEDDESK_GATE_CHECKPOINT_DIRECTORY+x}${SEEDDESK_GATE_CHECKPOINT_STANDING+x}"
test ! -e /run/seeddesk/gate-checkpoints
if env | grep '^SEEDDESK_ARTIFACT_' >/dev/null; then
echo profile-received-artifact-handoff >&2
exit 72
fi
mkdir -p .artifacts
printf 'profiled\n' >.artifacts/profile-ran # atomic-write: exempt read after the fixture gate exits
echo diagnostic-complete-profile
"#,
    );
    seeddesk_atomic_file::write(
        repository.join("Makefile"),
        "test-all-profile:\n\t./scripts/test-all-profile.sh\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(repository.join(".gitignore"), "/.artifacts/\n").unwrap();
    run_git(&repository, &["add", ".gitignore", "Makefile", "scripts"]);
    run_git(
        &repository,
        &["commit", "-q", "-m", "add fake complete profile"],
    );

    let workspace = ChatWorkspace::create(&repository, 83).unwrap();
    seeddesk_atomic_file::write(workspace.path.join("uncommitted-profile-input"), "dirty\n")
        .unwrap();
    let broker = ChatBuildBroker::start(&workspace, 83).unwrap();
    let (raw_status, stdout, stderr) = run_broker_request(
        &broker,
        AuthenticatedBuildRequest::plain(BuildRequestKind::TestAllProfile(
            TestAllProfileMode::Light,
        )),
    );
    assert_broker_success(raw_status, &stdout, &stderr);
    assert!(String::from_utf8_lossy(&stdout).contains("diagnostic-complete-profile"));
    assert!(workspace.path.join(".artifacts/profile-ran").is_file());
    assert_no_broker_acceptance(&broker, &workspace);
    assert!(!workspace.vm_lab_path.exists());
    // A diagnostic answers only the chat that ran it, and its output is not
    // an authoritative gate's: nothing is retained for other chats.
    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    assert!(!shared.join(GATE_LOG_DIRECTORY_NAME).exists());
    assert!(!String::from_utf8_lossy(&stdout).contains("is retained, read-only for every chat"));
}

/// `make focused` runs the exact command in an unprivileged sandbox (read-only stores, no VM
/// hardware), returns its exit status, saves output in the worktree for parked waits, and neither
/// accepts nor retains logs for sibling chats.
#[test]
fn a_focused_command_runs_its_exact_line_and_answers_with_its_exit_status() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 84).unwrap();
    seeddesk_atomic_file::write(workspace.path.join("uncommitted-focused-input"), "dirty\n")
        .unwrap();
    let broker = ChatBuildBroker::start(&workspace, 84).unwrap();
    // Quoting, `$` and a second line all reach the shell exactly as written.
    let line = "set -eu\n\
test -f uncommitted-focused-input\n\
test \"${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE:-}\" = 1\n\
test -z \"${SEEDDESK_MUTATOR_BUILD_SOCKET+x}\"\n\
test ! -e /dev/kvm\n\
test -d \"$SEEDDESK_PROOF_STORE\" && test ! -w \"$SEEDDESK_PROOF_STORE\"\n\
printf '%s|%s\\n' 'focused-said' \"a  b\"\n\
echo focused-complained >&2\n\
exit 9";
    let requested = AuthenticatedBuildRequest::focused(FocusedCommand::parse(line).unwrap());
    let (raw_status, stdout, stderr) = run_broker_request(&broker, requested);
    let stdout = String::from_utf8_lossy(&stdout).into_owned();
    let stderr = String::from_utf8_lossy(&stderr).into_owned();
    assert_eq!(
        std::process::ExitStatus::from_raw(raw_status).code(),
        Some(9),
        "stdout={stdout:?}; stderr={stderr:?}"
    );
    assert!(stdout.contains("focused-said|a  b\n"), "{stdout}");
    assert!(stderr.contains("focused-complained"), "{stderr}");
    assert!(
        stdout.contains("inspect_gate"),
        "the client is told how to park: {stdout}"
    );

    // The attempt retires, and records how it ended, just after its client
    // was answered.
    wait_broker_idle(&broker, "the focused command did not retire");
    let end = broker.build_state().last_finished.expect("its completion");
    assert_eq!(end.exit_code, Some(9));
    let diagnostic = end.diagnostic.expect("it ran as a named diagnostic");
    assert_eq!(diagnostic.command.as_deref(), Some(line));
    let retained = crate::retained_diagnostic_log(&workspace.path, &end.attempt_id)
        .expect("its output is kept in the worktree");
    let log = fs::read_to_string(&retained).unwrap();
    assert!(
        log.contains("focused-said|a  b") && log.contains("focused-complained"),
        "{log}"
    );
    assert!(log.contains("\"operation\":\"focused_command\""), "{log}");

    let state = broker.build_state();
    assert!(state.attestation.is_none());
    assert!(!workspace.build_proof_path.exists());
    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    assert!(!shared.join(GATE_LOG_DIRECTORY_NAME).exists());
    assert!(
        fs::read_dir(shared.join(seeddesk_core::gate_history::PROOF_STORE_DIRECTORY_NAME))
            .map_or(true, |entries| entries.count() == 0),
        "a focused command wrote a proof"
    );
}

#[test]
fn brokered_revision_diagnostic_cannot_accept_or_replace_saved_gate_evidence() {
    let (_temporary, repository) = test_repository();
    fs::create_dir_all(repository.join("scripts")).unwrap();
    seeddesk_atomic_file::write(
        repository.join("scripts/test-vm.sh"),
        r#"set -eu
test "$VM_MODE" = desktop
test "$VM_CASE" = sshfs
test -z "${VM_REVISION:-}"
test "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE:-}" = 1
test "${SEEDDESK_ISOLATED_VALIDATION:-}" = 1
if env | grep -E '^SEEDDESK_(ARTIFACT_|GATE_CHECKPOINT_|GATE_ENVIRONMENT)' >/dev/null; then
exit 72
fi
mkdir -p tests/vm/artifacts
git rev-parse HEAD >tests/vm/artifacts/revision # atomic-write: exempt read after the fixture gate exits
echo selected-revision-diagnostic-passed
"#,
    )
    .unwrap();
    seeddesk_atomic_file::write(repository.join(".gitignore"), "/.artifacts/\n").unwrap();
    seeddesk_atomic_file::write(
        repository.join("Makefile"),
        "test-vm:\n\t/bin/sh scripts/test-vm.sh\n",
    )
    .unwrap();
    run_git(&repository, &["add", "."]);
    run_git(
        &repository,
        &["commit", "-qm", "revision with a diagnostic fixture"],
    );
    let workspace = ChatWorkspace::create(&repository, 183).unwrap();
    let head = workspace.inspect().unwrap().head_oid;
    // The selected revision predates the driver. Only the calling checkout
    // knows how to prepare it, just as a real historical comparison does.
    for (name, contents) in [
        (
            "test-vm.sh",
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/test-vm.sh"
            )),
        ),
        (
            "focused_vm_revision.py",
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/focused_vm_revision.py"
            )),
        ),
        (
            "process_scope.py",
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/process_scope.py"
            )),
        ),
        (
            "atomic_file.py",
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/atomic_file.py"
            )),
        ),
        // Where the broker shows the shared VM cache (`vm_cache_directory`).
        (
            "host_storage.py",
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/host_storage.py"
            )),
        ),
        (
            "app_location.py",
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/app_location.py"
            )),
        ),
    ] {
        seeddesk_atomic_file::write(workspace.path.join("scripts").join(name), contents).unwrap();
    }
    let selection = workspace.path.join(".artifacts/focused-vm-selection");
    fs::create_dir_all(&selection).unwrap();
    seeddesk_atomic_file::write(
        selection.join("request"),
        format!("desktop\nsshfs\n\n\n\n\n{head}\n"),
    )
    .unwrap();
    let broker = ChatBuildBroker::start(&workspace, 183).unwrap();
    let (raw_status, stdout, stderr) = run_broker_request(
        &broker,
        AuthenticatedBuildRequest::plain(BuildRequestKind::FocusedVm(VmTestMode::Desktop)),
    );
    assert_broker_success(raw_status, &stdout, &stderr);
    assert!(String::from_utf8_lossy(&stdout).contains("selected-revision-diagnostic-passed"));
    assert_no_broker_acceptance(&broker, &workspace);
    assert!(!workspace.vm_lab_path.exists());
    assert_eq!(
        inspect_build_readiness(&workspace, &head, None),
        BuildReadiness::Required
    );
    let runs = workspace
        .path
        .join(".artifacts/focused-vm-revisions")
        .join(&head);
    let run = fs::read_dir(runs)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.join("result.json").is_file())
        .unwrap();
    assert_eq!(
        fs::read_to_string(run.join("artifacts/revision"))
            .unwrap()
            .trim(),
        head
    );
    assert!(read_build_receipt_file(&run.join("result.json"), "diagnostic result").is_err());
    assert!(read_vm_lab_receipt(&run.join("result.json")).is_err());
    assert!(!run.join("source").exists());
}

#[test]
fn brokered_build_rejects_final_provider_state_symlinks() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().join("home");
    fs::create_dir(&home).unwrap();
    std::os::unix::fs::symlink("/dev/null", home.join(".claude.json")).unwrap();
    let environment = BTreeMap::from([(OsString::from("HOME"), home.as_os_str().to_owned())]);

    let error = provider_state_masks_from_environment(&environment)
        .unwrap_err()
        .to_string();
    assert!(error.contains("must not be a final symlink"), "{error}");
}

#[test]
fn build_brokers_start_in_parallel_namespaces_and_clean_up_their_own_endpoints() {
    const BROKERS: usize = 4;
    struct RunningBroker {
        _namespace: TempDir,
        broker: Option<ChatBuildBroker>,
        access: BuildBrokerAccess,
    }

    let start = Arc::new(Barrier::new(BROKERS));
    let workers = (0..BROKERS)
        .map(|index| {
            let start = Arc::clone(&start);
            thread::spawn(move || {
                start.wait();
                let (temporary, repository) = test_repository();
                let chat_id = 900 + index as u64;
                let workspace = ChatWorkspace::create(&repository, chat_id)?;
                let broker = ChatBuildBroker::start(&workspace, chat_id)?;
                let access = broker.access().clone();
                let status = vm_bridge::call_vm_portal(
                    &access.vm_socket_path,
                    &access.vm_credential,
                    &vm_bridge::VmToolRequest::Status,
                )
                .expect("a newly returned broker has a ready VM listener");
                assert_eq!(status.outcome, vm_bridge::VmPortalOutcome::Ok);
                Ok::<_, anyhow::Error>(RunningBroker {
                    _namespace: temporary,
                    broker: Some(broker),
                    access,
                })
            })
        })
        .collect::<Vec<_>>();

    let mut brokers = workers
        .into_iter()
        .map(|worker| {
            worker
                .join()
                .expect("parallel broker setup panicked")
                .expect("parallel broker setup failed")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        brokers
            .iter()
            .map(|running| running.access.socket_path.clone())
            .collect::<BTreeSet<_>>()
            .len(),
        BROKERS,
        "fixed broker leaves must live below distinct private Git namespaces"
    );
    assert_eq!(
        brokers
            .iter()
            .map(|running| running.access.vm_credential.clone())
            .collect::<BTreeSet<_>>()
            .len(),
        BROKERS,
        "parallel listeners must not share credentials"
    );
    for index in 0..BROKERS {
        let next = (index + 1) % BROKERS;
        assert!(
            vm_bridge::call_vm_portal(
                &brokers[index].access.vm_socket_path,
                &brokers[next].access.vm_credential,
                &vm_bridge::VmToolRequest::Status,
            )
            .is_err(),
            "a credential from another namespace reached the wrong listener"
        );
    }

    let paths = brokers
        .iter()
        .map(|running| {
            [
                running.access.socket_path.clone(),
                running.access.diagnostic_socket_path.clone(),
                running.access.prepare_chat_socket_path.clone(),
                running.access.picture_socket_path.clone(),
                running.access.vm_socket_path.clone(),
                running.access.client_path.clone(),
                running.access.client_source.clone(),
            ]
        })
        .collect::<Vec<_>>();
    for index in 0..BROKERS {
        let cleanup_started = seeddesk_test_seal::hang_guard::now();
        drop(brokers[index].broker.take());
        assert!(
            seeddesk_test_seal::hang_guard::since(cleanup_started)
                < test_budget(Duration::from_secs(5)),
            "parallel broker cleanup exceeded its bounded join"
        );
        assert!(
            paths[index].iter().all(|path| !path.exists()),
            "a broker left one of its private endpoints behind"
        );
        assert!(
            paths
                .iter()
                .skip(index + 1)
                .flatten()
                .all(|path| path.exists()),
            "one broker's cleanup removed another namespace's endpoint"
        );
    }
}

#[test]
fn the_vm_portal_answers_a_credentialed_caller_and_nobody_else() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 70).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 70).unwrap();
    let access = broker.access();

    // The whole path an agent's tool call takes, minus the provider: the
    // credentialed socket, the gateway behind it, and the lease's own
    // answer for a chat nobody has granted a VM to.
    let status = vm_bridge::call_vm_portal(
        &access.vm_socket_path,
        &access.vm_credential,
        &vm_bridge::VmToolRequest::Status,
    )
    .expect("the portal answers");
    assert_eq!(status.outcome, vm_bridge::VmPortalOutcome::Ok, "{status:?}");
    assert_eq!(status.data["phase"], serde_json::json!("off"));
    assert_eq!(status.data["granted"], serde_json::json!(false));

    let refused = vm_bridge::call_vm_portal(
        &access.vm_socket_path,
        &access.vm_credential,
        &vm_bridge::VmToolRequest::Snapshot { output: 0 },
    )
    .expect("the portal answers");
    assert_eq!(refused.outcome, vm_bridge::VmPortalOutcome::Unavailable);

    // A caller without the credential is answered with nothing at all,
    // rather than with a refusal it could learn anything from.
    assert!(
        vm_bridge::call_vm_portal(
            &access.vm_socket_path,
            &"0".repeat(access.vm_credential.len()),
            &vm_bridge::VmToolRequest::Status,
        )
        .is_err(),
        "an uncredentialed caller must reach nothing"
    );
}

#[test]
fn brokered_build_revokes_stale_proof_and_revalidates_exact_success() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 44).unwrap();
    let head_oid = git_head(&workspace.path);
    let head_oid = head_oid.as_str();

    write_test_protected_build(&workspace, head_oid);
    assert!(workspace.build_proof_path.exists());
    assert_eq!(
        prepare_brokered_build(&workspace, |_| Ok(())).unwrap(),
        (head_oid.to_owned(), PreviewScope::Bundle)
    );
    assert!(!workspace.build_proof_path.exists());
    let missing_proof = BuildReceipt::gated("0".repeat(40), GateScope::Full);
    assert!(validate_brokered_build_success(
        &workspace,
        head_oid,
        &PreviewScope::Bundle,
        &missing_proof
    )
    .is_err());

    let protected = write_test_protected_build(&workspace, head_oid);
    validate_brokered_build_success(&workspace, head_oid, &PreviewScope::Bundle, &protected)
        .unwrap();
    // A proof that recorded another preview cannot stand in for this one,
    // even at the exact same revision.
    assert!(
        validate_brokered_build_success(
            &workspace,
            head_oid,
            &PreviewScope::Bundle,
            &BuildReceipt::gated(head_oid, GateScope::apps(["paint".to_owned()]).unwrap(),)
        )
        .is_err(),
        "a receipt naming another preview is not this attempt's proof"
    );
    seeddesk_atomic_file::write(
        workspace.path.join("crates/seeddesk-desktop/src/main.rs"),
        "fn main() { println!(\"changed during build\"); }\n",
    )
    .unwrap();
    assert!(validate_brokered_build_success(
        &workspace,
        head_oid,
        &PreviewScope::Bundle,
        &protected
    )
    .is_err());
    assert!(prepare_brokered_build(&workspace, |_| Ok(())).is_err());
    assert!(
        !workspace.build_proof_path.exists(),
        "even a rejected authenticated attempt must revoke the older durable proof"
    );
}

#[test]
fn an_active_gate_can_be_inspected_and_cancelled_while_duplicate_builds_are_answered() {
    use crate::vm_bridge::{GateInspectionView, VmPortalOutcome, VmToolRequest};
    let (_temporary, repository) = test_repository();
    // Held-gate fixture opens a file under `target/` read-only inside its own PID and mount
    // namespaces to model what an agent inspects before deleting files during a running gate.
    commit_repo_file(
        &repository,
        "Makefile",
        // Ready is said only once the sleep that holds the lock runs: an exec
        // announces nothing, so the shell looks until the child is `sleep`.
        "check:\n\t@mkdir -p target/held-by-gate && touch target/held-by-gate/lock && exec 3<target/held-by-gate/lock && { sleep infinity & until [ \"$$(cat /proc/$$!/comm 2>/dev/null)\" = sleep ]; do :; done; echo held-gate-ready; wait; }\n",
        "held gate fixture",
    );
    let workspace = ChatWorkspace::create(&repository, 1761).unwrap();
    commit_repo_file(
        &workspace.path,
        "gate-input.rs",
        "// changed gate input\n",
        "require a gate",
    );
    fs::create_dir_all(workspace.path.join("target/idle")).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 1761).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let access = broker.access().clone();
    let client_barrier = Arc::clone(&barrier);
    // Loaded hosts recorded 266s of source prep and 349s of sandbox setup across bounded steps, so
    // readiness uses the contention-scaled `TEST_LOADED_PROCESS_DEADLINE` (still failing at 90s on
    // a quiet host) while cancellation keeps a short cleanup bound.
    let readiness_budget = test_budget(TEST_LOADED_PROCESS_DEADLINE);
    let client = thread::spawn(move || {
        client_barrier.wait();
        let mut stream = UnixStream::connect(&access.socket_path).unwrap();
        stream
            .set_read_timeout(Some(readiness_budget.saturating_mul(2)))
            .unwrap();
        stream
            .write_all(&build_broker_request(
                &access.credential,
                BuildRequestKind::Acceptance,
            ))
            .unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut identity = None;
        let mut cancelled = false;
        let status = crate::gate::protocol::relay_build_frames_observed(
            &mut stream,
            io::sink(),
            io::sink(),
            &mut identity,
            &mut cancelled,
        )
        .unwrap();
        (status, identity, cancelled)
    });
    barrier.wait();
    // Starting the fixture's sandboxed build took >60 idle-host seconds at load average >60 (vs 10s
    // alone), so observer and client share the same host-scaled `readiness_budget`.
    let deadline = seeddesk_test_seal::hang_guard::deadline(readiness_budget);
    let inspect = || {
        broker.vm_gateway().answer(&VmToolRequest::InspectGate {
            process_id: None,
            commit: None,
            view: GateInspectionView::Processes,
            park: false,
        })
    };
    await_gate_activity(
        deadline,
        || {
            inspect().data["output_tail"]
                .as_str()
                .is_some_and(|tail| tail.contains("held-gate-ready"))
        },
        || format!("held gate did not become observable: {}", inspect().data),
    );
    let status = inspect();
    assert_eq!(status.outcome, VmPortalOutcome::Ok);
    assert_eq!(status.data["view"], "processes");
    assert!(!status.data["processes"].as_array().unwrap().is_empty());
    let first_pid = status.data["processes"][0]["pid"].as_u64().unwrap() as u32;
    let detailed = broker.vm_gateway().answer(&VmToolRequest::InspectGate {
        process_id: Some(first_pid),
        commit: None,
        view: GateInspectionView::Summary,
        park: false,
    });
    assert_eq!(detailed.data["requested_process"]["pid"], first_pid);
    assert!(!detailed.data["requested_process"]["threads"]
        .as_array()
        .unwrap()
        .is_empty());
    // The summary every park reads is small and still names the attempt.
    let summary = broker.vm_gateway().answer(&VmToolRequest::InspectGate {
        process_id: None,
        commit: None,
        view: GateInspectionView::Summary,
        park: false,
    });
    assert_eq!(summary.data["view"], "summary");
    assert_eq!(summary.data["attempt_id"], status.data["attempt_id"]);
    assert!(summary.data.get("processes").is_none());
    assert!(
        summary.data["process_summary"]["observed"]
            .as_u64()
            .unwrap()
            > 0
    );
    let bytes = serde_json::to_vec(&summary.data).unwrap().len();
    assert!(bytes < 10 * 1024, "{bytes}-byte summary: {}", summary.data);
    let attempt_id = status.data["attempt_id"].as_str().unwrap().to_owned();
    let mut duplicate = send_broker_request(
        &broker,
        BuildRequestKind::Acceptance,
        Some(Duration::from_secs(30)),
    );
    let refusal = relay_build_frames(&mut duplicate, io::sink(), io::sink()).unwrap_err();
    assert!(format!("{refusal:#}").contains("inspect_gate"));
    // What the range is offered is a question rather than a build: the
    // broker answers it while this gate runs, from the chat's own
    // inspection, and the running attempt names the offer it was bound to.
    let head = git_head(&workspace.path);
    let query_timeout = Some(readiness_budget.saturating_mul(2));
    let mut question = send_broker_wire(
        &broker,
        &crate::gate::protocol::offer_request(
            &broker.access().credential,
            crate::gate::protocol::OfferFormat::Json,
        ),
        query_timeout,
    );
    let mut answer = Vec::new();
    let answered = relay_build_frames(&mut question, &mut answer, io::sink()).unwrap();
    assert!(std::process::ExitStatus::from_raw(answered).success());
    let offer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(offer["offer"], "try", "{offer}");
    assert_eq!(offer["preview"]["preview"], "bundle", "{offer}");
    assert_eq!(offer["head_oid"], head.as_str());
    assert_eq!(offer["accepted"], false);
    assert_eq!(summary.data["offer"]["offer"], "try", "{}", summary.data);
    assert_eq!(summary.data["offer"]["head_oid"], head.as_str());
    let mut human = send_broker_wire(
        &broker,
        &crate::gate::protocol::offer_request(
            &broker.access().credential,
            crate::gate::protocol::OfferFormat::Human,
        ),
        query_timeout,
    );
    let mut answer = Vec::new();
    relay_build_frames(&mut human, &mut answer, io::sink()).unwrap();
    let answer = String::from_utf8(answer).unwrap();
    assert!(
        answer.starts_with("Offer\n")
            && answer.contains("Try this version, previewing one complete desktop generation."),
        "{answer}"
    );
    // A read-only SDScheduler question is forwarded beside the running gate
    // too, for the chat's own checkouts only; a command that would change
    // anything is no question at all.
    let ask = |query: serde_json::Value| -> std::result::Result<serde_json::Value, String> {
        let mut stream = send_broker_wire(
            &broker,
            &crate::gate::protocol::scheduler_query_request(&broker.access().credential, &query),
            query_timeout,
        );
        let mut answer = Vec::new();
        relay_build_frames(&mut stream, &mut answer, io::sink())
            .map(|_| serde_json::from_slice(&answer).unwrap())
            .map_err(|error| format!("{error:#}"))
    };
    let foreign =
        ask(serde_json::json!({"command": "plan", "worktree": "/etc", "base": ""})).unwrap();
    assert!(
        foreign["error"]
            .as_str()
            .is_some_and(|error| error.contains("is no checkout of this chat's")),
        "{foreign}"
    );
    let own = ask(serde_json::json!({"command": "status"})).unwrap();
    assert!(
        own.get("features").is_some() || own.get("error").is_some(),
        "{own}"
    );
    let mutation =
        ask(serde_json::json!({"command": "submit", "worktree": workspace.path})).unwrap_err();
    assert!(mutation.contains("request rejected"), "{mutation}");
    assert_eq!(
        broker
            .vm_gateway()
            .answer(&VmToolRequest::CancelGate { attempt_id })
            .outcome,
        VmPortalOutcome::Ok
    );
    let (raw_status, identity, cancelled) = client.join().unwrap();
    assert!(!std::process::ExitStatus::from_raw(raw_status).success());
    assert!(cancelled);
    assert!(broker.build_state().attestation.is_none());
    let cleanup_deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
    await_gate_activity(
        cleanup_deadline,
        || {
            broker
                .vm_gateway()
                .answer(&VmToolRequest::InspectGate {
                    process_id: None,
                    commit: None,
                    view: GateInspectionView::Summary,
                    park: false,
                })
                .data["active"]
                != true
        },
        || "cancelled attempt did not retire".to_owned(),
    );
    let timing = assert_cancelled_broker_timing(&workspace);
    assert_eq!(timing["identity"]["attempt"], identity.unwrap().attempt);
}

#[test]
fn a_gate_waiting_for_shared_capacity_is_named_queued_until_its_slot_frees() {
    use std::sync::atomic::AtomicUsize;

    let state = Arc::new(Mutex::new(BrokerBuildState::default()));
    let count = Arc::new(AtomicUsize::new(0));
    let inspector = GateInspector::new(Arc::clone(&state), None);
    let build = ActiveBrokerBuild::begin(&state, &count).unwrap();
    build.note_phase("running", None);
    assert_eq!(
        inspector
            .inspect(&crate::gate::GateInspectionRequest::default())
            .data["phase"],
        "running"
    );

    build.note_queued(true);
    assert_eq!(
        inspector
            .inspect(&crate::gate::GateInspectionRequest::default())
            .data["phase"],
        "queued"
    );

    build.note_queued(false);
    assert_eq!(
        inspector
            .inspect(&crate::gate::GateInspectionRequest::default())
            .data["phase"],
        "running"
    );

    // Waiting is the one phase the broker learns from live observation rather
    // than from its own control flow, so it must never reach backwards over a
    // phase the broker has since moved on to.
    build.note_phase("validating output", None);
    build.note_queued(true);
    assert_eq!(
        inspector
            .inspect(&crate::gate::GateInspectionRequest::default())
            .data["phase"],
        "validating output"
    );
}

/// Dropping the broker shuts down listener sockets rather than merely closing them: a concurrently
/// forking thread holds duplicated listener fds until exec, which would otherwise keep accepting
/// callers (even after unlinking via a second link).
#[test]
fn a_dropped_broker_refuses_at_once_while_a_fork_holds_its_listeners() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 77).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 77).unwrap();
    let access = broker.access().clone();
    let second_names = [
        &access.socket_path,
        &access.diagnostic_socket_path,
        &access.soak_socket_path,
        &access.prepare_chat_socket_path,
        &access.picture_socket_path,
        &access.vm_socket_path,
    ]
    .into_iter()
    .enumerate()
    .map(|(index, socket)| {
        let name = workspace.private_git_directory.join(format!("x{index}"));
        fs::hard_link(socket, &name).unwrap();
        name
    })
    .collect::<Vec<_>>();
    let _holder = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
    drop(broker);
    for name in &second_names {
        let refused = UnixStream::connect(name).unwrap_err();
        assert_eq!(
            refused.kind(),
            std::io::ErrorKind::ConnectionRefused,
            "{}",
            name.display()
        );
    }
}

/// Starting several brokers creates empty mountpoints and shares the running
/// image, without allocating another executable in any private Git directory.
#[test]
fn broker_clients_share_the_pinned_running_image_without_private_copies() {
    use std::os::unix::fs::MetadataExt;
    let (_temporary, repository) = test_repository();
    let original = fs::metadata("/proc/self/exe").unwrap();
    for number in 1..=3 {
        let workspace = ChatWorkspace::create(&repository, number).unwrap();
        let broker = ChatBuildBroker::start(&workspace, number).unwrap();
        let image = fs::metadata(crate::gate::pinned_client_image().unwrap()).unwrap();
        assert_eq!((original.dev(), original.ino()), (image.dev(), image.ino()));
        for path in [&broker.access.client_path, &broker.access.client_source] {
            let metadata = fs::metadata(path).unwrap();
            assert_eq!(metadata.len(), 0);
            assert_eq!(metadata.blocks(), 0);
            assert_ne!((metadata.dev(), metadata.ino()), (image.dev(), image.ino()));
        }
    }
}

/// Cancelling a brokered attempt SIGKILLs its sandboxed process group and dispatches a non-blocking
/// `SDScheduler` cancel for requests matching `SEEDDESK_GATE_ATTEMPT_ID`, leaving other attempts
/// untouched.
#[test]
fn cancelling_a_brokered_gate_cancels_its_sdscheduler_request_after_sigkill() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 78).unwrap();
    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    let sds_socket = seeddesk_workflow::sdscheduler_ipc::repo_socket_path(&shared);
    fs::create_dir_all(sds_socket.parent().unwrap()).unwrap();
    let _ = fs::remove_file(&sds_socket);
    let listener = UnixListener::bind(&sds_socket).unwrap();

    let attempt_seen = Arc::new(Mutex::new(None::<String>));
    let cancelled_ids = Arc::new(Mutex::new(Vec::<u64>::new()));
    let stop_server = Arc::new(AtomicBool::new(false));
    let server_attempt = Arc::clone(&attempt_seen);
    let server_cancelled = Arc::clone(&cancelled_ids);
    let server_stop = Arc::clone(&stop_server);
    let worktree_str = workspace.path.to_string_lossy().into_owned();
    let sds_thread = thread::spawn(move || {
        let mut active_cancelling = false;
        for stream in listener.incoming() {
            if server_stop.load(Ordering::Acquire) {
                break;
            }
            let Ok(mut stream) = stream else {
                continue;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let req: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
            let reply = match req["command"].as_str() {
                Some("status") => {
                    let current = server_attempt.lock().unwrap().clone().unwrap_or_default();
                    serde_json::json!({
                        "done": true,
                        "protocol_version": 1,
                        "slots": 4,
                        "draining": false,
                        "active": [
                            {
                                "id": 401,
                                "worktree": worktree_str,
                                "attempt_id": current,
                                "cancelling": active_cancelling
                            },
                            {
                                "id": 402,
                                "worktree": worktree_str,
                                "attempt_id": "unrelated-attempt",
                                "cancelling": false
                            }
                        ],
                        "waiting": [],
                        "queues": {},
                        "runs": [],
                        "machines": []
                    })
                }
                Some("cancel") => {
                    assert_eq!(req["wait"], serde_json::json!(false));
                    let id = req["id"].as_u64().unwrap();
                    if id == 401 {
                        active_cancelling = true;
                    }
                    server_cancelled.lock().unwrap().push(id);
                    serde_json::json!({"done": true, "id": id, "state": "cancelling", "cancelling": true})
                }
                other => panic!("unexpected mock SDScheduler command: {other:?}"),
            };
            let _ = stream.write_all(format!("{reply}\n").as_bytes());
        }
    });

    let broker = ChatBuildBroker::start(&workspace, 78).unwrap();
    let attempt_file = workspace.path.join(".artifacts/broker-attempt-id");
    let fifo = workspace.path.join(".artifacts/broker-cancel-fifo");
    let line = format!(
        "set -eu\n\
         mkdir -p .artifacts\n\
         printf '%s' \"${{SEEDDESK_GATE_ATTEMPT_ID:-}}\" > \"{}\" # atomic-write: exempt test fixture recording its attempt id\n\
         rm -f \"{}\"\n\
         mkfifo \"{}\"\n\
         echo ready-for-cancel\n\
         read _ < \"{}\"\n",
        attempt_file.display(),
        fifo.display(),
        fifo.display(),
        fifo.display(),
    );
    let requested = AuthenticatedBuildRequest::focused(FocusedCommand::parse(&line).unwrap());
    let client = spawn_broker_client(&broker, requested);

    let deadline = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
    await_gate_activity(
        deadline,
        || {
            attempt_file.is_file()
                && fs::read_to_string(&attempt_file)
                    .map(|s| !s.is_empty())
                    .unwrap_or(false)
        },
        || "focused command did not publish SEEDDESK_GATE_ATTEMPT_ID".to_owned(),
    );
    let observed_attempt = fs::read_to_string(&attempt_file).unwrap();
    *attempt_seen.lock().unwrap() = Some(observed_attempt.clone());

    let inspector = broker.vm_gateway().gate_inspector.clone().unwrap();
    let reply = inspector.cancel(&observed_attempt);
    assert_eq!(
        reply.outcome,
        crate::vm_bridge::VmPortalOutcome::Ok,
        "{reply:?}"
    );
    let _ = client.join().unwrap();

    wait_broker_idle(&broker, "cancelled brokered command did not retire");

    stop_server.store(true, Ordering::Release);
    let _ = UnixStream::connect(&sds_socket);
    sds_thread.join().unwrap();

    assert_eq!(*cancelled_ids.lock().unwrap(), vec![401]);
}

/// Both `make focused` and `make check` outlive a disconnected unparked client: concurrent requests
/// get a busy refusal naming the attempt ID, output pumps keep draining to the retained log,
/// acceptance still publishes proof, and idle `inspect_gate` reports `last_attempt` and
/// acknowledges `owed_completion`.
#[test]
fn unparked_focused_scene_and_acceptance_outlive_disconnected_client_and_report_last_attempt() {
    let (_temporary, repository) = test_repository();
    install_fake_example_app_gate(
        &repository,
        r#"mkdir -p target
rm -f target/disconnect-acceptance-release
mkfifo target/disconnect-acceptance-release
echo disconnect-acceptance-ready
cat target/disconnect-acceptance-release >/dev/null"#,
        "echo disconnect-acceptance-completed",
        "check:\n\t./fake-app-build.sh\n",
        "disconnect-tolerant gate fixture",
    );
    let workspace = ChatWorkspace::create(&repository, 1941).unwrap();
    commit_example_app_change(&workspace);
    let broker = ChatBuildBroker::start(&workspace, 1941).unwrap();
    let inspector = broker.vm_gateway().gate_inspector.clone().unwrap();
    let deadline =
        seeddesk_test_seal::hang_guard::deadline(test_budget(TEST_LOADED_PROCESS_DEADLINE * 2));

    let read_stdout_until = |stream: &mut UnixStream, marker: &[u8]| -> String {
        let mut collected = Vec::new();
        loop {
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "timed out waiting for marker {:?}; collected: {}",
                String::from_utf8_lossy(marker),
                String::from_utf8_lossy(&collected)
            );
            stream
                .set_read_timeout(Some(
                    deadline.saturating_duration_since(seeddesk_test_seal::hang_guard::now()),
                ))
                .unwrap();
            let mut header = [0_u8; 5];
            stream.read_exact(&mut header).unwrap();
            let length =
                usize::try_from(u32::from_be_bytes(header[1..].try_into().unwrap())).unwrap();
            let mut payload = vec![0_u8; length];
            stream.read_exact(&mut payload).unwrap();
            if header[0] == BUILD_FRAME_STDOUT {
                collected.extend_from_slice(&payload);
                if collected
                    .windows(marker.len())
                    .any(|window| window == marker)
                {
                    return String::from_utf8_lossy(&collected).into_owned();
                }
            }
        }
    };

    let scene_fifo = workspace.path.join("target/disconnect-scene-release");
    let focused_line = format!(
        "set -eu\n\
         mkdir -p target\n\
         rm -f \"{}\"\n\
         mkfifo \"{}\"\n\
         echo disconnect-scene-ready\n\
         cat \"{}\" >/dev/null\n\
         echo disconnect-scene-rendered\n",
        scene_fifo.display(),
        scene_fifo.display(),
        scene_fifo.display(),
    );
    let wire = crate::gate::build_broker_request_for(
        &broker.access().credential,
        &AuthenticatedBuildRequest::focused(FocusedCommand::parse(&focused_line).unwrap()),
    );
    let mut scene_client = send_broker_wire(&broker, &wire, None);
    let startup_stdout = read_stdout_until(&mut scene_client, b"disconnect-scene-ready");
    let scene_attempt = broker.active_gate().unwrap().attempt_id;
    assert!(
        startup_stdout.contains(&format!("Attempt {scene_attempt}:")),
        "startup line must print the attempt id: {startup_stdout}"
    );
    assert!(
        startup_stdout.contains("cancel_gate"),
        "startup line must mention cancel_gate: {startup_stdout}"
    );
    drop(scene_client);

    let mut busy_client = send_broker_request(&broker, BuildRequestKind::Acceptance, None);
    let mut busy_reply = Vec::new();
    busy_client.read_to_end(&mut busy_reply).unwrap();
    let busy_text = String::from_utf8_lossy(&busy_reply);
    assert!(
        busy_text.contains("A gate is already running")
            && busy_text.contains(&scene_attempt)
            && busy_text.contains("park: true")
            && busy_text.contains("cancel_gate"),
        "{busy_text}"
    );

    release_stand_in_gate(&scene_fifo, "done");
    wait_broker_idle_with(&broker, deadline, || {
        "client-disconnected focused diagnostic did not finish".to_owned()
    });
    assert!(
        inspector.has_owed_completion(),
        "a client-disconnected attempt finishing unparked must be owed"
    );
    let scene_end = inspector.completion(&scene_attempt).unwrap();
    assert!(scene_end.succeeded, "{scene_end:?}");
    assert_eq!(scene_end.exit_code, Some(0));
    assert!(
        scene_end.output_tail.contains("disconnect-scene-rendered"),
        "{scene_end:?}"
    );
    let scene_log_path = scene_end
        .output_log
        .clone()
        .expect("focused diagnostic must record its retained log path");
    let scene_log = fs::read_to_string(&scene_log_path).unwrap();
    assert!(
        scene_log.contains("disconnect-scene-rendered"),
        "{scene_log}"
    );

    let idle = inspector.inspect(&crate::gate::GateInspectionRequest::default());
    assert_eq!(idle.data["active"], false);
    assert_eq!(idle.data["last_attempt"]["attempt_id"], scene_attempt);
    assert_eq!(idle.data["last_attempt"]["operation"], "focused_command");
    assert_eq!(idle.data["last_attempt"]["succeeded"], true);
    assert_eq!(idle.data["last_attempt"]["exit_code"], 0);
    assert_eq!(
        idle.data["last_attempt"]["output_log"],
        scene_log_path.display().to_string()
    );
    assert!(
        !inspector.has_owed_completion(),
        "idle inspect_gate must acknowledge the matching owed completion"
    );

    let mut gate_client = send_broker_request(&broker, BuildRequestKind::Acceptance, None);
    let gate_startup = read_stdout_until(&mut gate_client, b"disconnect-acceptance-ready");
    let gate_attempt = broker.active_gate().unwrap().attempt_id;
    assert!(
        gate_startup.contains(&format!("Attempt {gate_attempt}:")),
        "{gate_startup}"
    );
    drop(gate_client);

    release_stand_in_gate(
        &workspace.path.join("target/disconnect-acceptance-release"),
        "success",
    );
    wait_broker_idle_with(&broker, deadline, || {
        "client-disconnected acceptance gate did not finish".to_owned()
    });
    assert!(
        broker.build_state().attestation.is_some(),
        "authoritative acceptance must still publish after client disconnect"
    );
    assert!(inspector.has_owed_completion());
    let gate_log = read_gate_log(&workspace, &gate_attempt);
    assert!(
        gate_log.contains("disconnect-acceptance-completed"),
        "{gate_log}"
    );
    let footer = read_gate_log_footer(&gate_log, "disconnect-acceptance");
    assert_eq!(footer["result"], "passed", "{footer}");

    let idle_after_gate = inspector.inspect(&crate::gate::GateInspectionRequest::default());
    assert_eq!(idle_after_gate.data["active"], false);
    assert_eq!(
        idle_after_gate.data["last_attempt"]["attempt_id"],
        gate_attempt
    );
    assert_eq!(
        idle_after_gate.data["last_attempt"]["operation"],
        "make_check"
    );
    assert_eq!(idle_after_gate.data["last_attempt"]["succeeded"], true);
    assert!(idle_after_gate.data["last_attempt"]["offer"].is_string());
    assert!(!inspector.has_owed_completion());
}

#[test]
fn resolve_vm_selection_resolves_chat_head_forms_refuses_checkout_names_and_starts_no_marker() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 2701).unwrap();
    // Advance canonical separately so chat HEAD and main HEAD differ.
    let canonical_head = commit_repo_file(
        &repository,
        "CANONICAL.md",
        "canonical moved\n",
        "canonical advance",
    );
    // Make two commits in the chat so HEAD^ and HEAD^{/text} have distinct answers.
    let chat_first = commit_repo_file(
        &workspace.path,
        "chat-one.txt",
        "first\n",
        "chat unique subject",
    );
    let chat_tip = commit_repo_file(&workspace.path, "chat-two.txt", "second\n", "chat tip");
    assert_ne!(chat_tip, canonical_head);

    let resolve = |rev: &str| {
        crate::gate::broker::resolve_vm_selection(
            &workspace,
            &VmTestSelection {
                repeat: None,
                repeat_first: None,
                profile: None,
                seed: None,
                revision: Some(rev.to_owned()),
            },
        )
    };

    for (expression, expected) in [
        ("HEAD", chat_tip.as_str()),
        ("HEAD^", chat_first.as_str()),
        ("HEAD^{commit}", chat_tip.as_str()),
        ("HEAD^{/chat unique}", chat_first.as_str()),
        ("@", chat_tip.as_str()),
        ("@~1", chat_first.as_str()),
        ("@^{commit}", chat_tip.as_str()),
        ("main", canonical_head.as_str()),
        ("main@{0}", canonical_head.as_str()),
        (chat_first.as_str(), chat_first.as_str()),
    ] {
        let resolved = resolve(expression)
            .unwrap_or_else(|error| panic!("expected {expression} to resolve: {error:#}"));
        assert_eq!(
            resolved.revision.as_deref(),
            Some(expected),
            "revision {expression}"
        );
    }

    for refused in [
        "@{0}",
        "HEAD@{1}",
        "HEAD:src/compositor.rs",
        "ORIG_HEAD",
        "refs/worktree/x",
        "does-not-exist",
    ] {
        let error = resolve(refused)
            .expect_err(&format!("expected {refused} to be refused"))
            .to_string();
        assert!(
            error.contains("VM_REVISION must name a commit reachable in this repository"),
            "{refused}: {error}"
        );
    }

    // Shape 1: staged nested repository with fsmonitor/filter markers.
    let guard = WorktreeMarkerGuard::new();
    guard.plant_staged_nested_repo(&workspace.path);
    assert_eq!(
        resolve("HEAD").unwrap().revision.as_deref(),
        Some(chat_tip.as_str())
    );
    guard.assert_no_marker("resolve_vm_selection with staged nested repo");

    // Shape 2: worktree .git replaced to point at a test-made rogue repository.
    let rogue = guard.make_rogue_repo("rogue-vm");
    guard.replace_pointer(&workspace.path, &rogue);
    assert!(resolve("HEAD").is_err());
    guard.assert_no_marker("resolve_vm_selection with replaced .git");
}

#[test]
fn app_worktree_heads_and_acceptance_validation_ignore_nested_and_tampered_worktrees() {
    let (_temporary, repository) = test_repository();
    let mut workspace = ChatWorkspace::create(&repository, 2702).unwrap();
    let head = commit_repo_file(&workspace.path, "docs/NOTE.md", "note\n", "doc change");
    let fixture = AgentGitFixture::new();
    let app_private = fixture.tree().private_path().to_path_buf();
    let app_worktree = AppWorktree {
        repository: "our-apps".to_owned(),
        path: fixture.worktree.clone(),
        clone: fixture.root.join("repository"),
        private_git_directory: app_private,
        base_branch: "main".to_owned(),
        base_oid: fixture.head.clone(),
    };
    workspace.app_worktrees.push(app_worktree);

    // Site (d) shape 1: staged nested repository inside the app worktree.
    assert_eq!(
        app_worktree_heads(&workspace).unwrap(),
        vec![("our-apps".to_owned(), fixture.head.clone())]
    );
    fixture.assert_no_marker("app_worktree_heads with staged nested repo");

    // Site (e) shape 1: staged nested repository inside SeedDesk worktree.
    let guard = WorktreeMarkerGuard::new();
    guard.plant_staged_nested_repo(&workspace.path);
    run_git(&workspace.path, &["commit", "-q", "-m", "commit nested"]);
    let committed_with_nested = test_git_stdout(&workspace.path, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_owned();
    let receipt = BuildReceipt::gated(&committed_with_nested, GateScope::Full)
        .with_repositories(vec![("our-apps".to_owned(), fixture.head.clone())])
        .with_contract_key(Some(seeddesk_desktop_contract::current()));
    let validated = validate_attested_build(&workspace, &committed_with_nested, &receipt).unwrap();
    assert_eq!(
        validated.contract_key,
        Some(seeddesk_desktop_contract::current())
    );
    let broker_validated = validate_brokered_acceptance(
        &workspace,
        &committed_with_nested,
        &PreviewScope::Bundle,
        &receipt,
        &[("our-apps".to_owned(), fixture.head.clone())],
    )
    .unwrap();
    assert_eq!(
        broker_validated.contract_key,
        Some(seeddesk_desktop_contract::current())
    );
    guard.assert_no_marker("validate_attested_build / validate_brokered_acceptance nested");
    fixture.assert_no_marker("validate_attested_build / validate_brokered_acceptance app nested");

    // Site (e) shape 2: SeedDesk worktree .git replaced with rogue repo;
    // validate_attested_build reads desktop_protocol_compatibility_at from
    // canonical_root and starts no marker.
    let rogue_seeddesk = guard.make_rogue_repo("rogue-seeddesk");
    let saved_seeddesk_pointer = fs::read(workspace.path.join(".git")).unwrap();
    guard.replace_pointer(&workspace.path, &rogue_seeddesk);
    let receipt_orig = BuildReceipt::gated(&head, GateScope::Full)
        .with_repositories(vec![("our-apps".to_owned(), fixture.head.clone())])
        .with_contract_key(Some(seeddesk_desktop_contract::current()));
    let validated_rogue = validate_attested_build(&workspace, &head, &receipt_orig).unwrap();
    assert_eq!(
        validated_rogue.contract_key,
        Some(seeddesk_desktop_contract::current())
    );
    guard.assert_no_marker("validate_attested_build with replaced SeedDesk .git");
    seeddesk_atomic_file::write(workspace.path.join(".git"), &saved_seeddesk_pointer).unwrap();

    // Site (d) shape 2: app worktree .git replaced with rogue repo.
    let rogue_app = guard.make_rogue_repo("rogue-app");
    guard.replace_pointer(&fixture.worktree, &rogue_app);
    assert!(app_worktree_heads(&workspace).is_err());
    guard.assert_no_marker("app_worktree_heads with replaced .git");
    fixture.assert_no_marker("app_worktree_heads fixture with replaced .git");
}

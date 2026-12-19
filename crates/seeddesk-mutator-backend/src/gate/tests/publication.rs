use super::*;
use std::os::fd::AsFd;

/// The Markdown the chat changes: `NOTES` in `broker_publication_fixture.py`.
const NOTES: &str = "docs/notes.md";

type PublicationResult = (i32, Vec<u8>, Vec<u8>);

/// Drains output continuously so broker heartbeats do not fill the socket; Drop shuts down socket.
struct PublicationClient {
    socket: UnixStream,
    reader: Option<thread::JoinHandle<PublicationResult>>,
}

impl PublicationClient {
    fn start(mut socket: UnixStream) -> Self {
        let retained = socket.try_clone().unwrap();
        let reader = thread::spawn(move || {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let status = relay_build_frames(&mut socket, &mut stdout, &mut stderr).unwrap();
            (status, stdout, stderr)
        });
        Self {
            socket: retained,
            reader: Some(reader),
        }
    }

    fn finish(mut self) -> PublicationResult {
        self.reader.take().unwrap().join().unwrap()
    }
}

impl Drop for PublicationClient {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn await_fixture_activity(
    deadline: std::time::Instant,
    changes: &seeddesk_wait::Changes,
    mut condition: impl FnMut() -> bool,
    what: impl Fn() -> String,
) {
    let activity = crate::gate::GATE_ACTIVITY.subscribe().unwrap();
    while !condition() {
        assert!(
            !seeddesk_test_seal::hang_guard::passed(deadline),
            "{}",
            what()
        );
        seeddesk_wait::first_ready(
            &[
                (changes.as_fd(), seeddesk_wait::Interest::Readable),
                (activity.as_fd(), seeddesk_wait::Interest::Readable),
            ],
            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
        )
        .unwrap();
        changes.forget().unwrap();
        activity.clear().unwrap();
    }
}

/// Exercise full acceptance (broker auto-merges, gate replanning, check.sh, durable publication);
/// fixture jobs block on FIFOs until inputs change, and source mutation occurs at a separately held
/// publication boundary.
fn publication_after_merge(child: bool, merges: u8, mutation: Option<&str>) {
    let (_temporary, repository) = test_repository();
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/vm/broker_publication_fixture.py");
    let setup = std::process::Command::new("/usr/bin/python3")
        .arg("-B")
        .arg(source)
        .arg("prepare")
        .arg(&repository)
        .arg(merges.to_string())
        .output()
        .unwrap();
    assert!(
        setup.status.success(),
        "fixture setup: {}",
        String::from_utf8_lossy(&setup.stderr)
    );
    run_git(&repository, &["add", "."]);
    run_git(&repository, &["commit", "-q", "-m", "publication fixture"]);
    let parent = child.then(|| ChatWorkspace::create(&repository, 1770).unwrap());
    let incoming = parent
        .as_ref()
        .map_or(repository.as_path(), |parent| parent.path.as_path());
    let mut workspace = ChatWorkspace::create(&repository, 1771).unwrap();
    if let Some(parent) = &parent {
        workspace.base_branch = parent.branch.clone();
    }
    commit_file(&workspace.path, NOTES, "chat notes\n", "chat notes");
    // The fixture's gate hands over no runtime, so its range must be
    // documentation. Any other class fails here, naming why.
    let assessment = workspace.inspect().unwrap();
    assert_eq!(
        chat_preview_scope_of(&workspace, &assessment).unwrap(),
        PreviewScope::Documentation,
        "{:?}",
        assessment.eligibility
    );
    let head = || git_head(&workspace.path);
    let started = head();
    let fixture_directory = workspace.path.join("target/fixture");
    fs::create_dir_all(&fixture_directory).unwrap();
    let changes = seeddesk_wait::Changes::of(&fixture_directory).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 1771).unwrap();
    let inspector = broker.vm_gateway().gate_inspector.clone().unwrap();
    let client = PublicationClient::start(send_broker_request(
        &broker,
        BuildRequestKind::Acceptance,
        Some(test_budget(TEST_LOADED_PROCESS_DEADLINE)),
    ));
    let deadline = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
    let evidence = || {
        inspector
            .inspect(&crate::gate::GateInspectionRequest::default())
            .data
    };
    let require_running = || {
        let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
        // Before admission there is no output log yet. Once a finished gate
        // leaves one, report its cause instead of waiting for a job forever.
        if !broker.build_in_progress() {
            if let Some(log) = latest_gate_log(&shared, &workspace.identity) {
                let output = fs::read_to_string(
                    shared
                        .join(GATE_LOG_DIRECTORY_NAME)
                        .join(log.file_name().unwrap()),
                )
                .unwrap();
                panic!("fixture gate exited early: {output}");
            }
        }
    };
    let mut previous = started.clone();
    for stage in 0..merges {
        let ready = workspace.path.join(format!("target/fixture/{stage}-ready"));
        await_fixture_activity(
            deadline,
            &changes,
            || {
                require_running();
                ready.exists()
            },
            || format!("job with input {stage} never started: {}", evidence()),
        );
        // The early job passed before this dependent job started. Its inputs
        // stay unchanged through every parent merge and its proof is reused.
        let incoming_head = commit_repo_file(
            incoming,
            "canonical.txt",
            format!("{}\n", stage + 1),
            "parent advances while its child's job runs",
        );
        await_gate_activity(
            deadline,
            || {
                require_running();
                head() != previous
            },
            || format!("broker never merged input {}: {}", stage + 1, evidence()),
        );
        assert_merge_parents(&workspace.path, &previous, &incoming_head);
        previous = head();
    }
    let mut attempt = None;
    await_gate_activity(
        deadline,
        || {
            require_running();
            let observed = evidence();
            if observed["output_tail"]
                .as_str()
                .is_some_and(|tail| tail.contains("publication-gate-jobs-passed"))
            {
                attempt = observed["attempt_id"].as_str().map(ToOwned::to_owned);
            }
            attempt.is_some()
        },
        || format!("the real job gate never passed: {}", evidence()),
    );
    let attempt = attempt.unwrap();
    let accepted = head();
    let completed: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(workspace.path.join("target/fixture/completed-job.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(completed["head"], accepted);
    assert_eq!(completed["parent_input"], merges.to_string());
    assert_eq!(completed["chat_input"], "chat notes\n");
    assert_eq!(
        fs::read_to_string(workspace.path.join("target/fixture/early-runs")).unwrap(),
        "early\n",
        "a passed job with unchanged inputs must keep its proof through replans"
    );
    match mutation {
        Some("staged") => {
            seeddesk_atomic_file::write(workspace.path.join(NOTES), "ungated edit\n").unwrap();
            run_git(&workspace.path, &["add", NOTES]);
        }
        Some("untracked") => {
            seeddesk_atomic_file::write(workspace.path.join("new-source.txt"), "ungated source\n")
                .unwrap();
        }
        Some("commit") => {
            commit_file(
                &workspace.path,
                NOTES,
                "ungated commit\n",
                "unrelated HEAD move",
            );
        }
        None => {}
        _ => panic!("unknown source mutation"),
    }
    release_stand_in_gate(
        &workspace.path.join("target/fixture/publication"),
        "publish",
    );
    let (raw_status, stdout, stderr) = client.finish();
    let stdout = String::from_utf8_lossy(&stdout);
    let stderr = String::from_utf8_lossy(&stderr);
    wait_broker_idle_with(&broker, deadline, || {
        format!("publication never retired: {}", evidence())
    });
    let passed = mutation.is_none();
    assert_eq!(
        std::process::ExitStatus::from_raw(raw_status).success(),
        passed,
        "mutation={mutation:?}: stdout={stdout}; stderr={stderr}"
    );
    let end = inspector.completion(&attempt).unwrap();
    assert_eq!(end.succeeded, passed, "{end:?}");
    let state = broker.build_state();
    if passed {
        assert!(
            stdout.contains(&format!(
                "Mutator revision {accepted} passed every pending acceptance job."
            )),
            "{stdout}"
        );
        assert_eq!(state.attestation.as_ref().unwrap().head_oid, accepted);
        assert_eq!(end.revision_oid.as_deref(), Some(accepted.as_str()));
        assert_eq!(head(), accepted);
        assert!(!workspace.inspect().unwrap().uncommitted());
        assert!(inspector
            .inspect(&crate::gate::GateInspectionRequest {
                commit: Some(&accepted),
                ..Default::default()
            })
            .data["retained_acceptance"]["stands_for_requested_commit"]
            .as_bool()
            .unwrap());
    } else {
        assert!(
            state.attestation.is_none(),
            "ungated source received a proof"
        );
        assert!(
            !stdout.contains("passed every pending acceptance job"),
            "{stdout}"
        );
        let refusal = if mutation == Some("commit") {
            "refusing to accept an incoherent candidate"
        } else {
            "A Mutator candidate must be a clean committed snapshot"
        };
        assert!(stderr.contains(refusal), "{stderr}");
    }
    let log = read_gate_log(&workspace, &attempt);
    let footer = read_gate_log_footer(&log, "publication");
    assert_eq!(footer["result"], if passed { "passed" } else { "failed" });
    assert_eq!(end.revision_oid.as_deref(), Some(previous.as_str()));
}

#[test]
fn an_automatic_parent_merge_publishes_after_the_real_clean_source_check() {
    publication_after_merge(true, 1, None);
}

#[test]
fn successive_canonical_merges_publish_without_another_gate_invocation() {
    publication_after_merge(false, 2, None);
}

#[test]
fn real_source_mutations_after_an_automatic_merge_still_refuse_publication() {
    for mutation in ["staged", "untracked", "commit"] {
        publication_after_merge(true, 1, Some(mutation));
    }
}

//! Frontend integration tests that pair `HeadlessMutator` or frontend review
//! helpers with backend process lifecycle, coordinator child publication, and
//! official-update preparation.

use super::*;
use crate::coordinator_tools::CoordinatorToolCall;
use crate::frontend::{
    read_changed_file_diff, read_changes_without_worktree, ChangedFileReview, ChangedFileStatus,
};
use crate::portals::official_updates::{prepare_from_notice, OFFICIAL_UPSTREAM};

#[test]
fn a_shutdown_wait_allows_a_second_throttled_output_holder_scan() {
    seeddesk_test_seal::seal_test!();
    let mut headless = crate::frontend::headless::HeadlessMutator::open();
    let mut command = Command::new("/bin/sh");
    command.args(["-c", r#"printf '{"ready":true}\n'; exec sleep infinity"#]);
    let mut process = crate::agents::AgentProcess::start(command, Backend::Claude).unwrap();
    assert!(matches!(
        process
            .events
            .recv_timeout(test_budget(Duration::from_secs(10)))
            .unwrap(),
        crate::agents::AgentEvent::Message { .. }
    ));

    // Hold write end here; scan ignores self, forcing a second throttled pass like a racing fork.
    let writer = fs::OpenOptions::new()
        .write(true)
        .open(format!("/proc/{}/fd/1", process.child.id()))
        .unwrap();
    process.begin_fenced_termination();
    let leader = seeddesk_wait::Process::of_child(&process.child).unwrap();
    let deadline = crate::tests_prelude::test_deadline(Duration::from_secs(10));
    assert!(leader
        .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
        .unwrap());
    process.begin_fenced_termination();

    struct Writer(std::process::Child);
    impl Drop for Writer {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut writer = Writer(
        Command::new("/bin/sleep")
            .arg("infinity")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(writer))
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let scanned_at = seeddesk_core::clock::behaviour();
    process.begin_fenced_termination();
    assert!(writer.0.try_wait().unwrap().is_none());

    let mut polls = 0;
    let mut output_closed = false;
    headless.run_until_shutdown("the second scan to close the provider output", |_| {
        polls += 1;
        if polls == 2 {
            // Fail promptly if this wait freezes the clock, rather than
            // spending the hang guard waiting for an impossible retry.
            assert!(
                seeddesk_core::clock::behaviour_since(scanned_at) >= Duration::from_millis(500),
                "the shutdown wait froze the clock before the second cleanup scan"
            );
        }
        process.begin_fenced_termination();
        while let Ok(event) = process.events.try_recv_queued() {
            output_closed |= matches!(&event.event, crate::agents::AgentEvent::Ended);
        }
        output_closed && writer.0.try_wait().unwrap().is_some()
    });
    assert!(polls >= 2, "the first throttled scan unexpectedly finished");
    assert!(process.poll_fenced_termination().unwrap());
}

fn coordinator_model() -> AgentModel {
    AgentModel::first_offered(crate::Backend::Codex)
}

fn coordinator_fixture() -> (TempDir, ChatHostRuntime) {
    let (temporary, host, chat) = test_hosted_single_chat_for(943, coordinator_model());
    let mut runtime = test_chat_host_runtime(
        host,
        chat,
        "11111111-2222-4333-8444-555555555556",
        "0123456789abcdef0123456789abcdee",
        "i-943-children.sock",
    );
    assert!(runtime.core.push_user_message("Coordinate the work."));
    runtime.core.status = ChatStatus::Ready;
    (temporary, runtime)
}

fn coordinator_store(runtime: &ChatHostRuntime) -> ChatStore {
    runtime.host.session.ownership.store.clone()
}

fn coordinator_key(model: AgentModel) -> String {
    PickerChoice::of_agent(ChatAgent::chosen(model))
        .key()
        .to_owned()
}

fn make_coordinator(runtime: &ChatHostRuntime, models: &[AgentModel]) {
    coordinator_store(runtime)
        .write_coordinator_setting(
            &runtime.own_identity(),
            &CoordinatorSetting {
                enabled: true,
                inherit_subagent_limits: false,
                allowed: models.iter().map(|model| coordinator_key(*model)).collect(),
                set_by: CoordinatorSetter::Person,
            },
        )
        .unwrap();
}

#[test]
fn a_child_is_discoverable_only_after_its_coordinator_metadata_is_saved() {
    seeddesk_test_seal::seal_test!();
    let (temporary, mut runtime) = coordinator_fixture();
    make_coordinator(&runtime, &[coordinator_model()]);
    let store = coordinator_store(&runtime);
    let parent = runtime.own_identity();
    let repository = runtime.host.session.workspace.canonical_root.clone();
    let mut window = crate::frontend::headless::HeadlessMutator::open_in(temporary, repository);

    for request in ["blocked-title", "blocked-coordinator"] {
        let child = crate::coordinator_tools::spawn_child_identity(&parent, request, 0);
        let call = CoordinatorToolCall::SpawnChild {
            request_id: request.to_owned(),
            title: "Parser".to_owned(),
            opening: "Build the parser.".to_owned(),
            model: coordinator_model().context_key().to_owned(),
            start_commit: None,
            gate_mode: ChildGateMode::NoGates,
            coordinator_models: Some(BTreeSet::from([coordinator_model()
                .context_key()
                .to_owned()])),
            keep_after_integration: false,
            lands_itself: false,
            path_access: Vec::new(),
        };
        // Hold creation at a required metadata write, without depending on
        // which process wins the gap between publication and that write.
        let blocked = if request == "blocked-title" {
            store.name_path(&child)
        } else {
            store.coordinator_path(&child)
        };
        std::fs::create_dir(&blocked).unwrap();
        assert!(runtime.answer_coordinator_tool(&call).is_err());
        window.observe_store();
        assert!(
            !window
                .mutator
                .chats
                .iter()
                .any(|entry| entry.identity() == child),
            "a window must never discover a coordinator child as an ordinary handoff"
        );
        assert!(!store.log_path(&child).exists());

        std::fs::remove_dir(&blocked).unwrap();
        let reply = runtime.answer_coordinator_tool(&call).unwrap();
        assert_eq!(reply.data["chat"], child);
        window.observe_store();
        let entry = window
            .mutator
            .chats
            .iter()
            .find(|entry| entry.identity() == child)
            .expect("the completed child publication is discoverable");
        assert!(!entry.chat.has_agent_input());
        assert_eq!(entry.chat.custom_name.as_deref(), Some("Parser"));
        assert!(entry.chat.coordinator.as_ref().unwrap().enabled);
        let state = crate::chat_attention_state(entry, None, false, false);
        assert!(state.coordinated);
        assert!(!crate::chats_need_attention(std::iter::once(state)));
        assert_eq!(
            crate::attention_level(std::iter::once(state)),
            crate::AttentionLevel::Quiet,
            "an unsent coordinator opening must leave the attention summary empty"
        );
    }
    drop(runtime);
}

fn head(root: &Path) -> String {
    crate::checkout_git_stdout(root, &["rev-parse", "HEAD"], "read the test HEAD")
        .unwrap()
        .trim()
        .to_owned()
}

#[test]
fn a_prepared_official_update_shows_what_it_brings_in_before_anything_of_it_runs() {
    let (_temporary, root) = crate::tests_prelude::test_repository();
    let release = head(&root);
    run_git(&root, &["checkout", "-q", "-b", "official"]);
    seeddesk_atomic_file::write(root.join("official.txt"), "from upstream\n").unwrap();
    seeddesk_atomic_file::write(
        root.join("crates/seeddesk-desktop/src/main.rs"),
        "fn main() { official() }\n",
    )
    .unwrap();
    run_git(&root, &["add", "-A"]);
    run_git(&root, &["commit", "-q", "-m", "Official change"]);
    let target = head(&root);
    // The fork keeps its own customization on main; only the update check's observation ref holds
    // the official commit.
    run_git(&root, &["checkout", "-q", "main"]);
    seeddesk_atomic_file::write(root.join("mine.txt"), "customized\n").unwrap();
    run_git(&root, &["add", "-A"]);
    run_git(&root, &["commit", "-q", "-m", "My customization"]);
    run_git(
        &root,
        &["update-ref", "refs/seeddesk/official-upstream", &target],
    );
    run_git(&root, &["branch", "-q", "-D", "official"]);
    let fork = head(&root);
    let bytes = serde_json::to_vec(&json!({
        "schema": 1, "root": root, "upstream": OFFICIAL_UPSTREAM,
        "upstream_oid": target, "notice": {"key": target,
            "title": "Official updates", "detail": "Read the changes.",
            "opening": "Merge the exact official update, keeping both histories."}
    }))
    .unwrap();
    prepare_from_notice(&root, &bytes, &format!("prepare:official:{target}")).unwrap();
    let store = ChatStore::open(&root).unwrap();
    let identity = store.scan_chat_logs().unwrap().remove(0).0;

    let panel = read_changes_without_worktree(identity.clone(), &root, Some(&store)).unwrap();
    assert!(!panel.loading);
    assert_eq!(panel.floor, release);
    assert_eq!(panel.commits, 1);
    assert_eq!(panel.source.as_deref(), Some(root.as_path()));
    assert!(
        panel
            .against
            .starts_with("Nothing from this official update has run"),
        "{}",
        panel.against
    );
    assert!(
        panel
            .subtitle()
            .starts_with("Nothing from this official update has run"),
        "{}",
        panel.subtitle()
    );
    let listed = panel
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.status))
        .collect::<Vec<_>>();
    assert_eq!(
        listed,
        [
            (
                "crates/seeddesk-desktop/src/main.rs",
                ChangedFileStatus::Modified
            ),
            ("official.txt", ChangedFileStatus::Added),
        ]
    );
    assert!(panel.files.iter().all(|file| file.review
        == ChangedFileReview::Incoming {
            target: target.clone()
        }));
    let diff = read_changed_file_diff(&root, &panel.floor, &panel.files[0]).unwrap();
    assert!(diff.contains("-fn main() {}"), "{diff}");
    assert!(diff.contains("+fn main() { official() }"), "{diff}");
    // Reading it ran and changed nothing in the fork.
    assert_eq!(head(&root), fork);
    assert!(!root.join("official.txt").exists());
    assert!(
        crate::checkout_git_stdout(&root, &["status", "--porcelain"], "status")
            .unwrap()
            .trim()
            .is_empty()
    );

    // A chat prepared for anything else still has nothing to list.
    let other = read_changes_without_worktree("c".repeat(32), &root, Some(&store)).unwrap();
    assert!(other.files.is_empty() && other.source.is_none());
    // Once the update has been carried out, its worktree's card applies.
    let mut record = store.read_chat_scripted_turn(&identity).unwrap().unwrap();
    record.finished = true;
    store.write_chat_scripted_turn(&identity, &record).unwrap();
    let finished = read_changes_without_worktree(identity, &root, Some(&store)).unwrap();
    assert!(finished.files.is_empty() && finished.source.is_none());
}

fn git_with_input(root: &Path, args: &[&str], input: &str) -> String {
    use std::io::Write;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn an_incoming_official_update_lists_every_changed_file() {
    let (_temporary, root) = crate::tests_prelude::test_repository();
    let release = head(&root);
    let expected = 501;
    let blob = git_with_input(&root, &["hash-object", "-w", "--stdin"], "incoming\n");
    let mut entries =
        crate::checkout_git_stdout(&root, &["ls-tree", &release], "read release tree").unwrap();
    if !entries.is_empty() && !entries.ends_with('\n') {
        entries.push('\n');
    }
    for index in 0..expected {
        entries.push_str(&format!("100644 blob {blob}\tofficial-{index:04}.txt\n"));
    }
    let tree = git_with_input(&root, &["mktree"], &entries);
    let target = git_with_input(
        &root,
        &[
            "commit-tree",
            &tree,
            "-p",
            &release,
            "-m",
            "Large official update",
        ],
        "",
    );
    run_git(
        &root,
        &["update-ref", "refs/seeddesk/official-upstream", &target],
    );
    let bytes = serde_json::to_vec(&json!({
        "schema": 1, "root": root, "upstream": OFFICIAL_UPSTREAM,
        "upstream_oid": target, "notice": {"key": target,
            "title": "Official updates", "detail": "Read the changes.",
            "opening": "Merge the exact official update, keeping both histories."}
    }))
    .unwrap();
    prepare_from_notice(&root, &bytes, &format!("prepare:official:{target}")).unwrap();
    let store = ChatStore::open(&root).unwrap();
    let identity = store.scan_chat_logs().unwrap().remove(0).0;

    let panel = read_changes_without_worktree(identity, &root, Some(&store)).unwrap();
    assert_eq!(panel.files.len(), expected);
    assert!(
        panel
            .subtitle()
            .starts_with("Nothing from this official update has run; pressing Send runs it."),
        "{}",
        panel.subtitle()
    );
    assert!(
        !panel.subtitle().contains("not listed"),
        "{}",
        panel.subtitle()
    );
    assert_eq!(panel.files[0].path, "official-0000.txt");
    assert_eq!(
        panel.files[expected - 1].path,
        format!("official-{:04}.txt", expected - 1)
    );
}

#[track_caller]
fn answer_child_snapshot(
    window: &mut crate::frontend::headless::HeadlessMutator,
    index: usize,
    revision: u64,
    configure: impl FnOnce(&mut crate::ChatHostSnapshotWire),
) {
    let identity = window.mutator.chats[index].identity().to_owned();
    window.mutator.probe_shared_chat_at(index);
    let probe = window.host_request().expect("child snapshot probe");
    let mut response = crate::tests_prelude::test_snapshot_response(String::new());
    response.revision = revision;
    response.request_id = Some(probe.request_id.clone());
    response
        .guardian_epoch
        .clone_from(&probe.host.guardian_epoch);
    let Some(ChatHostWirePayload::Snapshot { snapshot }) = response.payload.as_mut() else {
        unreachable!();
    };
    snapshot.identity = identity;
    snapshot.host_pid = probe.host.host_pid;
    snapshot.revision = revision;
    snapshot.status = "ready".to_owned();
    configure(snapshot);
    window.answer_host(probe, response);
    window.mutator.poll_frontend_host_operations();
}

#[track_caller]
fn relay_coordinator_probe(
    window: &mut crate::frontend::headless::HeadlessMutator,
    parent_index: usize,
    coordinator: &mut ChatHostRuntime,
) {
    let wait_wire = coordinator.landing_wait_wire();
    window.mutator.chats[parent_index].shared.landing_wait = wait_wire;
    window.mutator.models_changed();
    window.mutator.reconcile_changed_chat_models();
    while window.host_request().is_some() {}
    window.mutator.probe_shared_chat_at(parent_index);
    let probe = window.host_request().expect("coordinator snapshot probe");
    let request = crate::tests_prelude::test_chat_host_wire_request(
        &probe.request_id,
        "11111111-2222-4333-8444-555555555556",
        "0123456789abcdef0123456789abcdee",
        probe.command.clone(),
    );
    let mut response = coordinator.answer_ipc(&request);
    assert!(response.ok, "{response:?}");
    response
        .guardian_epoch
        .clone_from(&probe.host.guardian_epoch);
    window.answer_host(probe, response);
    window.mutator.poll_frontend_host_operations();
    coordinator.poll_landing_wait();
}

#[track_caller]
fn spawn_test_child(
    coordinator: &mut ChatHostRuntime,
    window: &mut crate::frontend::headless::HeadlessMutator,
    request_id: &str,
    title: &str,
    lands_itself: bool,
) -> (String, usize) {
    let call = CoordinatorToolCall::SpawnChild {
        request_id: request_id.to_owned(),
        title: title.to_owned(),
        opening: "Implement the assigned work.".to_owned(),
        model: coordinator_model().context_key().to_owned(),
        start_commit: None,
        gate_mode: if lands_itself {
            ChildGateMode::Mandatory
        } else {
            ChildGateMode::NoGates
        },
        coordinator_models: None,
        keep_after_integration: false,
        lands_itself,
        path_access: Vec::new(),
    };
    let reply = coordinator.answer_coordinator_tool(&call).unwrap();
    let child = reply.data["chat"].as_str().unwrap().to_owned();
    let store = coordinator_store(coordinator);
    let mut recorder = store.open_recorder(&child).unwrap();
    recorder
        .record(&test_user_record(
            None,
            "Implement the assigned work.",
            None,
        ))
        .unwrap();
    drop(recorder);
    window.observe_store();
    let child_index = window.chat_index_of(&child);
    window.attach_host(child_index);
    window.mutator.chats[child_index].shared.owner_active = true;
    window.mutator.poll_shared_tail_at(child_index);
    assert!(window.mutator.chats[child_index].chat.has_agent_input());
    (child, child_index)
}

#[test]
fn children_wait_wakes_once_for_interim_child_provider_error_despite_landed_pending_and_candidate()
{
    use seeddesk_workflow::merge_manager_protocol::ProposalStatus;
    seeddesk_test_seal::seal_test!();
    let (temporary, mut coordinator) = coordinator_fixture();
    make_coordinator(&coordinator, &[coordinator_model()]);
    let store = coordinator_store(&coordinator);
    let parent = coordinator.own_identity();
    store.write_chat_auto_merge(&parent, true).unwrap();
    let repository = coordinator.host.session.workspace.canonical_root.clone();
    let mut window = crate::frontend::headless::HeadlessMutator::open_in(temporary, repository);
    window.observe_store();
    let parent_index = window.chat_index_of(&parent);
    window.attach_host(parent_index);
    window.mutator.chats[parent_index].shared.owner_active = true;

    let (child, child_index) =
        spawn_test_child(&mut coordinator, &mut window, "err-1", "Child", true);
    let (sibling, _sibling_index) =
        spawn_test_child(&mut coordinator, &mut window, "err-2", "Sibling", false);

    // Record an acknowledged interim report, a previously landed commit, a pending merge-manager
    // proposal, and an unsubmitted accepted commit so every condition that previously masked
    // child rest is active simultaneously.
    let interim = crate::ChildReport {
        evidence_manifest: None,
        mode: crate::ChildReportMode::Implementation,
        interim: true,
        reviewed_revision: None,
        commit: Some("a".repeat(40)),
        repositories: Vec::new(),
        summary: "Checkpoint commit.".to_owned(),
        verified: "Focused checks.".to_owned(),
        open_risks: "Second part remains.".to_owned(),
        accepted: true,
        reported_unix_ms: 11,
    };
    store.write_child_report(&child, &interim).unwrap();
    crate::children_wait::ChildChange::Report {
        chat: child.clone(),
        report: interim,
    }
    .acknowledge(&store)
    .unwrap();
    window.mutator.chats[child_index].chat.merged = Some("b".repeat(40));
    let mut queued_proposal = crate::tests_prelude::test_proposal(
        &format!("mutator/{child}/chat-2"),
        ProposalStatus::Queued,
    );
    queued_proposal.proposal_id = "proposal-2".to_owned();
    queued_proposal.submitted_unix_ms = 2_000;
    window.report_merge_manager_holding(vec![
        crate::tests_prelude::test_proposal(
            &format!("mutator/{child}/chat-2"),
            ProposalStatus::Landed {
                canonical_oid: "b".repeat(40),
            },
        ),
        queued_proposal,
    ]);
    let manager_record = crate::landing_wait::manager_landing_record(
        window
            .mutator
            .merge_manager_model
            .snapshot
            .as_deref()
            .unwrap(),
        &child,
    );
    assert!(manager_record.landed_oid.is_some() && manager_record.pending);

    coordinator.test_install_children_wait().unwrap();

    // Child's next turn ends in a recoverable provider error (e.g. HTTP 400 INVALID_ARGUMENT).
    let mut child_core = crate::ConversationCore::new(ChatAgent::chosen(coordinator_model()));
    assert!(child_core.push_user_message("Finish part 2."));
    child_core.fail_turn_recoverably(2, "INVALID_ARGUMENT (code 400)");
    let expected_error = child_core.last_turn_error.clone();
    assert_eq!(
        expected_error.as_deref(),
        Some("INVALID_ARGUMENT (code 400)")
    );

    answer_child_snapshot(&mut window, child_index, 2, |snapshot| {
        snapshot.status = "ready".to_owned();
        snapshot.candidate_action = Some(crate::CandidateAction::Try);
        snapshot.last_turn_error = expected_error.clone();
    });
    assert!(window.mutator.readiness.models);
    assert!(window.mutator.chats[child_index].rests_as_child());

    relay_coordinator_probe(&mut window, parent_index, &mut coordinator);
    assert!(
        store.read_landing_wait(&parent).unwrap().is_none(),
        "provider error must wake the parked coordinator"
    );
    let queued_after_first =
        serde_json::to_string(&store.read_chat_queued(&parent).unwrap()).unwrap();
    assert_eq!(
        queued_after_first
            .matches("provider error: INVALID_ARGUMENT (code 400)")
            .count(),
        1,
        "{queued_after_first}"
    );
    assert!(store.read_child_setting(&child).unwrap().unwrap().rest_told);

    // Re-parking while the sibling still runs must not wake a second time for the same error.
    coordinator.test_install_children_wait().unwrap();
    relay_coordinator_probe(&mut window, parent_index, &mut coordinator);
    assert!(
        store.read_landing_wait(&parent).unwrap().is_some(),
        "already-reported provider error must not wake twice (sibling {sibling} keeps the wait)"
    );
    assert_eq!(
        serde_json::to_string(&store.read_chat_queued(&parent).unwrap()).unwrap(),
        queued_after_first
    );
    drop(coordinator);
}

#[test]
fn children_wait_wakes_for_overdue_background_command_while_preserving_stop_button() {
    seeddesk_test_seal::seal_test!();
    let (temporary, mut coordinator) = coordinator_fixture();
    make_coordinator(&coordinator, &[coordinator_model()]);
    let store = coordinator_store(&coordinator);
    let parent = coordinator.own_identity();
    let repository = coordinator.host.session.workspace.canonical_root.clone();
    let mut window = crate::frontend::headless::HeadlessMutator::open_in(temporary, repository);
    window.observe_store();
    window.report_idle_merge_manager();
    let parent_index = window.chat_index_of(&parent);
    window.attach_host(parent_index);
    window.mutator.chats[parent_index].shared.owner_active = true;

    let (_child, child_index) =
        spawn_test_child(&mut coordinator, &mut window, "bg-1", "Background", false);
    coordinator.test_install_children_wait().unwrap();

    // While background tasks are still within grace, the child is running and not resting.
    answer_child_snapshot(&mut window, child_index, 2, |snapshot| {
        snapshot.status = "ready".to_owned();
        snapshot.background_tasks = 1;
        snapshot.background_tasks_overdue = false;
    });
    assert!(window.mutator.chats[child_index].agent_is_running());
    assert!(!window.mutator.chats[child_index].rests_as_child());
    relay_coordinator_probe(&mut window, parent_index, &mut coordinator);
    assert!(store.read_landing_wait(&parent).unwrap().is_some());

    // Once background tasks become overdue, Stop-button semantics (`agent_is_running`) stay intact
    // while child rest detection wakes the parked coordinator naming the background command.
    window.mutator.readiness.models = false;
    answer_child_snapshot(&mut window, child_index, 3, |snapshot| {
        snapshot.status = "ready".to_owned();
        snapshot.background_tasks = 1;
        snapshot.background_tasks_overdue = true;
    });
    assert!(window.mutator.readiness.models);
    assert!(
        window.mutator.chats[child_index].agent_is_running(),
        "overdue background command must keep Stop-button semantics intact"
    );
    assert!(window.mutator.chats[child_index].rests_as_child());
    relay_coordinator_probe(&mut window, parent_index, &mut coordinator);
    assert!(store.read_landing_wait(&parent).unwrap().is_none());
    let queued = serde_json::to_string(&store.read_chat_queued(&parent).unwrap()).unwrap();
    assert!(
        queued.contains(
            "came to rest without reporting work (a background command is still running)"
        ),
        "{queued}"
    );
    drop(coordinator);
}

#[test]
fn children_wait_tracks_plain_resting_child_after_settle_and_names_open_plan_items() {
    seeddesk_test_seal::seal_test!();
    let (temporary, mut coordinator) = coordinator_fixture();
    make_coordinator(&coordinator, &[coordinator_model()]);
    let store = coordinator_store(&coordinator);
    let parent = coordinator.own_identity();
    let repository = coordinator.host.session.workspace.canonical_root.clone();
    let mut window = crate::frontend::headless::HeadlessMutator::open_in(temporary, repository);
    window.observe_store();
    window.report_idle_merge_manager();
    let parent_index = window.chat_index_of(&parent);
    window.attach_host(parent_index);
    window.mutator.chats[parent_index].shared.owner_active = true;

    let (child, child_index) =
        spawn_test_child(&mut coordinator, &mut window, "plan-1", "Planned", false);
    let update = crate::plan::PlanUpdate {
        sections: vec![crate::plan::NewSection {
            title: "Steps".to_owned(),
            kind: crate::plan::SectionKind::Phase,
            after: None,
            items: vec![
                crate::plan::NewItem {
                    title: "Done step".to_owned(),
                    status: crate::plan::Status::Done,
                    ..Default::default()
                },
                crate::plan::NewItem {
                    title: "Open step 1".to_owned(),
                    status: crate::plan::Status::Doing,
                    ..Default::default()
                },
                crate::plan::NewItem {
                    title: "Open step 2".to_owned(),
                    status: crate::plan::Status::Todo,
                    ..Default::default()
                },
            ],
        }],
        ..Default::default()
    };
    let checked = crate::plan::Checked {
        now_unix_ms: 2,
        is_own_child: &|_| false,
        is_on_branch: &|_| false,
    };
    store
        .change_plan(
            &child,
            || crate::plan::Plan::new(1),
            |current| current.apply(&update, &checked),
        )
        .unwrap();

    coordinator.test_install_children_wait().unwrap();
    answer_child_snapshot(&mut window, child_index, 2, |snapshot| {
        snapshot.status = "ready".to_owned();
        snapshot.candidate_action = Some(crate::CandidateAction::Try);
    });
    relay_coordinator_probe(&mut window, parent_index, &mut coordinator);
    assert!(
        window.mutator.agents_at_rest.resting(&child),
        "resting child with candidate_action must still enter agents_at_rest"
    );
    assert!(
        store.read_landing_wait(&parent).unwrap().is_some(),
        "plain rest must wait AGENT_REST_SETTLES_AFTER before waking"
    );

    window.advance(crate::frontend::AGENT_REST_SETTLES_AFTER);
    window.mutator.models_changed();
    relay_coordinator_probe(&mut window, parent_index, &mut coordinator);
    assert!(store.read_landing_wait(&parent).unwrap().is_none());
    let queued = serde_json::to_string(&store.read_chat_queued(&parent).unwrap()).unwrap();
    assert!(
        queued.contains("came to rest without reporting work (2 plan items remain open)"),
        "{queued}"
    );
    drop(coordinator);
}

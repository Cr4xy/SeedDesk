use super::test_support::{
    begin_active_build, snapshot_command, test_agent_runner, test_claude_client, wire_request_for,
};
use super::*;
pub use super::{external_completions_are_held, HeldCompletions};
use crate::tests_prelude::*;

const EPOCH: &str = "98989898-7676-4545-8323-101010101010";
const NONCE: &str = "0f1e2d3c4b5a69780f1e2d3c4b5a6978";

fn resting_chat(id: u64) -> (TempDir, ChatHostRuntime) {
    let (temporary, mut host, chat) = test_hosted_single_chat(id);
    crate::hosted_hooks::harness_clock(temporary.path());
    host.session.retains_dormant_build = true;
    let mut runtime = test_chat_host_runtime(host, chat, EPOCH, NONCE, &format!("i-{id}.sock"));
    assert!(runtime.core.apply_and_record(TranscriptRecord::User {
        item: None,
        text: "Implement the chat's work.".to_owned(),
        at_unix_ms: None,
    }));
    runtime.core.status = ChatStatus::Ready;
    (temporary, runtime)
}

#[test]
fn a_failed_child_observation_retries_without_another_file_change_then_goes_quiet() {
    seeddesk_test_seal::seal_test!();
    let (temporary, mut runtime) = resting_chat(2413);
    let clock = crate::hosted_hooks::harness_clock(temporary.path());
    let path = runtime
        .host
        .session
        .ownership
        .store
        .coordinator_path(&runtime.own_identity());
    seeddesk_atomic_file::write(&path, b"incomplete").unwrap();
    runtime.poll_children();
    assert!(runtime.children_retry);
    let due = runtime
        .next_deadline()
        .expect("a failed read owns recovery");
    std::fs::remove_file(path).unwrap();
    clock.advance(due.saturating_duration_since(seeddesk_core::clock::behaviour()));
    runtime.poll_children();
    assert!(!runtime.children_retry);
    assert_eq!(runtime.next_deadline(), None);
}

/// The process owner retires this inert child even on an assertion unwind.
/// Frames are captured at the synchronous production writer admission.
#[track_caller]
fn ready_provider(runtime: &mut ChatHostRuntime) -> mpsc::Receiver<AgentWrite> {
    let identity =
        AgentIdentity::of_chat(runtime.core.agent, &runtime.host.session.workspace.identity)
            .unwrap()
            .unwrap();
    let mut sleeper = Command::new("/bin/sleep");
    sleeper.arg("infinity");
    let mut process = AgentProcess::start(sleeper, Backend::Claude).unwrap();
    let (writes, captured) = mpsc::sync_channel(MAX_QUEUED_AGENT_WRITES);
    process.input = AgentInput {
        writes,
        pending_fence: None,
        next_delivery_id: 1,
    };
    let mut client = test_claude_client(&identity, process);
    client.turn_active = false;
    let mut runner = test_agent_runner(identity, AgentClient::Claude(client));
    runner.session_recorded = false;
    runtime.host.session.runner = Some(runner);
    captured
}

fn preview_incompatible(runtime: &mut ChatHostRuntime) {
    let assessment = &mut runtime.host.session.workspace_assessment;
    assessment.eligibility = HotReloadEligibility::PreviewIncompatible {
        candidate: DesktopProtocolCompatibility {
            contract_key: Some(seeddesk_desktop_contract::current()),
            api_version: 34,
            state_schema: 23,
        },
        running: DesktopProtocolCompatibility {
            contract_key: Some(seeddesk_desktop_contract::current()),
            api_version: 33,
            state_schema: 22,
        },
    };
    assessment.base_advance = BaseAdvance::Commits(0);
    runtime.automatic_sync_requested = true;
}

#[track_caller]
fn arrived_ipc(
    runtime: &mut ChatHostRuntime,
    command: ChatHostWireCommand,
) -> mpsc::Receiver<ChatHostWireResponse> {
    let (requests, receiver) = mpsc::channel();
    runtime.ipc.requests = receiver;
    let (reply, response) = mpsc::sync_channel(1);
    requests
        .send(crate::host::wire::ChatHostIpcRequest {
            queued_at: seeddesk_core::clock::measurement(),
            request: wire_request_for(runtime, "11111111-2222-4333-8444-555555555555", command),
            reply,
        })
        .unwrap();
    response
}

#[test]
fn a_completed_observation_releases_waiting_work_in_the_same_tick() {
    let _held = HeldCompletions::new();
    let (_temporary, mut runtime) = resting_chat(2404);
    let writes = ready_provider(&mut runtime);
    runtime
        .host
        .session
        .runner
        .as_mut()
        .unwrap()
        .pending
        .push_back(PendingMessage::with_prompt_and_item(
            "freshly observed files".to_owned(),
            None,
            "user:2404".to_owned(),
        ));
    runtime.request_workspace_observation(true);
    let pending = runtime
        .workspace_observation_pending
        .expect("post-turn observation admitted");
    runtime.tick();
    assert!(runtime.refresh_before_dispatch);
    assert!(matches!(writes.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(runtime.host.session.message_is_waiting());

    let mut assessment = runtime.host.session.workspace_assessment.clone();
    assessment.base_advance = BaseAdvance::Commits(37);
    runtime
        .workspace_observation_sender
        .send(WorkspaceObservationResult {
            spend_observation: None,
            serial: pending.serial,
            chat_identity: runtime.host.session.workspace.identity.clone(),
            workspace_path: runtime.host.session.workspace.path.clone(),
            workspace_epoch: Some(pending.workspace_epoch),
            outcome: Ok(WorkspaceObservation::Local {
                assessment: Box::new(assessment),
                build_input_stamp: runtime.host.session.build_input_stamp.clone(),
                build_readiness: runtime.host.session.build_readiness,
                build_state_revision: runtime.host.session.build_state_revision,
                incoming_merge_forecast: None,
            }),
            settled: true,
            checkout_departures: None,
        })
        .unwrap();
    runtime.tick();
    assert_eq!(
        runtime.host.session.workspace_assessment.base_advance,
        BaseAdvance::Commits(37)
    );
    assert!(!runtime.refresh_before_dispatch);
    let frame: serde_json::Value =
        serde_json::from_slice(&writes.try_recv().expect("dispatch follows adoption").bytes)
            .unwrap();
    assert!(frame.to_string().contains("freshly observed files"));
    assert!(runtime
        .host
        .session
        .runner
        .as_ref()
        .unwrap()
        .delivery_in_flight
        .is_some());
    runtime.tick();
    assert!(matches!(writes.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[test]
fn queued_provider_work_precedes_optional_protocol_sync() {
    let _held = HeldCompletions::new();
    let (_temporary, mut runtime) = resting_chat(2405);
    let _writes = ready_provider(&mut runtime);
    let mut pending = PendingMessage::unsent("await provider evidence".to_owned());
    if let PendingMessage::User {
        dispatch_unknown, ..
    } = &mut pending
    {
        *dispatch_unknown = ProviderDispatchState::Unknown;
    }
    runtime
        .host
        .session
        .runner
        .as_mut()
        .unwrap()
        .pending
        .push_back(pending);
    preview_incompatible(&mut runtime);
    assert!(
        !runtime.schedule_automatic_protocol_sync_if_needed(),
        "queued provider work withholds optional sync at its admission point"
    );
    assert!(runtime.host.session.message_is_waiting());
    assert!(runtime.automatic_sync_pending.is_none());
    runtime
        .host
        .session
        .runner
        .as_mut()
        .unwrap()
        .pending
        .clear();
    assert!(
        runtime.schedule_automatic_protocol_sync_if_needed(),
        "the fixture can otherwise admit sync"
    );
    assert!(runtime.automatic_sync_pending.is_some());
}

#[test]
fn already_arrived_stop_precedes_optional_protocol_sync() {
    let _held = HeldCompletions::new();
    let (_temporary, mut runtime) = resting_chat(2406);
    let _writes = ready_provider(&mut runtime);
    preview_incompatible(&mut runtime);
    let response = arrived_ipc(&mut runtime, ChatHostWireCommand::Stop);
    runtime.tick();
    assert!(
        response
            .try_recv()
            .expect("this tick answers arrived IPC")
            .ok
    );
    assert!(runtime.automatic_sync_pending.is_none());
    assert_eq!(
        runtime.core.status,
        ChatStatus::Failed("you stopped this chat's agent".to_owned())
    );
}

#[test]
fn an_idle_tick_has_no_git_demand_and_snapshot_never_waits_for_a_preview_probe() {
    let _held = HeldCompletions::new();
    let (_temporary, mut runtime) = resting_chat(2407);
    runtime.next_workspace_refresh = seeddesk_core::clock::behaviour();
    runtime.tick();
    assert!(runtime.workspace_observation_pending.is_none());
    assert!(runtime.automatic_sync_pending.is_none());
    assert_eq!(runtime.next_workspace_observation_serial, 1);

    runtime.preview_probe_pending = Some(("held-candidate".to_owned(), "held-token".to_owned()));
    runtime.next_preview_liveness_check = seeddesk_core::clock::behaviour();
    let response = arrived_ipc(&mut runtime, snapshot_command());
    runtime.tick();
    assert!(
        response
            .try_recv()
            .expect("a withheld probe cannot delay IPC")
            .ok
    );
    assert!(runtime.preview_probe_pending.is_some());
    assert!(
        runtime.workspace_observation_pending.is_some(),
        "Snapshot asks the worker to observe files"
    );
    assert!(runtime.automatic_sync_pending.is_none());
    assert!(!runtime.automatic_sync_requested);
}

// Dead-provider background and subordinate reports are cleared before a
// post-turn observation is adopted by tick::tests::
// a_turn_coming_to_rest_tells_every_window_to_ask_its_host_again.

#[test]
fn idle_owner_has_no_housekeeping_deadline_and_retries_own_their_lifetime() {
    use seeddesk_wait::Bound;
    seeddesk_test_seal::seal_test!();
    let (temporary, mut runtime) = resting_chat(2410);
    let clock = crate::hosted_hooks::harness_clock(temporary.path());
    assert_eq!(runtime.next_deadline(), None);
    assert_eq!(
        super::readiness::Deadline::for_runtime(&runtime).remaining(),
        Some(Duration::MAX)
    );
    for _ in 0..100 {
        clock.advance(Duration::from_secs(60));
        assert_eq!(runtime.next_deadline(), None);
    }
    let now = seeddesk_core::clock::behaviour();
    runtime.owner_release_retry.failed(now);
    let deadline = runtime
        .next_deadline()
        .expect("a failed durable release owns a retry");
    let bound = super::readiness::Deadline::for_runtime(&runtime);
    assert_eq!(bound.remaining(), Some(deadline - now));
    clock.advance(deadline - now);
    assert_eq!(bound.remaining(), None);
    runtime.owner_release_retry = OwnerReleaseRetry::default();
    assert_eq!(runtime.next_deadline(), None);
}

#[test]
fn pending_transcript_bytes_own_a_single_sync_deadline() {
    seeddesk_test_seal::seal_test!();
    let (temporary, mut runtime) = resting_chat(2411);
    let clock = crate::hosted_hooks::harness_clock(temporary.path());
    runtime
        .core
        .recorder
        .as_mut()
        .unwrap()
        .record(&TranscriptRecord::Delta {
            item: "synthetic-stream".into(),
            text: "one delta".into(),
            model: None,
            at_unix_ms: None,
        })
        .unwrap();
    let deadline = runtime
        .next_deadline()
        .expect("unsynced output must reach disk even if the provider goes silent");
    clock.advance(deadline.saturating_duration_since(seeddesk_core::clock::behaviour()));
    runtime
        .core
        .recorder
        .as_mut()
        .unwrap()
        .sync_pending_if_due()
        .unwrap();
    assert_eq!(runtime.next_deadline(), None);
}

#[test]
fn a_clock_move_between_owner_work_and_wait_admission_cannot_postpone_its_deadline() {
    use seeddesk_wait::Bound;
    seeddesk_test_seal::seal_test!();
    let (temporary, mut runtime) = resting_chat(2414);
    let clock = crate::hosted_hooks::harness_clock(temporary.path());
    let now = seeddesk_core::clock::behaviour();
    runtime.owner_release_retry.failed(now);
    let due = runtime.next_deadline().unwrap();
    // The owner has already serviced this clock reading. Time advances
    // before it computes the bound of its following kernel wait.
    clock.advance(due - now);
    assert_eq!(runtime.next_deadline(), Some(due));
    assert_eq!(
        super::readiness::Deadline::for_runtime(&runtime).remaining(),
        None
    );
}

#[test]
fn deferred_provider_admission_owns_a_deadline_only_while_its_message_waits() {
    seeddesk_test_seal::seal_test!();
    let (temporary, mut runtime) = resting_chat(2415);
    let _writes = ready_provider(&mut runtime);
    let clock = crate::hosted_hooks::harness_clock(temporary.path());
    runtime
        .host
        .session
        .runner
        .as_mut()
        .unwrap()
        .pending
        .push_back(PendingMessage::unsent(
            "retry the bounded writer admission".to_owned(),
        ));
    let now = seeddesk_core::clock::behaviour();
    let delay = runtime.host.session.provider_admission_retry.failed(now);
    assert_eq!(runtime.next_deadline(), Some(now + delay));
    clock.advance(delay);
    assert!(runtime
        .host
        .session
        .provider_admission_retry
        .ready(seeddesk_core::clock::behaviour()));
    runtime
        .host
        .session
        .runner
        .as_mut()
        .unwrap()
        .pending
        .clear();
    assert_eq!(runtime.next_deadline(), None);
}

#[test]
fn ephemeral_vm_projection_changes_once_without_a_transcript_append() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = resting_chat(2412);
    let before = super::readiness::Projection::of(&runtime);
    let messages = runtime.core.transcript_messages_total;
    runtime.vm.grant("synthetic-lease".to_owned()).unwrap();
    let after = super::readiness::Projection::of(&runtime);
    assert!(
        before != after,
        "a VM grant must wake windows reading the host"
    );
    assert!(after == super::readiness::Projection::of(&runtime));
    assert_eq!(runtime.core.transcript_messages_total, messages);
    assert_eq!(runtime.next_deadline(), None, "an idle grant owns no timer");
}

#[test]
fn active_broker_build_wakes_gate_activity_and_changes_projection_for_focused_commands() {
    use std::os::fd::AsFd;

    #[track_caller]
    fn assert_activity_ready(activity: &impl AsFd, message: &str) {
        assert_eq!(
            seeddesk_wait::first_ready(
                &[(activity.as_fd(), seeddesk_wait::Interest::Readable)],
                &|| Some(Duration::ZERO),
            )
            .unwrap(),
            Some(0),
            "{message}"
        );
    }

    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = resting_chat(2413);
    runtime.tick();
    let initial_revision = runtime.revision;
    let before = super::readiness::Projection::of(&runtime);
    let activity = crate::gate::GATE_ACTIVITY.subscribe().unwrap();
    activity.clear().unwrap();

    let active = begin_active_build(&runtime);
    assert_activity_ready(
        &activity,
        "starting a brokered command must wake chat-host gate activity",
    );
    activity.clear().unwrap();
    let started = super::readiness::Projection::of(&runtime);
    assert!(
        before != started,
        "starting a focused command must change the host projection"
    );
    assert!(started == super::readiness::Projection::of(&runtime));
    runtime.tick();
    let started_revision = runtime.revision;
    assert_ne!(started_revision, initial_revision);

    let diagnostic = crate::DiagnosticOperation {
        inputs: None,
        operation: "focused_command".to_owned(),
        vm_case: None,
        vm_selection: None,
        command: Some("./fake-focused.sh".to_owned()),
        fresh_install: None,
    };
    active.mark_diagnostic(diagnostic);
    assert_activity_ready(
        &activity,
        "classifying a brokered diagnostic must wake chat-host gate activity",
    );
    activity.clear().unwrap();
    let classified = super::readiness::Projection::of(&runtime);
    assert!(started != classified);
    runtime.tick();
    let classified_revision = runtime.revision;
    assert_ne!(classified_revision, started_revision);
    runtime.tick();
    assert_eq!(
        runtime.revision, classified_revision,
        "unchanged active-gate projection must not churn revision on subsequent ticks"
    );

    drop(active);
    assert_activity_ready(
        &activity,
        "ending a brokered command must wake chat-host gate activity",
    );
    let ended = super::readiness::Projection::of(&runtime);
    assert!(ended == before);
    runtime.tick();
    assert_ne!(
        runtime.revision, classified_revision,
        "ending a focused command must bump revision so conditional snapshots clear progress"
    );
}

use super::{parked_handover::*, suspension::SuspensionController, *};
use crate::store::{test_saved_gate_wait, test_saved_landing_wait};
use crate::tests_prelude::*;

const EPOCH: &str = "11111111-2222-4333-8444-555555555555";
const NONCE: &str = "0123456789abcdef0123456789abcdef";
const CONVERT: &str = "11111111-1111-4111-8111-111111111111";
const HAND: &str = "22222222-2222-4222-8222-222222222222";

fn waits() -> Vec<WaitRecord> {
    let mut gate = test_saved_gate_wait();
    gate.model = AgentModel::ClaudeOpus;
    let mut landing = test_saved_landing_wait();
    landing.model = gate.model;
    let mut children = landing.clone();
    children.children = true;
    children.chats.clear();
    let mut coordinator = landing.clone();
    coordinator.children = false;
    coordinator.coordinator = true;
    vec![
        WaitRecord::Gate(gate),
        WaitRecord::Landing(landing),
        WaitRecord::Landing(children),
        WaitRecord::Landing(coordinator),
        WaitRecord::Restart(crate::restart_wait::DurableRestartWait {
            id: "7".repeat(32),
            model: AgentModel::ClaudeOpus,
            commit: None,
            called_session: "old".to_owned(),
            // The ending was saved before its continuation was retired.
            // Live session evidence is exercised by the headless restart tests.
            timer: None,
            woke: Some(crate::restart_wait::RestartWake::Person),
            running: crate::restart_wait::RunningSession {
                session: "old".to_owned(),
                ..Default::default()
            },
        }),
        WaitRecord::ReleaseCheck(crate::release_check_wait::DurableReleaseCheckWait {
            id: "8".repeat(32),
            model: AgentModel::ClaudeOpus,
            wake_on: crate::landing_wait::WakeOn::All,
            runs: vec![crate::release_check_wait::WatchedReleaseCheck {
                run_id: "20261216T210000Z-all-tests-a1b2c3".to_owned(),
                check: "all-tests".to_owned(),
                check_name: Some("All tests".to_owned()),
                commit: "1".repeat(40),
                state: crate::release_check_wait::ObservedRunState::Running,
                detail: None,
            }],
            started_unix_ms: 1_000,
            ended_unix_ms: None,
            trigger_run_id: None,
            woke: Some(crate::release_check_wait::ReleaseCheckWake::Person),
        }),
    ]
}

fn fixture(record: &WaitRecord) -> (TempDir, ChatHostRuntime) {
    let (temporary, host, chat) = test_hosted_single_chat(2491);
    let mut runtime = test_chat_host_runtime(host, chat, EPOCH, NONCE, "i-2491-park.sock");
    let store = runtime.host.session.ownership.store.clone();
    let identity = runtime.host.session.workspace.identity.clone();
    runtime.core.status = ChatStatus::Ready;
    runtime.merge_indicator_observed = true;
    assert!(runtime
        .core
        .push_user_message("Keep the person's original task."));
    store
        .write_agent_session(
            &identity,
            &AgentSession {
                schema: CHAT_SIDECAR_SCHEMA,
                backend: crate::RecordedBackend::Claude,
                id: "original-conversation".to_owned(),
            },
        )
        .unwrap();
    let mut roster = MixedRoster::empty();
    roster.entry(AgentModel::CodexSol).session = Some("chosen-conversation".to_owned());
    store.write_mixed_roster(&identity, &roster).unwrap();
    store
        .publish_wait(&identity, record)
        .require_durable()
        .unwrap();
    runtime.suspension = SuspensionController::recover(&store, &identity);
    (temporary, runtime)
}

fn ask(
    runtime: &mut ChatHostRuntime,
    id: &str,
    command: ChatHostWireCommand,
) -> ChatHostWireResponse {
    runtime.answer_ipc(&test_chat_host_wire_request(id, EPOCH, NONCE, command))
}

fn handover(runtime: &ChatHostRuntime) -> ChatHostWireCommand {
    ChatHostWireCommand::Handover {
        text: "the window's earlier prepared prompt".to_owned(),
        model: AgentModel::CodexSol,
        fed: runtime.core.transcript_messages_total,
    }
}

fn queued(runtime: &ChatHostRuntime) -> Vec<QueuedMessageRecord> {
    runtime
        .host
        .session
        .ownership
        .store
        .read_chat_queued(&runtime.host.session.workspace.identity)
        .unwrap()
}

#[test]
fn parked_conversion_preserves_every_wait_session_and_roster_without_starting_a_provider() {
    seeddesk_test_seal::seal_test!();
    for record in waits() {
        let (_temporary, mut runtime) = fixture(&record);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        // A completely unusable original executable cannot obstruct conversion.
        runtime.executables.claude = PathBuf::from("/no-original-provider");
        let response = ask(&mut runtime, CONVERT, ChatHostWireCommand::ToMixed);
        assert!(response.ok, "{response:?}");
        assert!(runtime.provider_parked());
        assert!(runtime.host.session.runner.is_none());
        assert!(queued(&runtime).is_empty());
        let WaitRecovery::Recovered(saved) = store.recover_wait(&identity) else {
            panic!("the wait was lost")
        };
        assert_eq!(*saved, record);
        assert!(store.read_agent_session(&identity).unwrap().is_none());
        let roster = store.read_mixed_roster(&identity).unwrap();
        assert_eq!(
            roster.session(AgentModel::ClaudeOpus).unwrap().id,
            "original-conversation"
        );
        assert_eq!(
            roster.session(AgentModel::CodexSol).unwrap().id,
            "chosen-conversation"
        );
        assert_eq!(roster.fed(AgentModel::ClaudeOpus), 1);
        let total = runtime.core.transcript_messages_total;
        assert!(ask(&mut runtime, CONVERT, ChatHostWireCommand::ToMixed).ok);
        assert_eq!(runtime.core.transcript_messages_total, total);
        // Re-reading all durable state after conversion leaves the original
        // model as the default for the eventual continuation.
        runtime.suspension = SuspensionController::recover(&store, &identity);
        runtime.host.session.roster = Some(store.read_mixed_roster(&identity).unwrap());
        runtime
            .end_suspension_for_input(crate::host::wake::WakeCause::Person)
            .unwrap();
        assert!(!runtime.provider_parked());
        assert!(matches!(
            queued(&runtime).as_slice(),
            [QueuedMessageRecord::Handover {
                model: AgentModel::ClaudeOpus,
                ..
            }]
        ));
        let once = queued(&runtime);
        runtime
            .end_suspension_for_input(crate::host::wake::WakeCause::Person)
            .unwrap();
        assert_eq!(queued(&runtime), once);
    }
}

#[test]
fn parked_handover_routes_each_continuation_once_to_the_chosen_model_without_the_original() {
    seeddesk_test_seal::seal_test!();
    for record in waits() {
        let (_temporary, mut runtime) = fixture(&record);
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.host.session.workspace.identity.clone();
        runtime.executables.claude = PathBuf::from("/no-original-provider");
        assert!(ask(&mut runtime, CONVERT, ChatHostWireCommand::ToMixed).ok);
        runtime.core.voice = Some(AgentModel::ClaudeOpus);
        runtime.core.fail_turn_for_usage(
            1,
            Backend::Claude,
            UsageLimitWindowKind::Credential,
            "The original provider's account is unavailable.",
        );
        assert!(runtime.core.usage_limit.is_some());
        let executable = runtime.host.session.workspace.path.join("chosen-provider");
        seeddesk_test_seal::descriptors::write_executable(
            &executable,
            b"#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
        )
        .unwrap();
        runtime.executables.codex = executable;
        let active = ActiveBrokerBuild::begin(
            &runtime.host.session.build_broker.build_state,
            &runtime.host.session.build_broker.active_builds,
        )
        .unwrap();
        let command = handover(&runtime);
        let answer = ask(&mut runtime, HAND, command.clone());
        assert!(answer.ok, "{answer:?}");
        assert!(!runtime.provider_parked());
        assert!(runtime.core.usage_limit.is_none());
        assert!(
            open_chat_log(&store.log_path(&identity))
                .unwrap()
                .unwrap()
                .usage_limit
                .is_none(),
            "a restart must not restore the original provider's usage wait"
        );
        assert!(
            runtime.host.session.build_broker.build_in_progress(),
            "ending the agent's wait cancelled independent broker work"
        );
        drop(active);
        assert!(
            runtime.host.session.runner.is_none(),
            "handover queues before provider startup"
        );
        assert!(
            runtime.next_deadline().is_some(),
            "the queued handover must start without a window polling"
        );
        let expected_revision = runtime.revision;
        let retire = ask(
            &mut runtime,
            "33333333-3333-4333-8333-333333333333",
            ChatHostWireCommand::Retire { expected_revision },
        );
        assert!(
            matches!(
                retire.payload,
                Some(ChatHostWirePayload::Command {
                    accepted: false,
                    ..
                })
            ),
            "{retire:?}"
        );
        let once = queued(&runtime);
        let [QueuedMessageRecord::Handover {
            model,
            text,
            item,
            fed,
            ..
        }] = once.as_slice()
        else {
            panic!("{once:?}")
        };
        assert_eq!(*model, AgentModel::CodexSol);
        assert!(is_parked_handover(item));
        assert!(text.contains("Keep the person's original task."));
        assert_eq!(
            text.matches("Mutator resumed this conversation").count(),
            1,
            "{text}"
        );
        assert!(*fed <= runtime.core.transcript_messages_total);
        assert!(ask(&mut runtime, HAND, command.clone()).ok);
        assert_eq!(queued(&runtime), once);
        // Lost response / new host: the outbox and roster, not a receipt in
        // this incarnation, retain both the selection and exact continuation.
        runtime.wire_receipts = ChatHostWireReceipts::default();
        runtime.suspension = SuspensionController::recover(&store, &identity);
        assert!(ask(&mut runtime, HAND, command).ok);
        assert_eq!(queued(&runtime), once);
        assert_eq!(
            chat_host_queue_recovery(
                &store,
                &identity,
                ChatAgent::Mixed,
                runtime.core.transcript_messages_total
            )
            .unwrap(),
            ChatHostQueueRecovery::Mixed(AgentModel::CodexSol)
        );
        assert!(runtime.recover_pending_provider_if_due());
        assert_eq!(
            runtime.host.session.runner.as_ref().unwrap().identity.model,
            AgentModel::CodexSol
        );
    }
}

#[test]
fn a_restart_between_handover_commit_and_wait_retirement_retains_the_chosen_model() {
    seeddesk_test_seal::seal_test!();
    let record = waits().remove(0);
    let (temporary, mut runtime) = fixture(&record);
    let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
    let store = runtime.host.session.ownership.store.clone();
    let identity = runtime.host.session.workspace.identity.clone();
    assert!(ask(&mut runtime, CONVERT, ChatHostWireCommand::ToMixed).ok);
    runtime.executables.codex = PathBuf::from("/bin/true");
    store.fail_next_gate_wait_clear_for_test(&identity);
    let command = handover(&runtime);
    let answer = ask(&mut runtime, HAND, command.clone());
    assert!(!answer.ok && answer.retryable, "{answer:?}");
    assert!(runtime.provider_parked());
    let once = queued(&runtime);
    assert!(!runtime.recover_pending_provider_if_due());
    assert!(
        runtime.next_deadline().is_some(),
        "the saved handover must retry without a window polling it"
    );
    let total = runtime.core.transcript_messages_total;
    runtime.poll_suspension();
    runtime.poll_suspension();
    assert_eq!(
        runtime.core.transcript_messages_total, total,
        "a held retry must not repeat its failure notice"
    );
    clock.advance(Duration::from_secs(1));
    // Crash recovery may still find the pre-unlink wait after an unfenced
    // retirement. Its own ID must append neither a second catch-up nor wake.
    store
        .publish_wait(&identity, &record)
        .require_durable()
        .unwrap();
    runtime.suspension = SuspensionController::recover(&store, &identity);
    runtime.wire_receipts = ChatHostWireReceipts::default();
    runtime.poll_suspension();
    assert!(!runtime.provider_parked());
    assert_eq!(queued(&runtime), once);
    assert!(ask(&mut runtime, HAND, command).ok);
    assert_eq!(queued(&runtime), once);
}

#[test]
fn natural_wake_before_handover_is_replaced_only_while_its_delivery_is_still_unclaimed() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture(&waits().remove(0));
    assert!(ask(&mut runtime, CONVERT, ChatHostWireCommand::ToMixed).ok);
    let command = handover(&runtime);
    runtime.suspension.gate_mut().unwrap().durable.outcome = Some("The gate passed.".to_owned());
    runtime.poll_gate_wait();
    assert!(!runtime.provider_parked());
    runtime.executables.codex = PathBuf::from("/bin/true");
    let answer = ask(&mut runtime, HAND, command);
    assert!(answer.ok, "{answer:?}");
    let once = queued(&runtime);
    let [QueuedMessageRecord::Handover { text, model, .. }] = once.as_slice() else {
        panic!("{once:?}")
    };
    assert_eq!(*model, AgentModel::CodexSol);
    assert_eq!(text.matches("Mutator resumed this conversation").count(), 1);
    assert!(text.contains("The gate passed."));
}

#[test]
fn converted_wait_carries_outstanding_solo_catch_up_once() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture(&waits().remove(0));
    assert!(runtime.core.apply_and_record(TranscriptRecord::Solo {
        model: AgentModel::ClaudeOpus,
        fed: 0,
    }));
    assert!(ask(&mut runtime, CONVERT, ChatHostWireCommand::ToMixed).ok);
    assert_eq!(
        runtime
            .host
            .session
            .roster
            .as_ref()
            .unwrap()
            .fed(AgentModel::ClaudeOpus),
        0
    );
    runtime
        .end_suspension_for_input(crate::host::wake::WakeCause::Person)
        .unwrap();
    let once = queued(&runtime);
    let [QueuedMessageRecord::Handover { text, .. }] = once.as_slice() else {
        panic!("{once:?}")
    };
    assert_eq!(text.matches("Keep the person's original task.").count(), 1);
    assert_eq!(text.matches("Mutator resumed this conversation").count(), 1);
    runtime
        .end_suspension_for_input(crate::host::wake::WakeCause::Person)
        .unwrap();
    assert_eq!(queued(&runtime), once);
}

#[test]
fn active_work_queued_input_and_stop_still_fence_parked_conversion_and_handover() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture(&waits().remove(0));
    runtime.core.status = ChatStatus::Streaming;
    let response = ask(&mut runtime, CONVERT, ChatHostWireCommand::ToMixed);
    assert!(!response.ok && response.retryable, "{response:?}");
    runtime.core.status = ChatStatus::Ready;
    let store = runtime.host.session.ownership.store.clone();
    let identity = runtime.host.session.workspace.identity.clone();
    store
        .write_chat_queued(
            &identity,
            &[QueuedMessageRecord::Instruction {
                item: "queued-input".to_owned(),
                text: "new input".to_owned(),
                recorded: true,
                prompt: None,
                carried: Vec::new(),
                dispatch_unknown: ProviderDispatchState::Ready,
            }],
        )
        .unwrap();
    assert!(!ask(&mut runtime, CONVERT, ChatHostWireCommand::ToMixed).ok);
    store.write_chat_queued(&identity, &[]).unwrap();
    assert!(ask(&mut runtime, CONVERT, ChatHostWireCommand::ToMixed).ok);
    runtime.core.background_tasks = 1;
    let command = handover(&runtime);
    assert!(!ask(&mut runtime, HAND, command.clone()).ok);
    assert!(runtime.provider_parked());
    assert!(queued(&runtime).is_empty());
    runtime.core.background_tasks = 0;
    runtime.suspension.begin_stop();
    assert!(!ask(&mut runtime, HAND, command).ok);
    assert!(runtime.provider_parked());
}

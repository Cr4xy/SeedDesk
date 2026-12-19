//! Provider setting changes racing an ordinary turn's completion. The held
//! double finishes that turn before reading and refusing the pause steer.

use super::hosted::{
    chat_after_a_first_turn, codex_answer, projection, provider_pid, send_and_await,
};
use super::*;
use crate::frontend::headless::hosted::streaming::StreamBoundary;
use crate::frontend::headless::HeadlessMutator;
use crate::{
    CoordinatorSetter, CoordinatorSetting, ProviderDispatchState, ProviderRestartReason,
    QueuedMessageRecord, SubagentLimitPhase,
};

const STEP: Duration = Duration::from_millis(500);

#[test]
fn coordinator_role_change_restarts_after_the_finished_turn_refuses_its_pause() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_hosted(temporary, repository);
    headless.report_idle_merge_manager();
    let (index, identity) = chat_after_a_first_turn(&mut headless);
    let store = headless.mutator.chat_store.clone();
    let original_session = store.read_agent_session(&identity).unwrap().unwrap();
    let mut hold = headless.hosted().hold_codex_turn(&identity, 2);
    headless.focus();
    headless.type_text("Keep working");
    headless.press_key(Keysym::Return, None);
    let accepted = hold.wait_at(&mut headless, StreamBoundary::TurnAccepted);
    let original_provider = provider_pid(&headless, &identity);
    assert_eq!(accepted.thread, original_session.id);
    headless.run_until("the window to see the held turn", |headless| {
        headless.mutator.chats[index].agent_is_running()
    });
    let diagnostics_before = headless.hosted().host_diagnostics().len();
    store
        .write_coordinator_setting(
            &identity,
            &CoordinatorSetting {
                enabled: true,
                inherit_subagent_limits: false,
                allowed: [
                    PickerChoice::of_agent(headless.mutator.chats[index].chat.agent)
                        .key()
                        .to_owned(),
                ]
                .into(),
                set_by: CoordinatorSetter::Person,
            },
        )
        .unwrap();
    let mut pause = None;
    headless.run_until_time_passes(
        "the host to steer its pause into the held turn",
        STEP,
        |_| {
            pause = store.read_subagent_handoff(&identity).unwrap();
            pause.as_ref().is_some_and(|handoff| {
                assert_eq!(handoff.reason, ProviderRestartReason::ToolRoles);
                assert_eq!(handoff.phase, SubagentLimitPhase::Waiting);
                let item = format!("subagent-limit:{}:pause", handoff.id);
                store
                    .read_chat_queued(&identity)
                    .unwrap()
                    .iter()
                    .any(|record| {
                        matches!(
                            record,
                            QueuedMessageRecord::Instruction {
                                item: queued,
                                dispatch_unknown: ProviderDispatchState::Unknown,
                                ..
                            } if queued == &item
                        )
                    })
            })
        },
    );
    assert!(pause.is_some());
    hold.check_held(&mut headless, &accepted);
    hold.release(&mut headless, &accepted).unwrap();
    let chunk = hold.wait_at(&mut headless, StreamBoundary::FirstChunk);
    hold.release(&mut headless, &chunk).unwrap();
    let completed = hold.wait_at(&mut headless, StreamBoundary::CompletionPending);
    hold.release(&mut headless, &completed).unwrap();

    // The double's stdin reader processes the queued steer only after emitting turn/completed;
    // assert this host diagnostic to prove refusal handling without sleeping or racing window
    // Ready.
    headless.run_until(
        "the host to handle the completed turn's steer refusal",
        |headless| {
            headless.hosted().host_diagnostics()[diagnostics_before..]
                .contains("mutator_steer_refused")
        },
    );
    // This is durable rejection evidence published before the provider's
    // handler logs its refusal. Inspecting the live queue here would race
    // the next attempt, which legitimately becomes Unknown again.
    let diagnostics = headless.hosted().host_diagnostics();
    assert!(
        diagnostics[diagnostics_before..]
            .contains(&format!("mutator_pending_submit_refused chat={identity}")),
        "a positively refused pause must leave its in-flight state before its response is handled"
    );

    headless.run_until_time_passes(
        "the provider to restart and resume the task",
        STEP,
        |headless| {
            store.read_subagent_handoff(&identity).unwrap().is_none()
                && projection(headless, &identity)
                    .iter()
                    .any(|(speaker, text)| {
                        *speaker == Speaker::Agent
                            && text.contains("Mutator resumed this same conversation")
                    })
                && !headless.mutator.chats[index].agent_is_running()
        },
    );
    let replacement = provider_pid(&headless, &identity);
    assert_ne!(original_provider, replacement);
    assert_eq!(
        store.read_agent_session(&identity).unwrap(),
        Some(original_session)
    );
    let arguments = fs::read(format!("/proc/{replacement}/cmdline")).unwrap();
    let arguments = String::from_utf8_lossy(&arguments);
    assert!(
        arguments.contains(crate::vm_bridge::TOOL_ROLES_ENV),
        "{arguments}"
    );
    assert!(arguments.contains("coordinator"), "{arguments}");
    assert_eq!(
        projection(&headless, &identity)
            .iter()
            .filter(|(speaker, text)| {
                *speaker == Speaker::Instruction
                    && text.starts_with("This chat's coordinator mode or allowed models changed")
            })
            .count(),
        1,
        "retrying the pause must not duplicate its transcript notice"
    );
    headless.focus();
    headless.type_text("Continue after the change");
    send_and_await(
        &mut headless,
        index,
        &codex_answer("Continue after the change"),
    );
    assert!(store.read_chat_queued(&identity).unwrap().is_empty());
}

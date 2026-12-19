//! Whole-session integration tests on real chat hosts, guardian processes, and provider doubles
//! without a display (harness in frontend/headless/hosted.rs); VM-only coverage is controller
//! launch and broker bar scan-out.

use super::hosted::{
    children_of, codex_answer, new_codex_chat, parent_of, projection, runs, select, send_and_await,
    texts, transcript,
};
use super::*;
use crate::frontend::headless::hosted::set_session;
use crate::frontend::headless::HeadlessMutator;
use crate::frontend::restart::{arm_restart_notices, restart_notice_model, RestartNoticeTarget};

/// What every hosted message is stamped with: the moment it was sent, on the
/// session's wall clock, which starts at `2026-01-01 12:00:00 UTC` and moves
/// only when a test moves it.
const SENT_AT_START: &str = "[Sent 2026-01-01 12:00:00 +00:00]";
const RESTARTED: &str = "SeedDesk was restarted while you were working.";
fn diagnostics_containing(fragment: &str) -> Vec<String> {
    crate::recorded_diagnostics()
        .into_iter()
        .filter(|line| line.contains(fragment))
        .collect()
}

#[track_caller]
fn provider_of(headless: &HeadlessMutator, identity: &str, script: &str) -> u32 {
    provider_process_matching(headless, identity, script)
        .unwrap_or_else(|| panic!("the host of {identity} runs no {script}"))
}

#[test]
fn a_chat_a_restart_interrupted_is_taken_up_again_and_told_so_exactly_once() {
    seeddesk_test_seal::seal_test!();
    set_session("seeddesk-session-before");
    let mut headless = HeadlessMutator::open_hosted_with_providers();
    let (index, identity) = new_codex_chat(&mut headless);
    headless.type_text("Working");
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
    send_and_await(&mut headless, index, &codex_answer("Working"));

    let store = headless.mutator.chat_store.clone();
    let chat = &headless.mutator.chats[index].chat;
    let model = restart_notice_model(chat.agent, chat.voice).expect("a single-model chat");
    let armed = arm_restart_notices(
        &store,
        &[RestartNoticeTarget {
            identity: identity.clone(),
            model,
        }],
        Some("seeddesk-session-before"),
    );
    assert_eq!(armed, std::slice::from_ref(&identity));
    let notice = store.restart_notice_path(&identity);
    assert!(notice.exists());
    let host_before = headless.hosted().host_pid(&identity).expect("a host");
    let provider_before = provider_of(&headless, &identity, "fake_codex.py");

    let mut headless = headless.restart_hosted("seeddesk-session-after");
    // A host continues a chat by itself only once the window has told it the
    // chat's merge stage, which the window learns from the merge manager.
    headless.report_idle_merge_manager();
    // The old guardian waited, as it went, until every process it ran had
    // exited and been reaped, so nothing of the old session is left by now.
    assert!(
        !runs(host_before) && !runs(provider_before),
        "the restart left the old host or its agent running"
    );
    headless.run_until("the new window to list the interrupted chat", |headless| {
        headless
            .mutator
            .chats
            .iter()
            .any(|entry| entry.identity() == identity)
    });
    let index = headless.chat_index_of(&identity);
    let found = "mutator_restart_notices_found interrupted=1 armed=0\n";
    assert_eq!(
        diagnostics_containing("mutator_restart_notices_found"),
        [found],
        "the window did not read exactly the one interrupted chat out of the store"
    );
    let restarted = |headless: &HeadlessMutator| {
        headless
            .hosted()
            .provider_inputs()
            .iter()
            .filter(|input| input.contains(RESTARTED))
            .count()
    };
    headless.run_until_time_passes(
        "the interrupted chat to be taken up and its agent told",
        Duration::from_millis(500),
        |headless| {
            restarted(headless) == 1
                && !headless.mutator.chats[index].agent_is_running()
                && !notice.exists()
        },
    );
    let host_after = headless.hosted().host_pid(&identity).expect("a new host");
    assert_eq!(
        parent_of(host_after),
        std::process::id(),
        "the new guardian did not start the chat's host"
    );
    assert!(headless
        .hosted()
        .host_diagnostics()
        .contains(&format!("mutator_restart_notice_queued chat={identity}")));
    assert!(
        headless.hosted().host_diagnostics().contains(&format!(
            "mutator_chat_resumed chat={identity} backend=codex"
        )),
        "the chat was not resumed on its own agent"
    );
    let told = headless.hosted().provider_inputs();
    assert!(
        told.len() == 2 && told[0] == "Working" && told[1].starts_with(RESTARTED),
        "{told:?}"
    );

    let index = select(&mut headless, &identity);
    headless.focus();
    headless.type_text("Again");
    send_and_await(&mut headless, index, &codex_answer("Again"));
    assert_eq!(
        restarted(&headless),
        1,
        "the restart message was delivered again"
    );
    let told = headless.hosted().provider_inputs();
    assert!(
        told.len() == 3 && told[1].starts_with(RESTARTED) && told[2] == "Again",
        "{told:?}"
    );
    assert!(
        !notice.exists(),
        "the delivered notice was left in the store"
    );
}
#[test]
fn a_claude_chat_beside_a_codex_chat_hears_only_its_own_messages_and_is_priced_per_turn() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_hosted_with(
        temporary,
        repository,
        &[Backend::Codex, Backend::Claude],
    );
    let (codex_index, codex) = new_codex_chat(&mut headless);
    headless.type_text("Hi");
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
    send_and_await(&mut headless, codex_index, &codex_answer("Hi"));

    headless.click_area(crate::new_chat_button_area(headless.mutator.sidebar_width));
    headless.settle_filesystem();
    let sonnet = headless
        .mutator
        .picker_layout()
        .options
        .into_iter()
        .find(|(choice, _)| *choice == PickerChoice::Single(AgentModel::ClaudeSonnet))
        .expect("the picker offers Sonnet")
        .1;
    headless.click_area(sonnet);
    headless.run_until("the Claude chat to be created", |headless| {
        headless
            .mutator
            .active_chat
            .is_some_and(|active| active != codex_index)
            && headless.mutator.workers.filesystem.is_idle()
    });
    let claude_index = headless.mutator.active_chat.unwrap();
    let claude = headless.mutator.chats[claude_index].identity().to_owned();
    assert_eq!(
        headless.mutator.chats[claude_index].chat.agent,
        ChatAgent::chosen(AgentModel::ClaudeSonnet)
    );
    headless.type_text("Fresh");
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
    send_and_await(
        &mut headless,
        claude_index,
        "Hello from Claude. You sent Fresh.",
    );
    assert_eq!(
        texts(&transcript(&headless, &claude), "delta").concat(),
        "Hello from Claude. You sent Fresh."
    );
    let spend = headless
        .mutator
        .chat_store
        .read_chat_spend(&claude)
        .loaded_or_missing();
    assert!(
        (spend.claude_usd - 0.01).abs() < 1e-9 && spend.codex_usd.is_empty(),
        "{spend:?}"
    );

    let (codex_host, claude_host) = (
        headless.hosted().host_pid(&codex).expect("the Codex host"),
        headless
            .hosted()
            .host_pid(&claude)
            .expect("the Claude host"),
    );
    assert_ne!(codex_host, claude_host);
    for host in [codex_host, claude_host] {
        assert_eq!(parent_of(host), std::process::id());
        assert!(!children_of(host).is_empty());
    }
    provider_of(&headless, &codex, "fake_codex.py");
    provider_of(&headless, &claude, "fake_claude.py");

    select(&mut headless, &codex);
    headless.focus();
    headless.type_text("Return");
    send_and_await(&mut headless, codex_index, &codex_answer("Return"));
    assert_eq!(
        headless.hosted().provider_inputs_of(Backend::Codex),
        ["Hi", "Return"]
    );
    assert_eq!(
        headless.hosted().provider_inputs_of(Backend::Claude),
        ["Fresh"]
    );
    for backend in [Backend::Codex, Backend::Claude] {
        let stamped = headless.hosted().provider_send_times_of(backend);
        assert!(
            !stamped.is_empty() && stamped.iter().all(|stamp| stamp == SENT_AT_START),
            "{backend:?} was handed {stamped:?}"
        );
    }
    assert_eq!(
        projection(&headless, &claude)
            .iter()
            .filter(|(speaker, _)| *speaker == Speaker::User)
            .count(),
        1
    );
    headless.draw();
    let agent = headless
        .window_frame()
        .count_color(None, agent_bubble_color(), 2);
    assert!(agent > 1_000, "the agent's bubbles drew {agent} pixels");
}
#[test]
fn a_second_window_reads_a_chat_another_window_runs_and_writes_into_it_once() {
    seeddesk_test_seal::seal_test!();
    let mut owner = HeadlessMutator::open_hosted_with_providers();
    let (index, identity) = new_codex_chat(&mut owner);
    owner.type_text("Hi");
    owner.press_key(Keysym::Return, None);
    owner.settle_filesystem();
    send_and_await(&mut owner, index, &codex_answer("Hi"));
    let host = owner
        .hosted()
        .host_pid(&identity)
        .expect("the owner's host");
    let provider = provider_of(&owner, &identity, "fake_codex.py");

    let mut reader = owner.open_second_hosted_window();
    reader.run_until(
        "the second window to list the chat and its history",
        |reader| {
            reader.mutator.chats.iter().any(|entry| {
                entry.identity() == identity
                    && entry
                        .chat
                        .messages
                        .iter()
                        .any(|message| message.text == codex_answer("Hi"))
            })
        },
    );
    let reader_index = select(&mut reader, &identity);
    reader.focus();
    reader.type_text("Reader");
    send_and_await(&mut reader, reader_index, &codex_answer("Reader"));

    assert_eq!(owner.hosted().provider_inputs(), ["Hi", "Reader"]);
    assert_eq!(
        texts(&transcript(&owner, &identity), "user"),
        ["Hi", "Reader"],
        "the message was not recorded exactly once"
    );
    assert!(
        reader.hosted().host_pid(&identity).is_none(),
        "the second window started a host of its own for the chat"
    );
    assert!(runs(host) && runs(provider));
    assert_eq!(owner.hosted().host_pid(&identity), Some(host));
    assert_eq!(provider_of(&owner, &identity, "fake_codex.py"), provider);
    drop(reader);
    assert!(
        runs(host),
        "closing the second window took the owner's host"
    );
}

#[test]
fn a_gemini_chat_streams_through_the_sandbox_and_publishes_usage() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_hosted_with(temporary, repository, &[Backend::Gemini]);
    headless.focus();
    headless.click_area(crate::new_chat_button_area(headless.mutator.sidebar_width));
    headless.settle_filesystem();
    let neon = headless
        .mutator
        .picker_layout()
        .options
        .into_iter()
        .find(|(choice, _)| *choice == PickerChoice::Single(AgentModel::GeminiNeon))
        .expect("the picker offers Gemini 4 Neon")
        .1;
    headless.click_area(neon);
    headless.run_until("the Gemini chat to be created", |headless| {
        headless.mutator.active_chat.is_some() && headless.mutator.workers.filesystem.is_idle()
    });
    let index = headless.mutator.active_chat.unwrap();
    let identity = headless.mutator.chats[index].identity().to_owned();
    assert_eq!(
        headless.mutator.chats[index].chat.agent,
        ChatAgent::chosen(AgentModel::GeminiNeon)
    );
    headless.type_text("NeonHello");
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
    send_and_await(
        &mut headless,
        index,
        "Hello from Gemini. You sent NeonHello.",
    );
    let provider_before = provider_of(&headless, &identity, "fake_agy.py");

    headless.focus();
    headless.type_text("FollowUp");
    send_and_await(
        &mut headless,
        index,
        "Hello from Gemini. You sent FollowUp.",
    );
    assert_eq!(
        provider_of(&headless, &identity, "fake_agy.py"),
        provider_before,
        "second turn reused the live Gemini ACP process"
    );
    assert_eq!(
        headless.hosted().provider_inputs_of(Backend::Gemini),
        ["NeonHello", "FollowUp"]
    );
    headless.run_until_time_passes(
        "the Gemini usage windows to be published",
        Duration::from_secs(1),
        |headless| {
            headless.mutator.usage.iter().any(|row| {
                row.backend == Backend::Gemini
                    && row.submeters.len() == 2
                    && row.submeters[0].label == "weekly"
                    && row.submeters[1].label == "session"
            })
        },
    );
}

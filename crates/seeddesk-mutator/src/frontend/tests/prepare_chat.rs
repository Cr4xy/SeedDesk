//! Tests Prepare-chat via real chat hosts and the Codex double (typed `prepare_mutator_chat` tool
//! and legacy `$SEEDDESK_MUTATOR_PREPARE_CHAT_CLIENT`), where the requester's turn blocks and
//! receives the result directly (late path is in `hosted.rs`); only real pointer presses on trusted
//! cards remain in `mutator-conversations`.

use super::hosted::{
    chat_after_a_first_turn, codex_answer, codex_tool_record_path, projection, provider_pid, runs,
};
use super::*;
use crate::frontend::headless::{newest_exchanged, HeadlessMutator};
use crate::headless::hosted::prepare_fixture_models;

const OPENING: &str = "Take the second half of the plan and implement it.";
const SECOND_OPENING: &str = "Audit the first half independently and report only concrete risks.";
const OUTCOME_HEADER: &str = "Trusted Mutator Prepare-chat outcome for request ";

/// Double writes in place; incomplete mid-write JSON returns None until turn completes.
fn outcome(headless: &HeadlessMutator) -> Option<serde_json::Value> {
    let text = fs::read_to_string(outcome_path(headless)).ok()?;
    serde_json::from_str(&text).ok()
}

fn outcome_path(headless: &HeadlessMutator) -> PathBuf {
    codex_tool_record_path(headless, "seeddesk-mutator-prepared-chat")
}

struct Asked {
    index: usize,
    source: String,
    host: u32,
    requester: u32,
    request: PreparedChatConsentWire,
}

#[track_caller]
fn submit_text(headless: &mut HeadlessMutator, text: &str) {
    headless.focus();
    headless.type_text(text);
    headless.press_key(Keysym::Return, None);
}

fn ask(headless: &mut HeadlessMutator, trigger: &str) -> Asked {
    let (index, source) = chat_after_a_first_turn(headless);
    let host = headless
        .hosted()
        .host_pid(&source)
        .expect("the source's host");
    let requester = provider_pid(headless, &source);
    submit_text(headless, trigger);
    headless.await_submission(&source, "the agent's Prepare-chat card", |headless| {
        headless.mutator.active_pending_prepared_chat().is_some()
            && headless.mutator.active_prepared_chat_consent_is_presented()
    });
    let request = headless
        .mutator
        .active_pending_prepared_chat()
        .expect("the card")
        .clone();
    assert!(
        headless
            .hosted()
            .provider_inputs()
            .iter()
            .any(|input| input == trigger),
        "the agent was not handed the request: {:?}",
        headless.hosted().provider_inputs()
    );
    assert!(
        !outcome_path(headless).exists(),
        "the call returned unanswered"
    );
    assert!(headless.mutator.chats[index].agent_is_running());
    Asked {
        index,
        source,
        host,
        requester,
        request,
    }
}

fn the_call_answered(
    headless: &mut HeadlessMutator,
    asked: &Asked,
    trigger: &str,
) -> serde_json::Value {
    let inputs_before = headless.hosted().provider_inputs().len();
    // Provider reply and window host snapshot arrive independently, so wait for both before
    // checking the card is gone. If the durable route ran instead, the requester stops without the
    // call returning and fails the assertions below.
    headless.run_until(
        "the requesting call's answer and its turn's end",
        |headless| {
            !runs(asked.requester)
                || headless
                    .hosted()
                    .provider_input_log()
                    .contains(OUTCOME_HEADER)
                || (outcome(headless).is_some()
                    && headless
                        .mutator
                        .chats
                        .iter()
                        .find(|entry| entry.identity() == asked.source)
                        .is_some_and(|entry| {
                            !entry.agent_is_running() && !entry.awaits_trusted_decision()
                        })
                    && headless.mutator.active_pending_prepared_chat().is_none()
                    && newest_exchanged(&projection(headless, &asked.source))
                        == Some(&(Speaker::Agent, codex_answer(trigger))))
        },
    );
    assert!(
        runs(asked.requester),
        "the requester was stopped instead of answered in its call"
    );
    assert_eq!(headless.hosted().host_pid(&asked.source), Some(asked.host));
    assert_eq!(
        provider_pid(headless, &asked.source),
        asked.requester,
        "the requester was stopped and resumed rather than answered"
    );
    let inputs = headless.hosted().provider_inputs();
    assert_eq!(
        inputs.len(),
        inputs_before,
        "the agent was handed something after its call: {inputs:?}"
    );
    assert!(
        !headless
            .hosted()
            .provider_input_log()
            .contains(OUTCOME_HEADER),
        "the outcome went to the agent as a message instead of its call's result"
    );
    assert_eq!(
        projection(headless, &asked.source)
            .iter()
            .filter(|(speaker, text)| *speaker == Speaker::User && text == trigger)
            .count(),
        1,
        "the request was replayed"
    );
    assert!(
        headless.mutator.active_pending_prepared_chat().is_none(),
        "the card stayed after its decision"
    );
    assert!(!headless.mutator.chats[asked.index].awaits_trusted_decision());
    outcome(headless).expect("the call's record")
}

fn tool_answer(record: &serde_json::Value) -> (serde_json::Value, String) {
    assert!(
        record.get("probe_error").is_none(),
        "the typed call failed: {record}"
    );
    let call = &record["tool_result"]["call"];
    assert_eq!(call["tool"], "prepare_mutator_chat", "{record}");
    assert_eq!(call["is_error"], false, "{record}");
    let text = call["text"]
        .as_array()
        .expect("the call's text")
        .iter()
        .map(|block| block.as_str().expect("a text block"))
        .collect::<Vec<_>>()
        .join("\n");
    (call["structured"].clone(), text)
}

fn prepared_as_described(
    headless: &HeadlessMutator,
    asked: &Asked,
    expected: &[(&str, &str, usize)],
) {
    let store = &headless.mutator.chat_store;
    let request_id = &asked.request.request_id;
    let identity = |index| prepared_chat_target_identity_at(&asked.source, request_id, index);
    for (index, (model, opening, group)) in expected.iter().enumerate() {
        let created = identity(index);
        let log = open_chat_log(&store.log_path(&created))
            .unwrap()
            .unwrap_or_else(|| panic!("chat {index} of the proposal was not prepared"));
        assert_eq!(
            log.agent,
            crate::parse_prepared_chat_model(model).unwrap(),
            "chat {index} is not on the model the card named"
        );
        assert!(log.messages.is_empty());
        assert_eq!(store.read_chat_prepared(&created), [(*opening).to_owned()]);
        assert_eq!(
            store.read_chat_spawned_by(&created).as_deref(),
            Some(asked.source.as_str()),
            "chat {index} lost the chat that asked for it"
        );
        assert_eq!(
            store.read_chat_group(&created),
            Some(identity(*group)),
            "chat {index} is not in its own opening's sibling group"
        );
        assert!(
            !store.owner_path(&created).exists(),
            "chat {index} has an owner"
        );
        assert!(
            log.header.workspace_deferred,
            "chat {index} is not deferred"
        );
        assert!(
            !log.header.worktree.exists(),
            "chat {index} already has a checkout"
        );
        assert!(
            !crate::checkout_git_status(
                &headless.mutator.project_root,
                &[
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{}", log.header.branch),
                ],
                "verify a prepared chat has no branch",
            )
            .unwrap(),
            "chat {index} already has a branch"
        );
        assert!(!store.read_chat_workspace_materialized(&created).unwrap());
        assert!(
            headless.hosted().host_pid(&created).is_none(),
            "chat {index} was started"
        );
    }
    assert!(
        !store.log_path(&identity(expected.len())).exists(),
        "the proposal prepared more chats than the card named"
    );
}

fn prepare(headless: &mut HeadlessMutator) {
    let layout = prepared_chat_consent_layout(
        headless.mutator.sidebar_width,
        headless.mutator.width,
        headless.mutator.height,
    );
    headless.click_area(layout.create);
}

fn nothing_decided(headless: &HeadlessMutator, asked: &Asked, chats_before: usize, what: &str) {
    assert!(
        headless.mutator.active_prepared_chat_consent_is_presented(),
        "{what} took the card away"
    );
    assert_eq!(
        headless
            .mutator
            .active_pending_prepared_chat()
            .map(|card| &card.request_id),
        Some(&asked.request.request_id)
    );
    assert!(runs(asked.requester), "{what} ended the agent's wait");
    assert!(!outcome_path(headless).exists(), "{what} answered the call");
    assert_eq!(
        headless.mutator.chats.len(),
        chats_before,
        "{what} listed a chat"
    );
    let first = prepared_chat_target_identity_at(&asked.source, &asked.request.request_id, 0);
    assert!(
        !headless.mutator.chat_store.log_path(&first).exists(),
        "{what} prepared a chat"
    );
}

/// Keys (button initial, Enter, or pre-typed letters) must never grant consent on a Prepare-chat
/// card; only an aimed pointer press decides it, and declining answers the requester's own call
/// with nothing left behind.
#[test]
fn only_a_press_on_the_card_answers_it_and_a_declined_typed_request_answers_its_own_call() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open_hosted_with_providers();
    let trigger = format!("PrepareChat {OPENING}");
    let asked = ask(&mut headless, &trigger);
    assert_eq!(
        (
            asked.request.opening_preview.as_str(),
            asked.request.total_chats()
        ),
        (OPENING, 1)
    );
    let chats_before = headless.mutator.chats.len();

    for (key, text) in [
        (Keysym::p, Some("p")),
        (Keysym::P, Some("P")),
        (Keysym::y, Some("y")),
        (Keysym::space, Some(" ")),
        (Keysym::Return, None),
        (Keysym::KP_Enter, None),
    ] {
        headless.press_key(key, text);
        headless.turn();
        nothing_decided(&headless, &asked, chats_before, &format!("{key:?}"));
    }

    let layout = prepared_chat_consent_layout(
        headless.mutator.sidebar_width,
        headless.mutator.width,
        headless.mutator.height,
    );
    headless.click_area(layout.cancel);
    let record = the_call_answered(&mut headless, &asked, &trigger);
    let (structured, text) = tool_answer(&record);
    assert_eq!(structured["status"], "declined", "{record}");
    assert_eq!(structured["preparation"], "not_prepared", "{record}");
    assert_eq!(structured["request_id"], asked.request.request_id.as_str());
    assert_eq!(text.matches(OUTCOME_HEADER).count(), 1, "{text}");
    assert!(text.contains("user declined to prepare"), "{text}");
    assert!(text.contains(&OPENING[..40]), "{text}");
    assert_eq!(headless.mutator.chats.len(), chats_before);
    let first = prepared_chat_target_identity_at(&asked.source, &asked.request.request_id, 0);
    assert!(!headless.mutator.chat_store.log_path(&first).exists());
}

#[test]
fn one_press_prepares_the_stdin_clients_same_opening_fleet_and_answers_its_call() {
    seeddesk_test_seal::seal_test!();
    let [claude, codex, gemini] = prepare_fixture_models();
    let mut headless = HeadlessMutator::open_hosted_with_providers();
    let trigger = format!("PrepareChatBatch {OPENING}");
    let asked = ask(&mut headless, &trigger);
    assert_eq!(
        (
            asked.request.opening_preview.as_str(),
            asked.request.total_chats()
        ),
        (OPENING, 4)
    );
    prepare(&mut headless);
    let record = the_call_answered(&mut headless, &asked, &trigger);
    assert_eq!(record["returncode"], 0, "{record}");
    let answered = record["stdout"].as_str().expect("the client's output");
    assert_eq!(answered.matches(OUTCOME_HEADER).count(), 1, "{answered}");
    assert!(
        answered.contains("4 requested chats were prepared exactly once"),
        "{answered}"
    );
    assert!(answered.contains(&OPENING[..40]), "{answered}");
    prepared_as_described(
        &headless,
        &asked,
        &[
            (claude.context_key(), OPENING, 0),
            (claude.context_key(), OPENING, 0),
            (codex.context_key(), OPENING, 0),
            (gemini.context_key(), OPENING, 0),
        ],
    );
}

#[test]
fn one_press_prepares_every_opening_of_a_typed_proposal_on_its_own_fleet() {
    seeddesk_test_seal::seal_test!();
    let [claude, codex, gemini] = prepare_fixture_models();
    let mut headless = HeadlessMutator::open_hosted_with_providers();
    let trigger = format!("PrepareChatMulti {OPENING}");
    let asked = ask(&mut headless, &trigger);
    assert_eq!(asked.request.total_chats(), 5);
    prepare(&mut headless);
    let record = the_call_answered(&mut headless, &asked, &trigger);
    let (structured, text) = tool_answer(&record);
    assert_eq!(structured["status"], "prepared", "{record}");
    assert_eq!(structured["preparation"], "prepared", "{record}");
    // Both describe the moment of preparation and say so, beside the command
    // that reads the chat's state when it matters.
    assert_eq!(structured["chat_state"], "dormant", "{record}");
    assert_eq!(structured["provider_started"], false, "{record}");
    assert_eq!(structured["chat_state_as_of"], "preparation", "{record}");
    assert_eq!(
        structured["current_state_command"],
        format!(
            "python3 scripts/chat_transcript.py --status {}",
            structured["chat_identity"].as_str().unwrap()
        ),
        "{record}"
    );
    assert_eq!(structured["request_id"], asked.request.request_id.as_str());
    assert_eq!(text.matches(OUTCOME_HEADER).count(), 1, "{text}");
    assert!(
        text.contains("5 requested chats were prepared exactly once")
            && text.contains("`python3 scripts/chat_transcript.py --status --prepared-by`"),
        "{text}"
    );
    assert!(text.contains(&OPENING[..40]), "{text}");
    assert!(text.contains(&SECOND_OPENING[..40]), "{text}");
    prepared_as_described(
        &headless,
        &asked,
        &[
            (claude.context_key(), OPENING, 0),
            (claude.context_key(), OPENING, 0),
            (codex.context_key(), OPENING, 0),
            (gemini.context_key(), SECOND_OPENING, 3),
            ("mixed", SECOND_OPENING, 3),
        ],
    );
}

/// Advance retry timers while waiting for an already-admitted operation,
/// under the hosted harness's shorter diagnostic hang guard.
fn await_held_message_event(
    headless: &mut HeadlessMutator,
    what: &str,
    mut done: impl FnMut(&mut HeadlessMutator) -> bool,
) {
    headless.run_until_within(what, Duration::from_secs(20), |headless| {
        if done(headless) {
            true
        } else {
            headless.advance(Duration::from_millis(500));
            false
        }
    });
}

fn write_to_prepared(
    headless: &mut HeadlessMutator,
    parent: &str,
    child: &str,
    text: &str,
) -> serde_json::Value {
    if headless
        .mutator
        .active_entry()
        .map(|entry| entry.identity())
        != Some(parent)
    {
        super::hosted::select(headless, parent);
    }
    let path = codex_tool_record_path(headless, "seeddesk-mutator-tool-message_chat");
    let _ = fs::remove_file(&path);
    let arguments = serde_json::json!({"chat": child, "text": text});
    submit_text(headless, &format!("CallTool message_chat {arguments}"));
    await_held_message_event(
        headless,
        "the parent's message_chat call and turn to finish",
        |headless| {
            fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .is_some()
                && headless
                    .mutator
                    .chats
                    .iter()
                    .find(|entry| entry.identity() == parent)
                    .is_some_and(|entry| !entry.agent_is_running())
        },
    );
    let record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    assert!(record.get("probe_error").is_none(), "{record}");
    record["tool_result"]["call"].clone()
}

#[test]
fn unopened_child_messages_survive_restart_and_join_the_first_turn_once() {
    seeddesk_test_seal::seal_test!();
    crate::frontend::headless::hosted::set_session("before-held-parent-messages");
    let mut headless = HeadlessMutator::open_hosted_with_providers();
    headless.report_idle_merge_manager();
    let trigger = format!("PrepareChatMulti {OPENING}");
    let asked = ask(&mut headless, &trigger);
    prepare(&mut headless);
    the_call_answered(&mut headless, &asked, &trigger);
    let parent = asked.source.clone();
    let child = prepared_chat_target_identity_at(&parent, &asked.request.request_id, 2);
    let archived = prepared_chat_target_identity_at(&parent, &asked.request.request_id, 0);
    let deleted = prepared_chat_target_identity_at(&parent, &asked.request.request_id, 1);
    let messages = [
        "Also inspect the shared helper.",
        "Keep the existing public signature.",
        "Explain the evidence in your final report.",
    ];
    for text in messages {
        let call = write_to_prepared(&mut headless, &parent, &child, text);
        assert_eq!(call["is_error"], false, "{call}");
        assert!(call.to_string().contains("Your message is held"), "{call}");
        assert!(call.to_string().contains("when the person"), "{call}");
    }
    for target in [&archived, &deleted] {
        let call = write_to_prepared(
            &mut headless,
            &parent,
            target,
            "A held message for a chat that will be put away.",
        );
        assert_eq!(call["is_error"], false, "{call}");
    }
    let store = headless.mutator.chat_store.clone();
    let outgoing = store
        .read_question_routing(&parent)
        .unwrap()
        .unwrap()
        .outgoing;
    assert_eq!(outgoing.len(), 5);
    for target in [&child, &archived, &deleted] {
        assert!(headless.hosted().host_pid(target).is_none());
        assert!(!store.owner_path(target).exists());
        assert!(projection(&headless, target).is_empty());
        assert_eq!(store.read_chat_prepared(target), [OPENING.to_owned()]);
    }
    headless = headless.replace_hosted_window();
    headless = headless.restart_hosted("after-held-parent-messages");
    headless.report_idle_merge_manager();
    await_held_message_event(
        &mut headless,
        "the restarted window to recover the family",
        |headless| {
            headless
                .mutator
                .chats
                .iter()
                .any(|entry| entry.identity() == child)
                && headless
                    .mutator
                    .chats
                    .iter()
                    .any(|entry| entry.identity() == parent && entry.shared.host_revision > 0)
        },
    );
    assert_eq!(
        store
            .read_question_routing(&parent)
            .unwrap()
            .unwrap()
            .outgoing,
        outgoing
    );
    assert!(headless.hosted().host_pid(&child).is_none());
    assert_eq!(store.read_chat_prepared(&child), [OPENING.to_owned()]);
    store.write_chat_archived(&archived, true).unwrap();
    fs::remove_file(store.log_path(&deleted)).unwrap();
    await_held_message_event(
        &mut headless,
        "archived and deleted children to settle held messages",
        |_| {
            store
                .read_question_routing(&parent)
                .unwrap()
                .is_some_and(|record| record.outgoing.len() == 3)
        },
    );
    for target in [&archived, &deleted] {
        assert!(projection(&headless, &parent)
            .iter()
            .any(|(_, text)| text.contains(target) && text.contains("was not delivered")));
        assert!(headless.hosted().host_pid(target).is_none());
    }
    let expected_notices = store.parent_messages_for_opening(&child).unwrap();
    let expected_prompt = format!(
        "=== The user now writes ===\n{OPENING}{}",
        expected_notices
            .iter()
            .map(|notice| format!(
                "\n\n=== The Mutator wrote after the opening ===\n{}",
                notice.text
            ))
            .collect::<String>()
    );
    super::hosted::select(&mut headless, &child);
    headless.focus();
    headless.press_key(Keysym::Return, None);
    await_held_message_event(
        &mut headless,
        "the child's first turn and acknowledgements",
        |headless| {
            headless
                .hosted()
                .provider_input_log()
                .contains(&expected_prompt)
                && projection(headless, &child)
                    .iter()
                    .any(|(speaker, _)| *speaker == Speaker::Agent)
                && headless
                    .mutator
                    .chats
                    .iter()
                    .find(|entry| entry.identity() == child)
                    .is_some_and(|entry| !entry.agent_is_running() && entry.chat.has_answered())
                && store
                    .read_question_routing(&parent)
                    .unwrap()
                    .is_none_or(|record| record.outgoing.is_empty())
        },
    );
    let transcript = projection(&headless, &child);
    assert_eq!(
        transcript
            .iter()
            .filter(|(speaker, _)| *speaker == Speaker::Agent)
            .map(|(_, text)| text.clone())
            .collect::<Vec<_>>(),
        [codex_answer(&expected_prompt)]
    );
    let inputs: Vec<_> = transcript
        .iter()
        .filter(|(speaker, _)| matches!(speaker, Speaker::User | Speaker::Instruction))
        .collect();
    assert_eq!(inputs.len(), 4, "{transcript:?}");
    assert_eq!(inputs[0], &(Speaker::User, OPENING.to_owned()));
    for (entry, notice) in inputs[1..].iter().zip(&expected_notices) {
        assert_eq!(entry, &&(Speaker::Instruction, notice.text.clone()));
        assert!(entry.1.contains(&parent));
        assert!(entry.1.contains("another agent's"));
    }
    assert_eq!(
        headless
            .hosted()
            .provider_input_log()
            .matches(expected_prompt.as_str())
            .count(),
        1
    );
    for text in messages {
        assert!(projection(&headless, &parent)
            .iter()
            .any(|(_, said)| said.contains("was delivered") && said.contains(text)));
    }
    headless = headless.replace_hosted_window();
    headless = headless.restart_hosted("after-first-held-message-turn");
    headless.report_idle_merge_manager();
    await_held_message_event(
        &mut headless,
        "the completed child to be recovered",
        |headless| {
            headless
                .mutator
                .chats
                .iter()
                .any(|entry| entry.identity() == child)
        },
    );
    assert_eq!(projection(&headless, &child), transcript);
    assert_eq!(
        headless
            .hosted()
            .provider_input_log()
            .matches(expected_prompt.as_str())
            .count(),
        1
    );
}

#[test]
fn a_terminal_writes_to_the_chat_it_prepared_held_then_queued_then_interrupting() {
    seeddesk_test_seal::seal_test!();
    use crate::portals::{message_terminal_chat, TerminalMessageOutcome};
    use crate::question_routing::{MessageDelivery, MessageOptions, TerminalCli, TerminalPreparer};
    const SESSION: &str = "0b9b6c9e-3f43-4a8d-9a52-5c2f5d0e4a11";
    const HELD: &str = "Only half of the problem is covered by the plan.";
    const UPDATE: &str = "For your next turn: the second half lives in the helper.";
    const ACTION: &str = "Act now: extend the fix to the second half.";
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_hosted(temporary, repository.clone());
    headless.report_idle_merge_manager();
    let store = headless.mutator.chat_store.clone();
    let chat = crate::portals::prepare_terminal_chat(
        &repository,
        &store,
        ChatAgent::chosen(AgentModel::first_offered(Backend::Codex)),
        OPENING.into(),
        &crate::portals::TerminalChatRequest {
            fork: None,
            start: false,
            preparer: Some(TerminalPreparer::new(TerminalCli::ClaudeCode, SESSION)),
        },
    )
    .unwrap();
    let write = |text: &str, delivery| {
        message_terminal_chat(
            &store,
            &chat,
            TerminalCli::ClaudeCode,
            SESSION,
            text,
            &MessageOptions {
                delivery,
                progress_key: None,
            },
        )
        .unwrap()
    };
    assert_eq!(
        write(HELD, MessageDelivery::Interrupt),
        TerminalMessageOutcome::Held
    );
    await_held_message_event(
        &mut headless,
        "the prepared chat in the roster",
        |headless| {
            headless
                .mutator
                .chats
                .iter()
                .any(|entry| entry.identity() == chat && entry.chat.terminal_messages.len() == 1)
        },
    );
    assert!(
        headless.hosted().host_pid(&chat).is_none(),
        "holding starts nothing"
    );
    assert!(headless.hosted().provider_inputs().is_empty());

    let carried = store.parent_messages_for_opening(&chat).unwrap();
    assert_eq!(carried.len(), 1);
    let expected_prompt = format!(
        "=== The user now writes ===\n{OPENING}\n\n=== The Mutator wrote after the opening ===\n{}",
        carried[0].text
    );
    let index = super::hosted::select(&mut headless, &chat);
    headless.focus();
    headless.press_key(Keysym::Return, None);
    await_held_message_event(
        &mut headless,
        "the opening carrying the held message",
        |headless| {
            headless
                .hosted()
                .provider_input_log()
                .contains(&expected_prompt)
                && !headless.mutator.chats[index].agent_is_running()
                && headless.mutator.chats[index].chat.has_answered()
                && store.pending_terminal_messages(&chat).unwrap().is_empty()
        },
    );
    let transcript = projection(&headless, &chat);
    assert!(
        transcript
            .iter()
            .any(|(speaker, text)| *speaker == Speaker::Instruction
                && text.starts_with("The terminal agent that prepared this chat writes to you")
                && text.contains("not the person's")
                && text.ends_with(HELD)),
        "{transcript:?}"
    );
    let inputs_after_opening = headless.hosted().provider_inputs().len();

    assert_eq!(
        write(UPDATE, MessageDelivery::Informational),
        TerminalMessageOutcome::Delivered
    );
    await_held_message_event(&mut headless, "the host to queue the update", |_| {
        store.pending_terminal_messages(&chat).unwrap().is_empty()
    });
    assert!(!headless.mutator.chats[index].agent_is_running());
    assert_eq!(
        headless.hosted().provider_inputs().len(),
        inputs_after_opening,
        "an informational message starts no turn"
    );
    assert!(!headless.hosted().provider_input_log().contains(UPDATE));

    assert_eq!(
        write(ACTION, MessageDelivery::Interrupt),
        TerminalMessageOutcome::Delivered
    );
    await_held_message_event(&mut headless, "the interrupting turn", |headless| {
        headless.hosted().provider_input_log().contains(ACTION)
            && !headless.mutator.chats[index].agent_is_running()
            && store.pending_terminal_messages(&chat).unwrap().is_empty()
    });
    // The update waited durably for a useful turn: the interrupt's, or at the
    // latest the person's next message.
    if !headless.hosted().provider_input_log().contains(UPDATE) {
        submit_text(&mut headless, "Carry on");
    }
    await_held_message_event(&mut headless, "the update in a useful turn", |headless| {
        headless.hosted().provider_input_log().contains(UPDATE)
            && !headless.mutator.chats[index].agent_is_running()
    });
    assert_eq!(
        headless.hosted().provider_input_log().matches(HELD).count(),
        1,
        "the held message reached the agent once"
    );
}

fn typed_call_outcome(headless: &HeadlessMutator) -> Option<serde_json::Value> {
    let path = codex_tool_record_path(headless, "seeddesk-mutator-tool-prepare_mutator_chat");
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

#[test]
fn a_chat_prepared_on_a_chats_work_starts_on_its_commit_and_is_an_ordinary_chat() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open_hosted_with_providers();
    let store = headless.mutator.chat_store.clone();
    let (index, parent) = chat_after_a_first_turn(&mut headless);

    headless.focus();
    headless.type_text("OpenWorktree SeedDesk and commit");
    super::hosted::send_and_await(
        &mut headless,
        index,
        &codex_answer("OpenWorktree SeedDesk and commit"),
    );
    headless.run_until("the window to learn the parent's worktree", |headless| {
        headless.mutator.chats[index].shared.worktree_open
    });
    let parent_branch = headless.mutator.chats[index].shared.branch.clone();
    let parent_worktree = headless.mutator.chats[index].shared.worktree.clone();
    let parent_commit = head_of(&parent_worktree);
    let parent_base = store
        .read_chat_worktrees(&parent)
        .unwrap()
        .repository(SEEDDESK_REPOSITORY_NAME)
        .expect("the parent's worktree record")
        .clone();
    assert!(crate::parent_chat_of(&parent_base.base_branch).is_none());

    let arguments = serde_json::json!({"opening": OPENING, "branch_from_this_chat": true});
    let host = headless
        .hosted()
        .host_pid(&parent)
        .expect("the parent's host");
    let requester = provider_pid(&headless, &parent);
    submit_text(
        &mut headless,
        &format!("CallTool prepare_mutator_chat {arguments}"),
    );
    headless.await_submission(&parent, "the agent's Prepare-chat card", |headless| {
        headless.mutator.active_pending_prepared_chat().is_some()
            && headless.mutator.active_prepared_chat_consent_is_presented()
    });
    let request = headless
        .mutator
        .active_pending_prepared_chat()
        .expect("the card")
        .clone();
    assert_eq!(
        request.branch_from,
        Some(PreparedChatBranchFrom {
            branch: parent_branch.clone(),
            commit: parent_commit.clone(),
        }),
        "the card does not name the commit the chat would start on"
    );
    let asked = Asked {
        index,
        source: parent.clone(),
        host,
        requester,
        request,
    };
    prepare(&mut headless);
    headless.run_until("the typed call's answer and its turn's end", |headless| {
        typed_call_outcome(headless).is_some() && !headless.mutator.chats[index].agent_is_running()
    });
    let record = typed_call_outcome(&headless).unwrap();
    assert_eq!(record["tool_result"]["call"]["is_error"], false, "{record}");

    let prepared = prepared_chat_target_identity_at(&parent, &asked.request.request_id, 0);
    let log = open_chat_log(&store.log_path(&prepared))
        .unwrap()
        .expect("the chat was prepared");
    assert_eq!(log.header.base_branch, parent_base.base_branch);
    assert_eq!(log.header.base_oid, parent_base.base_oid);
    let start = store
        .read_chat_worktrees(&prepared)
        .unwrap()
        .repository(SEEDDESK_REPOSITORY_NAME)
        .expect("the chat's worktree is recorded to start on the work")
        .clone();
    assert_eq!(start.start_oid, parent_commit);
    assert_eq!(start.base_branch, parent_base.base_branch);
    assert_eq!(start.base_oid, parent_base.base_oid);
    assert!(!start.opened);
    assert_eq!(
        store.read_chat_spawned_by(&prepared).as_deref(),
        Some(parent.as_str())
    );
    assert!(!store
        .log_path(&prepared_chat_target_identity_at(
            &parent,
            &asked.request.request_id,
            1
        ))
        .exists());

    // The asking chat moves on; the chat still starts where the card said,
    // with its worktree open before its agent's first turn.
    commit_file(
        &parent_worktree,
        "later.txt",
        "later\n",
        "the parent moves on",
    );
    let prepared_index = super::hosted::select(&mut headless, &prepared);
    assert!(!headless.mutator.chats[prepared_index].is_child());
    headless.focus();
    headless.press_key(Keysym::Return, None);
    await_held_message_event(&mut headless, "the chat's first turn", |headless| {
        projection(headless, &prepared)
            .iter()
            .any(|(speaker, _)| *speaker == Speaker::Agent)
            && !headless.mutator.chats[prepared_index].agent_is_running()
    });
    headless.run_until("the window to learn the chat's worktree", |headless| {
        headless.mutator.chats[prepared_index].shared.worktree_open
    });
    let opened = store.read_chat_worktrees(&prepared).unwrap();
    let opened = opened
        .repository(SEEDDESK_REPOSITORY_NAME)
        .expect("the chat's worktree record");
    assert!(opened.opened);
    assert_eq!(opened.start_oid, parent_commit);
    let prepared_worktree = headless.mutator.chats[prepared_index]
        .shared
        .worktree
        .clone();
    assert_eq!(head_of(&prepared_worktree), parent_commit);
    assert!(prepared_worktree.join("opened.txt").is_file());
    assert!(!prepared_worktree.join("later.txt").exists());
    assert_eq!(
        headless.mutator.chats[prepared_index].shared.base_branch,
        parent_base.base_branch
    );
    assert!(!headless.mutator.chats[prepared_index].is_child());

    headless.secondary_click(super::hosted::chat_row(&headless, prepared_index));
    let menu = headless.mutator.chat_menu.as_ref().expect("the row's menu");
    for item in [
        ChatMenuItem::Merge(MergeSource::Canonical),
        ChatMenuItem::Merge(MergeSource::Integration),
        ChatMenuItem::AutoMerge(true),
    ] {
        assert!(menu.items.contains(&item), "{item:?} in {:?}", menu.items);
    }
    assert!(!menu.items.contains(&ChatMenuItem::MergeParent));
}

/// Exercise the real roster, start-setting follower, chat host, sandbox and
/// native provider startup together. The provider double owns protocol facts;
/// the rollout adapter's tests separately preserve the native lineage bytes.
#[test]
fn a_codex_terminal_fork_waits_for_start_authority_and_resumes_after_restart() {
    seeddesk_test_seal::seal_test!();
    use crate::agents::{
        codex_fork,
        codex_fork_tests::{goal, lineage, path, record, LEAF},
    };
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_hosted(temporary, repository.clone());
    let profile = TempDir::new().unwrap();
    let leaf = [
        lineage(profile.path()),
        record(
            9,
            "event_msg",
            serde_json::json!({"type":"thread_goal_updated","threadId":LEAF,"goal":goal(LEAF)}),
        ),
    ]
    .concat();
    let snapshot =
        codex_fork::snapshot(profile.path(), LEAF, &profile.path().join(path(LEAF)), leaf).unwrap();
    let store = headless.mutator.chat_store.clone();
    let model = AgentModel::first_offered(Backend::Codex);
    let identity = crate::portals::prepare_terminal_chat(
        &repository,
        &store,
        ChatAgent::chosen(model),
        OPENING.into(),
        &crate::portals::TerminalChatRequest {
            fork: Some(crate::portals::TerminalConversation {
                session: LEAF.into(),
                model,
                conversation: Vec::new(),
                codex: Some(snapshot),
                gemini_app_data: None,
            }),
            start: true,
            preparer: None,
        },
    )
    .unwrap();
    await_held_message_event(
        &mut headless,
        "the terminal fork in the roster",
        |headless| headless.mutator.chats.index_of(&identity).is_some(),
    );
    headless.mutator.follow_terminal_starts();
    headless.settle_filesystem();
    assert!(headless.hosted().host_pid(&identity).is_none());
    assert!(headless.hosted().provider_inputs().is_empty());
    assert_eq!(store.read_chat_prepared(&identity), [OPENING]);
    headless
        .mutator
        .settings_store
        .set_terminal_chats_start_mutator_chats(true)
        .unwrap();
    headless.mutator.settings.terminal_chats_start_mutator_chats = true;
    await_held_message_event(&mut headless, "the authorized fork opening", |headless| {
        projection(headless, &identity)
            .iter()
            .any(|(speaker, _)| *speaker == Speaker::Agent)
    });
    let start_path = codex_tool_record_path(&headless, "seeddesk-mutator-thread-start");
    let started: serde_json::Value =
        serde_json::from_slice(&fs::read(&start_path).unwrap()).unwrap();
    assert_eq!(started["method"], "thread/fork");
    assert_eq!(started["source_thread"], LEAF);
    assert_eq!(started["defer_goal"], true);
    assert_eq!(started["inherited_goal"]["status"], "active");
    assert_eq!(started["inherited_goal"]["tokenBudget"], 600);
    let new_thread = started["thread_id"].as_str().unwrap().to_owned();
    assert_ne!(new_thread, LEAF);
    assert_eq!(started["inherited_goal"]["threadId"], new_thread);
    assert_eq!(started["inherited_goal"]["tokensUsed"], 0);
    assert_eq!(
        headless
            .hosted()
            .provider_inputs()
            .iter()
            .filter(|input| input.as_str() == OPENING)
            .count(),
        1
    );
    headless = headless.restart_hosted("after-codex-terminal-fork");
    headless.report_idle_merge_manager();
    let index = super::hosted::select(&mut headless, &identity);
    submit_text(&mut headless, "Continue after restart");
    await_held_message_event(
        &mut headless,
        "the new native thread after restart",
        |headless| {
            projection(headless, &identity)
                .iter()
                .any(|(speaker, text)| {
                    *speaker == Speaker::Agent && text.contains("Continue after restart")
                })
                && !headless.mutator.chats[index].agent_is_running()
        },
    );
    let resumed: serde_json::Value =
        serde_json::from_slice(&fs::read(&start_path).unwrap()).unwrap();
    assert_eq!(resumed["method"], "thread/resume");
    assert_eq!(resumed["thread_id"], new_thread);
    assert_eq!(
        headless
            .hosted()
            .provider_inputs()
            .iter()
            .filter(|input| input.as_str() == OPENING)
            .count(),
        1,
        "the inherited opening is delivered once"
    );
}

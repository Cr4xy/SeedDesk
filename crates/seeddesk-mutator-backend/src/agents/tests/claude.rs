use super::helpers::*;
use super::*;

#[test]
fn claude_command_lifecycle_requires_a_complete_named_frame() {
    let frame = json!({
        "type": "command_lifecycle",
        "command_uuid": "frame-7",
        "state": "started"
    });
    let accepted = claude_command_lifecycle(&frame).expect("a complete lifecycle frame is decoded");
    assert_eq!(accepted.command, "frame-7");
    assert_eq!(accepted.state, "started");

    for malformed in [
        json!({"type": "assistant", "command_uuid": "frame-7", "state": "started"}),
        json!({"type": "command_lifecycle", "state": "started"}),
        json!({"type": "command_lifecycle", "command_uuid": "frame-7"}),
        json!({"type": "command_lifecycle", "command_uuid": 7, "state": "started"}),
    ] {
        assert_eq!(claude_command_lifecycle(&malformed), None);
    }
}

#[test]
fn a_claude_compaction_boundary_is_visible_and_idempotent() {
    let mut client = claude_client();
    let mut chat = ConversationCore::new(ChatAgent::Mixed);
    let boundary = json!({
        "type": "system",
        "subtype": "compact_boundary",
        "compact_metadata": {"trigger": "auto", "pre_tokens": 180000},
        "uuid": "11111111-2222-4333-8444-555555555555",
        "session_id": "conversation"
    });

    claude_handle(&mut client, &mut chat, boundary.clone());
    claude_handle(&mut client, &mut chat, boundary);

    assert_eq!(chat.messages.len(), 1, "a replay updates the same notice");
    assert_eq!(chat.messages[0].speaker, Speaker::System);
    assert!(chat.messages[0]
        .item_id
        .as_deref()
        .is_some_and(|item| item.starts_with(CONTEXT_COMPACTION_NOTICE_PREFIX)));
    assert!(chat.messages[0].text.contains("Claude Opus 5"));
    assert!(chat.messages[0]
        .text
        .contains("summarizing earlier conversation"));
    assert!(chat.messages[0]
        .text
        .contains("Mutator transcript is unchanged"));
}

#[test]
fn every_claude_chat_compacts_well_before_the_cli_refuses_its_prompt() {
    let percents = claude_environment()
        .into_iter()
        .filter(|(name, _)| *name == "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE")
        .map(|(_, percent)| percent.parse::<u32>().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        percents.len(),
        1,
        "every Claude chat is told once when to compact"
    );
    // Default CLI compacts only 10,000 tokens before refusing prompts, which uncounted
    // resumed-process overhead exceeds.
    // 50..=90% leaves >=10% headroom for resume overhead without compacting every few turns.
    assert!(
        (50..=90).contains(&percents[0]),
        "a Claude chat compacts at {}% of its context window",
        percents[0]
    );
}

#[test]
fn unknown_claude_lifecycle_keeps_the_key_for_a_later_acknowledgement() {
    for (state, expected) in [
        ("queued", ProviderDeliveryEvidence::Accepted),
        ("started", ProviderDeliveryEvidence::Accepted),
        ("completed", ProviderDeliveryEvidence::Accepted),
        ("cancelled", ProviderDeliveryEvidence::SteerRefused),
        ("discarded", ProviderDeliveryEvidence::SteerRefused),
    ] {
        let mut client = claude_client();
        client.awaiting_command = Some("frame-7".to_owned());
        let mut chat = chosen_chat(AgentModel::ClaudeOpus);
        for (next, evidence) in [
            ("future-state", ProviderDeliveryEvidence::None),
            (state, expected),
        ] {
            let message = json!({
                "type": "command_lifecycle",
                "command_uuid": "frame-7",
                "state": next
            });
            assert_eq!(
                claude_delivery_evidence(
                    client.awaiting_command.as_deref(),
                    Some(MessageDisposition::Steer),
                    &message,
                ),
                evidence
            );
            claude_handle(&mut client, &mut chat, message);
            if evidence == ProviderDeliveryEvidence::None {
                assert_eq!(client.awaiting_command.as_deref(), Some("frame-7"));
                assert!(!client.lifecycle_correlated);
            } else {
                assert_eq!(client.awaiting_command, None);
                assert!(client.lifecycle_correlated);
            }
        }
    }
}

fn error_result(subtype: &str, result: &str) -> Value {
    json!({"type": "result", "subtype": subtype, "is_error": true,
        "result": result, "total_cost_usd": 0.0})
}

fn refusal_result() -> Value {
    error_result(
        "success",
        "You've hit your session limit · resets 1:10am (Europe/Berlin)",
    )
}

fn public_assistant(id: &str, text: &str) -> Value {
    json!({"type": "assistant", "parent_tool_use_id": null,
        "message": {"id": id, "content": [{"type": "text", "text": text}]}})
}

fn stream_event(event: Value) -> Value {
    json!({"type": "stream_event", "event": event})
}

fn with_parent(mut frame: Value, parent: &str) -> Value {
    frame["parent_tool_use_id"] = json!(parent);
    frame
}

#[test]
fn claude_repeated_exhaustion_keeps_one_notice_and_allows_children_to_continue() {
    let mut client = claude_client();
    let mut chat = chosen_chat(AgentModel::ClaudeOpus);
    claude_handle(
        &mut client,
        &mut chat,
        json!({"type": "system", "subtype": "background_tasks_changed",
            "tasks": [{"task_id": "child", "task_type": "agent", "description": "Review tests"}]}),
    );
    claude_handle(&mut client, &mut chat, refusal_result());
    let wait = chat.usage_limit.unwrap();

    for index in 0..30 {
        let mut error = public_assistant(
            &format!("error-{index}"),
            refusal_result()["result"].as_str().unwrap(),
        );
        if index % 2 == 0 {
            error["error"] = json!("rate_limit");
        }
        assert!(!agent_message_is_turn_activity(Backend::Claude, &error));
        claude_handle(&mut client, &mut chat, error.clone());
        claude_handle(&mut client, &mut chat, with_parent(error, "child"));
        claude_handle(
            &mut client,
            &mut chat,
            json!({"type": "system", "subtype": "task_notification"}),
        );
        claude_handle(&mut client, &mut chat, refusal_result());
        assert_eq!(chat.usage_limit, Some(wait));
        assert_eq!(chat.messages.len(), 1);
    }

    claude_handle(
        &mut client,
        &mut chat,
        with_parent(
            public_assistant("blessed-child", "The provider let me continue the review."),
            "child",
        ),
    );
    assert_eq!(chat.messages.len(), 1);
    assert_eq!(retained_usage_limit_wait(&chat.messages), Some(wait));
    assert_eq!(chat.background_tasks, 1);
    assert_eq!(chat.activity.retained.len(), 1);
    assert_eq!(chat.activity.retained[0].status, ActivityStatus::Started);
    assert_eq!(
        chat.activity.retained[0].commentary.as_deref(),
        Some("The provider let me continue the review.")
    );
    assert_eq!(client.stop_task_serial, 0);
    assert!(!client.process.fenced_termination_started());
    assert!(client.process.child.try_wait().unwrap().is_none());

    claude_handle(
        &mut client,
        &mut chat,
        public_assistant("root-continued", "I can continue too."),
    );
    assert!(chat.usage_limit.is_none());
    assert!(client.turn_active);
    assert_eq!(chat.status, ChatStatus::Streaming);
    assert_eq!(
        chat.messages
            .iter()
            .filter(|message| message.text.contains("usage became available"))
            .count(),
        1
    );
}

#[test]
fn claude_interleaved_subagent_streams_cannot_consume_parent_blocks_or_finish_its_turn() {
    let mut client = claude_client();
    let mut chat = chosen_chat(AgentModel::ClaudeOpus);
    for event in [
        json!({"type": "message_start", "message": {"id": "root"}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hel"}}),
    ] {
        claude_handle(&mut client, &mut chat, stream_event(event));
    }
    for frame in [
        stream_event(json!({"type": "message_start", "message": {"id": "nested"}})),
        stream_event(
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        ),
        stream_event(
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Child text"}}),
        ),
        public_assistant("nested", "Child text"),
        json!({"type": "result", "subtype": "success", "is_error": false, "total_cost_usd": 99.0}),
        refusal_result(),
    ] {
        let frame = with_parent(frame, "child");
        assert!(!agent_message_is_turn_activity(Backend::Claude, &frame));
        claude_handle(&mut client, &mut chat, frame);
    }
    assert!(client.turn_active);
    assert_eq!(chat.completed_turns, 0);
    assert!(chat.usage_limit.is_none());
    assert_eq!(chat.spend.total_usd(), 0.0);
    claude_handle(&mut client, &mut chat, public_assistant("root", "Hello!"));
    assert_eq!(chat.messages.len(), 1);
    assert_eq!(chat.messages[0].text, "Hello!");
    assert_eq!(
        chat.activity.retained[0].commentary.as_deref(),
        Some("Child text")
    );
}

fn own_tool_uses(message: &str, ids: &[&str]) -> Value {
    let content = ids
        .iter()
        .map(|id| json!({"type": "tool_use", "id": id, "name": "Bash", "input": {"command": "make check"}}))
        .collect::<Vec<_>>();
    json!({"type": "assistant", "parent_tool_use_id": null,
        "message": {"id": message, "content": content}})
}

fn own_tool_result(id: &str) -> Value {
    json!({"type": "user", "parent_tool_use_id": null,
        "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": "done"}]}})
}

/// Claude streams nothing while running tools, so the chat tracks pending parent tool uses.
/// Subagent tool uses run inside the parent tool use and receive no streamed results, so they must
/// not be counted.
#[test]
fn claude_knows_which_of_its_own_tool_uses_still_await_a_result() {
    let mut client = claude_client();
    let mut chat = chosen_chat(AgentModel::ClaudeOpus);
    assert!(!client.stream.awaits_tool_results());

    claude_handle(
        &mut client,
        &mut chat,
        own_tool_uses("root-1", &["shell", "subagent"]),
    );
    assert!(client.stream.awaits_tool_results());
    claude_handle(
        &mut client,
        &mut chat,
        with_parent(own_tool_uses("nested", &["child-shell"]), "subagent"),
    );
    claude_handle(&mut client, &mut chat, own_tool_result("shell"));
    assert!(
        client.stream.awaits_tool_results(),
        "the subagent's own tool use is still running"
    );
    claude_handle(&mut client, &mut chat, own_tool_result("subagent"));
    assert!(
        !client.stream.awaits_tool_results(),
        "a subagent's tool use is never awaited, though the CLI streams no result for it"
    );

    claude_handle(
        &mut client,
        &mut chat,
        own_tool_uses("root-2", &["unreported"]),
    );
    assert!(client.stream.awaits_tool_results());
    claude_handle(
        &mut client,
        &mut chat,
        json!({"type": "stream_event", "parent_tool_use_id": null,
            "event": {"type": "message_start", "message": {"id": "root-3"}}}),
    );
    assert!(
        !client.stream.awaits_tool_results(),
        "the model is asked again only once every result is in, seen here or not"
    );

    claude_handle(
        &mut client,
        &mut chat,
        own_tool_uses("root-3", &["finished"]),
    );
    claude_handle(
        &mut client,
        &mut chat,
        json!({"type": "result", "subtype": "success", "is_error": false, "total_cost_usd": 0.0}),
    );
    assert!(!client.stream.awaits_tool_results());

    client
        .handle_message(own_tool_uses("root-4", &["cut-short"]), &mut chat, 7, 2)
        .unwrap();
    let mut client = AgentClient::Claude(client);
    assert!(client.awaits_tool_results());
    client.clear_turn();
    assert!(
        !client.awaits_tool_results(),
        "a turn the window ended takes its awaited results with it"
    );
}

#[test]
fn claude_discussing_usage_limits_is_still_an_answer() {
    let mut client = claude_client();
    let mut chat = chosen_chat(AgentModel::ClaudeOpus);
    for (index, text) in [
        "We should fix the usage limit handling.",
        "You've hit your session limit is the text we need to test.",
        "The provider reports a rate_limit error.",
    ]
    .into_iter()
    .enumerate()
    {
        let frame = public_assistant(&format!("answer-{index}"), text);
        assert!(agent_message_is_turn_activity(Backend::Claude, &frame));
        claude_handle(&mut client, &mut chat, frame);
    }
    assert_eq!(chat.messages.len(), 3);
}

const SECOND_ACCOUNT: &str = "88888888888888888888888888888888";

/// A Claude account list with the person's own login and one added account,
/// both with room, and a chat whose next process runs on the added one after
/// its conversation last ran on the person's login.
fn handed_over_client(
    temporary: &Path,
    store: &ChatStore,
    identity: &str,
) -> (ClaudeClient, crate::AccountsStore) {
    let accounts =
        crate::AccountsStore::at(crate::AccountProvider::Claude, temporary.join(".claude"));
    let mut second = accounts.read().unwrap().accounts.remove(0);
    second.id = SECOND_ACCOUNT.into();
    second.label = "second@example.invalid".into();
    second.identity = Some("second".into());
    accounts.register(second.clone()).unwrap();
    let context = crate::ClaudeSessionContext::for_test(
        store.clone(),
        identity,
        accounts.clone(),
        second,
        crate::ClaudeSessionBinding {
            account: crate::DEFAULT_ACCOUNT.into(),
            quota_failure: None,
        },
    );
    (
        ClaudeClient {
            account: Some(Box::new(context)),
            ..claude_client()
        },
        accounts,
    )
}

fn claude_ready() -> Value {
    json!({"type": "control_response", "response": {
        "subtype": "success",
        "request_id": crate::CLAUDE_INITIALIZE_REQUEST_ID,
        "response": {}
    }})
}

#[test]
fn claude_accounts_announce_a_handover_and_record_a_limit_against_their_account() {
    let (temporary, store) = test_chat_store();
    let identity = "55555555555555555555555555555555";
    let (mut client, accounts) = handed_over_client(temporary.path(), &store, identity);
    let mut chat = chosen_chat(AgentModel::ClaudeOpus);
    claude_handle(&mut client, &mut chat, claude_ready());
    assert!(
        chat.messages
            .iter()
            .any(|message| message.text == "Continuing with Claude account second@example.invalid."),
        "the transcript says which account the chat continues on"
    );
    assert_eq!(
        crate::ClaudeSessionContext::recorded_account(&store, identity, AgentModel::ClaudeOpus)
            .unwrap()
            .as_deref(),
        Some(SECOND_ACCOUNT)
    );

    claude_handle(
        &mut client,
        &mut chat,
        error_result("success", "You've hit your weekly limit"),
    );
    let wait = chat.usage_limit.expect("a weekly limit is a wait");
    assert_eq!(
        client.account.as_ref().unwrap().binding.quota_failure,
        Some((SECOND_ACCOUNT.to_owned(), wait.observed_unix_ms)),
        "the limit belongs to the account this process ran on"
    );
    let listed = accounts.read().unwrap();
    assert!(listed
        .account(SECOND_ACCOUNT)
        .unwrap()
        .failures
        .contains_key(AgentModel::ClaudeOpus.id()));
    assert!(listed
        .account(crate::DEFAULT_ACCOUNT)
        .unwrap()
        .failures
        .is_empty());
}

/// An added account's credential lives in a profile no terminal is pointed
/// at, so a broken sign-in on it names the repair in Settings rather than the
/// terminal login, and keeps every chat off that account until it works.
#[test]
fn claude_accounts_name_the_settings_repair_for_an_added_accounts_broken_sign_in() {
    let (temporary, store) = test_chat_store();
    let identity = "66666666666666666666666666666666";
    let (mut client, accounts) = handed_over_client(temporary.path(), &store, identity);
    let mut chat = chosen_chat(AgentModel::ClaudeOpus);
    claude_handle(&mut client, &mut chat, claude_ready());
    claude_handle(
        &mut client,
        &mut chat,
        error_result(
            "error_during_execution",
            "Failed to authenticate: OAuth session expired and could not be refreshed",
        ),
    );
    let wait = chat.usage_limit.expect("a broken sign-in is a wait");
    assert_eq!(wait.window, UsageLimitWindowKind::Credential);
    let notice = &chat.messages.last().unwrap().text;
    assert!(
        notice.contains("Sign in again beside second@example.invalid"),
        "{notice}"
    );
    assert!(!notice.contains("claude auth login"), "{notice}");
    assert_eq!(
        accounts
            .read()
            .unwrap()
            .account(SECOND_ACCOUNT)
            .unwrap()
            .signed_out,
        Some(wait.observed_unix_ms)
    );
}

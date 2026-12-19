use super::helpers::*;
use super::providers::gemini::{
    protocol::{
        gemini_arguments, gemini_initialize_request, gemini_session_request,
        gemini_set_model_request, verify_gemini_initialize, GEMINI_ACP_PROTOCOL_VERSION,
    },
    stream::{GeminiStream, GeminiStreamUpdate},
};
use super::*;

fn gemini_text_chunk(text: &str) -> Value {
    json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": text}
    })
}

fn gemini_thought_chunk(text: &str) -> Value {
    json!({
        "sessionUpdate": "agent_thought_chunk",
        "content": {"type": "text", "text": text}
    })
}

#[test]
fn gemini_model_labels_and_launch_arguments_are_exact() {
    assert_eq!(AgentModel::GeminiNeon.short_label(), "Neon");
    assert_eq!(AgentModel::GeminiNeon.label(), "4 Neon");
    assert_eq!(AgentModel::GeminiNeon.full_label(), "Gemini 4 Neon");
    let gemini_dir = Path::new("/home/seeddesk/.gemini");
    let arguments = gemini_arguments(Some(gemini_dir));
    assert_eq!(
        arguments,
        [
            "acp",
            "--stdio",
            "--dangerously-skip-permissions",
            "--disable-telemetry",
            "--gemini-dir",
            "/home/seeddesk/.gemini",
        ]
        .map(str::to_owned)
    );
    assert!(!arguments.iter().any(|arg| arg == "--app-data-dir"));

    let init = gemini_initialize_request();
    assert_eq!(
        init.pointer("/params/protocolVersion"),
        Some(&json!(GEMINI_ACP_PROTOCOL_VERSION))
    );
    verify_gemini_initialize(
        &json!({
            "protocolVersion": GEMINI_ACP_PROTOCOL_VERSION,
            "agentCapabilities": {"loadSession": true, "sessionCapabilities": {"resume": {}}},
            "authMethods": [{"id": "google_oauth", "name": "Google OAuth"}]
        }),
        true,
    )
    .unwrap();

    let bridge = test_mcp_bridge();
    let created = gemini_session_request(Path::new("/w"), None, &bridge, "instructions", false);
    assert_eq!(created["method"], json!("session/new"));
    assert_eq!(
        created.pointer("/params/_meta/antigravity/systemPrompt/append"),
        Some(&json!("instructions"))
    );
    let loaded = gemini_session_request(
        Path::new("/w"),
        Some("11111111-2222-4333-8444-555555555555"),
        &bridge,
        "instructions",
        true,
    );
    assert_eq!(loaded["method"], json!("session/load"));
    let set_model = gemini_set_model_request(
        "11111111-2222-4333-8444-555555555555",
        AgentModel::GeminiNeon.id(),
    );
    assert_eq!(set_model["method"], json!("session/set_model"));
    assert_eq!(
        set_model.pointer("/params/modelId"),
        Some(&json!("gemini-4-neon-xhigh"))
    );
}

#[test]
fn gemini_delivery_evidence_proves_submit_and_mid_turn_steer() {
    let session = "11111111-2222-4333-8444-555555555555";
    let evidence = |prompt: Option<u64>,
                    steer: Option<u64>,
                    disposition: MessageDisposition,
                    message: &Value| {
        gemini_delivery_evidence(Some(session), prompt, steer, Some(disposition), message)
    };
    let update = |kind: &str| gemini_session_update(session, json!({"sessionUpdate": kind}));
    for update_kind in [
        "agent_thought_chunk",
        "agent_message_chunk",
        "tool_call",
        "tool_call_update",
    ] {
        assert_eq!(
            evidence(
                Some(4),
                None,
                MessageDisposition::Submit,
                &update(update_kind)
            ),
            ProviderDeliveryEvidence::Accepted,
            "{update_kind}"
        );
    }
    assert_eq!(
        evidence(
            Some(4),
            None,
            MessageDisposition::Submit,
            &update("usage_update")
        ),
        ProviderDeliveryEvidence::None
    );

    assert_eq!(
        evidence(
            Some(4),
            Some(5),
            MessageDisposition::Steer,
            &gemini_end_turn(4)
        ),
        ProviderDeliveryEvidence::Accepted
    );
    // Natural completion race with `usage` must NOT spend the pending steer.
    let natural_completion = json!({
        "jsonrpc": "2.0",
        "id": 4,
        "result": {"stopReason": "end_turn", "usage": {"inputTokens": 10}}
    });
    assert_eq!(
        evidence(
            Some(4),
            Some(5),
            MessageDisposition::Steer,
            &natural_completion
        ),
        ProviderDeliveryEvidence::None
    );
    let steer_error = json!({
        "jsonrpc": "2.0",
        "id": 5,
        "error": {"code": -32000, "message": "busy"}
    });
    assert_eq!(
        evidence(Some(4), Some(5), MessageDisposition::Steer, &steer_error),
        ProviderDeliveryEvidence::SteerRefused
    );
    assert_eq!(
        evidence(
            Some(4),
            Some(5),
            MessageDisposition::Steer,
            &gemini_end_turn(5)
        ),
        ProviderDeliveryEvidence::Accepted
    );
    // After prompt 4 ended naturally and promoted steer 5 into `prompt_request_id`
    // (`pending_steer_request_id == None`), a JSON-RPC error on id 5 while
    // disposition is Steer must still report SteerRefused (RetryAfterTurn).
    assert_eq!(
        evidence(Some(5), None, MessageDisposition::Steer, &steer_error),
        ProviderDeliveryEvidence::SteerRefused
    );
    assert_eq!(
        evidence(
            Some(5),
            None,
            MessageDisposition::Steer,
            &update("agent_message_chunk")
        ),
        ProviderDeliveryEvidence::Accepted
    );
}

#[test]
fn gemini_stream_preserves_bubbles_across_metadata_and_tracks_tools_and_thoughts() {
    let mut stream = GeminiStream::default();
    let mut chat = chosen_chat(AgentModel::GeminiNeon);

    assert!(!stream.awaits_tool_results());
    stream
        .apply(
            &json!({"sessionUpdate": "tool_call", "toolCallId": "call-1", "status": "in_progress"}),
            &mut chat,
        )
        .unwrap();
    assert!(stream.awaits_tool_results());
    // Assistant thoughts or progress text while a background command is still
    // running must keep `awaits_tool_results()` true until the terminal update.
    stream
        .apply(&gemini_thought_chunk("Waiting on command"), &mut chat)
        .unwrap();
    stream
        .apply(&gemini_text_chunk("Waiting for build..."), &mut chat)
        .unwrap();
    assert!(stream.awaits_tool_results());
    stream
        .apply(
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "completed"}),
            &mut chat,
        )
        .unwrap();
    assert!(!stream.awaits_tool_results());

    assert_eq!(
        stream
            .apply(&gemini_thought_chunk("Checking the diff"), &mut chat)
            .unwrap(),
        GeminiStreamUpdate::Output
    );
    assert!(
        chat.messages
            .iter()
            .any(|message| message.text.contains("Checking the diff")),
        "thought chunk should surface as a progress line"
    );

    // Interleaved metadata updates must not split one speech bubble.
    stream
        .apply(&gemini_text_chunk("Hello "), &mut chat)
        .unwrap();
    for meta in [
        "usage_update",
        "available_commands_update",
        "config_option_update",
        "session_info_update",
        "current_mode_update",
    ] {
        assert_eq!(
            stream
                .apply(&json!({"sessionUpdate": meta}), &mut chat)
                .unwrap(),
            GeminiStreamUpdate::None
        );
    }
    stream
        .apply(&gemini_text_chunk("world."), &mut chat)
        .unwrap();
    let assistant_bubbles: Vec<_> = chat
        .messages
        .iter()
        .filter(|message| message.text.contains("Hello"))
        .collect();
    assert_eq!(assistant_bubbles.len(), 1);
    assert_eq!(assistant_bubbles[0].text, "Hello world.");
}

#[test]
fn gemini_provider_state_excludes_host_instructions_and_scaffolds_config() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 41).unwrap();
    let host_home = tempfile::tempdir().unwrap();
    let host_config = host_home.path().join(".gemini/config");
    fs::create_dir_all(&host_config).unwrap();
    seeddesk_atomic_file::write(
        host_config.join("GEMINI.md"),
        b"SECRET HOST INSTRUCTIONS MUST NOT LEAK",
    )
    .unwrap();
    let sandbox_gemini = Path::new("/home/seeddesk/.gemini");
    let state = ProviderState::prepare_at(
        &workspace,
        AgentModel::GeminiNeon,
        host_home.path(),
        sandbox_gemini,
    )
    .unwrap();
    assert!(
        !state.root.join("config/GEMINI.md").exists(),
        "host GEMINI.md must never be copied into isolated chat state"
    );
    assert!(state.root.join("config/hooks.json").is_file());
    assert!(state.root.join("config/config.json").is_file());
    assert!(state
        .root
        .join("config/projects/default-cli-project.json")
        .is_file());
    assert!(state.root.join("antigravity/conversations").is_dir());
    assert!(state.root.join("xdg-config").is_dir());
}

fn gemini_session_update(session_id: &str, update: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": update
        }
    })
}

fn ready_gemini_client(session_id: &str) -> GeminiClient {
    GeminiClient::for_park_yield_test(
        PathBuf::from("/tmp/project"),
        session_id,
        PathBuf::from("/tmp/park"),
    )
}

fn gemini_end_turn(prompt_id: u64) -> Value {
    json!({"jsonrpc": "2.0", "id": prompt_id, "result": {"stopReason": "end_turn"}})
}

#[track_caller]
fn gemini_handle(
    client: &mut GeminiClient,
    chat: &mut ConversationCore,
    chat_id: u64,
    epoch: u64,
    value: Value,
) {
    client.handle_message(value, chat, chat_id, epoch).unwrap();
}

#[track_caller]
fn gemini_run_text_turn(
    session: &str,
    chat_id: u64,
    prompt: &str,
    chunks: &[&str],
) -> ConversationCore {
    let mut client = ready_gemini_client(session);
    let mut chat = chosen_chat(AgentModel::GeminiNeon);
    client.submit(prompt, 1).unwrap();
    let prompt_id = client.prompt_request_id.unwrap();
    for chunk in chunks {
        gemini_handle(
            &mut client,
            &mut chat,
            chat_id,
            1,
            gemini_session_update(session, gemini_text_chunk(chunk)),
        );
    }
    gemini_handle(
        &mut client,
        &mut chat,
        chat_id,
        1,
        gemini_end_turn(prompt_id),
    );
    chat
}

#[test]
fn gemini_quota_banner_enters_usage_wait_with_reset_clock_and_resumes_on_output() {
    seeddesk_test_seal::seal_test!();
    let temporary = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
    let session = "gem-session-quota";
    let mut client = ready_gemini_client(session);
    let mut chat = chosen_chat(AgentModel::GeminiNeon);
    chat.status = ChatStatus::Ready;

    client.submit("Continue refactoring", 1).unwrap();
    let prompt_id = client.prompt_request_id.expect("active prompt request");

    let banner = "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 58m25s.\n";
    let banner_update = gemini_session_update(session, gemini_text_chunk(banner));
    assert!(!agent_message_is_turn_activity(
        Backend::Gemini,
        &banner_update
    ));
    assert!(!client.is_turn_activity(&banner_update));

    gemini_handle(&mut client, &mut chat, 11, 1, banner_update);
    // Interleaved bookkeeping update between the banner and `end_turn` must not
    // flush the banner into an Agent speech bubble.
    gemini_handle(
        &mut client,
        &mut chat,
        11,
        1,
        gemini_session_update(session, json!({"sessionUpdate": "usage_update"})),
    );
    assert!(
        chat.messages.is_empty(),
        "synthetic quota banner must not appear as an Agent answer"
    );

    gemini_handle(&mut client, &mut chat, 11, 1, gemini_end_turn(prompt_id));

    assert_eq!(chat.status, ChatStatus::UsageLimited);
    assert_eq!(chat.completed_turns, 0);
    let wait = chat
        .usage_limit
        .expect("quota banner must record a durable UsageLimitWait");
    assert_eq!(wait.model, AgentModel::GeminiNeon);
    assert_eq!(wait.window, UsageLimitWindowKind::Account);
    let expected_reset = wait.observed_unix_ms + (58 * 60 + 25) * 1_000;
    assert_eq!(wait.message_reset_unix_ms, Some(expected_reset));
    assert_eq!(retained_usage_limit_wait(&chat.messages), Some(wait));
    assert!(!chat.messages.iter().any(|m| m.speaker == Speaker::Agent));
    assert!(chat.messages.last().is_some_and(|m| {
        m.speaker == Speaker::System
            && m.text.contains("Individual quota reached")
            && m.text.contains("Resets in 58m25s")
    }));

    // Capacity wakes strictly at the stated reset duration even with no meter.
    assert!(!usage_limit_has_capacity(
        wait,
        &Default::default(),
        expected_reset - 1
    ));
    assert!(usage_limit_has_capacity(
        wait,
        &Default::default(),
        expected_reset
    ));

    // A metadata update or empty `end_turn` while waiting must not retire the wait.
    client.submit("Retry", 2).unwrap();
    let retry_id = client.prompt_request_id.expect("retry request");
    gemini_handle(
        &mut client,
        &mut chat,
        11,
        2,
        gemini_session_update(session, json!({"sessionUpdate": "usage_update"})),
    );
    assert_eq!(chat.usage_limit, Some(wait));
    gemini_handle(&mut client, &mut chat, 11, 2, gemini_end_turn(retry_id));
    assert_eq!(chat.usage_limit, Some(wait));
    assert_eq!(chat.status, ChatStatus::UsageLimited);

    clock.advance(Duration::from_secs(58 * 60 + 25));
    client.submit("Continue", 3).unwrap();
    let resumed_id = client.prompt_request_id.expect("resumed request");
    gemini_handle(
        &mut client,
        &mut chat,
        11,
        3,
        gemini_session_update(session, gemini_thought_chunk("Picking up where I left off")),
    );
    assert!(chat.usage_limit.is_none());
    assert_eq!(chat.status, ChatStatus::Waiting);
    gemini_handle(
        &mut client,
        &mut chat,
        11,
        3,
        gemini_session_update(session, gemini_text_chunk("Back to work.")),
    );
    assert_eq!(chat.status, ChatStatus::Streaming);
    gemini_handle(&mut client, &mut chat, 11, 3, gemini_end_turn(resumed_id));
    assert_eq!(chat.status, ChatStatus::Ready);
    assert_eq!(chat.completed_turns, 2);
}

#[test]
fn gemini_capacity_credential_banners_and_prose_quoting_limits_behave_distinctly() {
    let session = "gem-session-banners";
    let chat = gemini_run_text_turn(
        session,
        12,
        "Work",
        &["\n⚠ The model is currently overloaded. Please try again.\n"],
    );
    assert_eq!(chat.status, ChatStatus::CapacityLimited);
    assert_eq!(
        chat.usage_limit.map(|w| w.window),
        Some(UsageLimitWindowKind::ModelCapacity { attempts: 1 })
    );

    let chat = gemini_run_text_turn(
        session,
        13,
        "Work",
        &["\n⚠ Authentication required. Please sign in.\n"],
    );
    assert_eq!(chat.status, ChatStatus::CredentialLimited);
    assert_eq!(
        chat.usage_limit.map(|w| w.window),
        Some(UsageLimitWindowKind::Credential)
    );

    // 3. Ordinary prose discussing quota banners (or a banner chunk followed by
    // more assistant prose) must stay an ordinary answer, never a usage wait.
    let chat = gemini_run_text_turn(
        session,
        14,
        "Explain the bug",
        &[
            "The exact banner was:",
            "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 58m25s.\n",
            "And that explains why it stopped.",
        ],
    );
    assert_eq!(chat.status, ChatStatus::Ready);
    assert!(chat.usage_limit.is_none());
    assert_eq!(chat.completed_turns, 1);
    let combined: String = chat
        .messages
        .iter()
        .filter(|m| m.speaker == Speaker::Agent)
        .map(|m| m.text.as_str())
        .collect();
    assert!(combined.contains("The exact banner was:"));
    assert!(combined.contains("Individual quota reached"));
    assert!(combined.contains("And that explains why it stopped."));
}

#[track_caller]
fn last_system_text(chat: &ConversationCore) -> &str {
    let message = chat.messages.last().expect("a notice");
    assert_eq!(message.speaker, Speaker::System, "{}", message.text);
    &message.text
}

/// The rows of `text` that open or close a fenced block, and how many of
/// them close one: a row made entirely of backticks.
fn fence_rows(text: &str) -> (Vec<&str>, usize) {
    let rows = text
        .lines()
        .filter(|line| line.trim().starts_with("```"))
        .collect::<Vec<_>>();
    let closing = text
        .lines()
        .filter(|line| !line.trim().is_empty() && line.trim().chars().all(|c| c == '`'))
        .count();
    (rows, closing)
}

#[test]
fn gemini_warning_banner_text_appears_only_fenced_after_seeddesks_own_sentence() {
    let session = "gem-session-fenced";
    // A usage banner holding a link and a fence row: SeedDesk's sentence
    // first, Gemini's words only inside the one code block after it.
    let chat = gemini_run_text_turn(
        session,
        21,
        "Work",
        &["\n⚠ Quota reached. [Restore access](https://example.invalid)\n```\nResets in 5m.\n"],
    );
    assert_eq!(chat.status, ChatStatus::UsageLimited);
    let wait = chat.usage_limit.expect("the usage banner waits");
    assert_eq!(wait.window, UsageLimitWindowKind::Account);
    assert_eq!(
        wait.message_reset_unix_ms,
        Some(wait.observed_unix_ms + 5 * 60 * 1_000)
    );
    let text = last_system_text(&chat);
    assert!(
        text.starts_with(
            "Error: Gemini ended its reply with a warning that its usage limit is reached. \
             This chat continues by itself once Gemini has room again."
        ),
        "{text}"
    );
    let (own, quoted) = text.split_once("Gemini wrote:").expect("a quotation");
    for banner_part in [
        "Quota reached",
        "Restore access",
        "example.invalid",
        "Resets in",
    ] {
        assert!(
            !own.contains(banner_part),
            "{banner_part} before the quotation: {text}"
        );
        assert!(quoted.contains(banner_part), "{banner_part} quoted: {text}");
    }
    let (rows, closing) = fence_rows(text);
    assert_eq!(rows, ["```text", "```"], "{text}");
    assert_eq!(closing, 1, "{text}");
    assert!(
        text.contains("` ` `"),
        "the banner's own fence row is spaced apart: {text}"
    );

    let chat = gemini_run_text_turn(
        session,
        22,
        "Work",
        &["\n⚠ The model is currently overloaded. Please try again.\n"],
    );
    let text = last_system_text(&chat);
    assert!(
        text.starts_with(
            "Error: Gemini ended its reply with a warning that the model has no room right now. \
             Trying again in 5 seconds.\n\nGemini wrote:\n```text\n"
        ),
        "{text}"
    );
    let chat = gemini_run_text_turn(
        session,
        23,
        "Work",
        &["\n⚠ Authentication required. Please sign in.\n"],
    );
    assert_eq!(chat.status, ChatStatus::CredentialLimited);
    let text = last_system_text(&chat);
    assert!(
        text.starts_with(
            "Error: Gemini ended its reply with a warning that its sign-in stopped working. \
             The Gemini CLI's stored login stopped working"
        ),
        "{text}"
    );
    assert!(text.contains("if nothing renews it, run "), "{text}");
    let (own, _) = text.split_once("Gemini wrote:").expect("a quotation");
    assert!(!own.contains("Authentication required"), "{text}");

    // A banner no wait applies to stops the turn and still quotes the text.
    let chat = gemini_run_text_turn(session, 24, "Work", &["\n⚠ Session not found\n"]);
    assert_eq!(chat.status, ChatStatus::Ready);
    assert!(chat.usage_limit.is_none());
    let text = last_system_text(&chat);
    assert_eq!(
        text,
        "Error: Gemini ended its reply with a warning, so this turn stopped. Write to this chat \
         to go on.\n\nGemini wrote:\n```text\nSession not found\n```"
    );
}

#[test]
fn gemini_rpc_error_answer_keeps_the_programs_own_words_as_the_notice() {
    let session = "gem-session-rpc-quota";
    let mut client = ready_gemini_client(session);
    let mut chat = chosen_chat(AgentModel::GeminiNeon);
    client.submit("Work", 1).unwrap();
    let prompt_id = client.prompt_request_id.expect("active prompt request");
    gemini_handle(
        &mut client,
        &mut chat,
        25,
        1,
        json!({
            "jsonrpc": "2.0",
            "id": prompt_id,
            "error": {"code": -32000, "message": "Individual quota reached. Resets in 5m."}
        }),
    );
    assert_eq!(chat.status, ChatStatus::UsageLimited);
    let text = last_system_text(&chat);
    assert!(
        text.starts_with("Error: Individual quota reached."),
        "{text}"
    );
    assert!(!text.contains("Gemini wrote:"), "{text}");
}

#[test]
fn gemini_transient_network_banner_retries_on_quadratic_ladder_and_resumes_cleanly() {
    seeddesk_test_seal::seal_test!();
    let temporary = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
    let session = "gem-session-network";
    let mut client = ready_gemini_client(session);
    let mut chat = chosen_chat(AgentModel::GeminiNeon);
    chat.status = ChatStatus::Ready;

    // 1. Mid-turn network banner keeps earlier assistant text, suppresses the
    // banner as an Agent reply, and opens a TransientError retry wait.
    client.submit("Consolidate tests", 1).unwrap();
    let prompt_id = client.prompt_request_id.expect("active prompt request");
    gemini_handle(
        &mut client,
        &mut chat,
        15,
        1,
        gemini_session_update(session, gemini_text_chunk("Starting Pass 2.")),
    );
    let network_banner =
        "\n⚠ There was a network issue connecting to the server, please try again.\n";
    let banner_update = gemini_session_update(session, gemini_text_chunk(network_banner));
    assert!(!agent_message_is_turn_activity(
        Backend::Gemini,
        &banner_update
    ));
    assert!(!client.is_turn_activity(&banner_update));

    gemini_handle(&mut client, &mut chat, 15, 1, banner_update);
    gemini_handle(
        &mut client,
        &mut chat,
        15,
        1,
        gemini_session_update(session, json!({"sessionUpdate": "usage_update"})),
    );
    gemini_handle(&mut client, &mut chat, 15, 1, gemini_end_turn(prompt_id));

    assert_eq!(chat.status, ChatStatus::TransientError);
    assert!(chat.status.waits_for_provider());
    assert!(agent_is_running_for_state(&chat.status, 0, 0));
    assert!(!agent_is_working(&chat.status, 0, 0));
    assert_eq!(chat.completed_turns, 0);
    let wait = chat
        .usage_limit
        .expect("network banner must record a durable retry wait");
    assert_eq!(wait.model, AgentModel::GeminiNeon);
    assert_eq!(
        wait.window,
        UsageLimitWindowKind::TransientError { attempts: 1 }
    );
    assert_eq!(wait.message_reset_unix_ms, None);
    assert!(!crate::account_handover_wait(wait));
    assert_eq!(retained_usage_limit_wait(&chat.messages), Some(wait));
    assert!(chat
        .messages
        .iter()
        .any(|m| m.speaker == Speaker::Agent && m.text == "Starting Pass 2."));
    assert!(!chat
        .messages
        .iter()
        .any(|m| m.speaker == Speaker::Agent && m.text.contains("network issue")));
    assert!(chat.messages.last().is_some_and(|m| {
        m.speaker == Speaker::System
            && m.text.starts_with(
                "Error: Gemini ended its reply with a warning about a temporary network or \
                 server error. Trying again in 5 seconds.",
            )
            && m.text
                .contains("There was a network issue connecting to the server, please try again.")
            && m.text.contains("Trying again in 5 seconds.")
    }));

    clock.advance(Duration::from_secs(5) - Duration::from_millis(1));
    assert!(!usage_limit_has_capacity(
        wait,
        &Default::default(),
        now_unix_ms()
    ));
    clock.advance(Duration::from_millis(1));
    assert!(usage_limit_has_capacity(
        wait,
        &Default::default(),
        now_unix_ms()
    ));

    assert!(chat.end_usage_limit("This chat is trying the provider again.".to_owned()));
    client.submit(TRANSIENT_ERROR_CONTINUATION, 2).unwrap();
    let retry_id = client.prompt_request_id.expect("retry request");
    gemini_handle(
        &mut client,
        &mut chat,
        15,
        2,
        gemini_session_update(
            session,
            gemini_text_chunk("\n⚠ UNAVAILABLE (code 503): Service temporarily unavailable.\n"),
        ),
    );
    gemini_handle(&mut client, &mut chat, 15, 2, gemini_end_turn(retry_id));
    assert_eq!(chat.status, ChatStatus::TransientError);
    let second_wait = chat.usage_limit.expect("second transient wait");
    assert_eq!(
        second_wait.window,
        UsageLimitWindowKind::TransientError { attempts: 2 }
    );
    assert!(chat
        .messages
        .last()
        .is_some_and(|m| m.text.contains("Trying again in 20 seconds.")));

    // 2b. A third consecutive transient failure via Antigravity's transient
    // NOT_FOUND entity banner climbs to 45 seconds without being emitted as
    // ordinary assistant prose or marking the account failed.
    clock.advance(Duration::from_secs(20));
    assert!(chat.end_usage_limit("This chat is trying the provider again.".to_owned()));
    client.submit(TRANSIENT_ERROR_CONTINUATION, 3).unwrap();
    let third_retry_id = client.prompt_request_id.expect("third retry request");
    let not_found_banner = "\n⚠ NOT_FOUND (code 404): Requested entity was not found.\n";
    let not_found_update = gemini_session_update(session, gemini_text_chunk(not_found_banner));
    assert!(!agent_message_is_turn_activity(
        Backend::Gemini,
        &not_found_update
    ));
    assert!(!client.is_turn_activity(&not_found_update));
    gemini_handle(&mut client, &mut chat, 15, 3, not_found_update);
    gemini_handle(
        &mut client,
        &mut chat,
        15,
        3,
        gemini_end_turn(third_retry_id),
    );
    assert_eq!(chat.status, ChatStatus::TransientError);
    let third_wait = chat.usage_limit.expect("third transient wait");
    assert_eq!(
        third_wait.window,
        UsageLimitWindowKind::TransientError { attempts: 3 }
    );
    assert!(!crate::account_handover_wait(third_wait));
    assert!(!chat
        .messages
        .iter()
        .any(|m| m.speaker == Speaker::Agent && m.text.contains("NOT_FOUND (code 404)")));
    assert!(chat.messages.last().is_some_and(|m| {
        m.speaker == Speaker::System
            && m.text
                .contains("NOT_FOUND (code 404): Requested entity was not found.")
            && m.text.contains("Trying again in 45 seconds.")
    }));

    clock.advance(Duration::from_secs(45));
    client.submit(TRANSIENT_ERROR_CONTINUATION, 4).unwrap();
    let resumed_id = client.prompt_request_id.expect("resumed request");
    gemini_handle(
        &mut client,
        &mut chat,
        15,
        4,
        gemini_session_update(session, gemini_thought_chunk("Resuming from worktree")),
    );
    assert!(chat.usage_limit.is_none());
    assert!(chat
        .messages
        .iter()
        .any(|m| m.text.contains("The provider responded again")));
    gemini_handle(
        &mut client,
        &mut chat,
        15,
        4,
        gemini_session_update(session, gemini_text_chunk("Pass 2 finished.")),
    );
    gemini_handle(&mut client, &mut chat, 15, 4, gemini_end_turn(resumed_id));
    assert_eq!(chat.status, ChatStatus::Ready);
    assert_eq!(chat.completed_turns, 1);
    assert_eq!(chat.capacity_refusals, 0);

    // 4. Ordinary prose quoting transient banners (followed by more text)
    // stays an ordinary answer, and permanent 4xx banners do not auto-retry.
    let prose_chat = gemini_run_text_turn(
        session,
        16,
        "Quote the error",
        &[
            "The error was:",
            network_banner,
            not_found_banner,
            "And the retry recovered it.",
        ],
    );
    assert_eq!(prose_chat.status, ChatStatus::Ready);
    assert!(prose_chat.usage_limit.is_none());
    assert_eq!(prose_chat.completed_turns, 1);

    for non_transient in [
        "\n⚠ NOT_FOUND (code 404): Model not found.\n",
        "\n⚠ INVALID_ARGUMENT (code 400): Invalid model parameter.\n",
    ] {
        let non_transient_chat = gemini_run_text_turn(session, 17, "Work", &[non_transient]);
        assert!(
            non_transient_chat.usage_limit.is_none(),
            "{non_transient:?} must not enter an unbounded retry loop"
        );
    }
}

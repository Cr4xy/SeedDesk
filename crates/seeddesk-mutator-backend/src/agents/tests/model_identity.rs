use super::helpers::*;
use super::*;

#[test]
fn retired_cursor_models_keep_their_exact_identity_outside_the_picker_with_no_launch_path() {
    let chat_uuid = "01234567-89ab-cdef-0123-456789abcdef";
    for (key, expected) in [
        ("cursor-sol", AgentModel::CursorSol),
        ("cursor-opus", AgentModel::CursorOpus),
        ("cursor-grok46", AgentModel::CursorGrok46),
        ("cursor-kimi", AgentModel::CursorKimi),
        ("cursor-grok", AgentModel::CursorGrok),
        ("cursor-auto", AgentModel::CursorAuto),
    ] {
        let model: AgentModel = serde_json::from_str(&format!("\"{key}\"")).unwrap();
        assert_eq!(model, expected);
        assert!(AgentModel::DURABLE.contains(&model));
        assert!(!AgentModel::ALL.contains(&model));
        assert!(model.is_retired_provider());
        assert_eq!(model.backend(), None);
        assert_eq!(model.recorded_backend(), RecordedBackend::RetiredCursor);
        assert_eq!(model.backend_label(), "Cursor");
        assert_eq!(model.backend_diagnostic_name(), "cursor");
        assert!(model.active_backend().is_err());
        assert!(AgentIdentity::of_chat(ChatAgent::chosen(model), chat_uuid).is_err());
        assert!(AgentIdentity::of_mixed_member(model, chat_uuid).is_err());
        assert_eq!(
            AgentModel::from_repair_model(model.repair_model()),
            Some(model)
        );
    }
    assert_eq!(AgentModel::CursorGrok.id(), "cursor-grok-4.5-high-fast");
    assert_eq!(
        AgentModel::CursorGrok.context_key(),
        "cursor:cursor-grok-4.5-high-fast"
    );
}

/// Opus 5.5 took Opus 5's picker tile, and a chat started on Opus 5 still
/// names and resumes on the exact model it began on.
#[test]
fn superseded_opus_chats_keep_their_exact_identity_outside_the_picker() {
    let model: AgentModel = serde_json::from_str(r#""claude-opus""#).unwrap();
    assert_eq!(model, AgentModel::ClaudeOpus);
    assert!(AgentModel::DURABLE.contains(&model));
    assert!(!AgentModel::ALL.contains(&model));
    assert_eq!(model.id(), "claude-opus-5");
    assert_eq!(model.context_key(), "claude:claude-opus-5");
    assert_eq!(
        AgentModel::from_repair_model(model.repair_model()),
        Some(model)
    );

    let successor: AgentModel = serde_json::from_str(r#""claude-opus55""#).unwrap();
    assert_eq!(successor, AgentModel::ClaudeOpus55);
    assert_eq!(successor.id(), "claude-opus-5-5");
    assert_eq!(successor.context_key(), "claude:claude-opus-5-5");
    assert_eq!(successor.backend(), Some(Backend::Claude));
    assert_eq!(
        AgentModel::from_repair_model(successor.repair_model()),
        Some(successor)
    );
}

/// Sol 6.1 took Spark's budget tile, and a chat started on Spark still
/// names and resumes on the exact model it began on.
#[test]
fn superseded_spark_chats_keep_their_exact_identity_outside_the_picker() {
    let model: AgentModel = serde_json::from_str(r#""codex-spark""#).unwrap();
    assert_eq!(model, AgentModel::CodexSpark);
    assert!(AgentModel::DURABLE.contains(&model));
    assert!(!AgentModel::ALL.contains(&model));
    assert_eq!(model.id(), "gpt-5.3-codex-spark");
    assert_eq!(model.context_key(), "codex:gpt-5.3-codex-spark");
    assert_eq!(model.codex_reasoning_effort(), None);
    assert_eq!(
        AgentModel::from_repair_model(model.repair_model()),
        Some(model)
    );

    let successor: AgentModel = serde_json::from_str(r#""codex-sol61""#).unwrap();
    assert_eq!(successor, AgentModel::CodexSol61);
    assert_eq!(successor.backend(), Some(Backend::Codex));
    assert_eq!(successor.id(), "gpt-6.1-sol");
    assert_eq!(successor.context_key(), "codex:gpt-6.1-sol-xhigh");
    assert_eq!(successor.codex_reasoning_effort(), Some("xhigh"));
    assert_eq!(
        AgentModel::from_repair_model(successor.repair_model()),
        Some(successor)
    );
}

#[test]
fn mixed_claude_identity_keeps_its_exact_derivation_contract() {
    let identity = "01234567-89ab-cdef-0123-456789abcdef";
    assert_eq!(
        mixed_claude_session_id(identity, AgentModel::ClaudeOpus),
        "20defb6b-ad3d-84fb-b140-e70a0243372e"
    );
    assert_eq!(
        mixed_claude_session_id(identity, AgentModel::ClaudeSonnet),
        "597f6618-aca0-8b72-8f2a-12b8594bd67c"
    );
}

#[test]
fn a_chat_log_records_the_model_its_agent_answers_on() {
    let path = Path::new("/store/chat.jsonl");
    for model in AgentModel::DURABLE {
        let recorded = serde_json::to_value(created_record_for(
            "0123456789abcdef0123456789abcdef",
            1,
            ChatAgent::chosen(model),
            "mutator/x/chat-1",
            PathBuf::from("/worktrees/chat-1"),
            "main",
            "0123456789abcdef0123456789abcdef01234567",
            false,
            7,
        ))
        .unwrap();
        let replayed: TranscriptRecord = serde_json::from_value(recorded).unwrap();
        assert_eq!(
            parse_chat_log_header(&replayed, path).unwrap().agent,
            ChatAgent::chosen(model)
        );
    }
}

#[test]
fn codex_budget_chats_resume_their_recorded_thread_under_the_same_contract() {
    let project_root = Path::new("/workspace/SeedDesk");
    for model in [
        AgentModel::CodexSpark,
        AgentModel::CodexSol61,
        AgentModel::CodexLuna,
    ] {
        let start = thread_start_request(
            project_root,
            model,
            crate::agents::MUTATOR_DEVELOPER_INSTRUCTIONS,
        );
        let resume = thread_resume_request(
            project_root,
            "thread-7",
            model,
            crate::agents::MUTATOR_DEVELOPER_INSTRUCTIONS,
        );
        assert_eq!(resume.get("method"), Some(&json!("thread/resume")));
        assert_eq!(
            start.pointer("/params/model"),
            Some(&json!(model.id())),
            "the Codex app server receives the selected budget model"
        );
        assert_eq!(
            resume.pointer("/params/threadId"),
            Some(&json!("thread-7")),
            "the recorded thread carries the conversation"
        );
        for parameter in [
            "cwd",
            "model",
            "sandbox",
            "approvalPolicy",
            "developerInstructions",
            "config",
        ] {
            assert_eq!(
                resume.pointer(&format!("/params/{parameter}")),
                start.pointer(&format!("/params/{parameter}")),
                "resuming must not change the chat's {parameter}"
            );
        }
    }
    assert_eq!(
        thread_start_request(
            project_root,
            AgentModel::CodexSol61,
            crate::agents::MUTATOR_DEVELOPER_INSTRUCTIONS
        )
        .pointer("/params/config/model_reasoning_effort"),
        Some(&json!("xhigh")),
        "Sol 6.1 runs at xhigh whatever the host's Codex configuration says"
    );
    assert_eq!(
        thread_start_request(
            project_root,
            AgentModel::CodexLuna,
            crate::agents::MUTATOR_DEVELOPER_INSTRUCTIONS
        )
        .pointer("/params/config"),
        None,
        "a model with no pinned effort leaves the host's configuration in charge"
    );
    assert_ne!(THREAD_RESUME_REQUEST_ID, THREAD_START_REQUEST_ID);
    assert_ne!(THREAD_RESUME_REQUEST_ID, INITIALIZE_REQUEST_ID);
}

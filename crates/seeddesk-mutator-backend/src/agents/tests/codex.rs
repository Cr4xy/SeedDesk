use super::helpers::*;
use super::*;

fn subordinate_activity(sender: &str, child: &str, kind: &str) -> Value {
    json!({
        "method": "item/completed",
        "params": {
            "threadId": sender,
            "turnId": "turn",
            "item": {
                "type": "subAgentActivity",
                "id": format!("activity-{sender}-{child}-{kind}"),
                "kind": kind,
                "agentThreadId": child,
                "agentPath": format!("/{child}")
            }
        }
    })
}

fn collab_tool_call(id: &str, tool: &str, child: &str, child_status: &str) -> Value {
    json!({
        "method": "item/completed",
        "params": {
            "threadId": "root",
            "turnId": "turn",
            "item": {
                "type": "collabAgentToolCall",
                "id": id,
                "tool": tool,
                "status": "completed",
                "senderThreadId": "root",
                "receiverThreadIds": [child],
                "agentsStates": {child: {"status": child_status, "message": null}}
            }
        }
    })
}

#[test]
fn a_completed_codex_compaction_is_one_visible_durable_notice() {
    let mut client = codex_cat_client(Some("root"), Some("turn"));
    let mut chat = ConversationCore::new(ChatAgent::Mixed);
    let boundary = json!({
        "method": "item/completed",
        "params": {
            "threadId": "root",
            "turnId": "turn",
            "item": {"type": "contextCompaction", "id": "compact-1"}
        }
    });

    client
        .handle_message(boundary.clone(), &mut chat, 7, 1)
        .unwrap();
    client.handle_message(boundary, &mut chat, 7, 1).unwrap();

    assert_eq!(chat.messages.len(), 1, "a replay updates the same notice");
    assert_eq!(chat.messages[0].speaker, Speaker::System);
    assert!(chat.messages[0]
        .item_id
        .as_deref()
        .is_some_and(|item| item.starts_with(CONTEXT_COMPACTION_NOTICE_PREFIX)));
    assert!(chat.messages[0].text.contains("Codex gpt-5.6-sol"));
    assert!(chat.messages[0]
        .text
        .contains("summarizing earlier conversation"));
    assert!(chat.messages[0]
        .text
        .contains("Mutator transcript is unchanged"));

    client
        .handle_message(
            json!({
                "method": "item/completed",
                "params": {
                    "threadId": "child",
                    "turnId": "child-turn",
                    "item": {"type": "contextCompaction", "id": "private-compact"}
                }
            }),
            &mut chat,
            7,
            1,
        )
        .unwrap();
    assert_eq!(
        chat.messages.len(),
        1,
        "a subordinate agent's private context is not the root chat's event"
    );
}

#[test]
fn collaboration_liveness_follows_every_descendant_without_a_timer() {
    let mut state = CodexCollaborationState::default();
    state.set_root_thread("root");
    for (sender, child) in [
        ("root", "child-a"),
        ("root", "child-b"),
        ("child-a", "grandchild"),
    ] {
        state.observe(
            Some("root"),
            &subordinate_activity(sender, child, "started"),
        );
    }
    assert_eq!(state.live_count(), 3);

    state.observe(
        Some("root"),
        &codex_turn_completed("root", None, "completed", None),
    );
    assert_eq!(
        state.live_count(),
        3,
        "the root answer ending says nothing about its live descendants"
    );

    state.observe(
        Some("root"),
        &codex_turn_completed("child-a", None, "completed", None),
    );
    assert_eq!(
        state.live_count(),
        2,
        "a nested descendant remains live after its parent turn ends"
    );
    state.observe(
        Some("root"),
        &json!({
            "method": "thread/status/changed",
            "params": {"threadId": "grandchild", "status": {"type": "idle"}}
        }),
    );
    state.observe(
        Some("root"),
        &collab_tool_call("wait-b", "wait", "child-b", "completed"),
    );
    assert_eq!(state.live_count(), 0);
}

#[test]
fn collaboration_relations_reconcile_child_events_seen_first() {
    let mut state = CodexCollaborationState::default();
    state.set_root_thread("root");
    state.observe(
        Some("root"),
        &codex_turn_started("fast-child", "child-turn"),
    );
    assert_eq!(
        state.live_count(),
        0,
        "an unrelated thread is never counted"
    );
    state.observe(
        Some("root"),
        &subordinate_activity("root", "fast-child", "started"),
    );
    assert_eq!(state.live_count(), 1);

    state.observe(
        Some("root"),
        &subordinate_activity("nested-parent", "nested-child", "started"),
    );
    assert_eq!(
        state.live_count(),
        1,
        "a nested relation is held but not counted before its parent is proved"
    );
    state.observe(
        Some("root"),
        &subordinate_activity("root", "nested-parent", "started"),
    );
    assert_eq!(
        state.live_count(),
        3,
        "relating the parent recursively adopts the nested child seen first"
    );

    state.observe(
        Some("root"),
        &codex_turn_completed("brief-child", None, "completed", None),
    );
    state.observe(
        Some("root"),
        &subordinate_activity("root", "brief-child", "started"),
    );
    assert_eq!(
        state.live_count(),
        3,
        "a child already observed finished cannot be resurrected by its delayed relation"
    );
}

#[test]
fn duplicated_activity_frames_and_interaction_do_not_resurrect_finished_work() {
    let mut state = CodexCollaborationState::default();
    state.set_root_thread("root");
    let completed_activity = subordinate_activity("root", "child", "started");
    let mut started_activity = completed_activity.clone();
    started_activity["method"] = json!("item/started");
    state.observe(Some("root"), &started_activity);
    assert_eq!(
        state.live_count(),
        0,
        "the duplicated provisional projection is not a lifecycle event of its own"
    );
    state.observe(
        Some("root"),
        &codex_turn_completed("child", None, "completed", None),
    );
    state.observe(Some("root"), &completed_activity);
    assert_eq!(
        state.live_count(),
        0,
        "a delayed parent projection cannot override the child's terminal event"
    );
    state.observe(
        Some("root"),
        &subordinate_activity("root", "child", "interacted"),
    );
    assert_eq!(
        state.live_count(),
        0,
        "interaction relates threads but its child lifecycle says whether work began"
    );
    state.observe(Some("root"), &codex_turn_started("child", "next-turn"));
    assert_eq!(state.live_count(), 1);
    state.observe(
        Some("root"),
        &codex_turn_completed("child", None, "completed", None),
    );
    state.observe(Some("root"), &completed_activity);
    assert_eq!(
        state.live_count(),
        0,
        "relationship discovery stays non-authoritative after the child is already known"
    );
    state.observe(
        Some("root"),
        &collab_tool_call("delayed-spawn-result", "spawnAgent", "child", "running"),
    );
    assert_eq!(
        state.live_count(),
        0,
        "a delayed parent snapshot cannot override the child's own terminal lifecycle"
    );
}

#[test]
fn subordinate_turn_completion_never_completes_the_root_conversation() {
    let mut client = codex_cat_client(Some("root"), Some("root-turn"));
    let mut chat = chosen_chat(AgentModel::CodexSol);
    chat.status = ChatStatus::Streaming;
    let send = |client: &mut CodexClient, chat: &mut ConversationCore, value: Value| {
        client.handle_message(value, chat, 7, 1).unwrap();
    };
    send(
        &mut client,
        &mut chat,
        subordinate_activity("root", "child", "started"),
    );
    assert_eq!(chat.live_subordinate_agents, 1);

    send(
        &mut client,
        &mut chat,
        codex_turn_completed("child", Some("child-turn"), "completed", None),
    );
    assert!(client.turn_active, "the root turn is still running");
    assert_eq!(client.turn_id.as_deref(), Some("root-turn"));
    assert_eq!(chat.status, ChatStatus::Streaming);
    assert_eq!(chat.completed_turns, 0);
    assert_eq!(chat.live_subordinate_agents, 0);

    send(
        &mut client,
        &mut chat,
        json!({
            "method": "item/completed",
            "params": {
                "threadId": "child",
                "turnId": "child-turn",
                "item": {"type": "agentMessage", "id": "child-answer", "text": "private child output"}
            }
        }),
    );
    assert!(
        chat.messages
            .iter()
            .all(|message| !message.text.contains("private child output")),
        "a descendant's transcript must not leak into the root conversation"
    );

    send(
        &mut client,
        &mut chat,
        codex_turn_started("child", "child-followup"),
    );
    assert_eq!(chat.live_subordinate_agents, 1);
    send(
        &mut client,
        &mut chat,
        codex_turn_completed("root", Some("root-turn"), "completed", None),
    );
    assert!(!client.turn_active);
    assert_eq!(chat.status, ChatStatus::Ready);
    assert_eq!(chat.completed_turns, 1);
    assert_eq!(
        chat.live_subordinate_agents, 1,
        "root completion preserves exact descendant work"
    );
    send(
        &mut client,
        &mut chat,
        codex_turn_completed("child", Some("child-followup"), "completed", None),
    );
    assert_eq!(chat.live_subordinate_agents, 0);
    assert_eq!(chat.completed_turns, 1);
}

#[test]
fn a_root_turn_can_end_while_collaboration_work_stays_live() {
    let mut state = CodexCollaborationState::default();
    state.set_root_thread("root");
    state.observe(
        Some("root"),
        &subordinate_activity("root", "child", "started"),
    );
    assert!(codex_message_belongs_to_root(
        Some("root"),
        &json!({"method": "turn/completed", "params": {"threadId": "root"}})
    ));
    assert!(!codex_message_belongs_to_root(
        Some("root"),
        &json!({"method": "turn/completed", "params": {"threadId": "child"}})
    ));
    state.observe(
        Some("root"),
        &json!({"method": "turn/completed", "params": {"threadId": "root"}}),
    );
    assert_eq!(state.live_count(), 1);
}

#[test]
fn codex_thread_uses_the_outer_sandbox_without_interactive_approvals() {
    let request = thread_start_request(
        Path::new("/workspace/SeedDesk"),
        AgentModel::CodexSol,
        crate::agents::MUTATOR_DEVELOPER_INSTRUCTIONS,
    );
    assert_eq!(
        request.pointer("/params/sandbox"),
        Some(&json!("danger-full-access"))
    );
    assert_eq!(
        request.pointer("/params/approvalPolicy"),
        Some(&json!("never"))
    );
}

#[test]
fn codex_resume_omits_history_larger_than_a_stream_frame() {
    let mut command = Command::new("/usr/bin/python3");
    command.args([
        "-c",
        r#"
import json, sys
assert json.loads(sys.stdin.readline())["method"] == "initialized"
resume = json.loads(sys.stdin.readline())
assert resume["method"] == "thread/resume"
assert resume["params"]["threadId"] == "saved-thread"
# Model the app-server's default full-history reply. The accumulated history
# exceeds a frame although each historical item is small.
turns = [] if resume["params"].get("excludeTurns", False) else [
    {"id": str(i), "items": [{"type": "agentMessage", "text": "x" * 1024}]}
    for i in range(17 * 1024)
]
print(json.dumps({"id": resume["id"], "result": {
    "thread": {"id": "saved-thread", "turns": turns}
}}), flush=True)
turn = json.loads(sys.stdin.readline())
assert turn["method"] == "turn/start"
assert turn["params"]["threadId"] == "saved-thread"
assert turn["params"]["input"][0]["text"].endswith("Continue the existing work")
print(json.dumps({"id": turn["id"], "result": {"turn": {"id": "next-turn"}}}), flush=True)
"#,
    ]);
    let mut client = codex_client(
        AgentProcess::start(command, Backend::Codex).unwrap(),
        None,
        None,
    );
    client.resumed_thread_id = Some("saved-thread".into());
    let mut chat = chosen_chat(AgentModel::CodexSol);
    chat.apply_and_record(TranscriptRecord::System {
        text: "The existing Mutator transcript".into(),
        at_unix_ms: None,
    });
    codex_handle(&mut client, &mut chat, codex_init_ok());
    let resumed = codex_next_frame(&client);
    codex_handle(&mut client, &mut chat, resumed);
    assert_eq!(client.thread_id.as_deref(), Some("saved-thread"));
    assert_eq!(chat.status, ChatStatus::Ready);
    assert_eq!(chat.messages.len(), 1);
    assert_eq!(chat.messages[0].text, "The existing Mutator transcript");
    client.submit("Continue the existing work", 1).unwrap();
    let started = codex_next_frame(&client);
    codex_handle(&mut client, &mut chat, started);
    assert_eq!(client.turn_id.as_deref(), Some("next-turn"));
}

/// A thread taken up again may announce a turn of its own before the answer
/// that says it is ready. The chat is then running that turn, and a message
/// written now joins it, rather than waiting for one.
#[test]
fn a_resumed_thread_that_announces_its_own_turn_first_is_not_shown_ready() {
    let mut client = CodexClient::resumed_test_client("taken-up");
    client.thread_id = None;
    let mut chat = chosen_chat(AgentModel::CodexSol);
    chat.status = ChatStatus::Connecting;
    client
        .handle_message(
            json!({"method": "turn/started", "params": {"threadId": "taken-up",
                "turn": {"id": "goal-turn", "status": "inProgress", "items": []}}}),
            &mut chat,
            1,
            0,
        )
        .unwrap();
    assert!(client.turn_active);
    client
        .handle_message(codex_resumed("taken-up"), &mut chat, 1, 0)
        .unwrap();
    assert_eq!(client.thread_id.as_deref(), Some("taken-up"));
    assert_eq!(chat.status, ChatStatus::Waiting);
    assert!(client.can_steer());
}

impl CodexClient {
    pub fn account_test_client(account: crate::CodexSessionContext) -> Self {
        Self::account_test_client_with_command(account, Command::new("/bin/cat"))
    }

    /// CodexClient over `/bin/cat` in the post-resume, idle-turn state held by a chat host.
    /// Lines written to it echo back as app-server output.
    pub fn resumed_test_client(thread: &str) -> Self {
        let mut client = codex_cat_client(Some(thread), None);
        client.resumed_thread_id = Some(thread.to_owned());
        client
    }

    fn account_test_client_with_command(
        mut account: crate::CodexSessionContext,
        command: Command,
    ) -> Self {
        account.recovery_requested = None;
        let mut client = codex_client(
            AgentProcess::start(command, Backend::Codex).unwrap(),
            None,
            None,
        );
        client.resumed_thread_id = account.resume_thread();
        client.account = Some(Box::new(account));
        client
    }
}

#[test]
fn codex_login_recovery_requires_the_exact_root_failure() {
    let rig = CodexAccountRig::new();
    let mut client = CodexClient::account_test_client(rig.context(rig.default_binding("original")));
    let mut chat = chosen_chat(AgentModel::CodexSol);
    codex_handle(&mut client, &mut chat, codex_resumed("original"));
    for message in [
        json!({"method": "item/agentMessage/delta", "params": {"threadId": "original", "itemId": "quoted-error", "delta": crate::CODEX_LOGIN_CHANGED_ERROR}}),
        codex_turn_completed(
            "child",
            Some("child-turn"),
            "failed",
            Some(crate::CODEX_LOGIN_CHANGED_ERROR),
        ),
        codex_turn_completed(
            "original",
            Some("interrupted-turn"),
            "interrupted",
            Some(crate::CODEX_LOGIN_CHANGED_ERROR),
        ),
        codex_turn_completed(
            "original",
            Some("failed-turn"),
            "failed",
            Some("Your access token could not be refreshed. Please sign in again."),
        ),
    ] {
        codex_handle(&mut client, &mut chat, message);
        assert!(client
            .account
            .as_ref()
            .unwrap()
            .recovery_requested
            .is_none());
    }
    codex_handle(
        &mut client,
        &mut chat,
        codex_turn_completed(
            "original",
            Some("failed-turn"),
            "failed",
            Some(crate::CODEX_LOGIN_CHANGED_ERROR),
        ),
    );
    assert_eq!(
        client.account.as_ref().unwrap().recovery_requested,
        Some(crate::CodexAccountRecovery::ReloadLogin)
    );
}

/// A turn Daybreak Blue held back for want of a hardware-key sign-in asks for
/// the chat to continue in the same process, and the transcript says so in
/// plain words instead of repeating the provider's refusal.
#[test]
fn codex_hardware_key_refusal_asks_to_continue_and_explains_itself() {
    let rig = CodexAccountRig::new();
    let mut client = CodexClient::account_test_client(rig.context(rig.default_binding("original")));
    let mut chat = chosen_chat(AgentModel::CodexSol);
    chat.push_user_message_with_item(Some("first-message"), "Audit the File Explorer");
    codex_handle(&mut client, &mut chat, codex_resumed("original"));
    codex_handle(
        &mut client,
        &mut chat,
        codex_turn_completed(
            "original",
            Some("failed-turn"),
            "failed",
            Some(crate::CODEX_HARDWARE_KEY_REFUSAL),
        ),
    );
    assert_eq!(
        client.account.as_ref().unwrap().recovery_requested,
        Some(crate::CodexAccountRecovery::ContinueAfterHardwareKey)
    );
    let shown = chat.messages.last().unwrap();
    assert_eq!(shown.speaker, Speaker::System);
    assert!(
        shown.text.contains("Daybreak Blue held back this reply"),
        "{}",
        shown.text
    );
    assert!(
        shown.text.contains("asked the agent to continue"),
        "{}",
        shown.text
    );
    assert!(!shown.text.contains("(status failed)"), "{}", shown.text);
    assert!(chat.usage_limit.is_none());
}

#[test]
fn codex_login_recovery_replaces_a_process_that_cached_the_previous_login() {
    let rig = CodexAccountRig::new();
    let login = rig.temporary.path().join("fixture-login");
    seeddesk_atomic_file::write(&login, "first").unwrap();
    let mut context = rig.context(rig.default_binding("original"));
    let mut chat = chosen_chat(AgentModel::CodexSol);
    for replacement in [false, true] {
        let mut command = Command::new("python3");
        command.args(["-u", "-c", r#"
import json, pathlib, sys
login = pathlib.Path(sys.argv[1])
cached = login.read_text()
def read(): return json.loads(sys.stdin.readline())
def send(value): print(json.dumps(value), flush=True)
assert read()["method"] == "initialized"
resume = read()
assert resume["method"] == "thread/resume"
assert resume["params"]["threadId"] == "original"
assert resume["params"]["model"] == "gpt-5.6-sol"
send({"id": resume["id"], "result": {"thread": {"id": "original"}}})
turn = read()
assert turn["method"] == "turn/start"
send({"id": turn["id"], "result": {"turn": {"id": "turn"}}})
error = None if cached == login.read_text() else {"message": "Your access token could not be refreshed because you have since logged out or signed in to another account. Please sign in again."}
send({"method": "turn/completed", "params": {"threadId": "original", "turn": {"id": "turn", "status": "failed" if error else "completed", "error": error}}})
# Remain alive with the cached login until the owner terminates this process.
for line in sys.stdin:
    raise AssertionError("the old provider must receive no further work")
"#]).arg(&login);
        let mut client = CodexClient::account_test_client_with_command(context, command);
        codex_handle(&mut client, &mut chat, codex_init_ok());
        let ready = codex_next_frame(&client);
        codex_handle(&mut client, &mut chat, ready);
        if !replacement {
            seeddesk_atomic_file::write(&login, "second").unwrap();
        }
        client.submit("Continue the existing work", 1).unwrap();
        for _ in 0..2 {
            let message = codex_next_frame(&client);
            codex_handle(&mut client, &mut chat, message);
        }
        let mut provider = AgentClient::Codex(client);
        assert_eq!(provider.ready_for_input(), replacement);
        let AgentClient::Codex(client) = &mut provider else {
            unreachable!()
        };
        context = *client.account.take().unwrap();
        if replacement {
            assert_eq!(chat.completed_turns, 1);
            assert!(context.binding.login_recovery.is_none());
            assert!(context.recovery_requested.is_none());
        } else {
            assert_eq!(
                context.recovery_requested,
                Some(crate::CodexAccountRecovery::ReloadLogin)
            );
            assert!(context.binding.login_recovery.is_some());
            assert!(!context.binding.fallback_requested);
        }
        drop(provider);
    }
    assert_eq!(chat.agent, ChatAgent::chosen(AgentModel::CodexSol));
    assert_eq!(context.binding.thread, "original");
    assert_eq!(context.binding.account, "default");
}

#[test]
fn restoring_after_catalog_cleanup_resumes_the_retained_native_conversation() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 79).unwrap();
    let store = ChatStore::open(&repository).unwrap();
    let profile = temporary.path().join("codex-home");
    std::fs::create_dir(&profile).unwrap();
    let model = AgentModel::CodexSol;
    let state = ProviderState::prepare(&workspace, model, &profile).unwrap();
    let rollout = state.root.join("sessions/original.jsonl");
    std::fs::create_dir_all(rollout.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&rollout, b"historic native conversation\n").unwrap();
    let catalog = state.root.join("cache/remote_plugin_catalog/full.json");
    std::fs::create_dir_all(catalog.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&catalog, b"disposable catalog").unwrap();
    let accounts = crate::AccountsStore::at(crate::AccountProvider::Codex, profile.clone());
    let selected = accounts.read().unwrap().accounts.remove(0);
    let mut context = crate::CodexSessionContext::for_test(
        store.clone(),
        workspace.identity.clone(),
        accounts.clone(),
        selected.clone(),
        crate::CodexSessionBinding {
            account: "default".into(),
            thread: "original".into(),
            rollout: Some(rollout.clone()),
            ..Default::default()
        },
    );
    context.isolate_native_state(&state).unwrap();
    context.persist().unwrap();
    let binding_path = crate::CodexSessionContext::path(&store, &workspace.identity, model);
    drop(context);
    drop(state);
    store
        .write_chat_archived(&workspace.identity, true)
        .unwrap();
    crate::reclaim_archived_chat(
        &store,
        crate::ArchivedChatReclaim {
            canonical_root: &repository,
            identity: &workspace.identity,
            path: &workspace.path,
            branch: &workspace.branch,
            base_branch: &workspace.base_branch,
            base_oid: &workspace.base_oid,
            worktrees_on_demand: workspace.layout == crate::WorkspaceLayout::Workspace,
            deleting: false,
        },
    )
    .unwrap();
    assert!(!catalog.exists());
    assert!(!workspace.path.exists());
    store
        .write_chat_archived(&workspace.identity, false)
        .unwrap();
    let restored = ChatWorkspace::attach_or_recreate(
        &repository,
        &workspace.identity,
        &workspace.path,
        &workspace.branch,
        &workspace.base_branch,
        &workspace.base_oid,
    )
    .unwrap();
    let state = ProviderState::prepare(&restored, model, &profile).unwrap();
    let binding = serde_json::from_slice(&std::fs::read(binding_path).unwrap()).unwrap();
    let mut context = crate::CodexSessionContext::for_test(
        store.clone(),
        workspace.identity.clone(),
        accounts,
        selected,
        binding,
    );
    context.isolate_native_state(&state).unwrap();
    // The native-server double opens the retained rollout, verifies the cache
    // miss, and accepts the same thread and its next turn. No real provider,
    // credentials, network, or host native state participates in this test.
    let mut command = Command::new("python3");
    command
        .args([
            "-u",
            "-c",
            r#"
import json, pathlib, sys
assert json.loads(sys.stdin.readline())["method"] == "initialized"
resume = json.loads(sys.stdin.readline())
assert resume["method"] == "thread/resume"
assert resume["params"]["threadId"] == "original"
assert resume["params"]["path"] == sys.argv[3]
assert pathlib.Path(sys.argv[1]).read_bytes() == b"historic native conversation\n"
assert not pathlib.Path(sys.argv[2]).exists()
print(json.dumps({"id": resume["id"], "result": {"thread": {"id": "original"}}}), flush=True)
turn = json.loads(sys.stdin.readline())
assert turn["method"] == "turn/start"
assert turn["params"]["threadId"] == "original"
print(json.dumps({"id": turn["id"], "result": {"turn": {"id": "continued-turn"}}}), flush=True)
"#,
        ])
        .arg(&rollout)
        .arg(&catalog)
        .arg(context.sandbox_rollout().unwrap());
    let mut client = CodexClient::account_test_client_with_command(context, command);
    let mut chat = chosen_chat(model);
    codex_handle(&mut client, &mut chat, codex_init_ok());
    let resumed = codex_next_frame(&client);
    codex_handle(&mut client, &mut chat, resumed);
    assert_eq!(client.thread_id.as_deref(), Some("original"));
    assert_eq!(chat.status, ChatStatus::Ready);
    client.submit("Continue the existing work", 1).unwrap();
    let started = codex_next_frame(&client);
    codex_handle(&mut client, &mut chat, started);
    assert_eq!(client.turn_id.as_deref(), Some("continued-turn"));
    assert_eq!(
        std::fs::read(rollout).unwrap(),
        b"historic native conversation\n"
    );
}

#[test]
fn a_stale_paginated_path_retries_the_same_thread_once_and_survives_replacement() {
    let rig = CodexAccountRig::new();
    let rollout = rig.rollout_path("original.jsonl");
    let binding_path = rig.binding_path();
    let mut client =
        CodexClient::account_test_client(rig.managed_context(crate::CodexSessionBinding {
            rollout: Some(rollout.clone()),
            ..rig.default_binding("original")
        }));
    let mut chat = chosen_chat(AgentModel::CodexSol);
    let original = codex_init_and_next_frame(&mut client, &mut chat);
    assert_eq!(original["params"]["path"], json!(rollout));
    let refusal = json!({"id": THREAD_RESUME_REQUEST_ID, "error": {"message":
        "cannot resume paginated thread original with stale path: requested old, current moved; omit path and resume by thread id"
    }});
    codex_handle(&mut client, &mut chat, refusal.clone());
    let retried = codex_next_frame(&client);
    let mut expected = original.clone();
    expected["params"].as_object_mut().unwrap().remove("path");
    assert_eq!(retried, expected, "only the stale locator changes");
    assert!(
        chat.messages.is_empty(),
        "no new turn or reconstructed conversation"
    );
    assert!(!client.account.as_ref().unwrap().binding.fallback_requested);
    let binding: crate::CodexSessionBinding =
        serde_json::from_slice(&fs::read(binding_path).unwrap()).unwrap();
    assert!(binding.resume_by_thread_id);
    assert!(
        client.handle_message(refusal, &mut chat, 1, 1).is_err(),
        "a repeated refusal never loops"
    );
    codex_handle(&mut client, &mut chat, codex_resumed("original"));
    assert_eq!(client.thread_id.as_deref(), Some("original"));
    assert_eq!(chat.status, ChatStatus::Ready);

    let mut replacement = CodexClient::account_test_client(rig.managed_context(binding));
    assert_eq!(
        codex_init_and_next_frame(&mut replacement, &mut chat),
        expected
    );
}

#[test]
fn a_stale_path_retry_requires_the_exact_resume_refusal_for_this_thread() {
    let rig = CodexAccountRig::new();
    let mut client =
        CodexClient::account_test_client(rig.managed_context(crate::CodexSessionBinding {
            rollout: Some(rig.rollout_path("original.jsonl")),
            ..rig.default_binding("original")
        }));
    let mut chat = chosen_chat(AgentModel::CodexSol);
    for (id, error) in [
        (THREAD_RESUME_REQUEST_ID, "cannot resume paginated thread other with stale path: requested old, current moved; omit path and resume by thread id"),
        (THREAD_RESUME_REQUEST_ID, "cannot resume paginated thread original with stale path: file is missing"),
        (THREAD_RESUME_REQUEST_ID, "authentication failed"),
        (INITIALIZE_REQUEST_ID, "cannot resume paginated thread original with stale path: requested old, current moved; omit path and resume by thread id"),
    ] {
        assert!(client.handle_message(json!({"id": id, "error": {"message": error}}), &mut chat, 1, 1).is_err());
        assert!(!client.account.as_ref().unwrap().binding.resume_by_thread_id);
    }
}

#[test]
fn codex_accounts_try_the_exact_rollout_then_keep_fallback_history_out_of_user_input() {
    for (reject_at_resume, replaced_default_login) in
        [(true, false), (false, false), (true, true), (false, true)]
    {
        let mut rig = CodexAccountRig::new();
        seeddesk_atomic_file::write(
            rig.store.log_path(&rig.identity),
            "A long conversation with compacted history\n",
        )
        .unwrap();
        if !replaced_default_login {
            rig.selected.id = "55555555555555555555555555555555".into();
        }
        let rollout = rig.rollout_path("original.jsonl");
        let mut context = rig.context(crate::CodexSessionBinding {
            rollout: Some(rollout.clone()),
            native_from_account: (!replaced_default_login).then(|| "default".into()),
            ..rig.default_binding("original")
        });
        let agent = ChatAgent::chosen(AgentModel::CodexSol);
        let mut chat = ConversationCore::new(agent);
        if replaced_default_login {
            assert!(context
                .request_recovery(crate::CODEX_LOGIN_CHANGED_ERROR, &chat)
                .unwrap());
        }
        let mut client = CodexClient::account_test_client(context);
        chat.spend
            .codex_usd
            .insert(AgentModel::CodexSol.context_key().into(), 1.25);
        let resume = codex_init_and_next_frame(&mut client, &mut chat);
        assert_eq!(resume["method"], "thread/resume");
        assert_eq!(resume["params"]["threadId"], "original");
        assert_eq!(resume["params"]["excludeTurns"], true);
        assert_eq!(resume["params"]["path"], rollout.to_str().unwrap());
        assert_eq!(resume["params"]["model"], AgentModel::CodexSol.id());
        if reject_at_resume {
            assert!(client.handle_message(json!({"id": THREAD_RESUME_REQUEST_ID, "error": {"code": -32000, "message": "invalid_encrypted_content"}}), &mut chat, 1, 1).is_err());
        } else {
            codex_handle(&mut client, &mut chat, codex_resumed("original"));
            assert_eq!(client.thread_id.as_deref(), Some("original"));
            assert!(!client.account.as_ref().unwrap().binding.fallback_requested);
            client.submit("Continue the existing work", 1).unwrap();
            let request = codex_next_frame(&client);
            codex_handle(
                &mut client,
                &mut chat,
                json!({"id": request["id"], "result": {"turn": {"id": "old-turn"}}}),
            );
            codex_handle(
                &mut client,
                &mut chat,
                codex_turn_completed(
                    "original",
                    Some("old-turn"),
                    "failed",
                    Some("invalid_encrypted_content"),
                ),
            );
        }
        let context = client.account.take().unwrap();
        assert!(context.binding.fallback_requested);
        drop(client);
        let mut client = CodexClient::account_test_client(*context);
        let start = codex_init_and_next_frame(&mut client, &mut chat);
        assert_eq!(start["method"], "thread/start");
        assert!(start["params"].get("path").is_none());
        let instructions = start["params"]["developerInstructions"].as_str().unwrap();
        assert!(instructions.contains("complete saved conversation"));
        assert!(instructions.contains("same selected model"));
        codex_handle(
            &mut client,
            &mut chat,
            json!({"id": THREAD_START_REQUEST_ID, "result": {"thread": {"id": "replacement"}}}),
        );
        let text = "The user's exact next message";
        client.submit(text, 2).unwrap();
        let turn = codex_next_frame(&client);
        let sent = turn["params"]["input"][0]["text"].as_str().unwrap();
        assert!(sent.ends_with(text));
        assert!(!sent.contains("complete saved conversation"));
        assert_eq!(
            chat.agent, agent,
            "account fallback must never convert a chat to Mixed"
        );
        assert!(chat
            .messages
            .iter()
            .any(|message| message.text.contains("saved history")));
    }
}

#[test]
fn codex_accounts_initialize_opts_into_the_installed_native_path_contract() {
    assert_eq!(
        crate::codex_initialize_request(true)["params"]["capabilities"]["experimentalApi"],
        true
    );
    assert!(crate::codex_initialize_request(false)["params"]
        .get("capabilities")
        .is_none());
}

#[test]
fn an_unreadable_codex_resume_retains_its_provider_baseline_and_only_charges_growth() {
    let (_temporary, store) = test_chat_store();
    let identity = "0000000000000000000000000000239e";
    seeddesk_atomic_file::write(store.spend_path(identity), b"unreadable").unwrap();
    let model = AgentModel::CodexSol;
    let mut chat = chosen_chat(model);
    chat.spend_availability = crate::SpendAvailability::Unreadable {
        reason: "injected cost refusal".into(),
    };
    let mut client = CodexClient::resumed_test_client("historic-thread");
    let report = |client: &mut CodexClient, chat: &mut ConversationCore, input: u64| {
        // `last` is one model request, and may be replayed too.
        codex_handle(
            client,
            chat,
            codex_token_usage("historic-thread", input, 0, Some(1000)),
        );
    };
    let price = |input| {
        crate::CodexTokenTotals {
            input,
            cached_input: 0,
            output: 0,
        }
        .priced(model.token_rates().unwrap())
    };
    report(&mut client, &mut chat, 10_000);
    assert!(!chat.spend.recorded(), "historic replay is no fresh charge");
    let retain = |chat: &ConversationCore| {
        store
            .reconcile_chat_spend_with_provider_baselines(
                identity,
                &chat.spend,
                &chat.spend_persisted,
                &chat.spend_availability,
                &chat.spend_provider_baselines,
            )
            .unwrap()
    };
    retain(&chat);
    let first_bytes = std::fs::read(store.spend_recovery_path(identity)).unwrap();
    report(&mut client, &mut chat, 10_000);
    retain(&chat);
    assert_eq!(
        std::fs::read(store.spend_recovery_path(identity)).unwrap(),
        first_bytes
    );
    report(&mut client, &mut chat, 12_000);
    assert!((chat.spend.total_usd() - price(2_000)).abs() < 1e-10);
    retain(&chat);
    // A replacement process gets the provider cursor from the same journal
    // as the fresh-charge cursor. Its resume adds nothing a second time.
    let saved = store.load_chat_spend(identity);
    let mut replacement = chosen_chat(model);
    replacement.spend = saved.spend;
    replacement.spend_persisted = saved.persisted;
    replacement.spend_availability = saved.availability;
    replacement.spend_provider_baselines = saved.provider_baselines;
    let mut resumed = CodexClient::resumed_test_client("historic-thread");
    report(&mut resumed, &mut replacement, 12_000);
    retain(&replacement);
    assert!((store.load_chat_spend(identity).spend.total_usd() - price(2_000)).abs() < 1e-10);
    report(&mut resumed, &mut replacement, 13_000);
    retain(&replacement);
    assert!((store.load_chat_spend(identity).spend.total_usd() - price(3_000)).abs() < 1e-10);
    // Recreate the durable target left by interruption after publication.
    let pending: Value =
        serde_json::from_slice(&std::fs::read(store.spend_recovery_path(identity)).unwrap())
            .unwrap();
    let mut historic = ChatSpend::default();
    historic
        .codex_usd
        .insert(model.context_key().into(), price(10_000));
    let mut target = historic.clone();
    target.add(&store.load_chat_spend(identity).spend);
    seeddesk_atomic_file::write(
        store.spend_path(identity),
        serde_json::to_vec(&ChatSpendRecord {
            schema: CHAT_SIDECAR_SCHEMA,
            spend: target.clone(),
        })
        .unwrap(),
    )
    .unwrap();
    seeddesk_atomic_file::write(store.spend_recovery_path(identity), serde_json::to_vec(&json!({
        "schema":3, "baseline":target, "fresh":ChatSpend::default(), "merged":target,
        "contribution":pending["contribution"], "provider_baselines":pending["provider_baselines"]
    })).unwrap()).unwrap();
    report(&mut resumed, &mut replacement, 13_000);
    let healed = retain(&replacement);
    assert!((healed.spend.total_usd() - price(13_000)).abs() < 1e-10);
    assert!(!store.spend_recovery_path(identity).exists());
}

#[test]
fn a_new_codex_thread_with_unreadable_costs_counts_its_first_usage() {
    let model = AgentModel::CodexSol;
    let mut chat = chosen_chat(model);
    chat.spend_availability = crate::SpendAvailability::Unreadable {
        reason: "injected cost refusal".into(),
    };
    let mut client = CodexClient::resumed_test_client("new-thread");
    client.resumed_thread_id = None;
    let report = codex_token_usage("new-thread", 2000, 0, None);
    codex_handle(&mut client, &mut chat, report.clone());
    let charged = chat.spend.clone();
    assert!(charged.recorded());
    codex_handle(&mut client, &mut chat, report);
    assert_eq!(
        chat.spend, charged,
        "a duplicate first report is no new charge"
    );
}

#[test]
fn codex_fallback_cost_is_combined_once_across_confirmation_resume_and_reconstruction() {
    let rig = CodexAccountRig::new();
    let model = AgentModel::CodexSol;
    let mut chat = chosen_chat(model);
    chat.spend
        .codex_usd
        .insert(model.context_key().into(), 1.25);
    let mut context = rig.context(crate::CodexSessionBinding {
        account: "11111111111111111111111111111111".into(),
        thread: "original".into(),
        native_from_account: Some("11111111111111111111111111111111".into()),
        ..Default::default()
    });
    let report = |client: &mut CodexClient, chat: &mut ConversationCore, input: u64| {
        let thread = client.thread_id.clone().unwrap();
        codex_handle(client, chat, codex_token_usage(&thread, input, 100, None));
    };
    let price = |input| {
        crate::CodexTokenTotals {
            input,
            cached_input: 0,
            output: 100,
        }
        .priced(model.token_rates().unwrap())
    };

    for (thread, prior) in [("rebuilt-1", 1.25), ("rebuilt-2", 1.25 + price(3_000))] {
        assert!(context
            .request_fallback("invalid_encrypted_content", &chat)
            .unwrap());
        assert_eq!(context.binding.prior_spend, prior);
        // Another notification of the same failure cannot recapture the
        // balance or add the previous baseline a second time.
        assert!(context
            .request_fallback("invalid_encrypted_content", &chat)
            .unwrap());
        assert_eq!(context.binding.prior_spend, prior);
        context.ready(thread, None).unwrap();
        let mut client = CodexClient::resumed_test_client(thread);
        client.account = Some(Box::new(context));
        report(&mut client, &mut chat, 1_000);
        assert_eq!(
            chat.spend.codex_usd[model.context_key()],
            prior + price(1_000)
        );
        for input in [1_000, 500] {
            report(&mut client, &mut chat, input);
            assert_eq!(
                chat.spend.codex_usd[model.context_key()],
                prior + price(1_000)
            );
        }
        codex_handle(
            &mut client,
            &mut chat,
            codex_turn_completed(thread, Some("confirmed"), "completed", None),
        );
        assert!(!client.account.as_ref().unwrap().binding.needs_history);
        for (input, expected) in [(1_000, 1_000), (2_000, 2_000)] {
            report(&mut client, &mut chat, input);
            assert_eq!(
                chat.spend.codex_usd[model.context_key()],
                prior + price(expected)
            );
        }
        drop(client);

        // Reload the durable binding in a new provider process, as a host
        // replacement does. Its first usage replay includes the same offset.
        let binding = crate::read_private_json::<crate::CodexSessionBinding>(&rig.binding_path())
            .unwrap()
            .unwrap();
        assert_eq!(binding.prior_spend, prior);
        context = rig.context(binding);
        context.ready(thread, None).unwrap();
        let mut resumed = CodexClient::resumed_test_client(thread);
        resumed.account = Some(Box::new(context));
        for input in [2_000, 500, 2_000] {
            report(&mut resumed, &mut chat, input);
            assert_eq!(
                chat.spend.codex_usd[model.context_key()],
                prior + price(2_000)
            );
        }
        report(&mut resumed, &mut chat, 3_000);
        assert_eq!(
            chat.spend.codex_usd[model.context_key()],
            prior + price(3_000)
        );
        context = *resumed.account.take().unwrap();
        // A later switch tries the current native thread before falling
        // back; its baseline is the entire correctly combined balance.
        context.binding.native_from_account = Some("11111111111111111111111111111111".into());
    }
}

/// A subagent raises the workspace barrier even though the parent turn is
/// still running. Its Prepare-chat call must receive the person's answer in
/// that same turn, including after the subagent has finished.
#[test]
fn prepare_chat_answers_a_live_turn_after_its_subagent_raised_the_barrier() {
    seeddesk_test_seal::seal_test!();
    let (temporary, host, chat) = test_hosted_single_chat_for(989, AgentModel::CodexSol);
    seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
    let origin = seeddesk_core::clock::behaviour();
    let epoch = "11111111-2222-4333-8444-555555555555";
    let nonce = "0123456789abcdef0123456789abcdef";
    let mut runtime = test_chat_host_runtime(host, chat, epoch, nonce, "i-989-consent.sock");
    let store = runtime.host.session.ownership.store.clone();
    let existing = store.scan_chat_logs().unwrap().len();
    let thread = "01931ab7-7a90-7ee0-8000-000000000001";
    let events = install_codex_runner(&mut runtime, thread, Some("root-turn"), origin);
    runtime.core.status = ChatStatus::Streaming;
    let inject = |runtime: &mut ChatHostRuntime, message: Value| {
        events
            .send(AgentEvent::Message {
                bytes: serde_json::to_vec(&message).unwrap(),
                observed_at: seeddesk_core::clock::behaviour(),
            })
            .unwrap();
        runtime.tick();
    };
    inject(
        &mut runtime,
        subordinate_activity(thread, "child", "started"),
    );
    assert_eq!(runtime.core.live_subordinate_agents, 1);
    assert!(runtime.refresh_before_dispatch);
    inject(
        &mut runtime,
        codex_turn_completed("child", Some("child-turn"), "completed", None),
    );
    assert_eq!(runtime.core.live_subordinate_agents, 0);
    assert!(runtime
        .host
        .session
        .runner
        .as_ref()
        .unwrap()
        .client
        .turn_active());
    assert!(runtime.refresh_before_dispatch);

    let request_id = "7c1e5a90-6b2d-4f3e-8a1b-2c3d4e5f6071";
    let (reply, answer) = mpsc::sync_channel(1);
    install_test_prepared_chat_request(
        &mut runtime,
        request_id,
        ChatAgent::chosen(AgentModel::CodexSol),
        "Review the next part.",
        false,
        None,
        reply,
    );
    let request = test_chat_host_wire_request(
        "7a7a7a7a-1b1b-4c4c-8d8d-5e5e5e5e5e5e",
        epoch,
        nonce,
        ChatHostWireCommand::PreparedChatDecision {
            prepared_chat_request_id: request_id.to_owned(),
            decision: PreparedChatDecisionWire::Create { chat_id: 11 },
        },
    );
    // History recovery remains a real fence and cannot consume the press.
    runtime.transcript_durability_frozen = true;
    let refused = runtime.answer_ipc(&request);
    assert!(
        refused.retryable && refused.refused_before_execution(),
        "{refused:?}"
    );
    assert!(answer.try_recv().is_err());
    runtime.transcript_durability_frozen = false;
    // Neither automatic workspace updates nor another recovered consent
    // card prevents answering a frozen request.
    runtime.automatic_sync_pending = Some(crate::host::runtime::AutomaticProtocolSyncPending {
        serial: 1,
        workspace_epoch: runtime.host.session.workspace_observation_epoch,
        expected_head: runtime.host.session.workspace.base_oid.clone(),
        base_branch: runtime.host.session.workspace.base_branch.clone(),
    });
    let (diagnostic_reply, _diagnostic_answer) = mpsc::sync_channel(1);
    let diagnostic = install_test_diagnostic_request(
        &mut runtime,
        "bf519ec4-5d92-4c69-804f-8192a3b4c5d6",
        "Inspect the failure",
        "frozen bytes",
        false,
        None,
        diagnostic_reply,
    );
    runtime.pending_soak = Some(crate::soak::SoakConsentWire {
        operation_id: "another-frozen-request".to_owned(),
        source_commit: runtime.host.session.workspace.base_oid.clone(),
        runs: 1,
        stagger_seconds: 0,
        max_concurrent_runs: 1,
        cargo_jobs_per_run: 1,
        test_threads_per_run: 1,
        profile_mode: "light".to_owned(),
        digest: "frozen-digest".to_owned(),
        requested_unix_ms: now_unix_ms(),
    });
    let accepted = runtime.answer_ipc(&request);
    assert!(accepted.ok, "{accepted:?}");
    assert!(
        runtime.refresh_before_dispatch,
        "consent must not lower the workspace fence"
    );
    assert!(runtime
        .host
        .session
        .runner
        .as_ref()
        .unwrap()
        .client
        .turn_active());
    runtime.advance_prepared_chat_transaction().unwrap();
    assert!(matches!(
        answer.try_recv(),
        Ok(PrepareChatPortalDecision::Decided {
            decision: PreparedChatRequestOutcome::Prepared { .. },
            ..
        })
    ));
    assert_eq!(store.scan_chat_logs().unwrap().len(), existing + 1);
    assert!(runtime.answer_ipc(&request).ok);
    runtime.advance_prepared_chat_transaction().unwrap();
    assert_eq!(store.scan_chat_logs().unwrap().len(), existing + 1);

    let denied = runtime.answer_ipc(&test_chat_host_wire_request(
        "9a7a7a7a-1b1b-4c4c-8d8d-5e5e5e5e5e5e",
        epoch,
        nonce,
        ChatHostWireCommand::DiagnosticDecision {
            diagnostic_request_id: diagnostic.request_id,
            digest: diagnostic.snapshot.digest,
            decision: DiagnosticDecisionWire::Deny,
        },
    ));
    assert!(
        denied.ok,
        "another pending card fenced a diagnostic answer: {denied:?}"
    );
    assert!(
        runtime.pending_soak.is_some(),
        "answering another card changed the soak"
    );
    runtime.pending_soak = None;
    let soak = runtime.answer_ipc(&test_chat_host_wire_request(
        "aa7a7a7a-1b1b-4c4c-8d8d-5e5e5e5e5e5e",
        epoch,
        nonce,
        ChatHostWireCommand::SoakDecision {
            operation_id: "absent".to_owned(),
            digest: "absent".to_owned(),
            decision: SoakDecisionWire::Deny,
        },
    ));
    assert_eq!(
        soak.error.as_deref(),
        Some("no Full Repository flake soak is awaiting a decision")
    );
    assert!(
        !soak.retryable,
        "the soak handler, not a workspace fence, must answer"
    );
    assert_eq!(seeddesk_core::clock::behaviour(), origin);
}

/// Clearing a readiness wake must not strand a handshake when the owner's
/// fair work budget expires before its first receive.
#[test]
fn an_expired_owner_budget_reschedules_already_published_provider_output() {
    seeddesk_test_seal::seal_test!();
    use std::os::fd::AsFd;
    let (temporary, host, chat) = test_hosted_single_chat_for(990, AgentModel::CodexSol);
    seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
    let origin = seeddesk_core::clock::behaviour();
    let mut runtime = test_chat_host_runtime(
        host,
        chat,
        "11111111-2222-4333-8444-555555555555",
        "0123456789abcdef0123456789abcdef",
        "i-990-budget.sock",
    );
    let thread = "root";
    let events = install_codex_runner(&mut runtime, thread, None, origin);
    runtime.core.status = ChatStatus::Connecting;

    let wake = crate::events::subscribe().unwrap();
    events
        .send(AgentEvent::Message {
            bytes: serde_json::to_vec(&codex_turn_completed(
                thread,
                Some("turn"),
                "completed",
                None,
            ))
            .unwrap(),
            observed_at: origin,
        })
        .unwrap();
    wake.clear().unwrap();
    let mut budget = AgentPollBudget {
        remaining: 0,
        deadline: origin,
    };
    runtime
        .host
        .session
        .poll_agent(&mut runtime.core, &mut budget, false)
        .unwrap();
    assert!(matches!(runtime.core.status, ChatStatus::Connecting));
    assert!(
        seeddesk_wait::ready(
            wake.as_fd(),
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now
        )
        .unwrap(),
        "unconsumed output must own the next turn"
    );
    wake.clear().unwrap();
    let mut budget = AgentPollBudget::for_ui_turn();
    runtime
        .host
        .session
        .poll_agent(&mut runtime.core, &mut budget, false)
        .unwrap();
    assert!(matches!(runtime.core.status, ChatStatus::Ready));
    wake.clear().unwrap();
    assert!(
        !seeddesk_wait::ready(
            wake.as_fd(),
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now
        )
        .unwrap(),
        "a drained provider has no continuation"
    );
}

#[test]
fn codex_fork_initializes_native_history_once_then_resumes_the_new_thread() {
    use crate::agents::providers::codex::THREAD_FORK_REQUEST_ID;
    use crate::agents::{
        codex_fork::Fork,
        codex_fork_tests::{path, CHILD, ROOT},
    };
    let rig = CodexAccountRig::new();
    let fork = Fork {
        thread: ROOT.into(),
        path: path(ROOT),
        effort: "high".into(),
        service_tier: Some("priority".into()),
        explicit_standard: false,
    };
    let context = rig.context(crate::CodexSessionBinding {
        terminal_fork: Some(fork),
        ..Default::default()
    });
    let home = context.history_home.clone();
    let mut client = CodexClient::account_test_client(context);
    let mut chat = chosen_chat(AgentModel::CodexSol);
    let request = codex_init_and_next_frame(&mut client, &mut chat);
    assert!(client.thread_id.is_none());
    assert_eq!(request["method"], "thread/fork");
    assert_eq!(request["params"]["threadId"], ROOT);
    assert!(request["params"].get("path").is_none());
    assert_eq!(request["params"]["cwd"], json!(client.project_root));
    assert_eq!(
        request["params"]["runtimeWorkspaceRoots"],
        json!([client.project_root])
    );
    assert_eq!(
        request["params"]["developerInstructions"],
        json!(client.instructions)
    );
    assert!(request["params"]["baseInstructions"]
        .as_str()
        .unwrap()
        .contains("current developer instructions"));
    assert_eq!(request["params"]["approvalPolicy"], "never");
    assert_eq!(request["params"]["sandbox"], "danger-full-access");
    assert_eq!(request["params"]["excludeTurns"], true);
    assert_eq!(request["params"]["deferGoalContinuation"], true);
    assert_eq!(
        request["params"]["config"]["model_reasoning_effort"],
        "high"
    );
    assert_eq!(request["params"]["serviceTier"], "priority");
    assert!(request["params"].get("lastTurnId").is_none());
    assert!(
        !client.turn_active,
        "only the explicit opening may begin a turn"
    );
    let new_path = home.join(path(CHILD));
    let answer = json!({"id":THREAD_FORK_REQUEST_ID,"result":{"model":AgentModel::CodexSol.id(),"modelProvider":"openai","reasoningEffort":"high","serviceTier":"priority","thread":{"forkedFromId":ROOT,"id":CHILD,"path":new_path,"daybreakEnabled":false}}});
    for (pointer, value) in [
        ("/result/model", json!("different-model")),
        ("/result/reasoningEffort", json!("low")),
        ("/result/thread/daybreakEnabled", json!(true)),
        ("/result/thread/forkedFromId", json!(CHILD)),
        ("/result/serviceTier", json!("other")),
    ] {
        let mut changed = answer.clone();
        *changed.pointer_mut(pointer).unwrap() = value;
        assert!(client
            .handle_message(changed, &mut chat, 1, 1)
            .unwrap_err()
            .to_string()
            .contains("exact model"));
        assert!(client.thread_id.is_none());
    }
    codex_handle(&mut client, &mut chat, answer);
    let saved: crate::CodexSessionBinding =
        serde_json::from_slice(&fs::read(rig.binding_path()).unwrap()).unwrap();
    assert_eq!(saved.thread, CHILD);
    assert_eq!(saved.rollout, Some(new_path.clone()));
    assert!(saved.terminal_fork.is_some());
    client
        .submit("Continue the inherited task in Mutator.", 1)
        .unwrap();
    let opening = codex_next_frame(&client);
    assert_eq!(opening["method"], "turn/start");
    assert_eq!(opening["params"]["threadId"], CHILD);
    assert_eq!(opening["params"]["effort"], "high");
    assert!(opening["params"].get("cyberAccessProgram").is_none());
    drop(client);
    let mut resumed = CodexClient::account_test_client(rig.managed_context(saved));
    resumed
        .handle_message(codex_init_ok(), &mut chat, 1, 2)
        .unwrap();
    assert_eq!(codex_next_frame(&resumed)["method"], "initialized");
    let request = codex_next_frame(&resumed);
    assert_eq!(request["method"], "thread/resume");
    assert_eq!(request["params"]["threadId"], CHILD);
    assert!(request["params"].get("path").is_none());
    assert_eq!(
        request["params"]["config"]["model_reasoning_effort"],
        "high"
    );
}

#[test]
fn codex_fork_failure_never_reconstructs_a_fresh_summary_conversation() {
    use crate::agents::providers::codex::THREAD_FORK_REQUEST_ID;
    use crate::agents::{
        codex_fork::Fork,
        codex_fork_tests::{path, ROOT},
    };
    let rig = CodexAccountRig::new();
    let mut client = CodexClient::account_test_client(rig.context(crate::CodexSessionBinding {
        terminal_fork: Some(Fork {
            thread: ROOT.into(),
            path: path(ROOT),
            effort: "high".into(),
            service_tier: None,
            explicit_standard: false,
        }),
        native_from_account: Some("original-account".into()),
        ..Default::default()
    }));
    let mut chat = chosen_chat(AgentModel::CodexSol);
    let error = client
        .handle_message(
            json!({"id":THREAD_FORK_REQUEST_ID,"error":{"message":"session not found"}}),
            &mut chat,
            1,
            1,
        )
        .unwrap_err();
    assert!(error.to_string().contains("thread/fork failed"));
    assert!(!client.account.as_ref().unwrap().binding.fallback_requested);
    assert!(client
        .account
        .as_ref()
        .unwrap()
        .pending_terminal_fork()
        .is_some());
    assert!(chat.messages.is_empty());
    assert!(client
        .handle_message(
            json!({"id":THREAD_FORK_REQUEST_ID,"result":{"thread":{"id":ROOT,"path":"/source"}}}),
            &mut chat,
            1,
            1
        )
        .is_err());
}

#[test]
fn codex_fork_restores_a_goal_on_the_unloaded_source_before_the_deferred_fork() {
    use crate::agents::providers::codex::{FORK_GOAL_REQUEST_ID, FORK_INDEX_REQUEST_ID};
    use crate::agents::{
        codex_fork::Fork,
        codex_fork_tests::{goal, path, ROOT},
    };
    let rig = CodexAccountRig::new();
    let mut context = rig.context(crate::CodexSessionBinding {
        terminal_fork: Some(Fork {
            thread: ROOT.into(),
            path: path(ROOT),
            effort: "high".into(),
            service_tier: None,
            explicit_standard: false,
        }),
        ..Default::default()
    });
    context.terminal_goal = Some(serde_json::from_value(goal(ROOT)).unwrap());
    let mut client = CodexClient::account_test_client(context);
    let mut chat = chosen_chat(AgentModel::CodexSol);
    let index = codex_init_and_next_frame(&mut client, &mut chat);
    assert_eq!(index["method"], "thread/list");
    assert_eq!(index["params"]["useStateDbOnly"], false);
    let page = json!({"id":FORK_INDEX_REQUEST_ID,"result":{"data":[],"nextCursor":"next-page"}});
    codex_handle(&mut client, &mut chat, page.clone());
    assert_eq!(codex_next_frame(&client)["params"]["cursor"], "next-page");
    assert!(
        client.handle_message(page, &mut chat, 1, 1).is_err(),
        "a repeated cursor cannot spin forever"
    );
    codex_handle(
        &mut client,
        &mut chat,
        json!({"id":FORK_INDEX_REQUEST_ID,"result":{"data":[],"nextCursor":null}}),
    );
    let goal = codex_next_frame(&client);
    assert_eq!(goal["method"], "thread/goal/set");
    assert_eq!(goal["params"]["threadId"], ROOT);
    assert_eq!(goal["params"]["tokenBudget"], 600);
    assert_eq!(goal["params"]["origin"], "automatic");
    assert!(client.thread_id.is_none());
    assert!(!client.turn_active);
    let mut restored = goal["params"].clone();
    restored["tokensUsed"] = json!(0);
    codex_handle(
        &mut client,
        &mut chat,
        json!({"id":FORK_GOAL_REQUEST_ID,"result":{"goal":restored}}),
    );
    let fork = codex_next_frame(&client);
    assert_eq!(fork["method"], "thread/fork");
    assert!(
        client
            .handle_message(
                json!({"id":FORK_GOAL_REQUEST_ID,"result":{"goal":restored}}),
                &mut chat,
                1,
                1,
            )
            .is_err(),
        "a repeated goal response cannot create another fork"
    );
    assert_eq!(fork["params"]["deferGoalContinuation"], true);
    let child = crate::agents::codex_fork_tests::CHILD;
    let child_path = client
        .account
        .as_ref()
        .unwrap()
        .history_home
        .join(path(child));
    codex_handle(
        &mut client,
        &mut chat,
        json!({"id":fork["id"],"result":{
            "model":AgentModel::CodexSol.id(),"modelProvider":"openai","reasoningEffort":"high","extra":true,
            "thread":{"id":child,"path":child_path,"forkedFromId":ROOT,"daybreakEnabled":false}
        }}),
    );
    let verify = codex_next_frame(&client);
    assert_eq!(verify["method"], "thread/goal/get");
    assert_eq!(verify["params"]["threadId"], child);
    assert!(client.thread_id.is_none());
    let mut changed = restored.clone();
    changed["threadId"] = json!(child);
    changed["tokenBudget"] = json!(1000);
    assert!(client
        .handle_message(
            json!({"id":verify["id"],"result":{"goal":changed}}),
            &mut chat,
            1,
            1
        )
        .is_err());
    assert!(
        client.thread_id.is_none(),
        "a changed remaining budget must not begin a turn"
    );
}

#[test]
fn quarantine_codex_requires_empty_thread_environments_before_becoming_ready() {
    const EXPECTED_REFUSAL: &str = "SeedDesk did not start this Quarantine review: Codex did not \
        confirm that it has no place to run programs. Check for Codex and Mutator updates, then \
        start the review again.";

    let response = |id: u64, environments: Option<Value>| {
        let mut thread = json!({"id": "thread-1"});
        if let Some(environments) = environments {
            thread["environments"] = environments;
        }
        json!({"id": id, "result": {"thread": thread}})
    };

    for (label, request_id, resumed) in [
        ("start", THREAD_START_REQUEST_ID, None),
        ("resume", THREAD_RESUME_REQUEST_ID, Some("thread-1")),
    ] {
        let mut ok_client = codex_cat_client(None, None);
        ok_client.quarantine = true;
        ok_client.resumed_thread_id = resumed.map(str::to_owned);
        let mut ok_chat = chosen_chat(AgentModel::CodexSol);
        codex_handle(
            &mut ok_client,
            &mut ok_chat,
            response(request_id, Some(json!([]))),
        );
        assert_eq!(ok_client.thread_id.as_deref(), Some("thread-1"), "{label}");
        assert_eq!(ok_chat.status, ChatStatus::Ready, "{label}");
        assert!(!ok_client.process.fenced_termination_started(), "{label}");

        for (case, value) in [
            ("missing", None),
            ("null", Some(Value::Null)),
            (
                "local environment",
                Some(json!([{"environmentId": "local", "cwd": "/x"}])),
            ),
            ("string none", Some(json!("none"))),
        ] {
            let mut client = codex_cat_client(None, None);
            client.quarantine = true;
            client.resumed_thread_id = resumed.map(str::to_owned);
            let mut chat = chosen_chat(AgentModel::CodexSol);
            let error = client
                .handle_message(response(request_id, value), &mut chat, 1, 1)
                .expect_err(&format!("{label}/{case} must be refused"))
                .to_string();
            assert_eq!(error, EXPECTED_REFUSAL, "{label}/{case}");
            assert!(!error.contains("/x"), "{label}/{case}: {error}");
            assert!(client.thread_id.is_none(), "{label}/{case}");
            assert!(
                client.process.fenced_termination_started(),
                "{label}/{case} must start fenced termination"
            );
            let submit_error = client
                .submit("Review this", 1)
                .expect_err("submit after refused start must fail")
                .to_string();
            assert!(
                submit_error.contains("Codex thread is not ready"),
                "{label}/{case}: {submit_error}"
            );
        }

        for (case, value) in [
            ("missing", None),
            (
                "local environment",
                Some(json!([{"environmentId": "local", "cwd": "/x"}])),
            ),
        ] {
            let mut ordinary = codex_cat_client(None, None);
            ordinary.resumed_thread_id = resumed.map(str::to_owned);
            let mut chat = chosen_chat(AgentModel::CodexSol);
            codex_handle(&mut ordinary, &mut chat, response(request_id, value));
            assert_eq!(
                ordinary.thread_id.as_deref(),
                Some("thread-1"),
                "{label}/{case}"
            );
            assert_eq!(chat.status, ChatStatus::Ready, "{label}/{case}");
            assert!(
                !ordinary.process.fenced_termination_started(),
                "{label}/{case}"
            );
        }
    }
}

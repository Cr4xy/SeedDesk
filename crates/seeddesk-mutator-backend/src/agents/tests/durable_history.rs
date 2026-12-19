use super::helpers::*;
use super::*;
use crate::test_git::{git_branch_exists, git_head};

#[test]
fn prepare_chat_transaction_rejects_unsafe_names_links_and_sizes() {
    let (_temporary, host, chat) = test_hosted_single_chat(827);
    let epoch = "11111111-2222-4333-8444-555555555560";
    let nonce = "0123456789abcdef0123456789abcdea";
    let mut runtime = test_chat_host_runtime(host, chat, epoch, nonce, "i-49-09abcdea.sock");
    let request_id = "6bc25f99-5b60-4f70-b182-930415263748";
    let (reply, _answer) = mpsc::sync_channel(1);
    let durable = install_test_prepared_chat_request(
        &mut runtime,
        request_id,
        ChatAgent::Mixed,
        "Retain this opening only in one safe transaction file.",
        true,
        None,
        reply,
    );
    let store = runtime.host.session.ownership.store.clone();
    let path = store.prepare_chat_path(&durable.source_chat);
    assert!(store.read_prepared_chat_request("../outside").is_err());

    store
        .clear_prepared_chat_request(&durable.source_chat)
        .unwrap();
    let trap = store.directory.join("prepare-chat-symlink-trap");
    let trap_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&trap)
        .unwrap();
    drop(trap_file);
    std::os::unix::fs::symlink(&trap, &path).unwrap();
    assert!(store
        .read_prepared_chat_request(&durable.source_chat)
        .unwrap_err()
        .to_string()
        .contains("open prepare-chat transaction"));
    fs::remove_file(&path).unwrap();
    fs::remove_file(&trap).unwrap();

    store
        .write_prepared_chat_request(&durable.source_chat, &durable)
        .unwrap();
    let alias = store.directory.join("prepare-chat-hardlink-alias");
    fs::hard_link(&path, &alias).unwrap();
    assert!(store
        .read_prepared_chat_request(&durable.source_chat)
        .unwrap_err()
        .to_string()
        .contains("not one private owned regular file"));
    fs::remove_file(&alias).unwrap();
    store
        .clear_prepared_chat_request(&durable.source_chat)
        .unwrap();

    let malformed = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    malformed.set_len(8 * 1024 * 1024 + 1).unwrap();
    drop(malformed);
    assert!(store
        .read_prepared_chat_request(&durable.source_chat)
        .unwrap_err()
        .to_string()
        .contains("decode prepare-chat transaction"));
    fs::remove_file(path).unwrap();
    runtime.pending_prepared_chat = None;
}

#[test]
fn duplicated_history_and_attachments_are_rehomed_and_durable() {
    let (_temporary, store) = test_chat_store();
    let source = "0123456789abcdef0123456789abcdef";
    let destination = "fedcba9876543210fedcba9876543210";
    let source_attachments = store.attachment_directory(source).unwrap();
    let source_picture = source_attachments.join("paste-7.png");
    seeddesk_atomic_file::write(&source_picture, b"picture bytes").unwrap();
    let mut source_recorder = store
        .create_recorder(&test_created_record(source, 1))
        .unwrap();
    source_recorder
        .record(&TranscriptRecord::User {
            item: Some("user:source".to_owned()),
            text: format!("Inspect {}", source_picture.display()),
            at_unix_ms: Some(7),
        })
        .unwrap();
    source_recorder
        .record(&TranscriptRecord::Final {
            item: "provider-item".to_owned(),
            text: "I inspected it.".to_owned(),
            model: None,
            at_unix_ms: Some(8),
        })
        .unwrap();
    source_recorder
        .record(&TranscriptRecord::System {
            text: "The source window reported this.".to_owned(),
            at_unix_ms: Some(9),
        })
        .unwrap();
    drop(source_recorder);

    let (old_directory, new_directory, bundle) =
        duplicate_chat_attachments(&store, source, destination).unwrap();
    assert_eq!(
        fs::read(new_directory.join("paste-7.png")).unwrap(),
        b"picture bytes"
    );

    let mut header = test_created_record(destination, 10);
    if let TranscriptRecord::Created {
        duplicated_from,
        duplicated_messages,
        ..
    } = &mut header
    {
        *duplicated_from = Some(source.to_owned());
        *duplicated_messages = Some(3);
    }
    let mut recorder = store.create_recorder(&header).unwrap();
    record_duplicated_log(
        &store.log_path(source),
        &mut recorder,
        &old_directory,
        &new_directory,
        destination,
    )
    .unwrap();
    drop(recorder);
    let loaded = open_chat_log(&store.log_path(destination))
        .unwrap()
        .unwrap();
    bundle.commit().unwrap();
    assert_eq!(loaded.header.duplicated_from.as_deref(), Some(source));
    assert_eq!(loaded.header.duplicated_messages, Some(3));
    assert_eq!(loaded.messages.len(), 3);
    assert!(loaded.messages[0]
        .text
        .contains(&new_directory.display().to_string()));
    assert!(!loaded.messages[0]
        .text
        .contains(&old_directory.display().to_string()));
    // Copied answers must explicitly carry their original author model even when the source omitted
    // per-message models.
    // Otherwise a duplicate chat started on a different picker model would put its own name on
    // borrowed work.
    assert_eq!(loaded.messages[1].model, Some(AgentModel::CodexSol));
    assert_eq!(
        loaded.messages[1].item_id.as_deref(),
        Some(duplicated_item_id(destination, "agent", "provider-item").as_str())
    );
}

#[test]
fn recorded_chat_history_replays_into_the_same_messages() {
    let (_temporary, store) = test_chat_store();
    let uuid = "0123456789abcdef0123456789abcdef";
    let mut chat = chat();
    chat.recorder = Some(
        store
            .create_recorder(&test_created_record(uuid, 7))
            .unwrap(),
    );

    chat.push_user_message("please fix the bug");
    chat.append_assistant_delta("item-1", "Looking");
    chat.append_assistant_delta("item-1", " into it.");
    chat.complete_assistant_item("item-1", "Looked into it.");
    chat.note_transport_problem(3, "connection reset");
    chat.note_turn_activity(3);
    chat.upsert_system_notice("note-1".to_owned(), "first".to_owned());
    chat.upsert_system_notice("note-1".to_owned(), "second".to_owned());
    chat.fail("the agent stopped");

    let log = open_chat_log(&store.log_path(uuid)).unwrap().unwrap();
    assert_eq!(log.header.uuid, uuid);
    assert_eq!(log.header.agent, ChatAgent::chosen(AgentModel::CodexSol));
    assert_eq!(log.header.branch, format!("mutator/{uuid}/chat-1"));
    assert_eq!(log.header.created_unix_ms, 7);
    assert_eq!(log.messages, chat.messages);
    assert!(
        log.messages
            .iter()
            .any(|message| message.text == "Looked into it."),
        "the authoritative final text replaces the streamed deltas"
    );
}
#[test]
fn a_chats_recorded_conversation_is_written_once_and_read_back() {
    let (_temporary, store) = test_chat_store();
    let identity = "00000000000000000000000000000007";
    assert_eq!(store.read_agent_session(identity).unwrap(), None);

    let session = test_agent_session(Backend::Claude, "01234567-89ab-cdef-0123-456789abcdef");
    store.write_agent_session(identity, &session).unwrap();
    assert_eq!(
        store.read_agent_session(identity).unwrap(),
        Some(session.clone())
    );
    // The same process recording the same conversation again is exactly
    // what a resumed chat does.
    store.write_agent_session(identity, &session).unwrap();

    let replacement = test_agent_session(Backend::Claude, "ffffffff-ffff-ffff-ffff-ffffffffffff");
    assert!(store
        .write_agent_session(identity, &replacement)
        .unwrap_err()
        .to_string()
        .contains("already holds"));
    assert_eq!(
        store.read_agent_session(identity).unwrap(),
        Some(session),
        "a chat keeps the one conversation it has"
    );

    let other = "00000000000000000000000000000008";
    seeddesk_atomic_file::write(
        store.session_path(other),
        br#"{"schema":99,"backend":"codex","id":"thread-1"}"#,
    )
    .unwrap();
    assert!(store
        .read_agent_session(other)
        .unwrap_err()
        .to_string()
        .contains("schema"));
    seeddesk_atomic_file::write(store.session_path(other), b"not json").unwrap();
    assert!(
        store.read_agent_session(other).is_err(),
        "a sidecar that cannot be understood must never be acted on"
    );
}

/// Backends do not persist a conversation until something is said, so a pre-speech crash leaves an
/// unresumable session ID.
/// Resuming clears it so the new agent can start fresh and record its own session.
#[test]
fn a_conversation_nothing_was_said_in_is_forgotten_so_the_next_one_can_be_recorded() {
    let (_temporary, store) = test_chat_store();
    let identity = "0000000000000000000000000000000e";
    let announced = test_agent_session(Backend::Codex, "thread-seeddesk-first");
    store.write_agent_session(identity, &announced).unwrap();

    store.clear_agent_session(identity).unwrap();
    assert_eq!(store.read_agent_session(identity).unwrap(), None);
    assert!(!store.session_path(identity).exists());
    // Forgetting what a chat never recorded is not an error, so taking up
    // a chat that has never spoken never depends on what it holds.
    store.clear_agent_session(identity).unwrap();

    let opened = test_agent_session(Backend::Codex, "thread-seeddesk-second");
    store.write_agent_session(identity, &opened).unwrap();
    assert_eq!(store.read_agent_session(identity).unwrap(), Some(opened));
}

#[track_caller]
#[allow(clippy::too_many_arguments)]
fn delete_empty_chat(
    repository: &Path,
    store: &ChatStore,
    identity: &str,
    path: &Path,
    branch: &str,
    base_branch: &str,
    base_oid: &str,
) -> WorkspaceCleanupOutcome {
    store.request_empty_chat_deletion(identity).unwrap();
    let quiescence = store
        .claim_chat_quiescence(identity)
        .unwrap()
        .expect("empty test chat is quiescent");
    let lifecycle = store
        .claim_workspace_lifecycle(identity, CrossProcessLockPurpose::WorkspaceRemoval)
        .unwrap()
        .expect("empty test chat owns its lifecycle");
    delete_empty_archived_chat(
        ArchivedWorkspaceRemoval {
            canonical_root: repository,
            identity,
            path,
            branch,
            base_branch,
            base_oid,
            // A chat from before workspaces is its checkout; a planned one is not.
            worktrees_on_demand: !path.join(".git").is_file(),
            process_exclusion: &quiescence._processes,
            lifecycle: &lifecycle,
        },
        store,
    )
    .unwrap()
}

#[test]
fn deleting_an_empty_chat_removes_its_transcript_checkout_branch_and_sidecars() {
    seeddesk_test_seal::seal_test!();
    // Behaviour time stands still on the harness clock, so the deletion's
    // scan for unsent drafts never runs out of its time slice.
    let clock_directory = tempfile::tempdir().unwrap();
    let _clock = seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 22).unwrap();
    let store = ChatStore::open(&repository).unwrap();
    let mut recorder = store
        .create_recorder(&created_record_for(
            &workspace.identity,
            22,
            ChatAgent::chosen(AgentModel::CodexSol),
            &workspace.branch,
            workspace.path.clone(),
            &workspace.base_branch,
            &workspace.base_oid,
            false,
            1,
        ))
        .unwrap();
    recorder
        .record(&TranscriptRecord::System {
            text: EMPTY_CHAT_STOPPED_MESSAGE.to_owned(),
            at_unix_ms: Some(2),
        })
        .unwrap();
    drop(recorder);
    store
        .replace_sidecar(
            &store.session_path(&workspace.identity),
            b"discarded-session",
        )
        .unwrap();
    store.write_chat_order(&workspace.identity, 7).unwrap();
    let attachment_directory = store.attachment_directory(&workspace.identity).unwrap();
    let agent_cache = store
        .shared_state_directory
        .join(AGENT_CACHE_STORE_DIRECTORY_NAME)
        .join(&workspace.identity);
    fs::create_dir_all(agent_cache.join("provider")).unwrap();
    seeddesk_atomic_file::write(agent_cache.join("provider/entry"), "private cache bytes\n")
        .unwrap();
    let head = git_head(&workspace.path);
    write_test_protected_build(&workspace, &head);
    assert!(workspace.build_proof_path.exists());

    assert_eq!(
        delete_empty_chat(
            &repository,
            &store,
            &workspace.identity,
            &workspace.path,
            &workspace.branch,
            &workspace.base_branch,
            &workspace.base_oid,
        ),
        WorkspaceCleanupOutcome::EmptyChatDeleted
    );
    assert!(!workspace.path.exists());
    assert!(!workspace.build_proof_path.exists());
    assert!(!attachment_directory.exists());
    assert!(!agent_cache.exists());
    assert!(!store.log_path(&workspace.identity).exists());
    assert!(!store.read_chat_archived(&workspace.identity));
    assert!(!store.read_chat_deleting(&workspace.identity));
    assert!(!store.session_path(&workspace.identity).exists());
    assert!(!store.order_path(&workspace.identity).exists());
    assert!(!git_branch_exists(&repository, &workspace.branch));
}

#[test]
fn deleting_an_empty_deferred_chat_never_materializes_its_workspace() {
    seeddesk_test_seal::seal_test!();
    // Behaviour time stands still on the harness clock, so the deletion's
    // scan for unsent drafts never runs out of its time slice.
    let clock_directory = tempfile::tempdir().unwrap();
    let _clock = seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
    let (_temporary, repository) = test_repository();
    let identity = "23232323232323232323232323232323";
    let plan = ChatWorkspace::plan_with_identity(&repository, 23, identity).unwrap();
    let store = ChatStore::open(&repository).unwrap();
    let mut recorder = store
        .create_recorder(&created_record_for(
            identity,
            23,
            ChatAgent::chosen(AgentModel::CodexSol),
            &plan.branch,
            plan.path.clone(),
            &plan.base_branch,
            &plan.base_oid,
            true,
            1,
        ))
        .unwrap();
    recorder
        .record(&TranscriptRecord::System {
            text: EMPTY_CHAT_STOPPED_MESSAGE.to_owned(),
            at_unix_ms: Some(2),
        })
        .unwrap();
    drop(recorder);

    assert_eq!(
        delete_empty_chat(
            &repository,
            &store,
            identity,
            &plan.path,
            &plan.branch,
            &plan.base_branch,
            &plan.base_oid,
        ),
        WorkspaceCleanupOutcome::EmptyChatDeleted
    );
    assert!(!plan.path.exists());
    assert!(!store.log_path(identity).exists());
    assert!(!store.read_chat_workspace_materialized(identity).unwrap());
    assert!(!git_branch_exists(&repository, &plan.branch));
}

#[test]
fn incomplete_tail_recovery_scans_the_full_limit_in_fixed_memory() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("bounded-recovery.jsonl");
    let header = serde_json::to_string(&created_record_for(
        "0000000000000000000000000000006a",
        1,
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        "mutator/test",
        PathBuf::from("/tmp/test"),
        "main",
        &"a".repeat(40),
        false,
        1,
    ))
    .unwrap();
    seeddesk_atomic_file::write(&path, format!("{header}\n")).unwrap();
    let committed = fs::metadata(&path).unwrap().len();
    OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(committed + 8 * 1024 * 1024)
        .unwrap();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    recover_incomplete_chat_tail(&mut file, &path).unwrap();
    assert_eq!(file.metadata().unwrap().len(), committed);
}

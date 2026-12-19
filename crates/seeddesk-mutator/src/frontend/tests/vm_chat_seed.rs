use super::*;
use crate::frontend::headless::{HeadlessMutator, Lane, DESK_WINDOW_SIZE};
use crate::vm_chat_seed::{run_cli_with_io, seed_chat, SeedChatSpec, SeedMessage, SeedRole};
use std::io::Cursor;

fn discover_stored_chats(window: &mut HeadlessMutator) {
    window.mutator.readiness.catalog = true;
    window.mutator.request_chat_store_observation();
    let key = window.run(Lane::StoreObservation);
    assert_eq!(window.deliver(Lane::StoreObservation), key);
    window.mutator.poll_chat_store_observation();
    loop {
        window.mutator.poll_transcript_restores();
        let Some(read) = window.history_read() else {
            break;
        };
        read.complete();
    }
    window.mutator.poll_transcript_restores();
}

fn find_rendered_link(headless: &mut HeadlessMutator, kind: markdown::LinkKind) -> (f64, f64) {
    headless.draw();
    let (width, height) = DESK_WINDOW_SIZE;
    (0..height)
        .step_by(2)
        .flat_map(|y| {
            (0..width)
                .step_by(4)
                .map(move |x| (f64::from(x) + 0.5, f64::from(y) + 0.5))
        })
        .find(|&position| {
            matches!(
                headless.mutator.click_target(position),
                Some(ClickTarget::TranscriptLink(_))
            ) && headless
                .mutator
                .transcript_hit(position)
                .link
                .is_some_and(|link| link.kind == kind)
        })
        .unwrap_or_else(|| panic!("expected rendered {kind:?} link in seeded chat"))
}

fn reap_auxiliary_children(headless: &mut HeadlessMutator) {
    for child in &mut headless.mutator.auxiliary_children {
        let _ = child.wait();
    }
}

#[test]
fn seeded_chat_loads_in_store_and_headless_mutator_with_clickable_links_and_custom_worktree() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    let canonical_repo = fs::canonicalize(&repository).unwrap();
    let custom_worktree = temporary.path().join("custom-worktree");
    fs::create_dir_all(&custom_worktree).unwrap();
    let note_file = custom_worktree.join("notes.txt");
    seeddesk_atomic_file::write(&note_file, "line one\nline two\n").unwrap();

    // Seed a target chat via inline CLI flags.
    let target_id = "0000000000000000000000000000a101";
    let mut target_stdout = Vec::new();
    run_cli_with_io(
        [
            "--repo",
            repository.to_str().unwrap(),
            "--id",
            target_id,
            "--title",
            "Referenced chat",
            "--user",
            "Start target chat",
            "--assistant",
            "Target answer",
        ],
        &mut Cursor::new(Vec::<u8>::new()),
        &mut target_stdout,
    )
    .expect("seed target chat via CLI flags");
    assert_eq!(String::from_utf8(target_stdout).unwrap().trim(), target_id);

    // Seed a chat with a custom worktree and clickable file, wishlist, and chat
    // links via JSON on stdin (`--spec -`).
    let wishlist_id = "7d1a0bd171eb47c1aae8b1e41d603c2f";
    let assistant_answer = format!(
        "Inspect [notes.txt](notes.txt#L2), [wishlist entry](seeddesk-wishlist:{wishlist_id}), and [Referenced chat](chat:{target_id})."
    );
    let spec_json = serde_json::json!({
        "title": "VM link repro",
        "worktree": custom_worktree,
        "messages": [
            {"role": "user", "text": "Show the links"},
            {"role": "assistant", "text": assistant_answer},
        ],
    })
    .to_string();
    let mut repro_stdout = Vec::new();
    run_cli_with_io(
        ["--repo", repository.to_str().unwrap(), "--spec", "-"],
        &mut Cursor::new(spec_json.into_bytes()),
        &mut repro_stdout,
    )
    .expect("seed repro chat via JSON spec");
    let repro_id = String::from_utf8(repro_stdout).unwrap().trim().to_owned();
    assert!(is_chat_identity(&repro_id), "unexpected id: {repro_id}");

    // Verify ChatStore directly reads valid logs, titles, and worktrees.
    let store = ChatStore::open(&repository).unwrap();
    let target_log = open_chat_log(&store.log_path(target_id))
        .unwrap()
        .expect("target chat log loads");
    assert_eq!(target_log.header.uuid, target_id);
    assert_eq!(target_log.header.worktree, canonical_repo);
    assert_eq!(
        store.read_chat_name(target_id).as_deref(),
        Some("Referenced chat")
    );
    assert_eq!(target_log.messages.len(), 2);

    let repro_log = open_chat_log(&store.log_path(&repro_id))
        .unwrap()
        .expect("repro chat log loads");
    assert_eq!(repro_log.header.uuid, repro_id);
    assert_eq!(repro_log.header.worktree, custom_worktree);
    assert_eq!(
        store.read_chat_name(&repro_id).as_deref(),
        Some("VM link repro")
    );
    assert_eq!(repro_log.messages.len(), 2);
    assert_eq!(repro_log.messages[0].speaker, Speaker::User);
    assert_eq!(repro_log.messages[0].text, "Show the links");
    assert_eq!(repro_log.messages[1].speaker, Speaker::Agent);
    assert_eq!(repro_log.messages[1].text, assistant_answer);

    // Verify HeadlessMutator discovers both chats in the sidebar, renders the
    // messages and links, and resolves the relative file link against the
    // custom worktree.
    let mut window = HeadlessMutator::open_in(temporary, repository);
    discover_stored_chats(&mut window);

    let repro_index = window
        .mutator
        .chats
        .iter()
        .position(|entry| entry.identity() == repro_id)
        .expect("seeded repro chat appears in sidebar");
    let target_index = window
        .mutator
        .chats
        .iter()
        .position(|entry| entry.identity() == target_id)
        .expect("seeded target chat appears in sidebar");
    assert_eq!(
        window.mutator.chats[repro_index]
            .chat
            .custom_name
            .as_deref(),
        Some("VM link repro")
    );
    assert_eq!(
        window.mutator.chats[repro_index].worktree(),
        custom_worktree
    );
    assert_eq!(
        window.mutator.chats[target_index]
            .chat
            .custom_name
            .as_deref(),
        Some("Referenced chat")
    );
    assert_eq!(
        window.mutator.chats[target_index].worktree(),
        canonical_repo
    );

    window.mutator.select_chat(repro_index);
    window.focus();
    discover_stored_chats(&mut window);

    let source_link = find_rendered_link(&mut window, markdown::LinkKind::Source);
    let _wishlist_link = find_rendered_link(&mut window, markdown::LinkKind::Wishlist);
    let _chat_link = find_rendered_link(&mut window, markdown::LinkKind::Chat);

    crate::frontend::auxiliary::STARTED_AUXILIARY_WINDOWS.with(|started| started.take());
    window.click(source_link);
    window.settle();
    let started =
        crate::frontend::auxiliary::STARTED_AUXILIARY_WINDOWS.with(|started| started.take());
    assert_eq!(
        started,
        [(
            NOTEPAD_REVIEW_ARGUMENT.to_owned(),
            serde_json::json!({
                "file": {
                    "path": note_file.to_str().unwrap(),
                    "line": 2
                }
            })
        )]
    );
    reap_auxiliary_children(&mut window);
}

#[test]
fn seeded_empty_titled_chat_appears_selectable_in_headless_mutator() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    let canonical_repo = fs::canonicalize(&repository).unwrap();

    let seeded = seed_chat(
        &repository,
        &SeedChatSpec {
            title: Some("Selectable header chat".to_owned()),
            ..SeedChatSpec::default()
        },
    )
    .expect("seed empty titled chat");
    assert_eq!(seeded.message_count, 0);
    assert_eq!(seeded.worktree, canonical_repo);
    assert_eq!(seeded.title.as_deref(), Some("Selectable header chat"));
    assert!(seeded.log_path.is_file());

    let mut window = HeadlessMutator::open_in(temporary, repository);
    discover_stored_chats(&mut window);

    let index = window
        .mutator
        .chats
        .iter()
        .position(|entry| entry.identity() == seeded.identity)
        .expect("empty titled seeded chat appears in sidebar");
    assert_eq!(
        window.mutator.chats[index].chat.custom_name.as_deref(),
        Some("Selectable header chat")
    );
    window.mutator.select_chat(index);
    window.focus();
    window.draw();
    assert_eq!(window.mutator.active_chat, Some(index));
}

#[test]
fn seeded_mixed_chat_and_system_failure_records_roundtrip() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    let model_key = AgentModel::ALL[0].context_key().to_owned();
    let spec_path = temporary.path().join("seed-spec.json");
    seeddesk_atomic_file::write(
        &spec_path,
        serde_json::json!({
            "repo": repository,
            "title": "Mixed transcript",
            "model": "mixed",
            "created_unix_ms": 1_700_000_000_000_u64,
            "messages": [
                {"role": "user", "text": "Question"},
                {"role": "assistant", "text": "Answer", "model": model_key},
                {"role": "system", "text": "System note"},
                {"role": "failure", "text": "Recorded refusal"},
            ],
        })
        .to_string(),
    )
    .unwrap();

    let mut stdout = Vec::new();
    run_cli_with_io(
        ["--spec", spec_path.to_str().unwrap()],
        &mut Cursor::new(Vec::<u8>::new()),
        &mut stdout,
    )
    .expect("seed mixed chat from spec file");
    let identity = String::from_utf8(stdout).unwrap().trim().to_owned();

    let store = ChatStore::open(&repository).unwrap();
    let log = open_chat_log(&store.log_path(&identity))
        .unwrap()
        .expect("mixed chat log loads");
    assert_eq!(log.header.agent, ChatAgent::Mixed);
    assert_eq!(log.header.created_unix_ms, 1_700_000_000_000);
    assert_eq!(log.messages.len(), 4);
    assert_eq!(log.messages[0].speaker, Speaker::User);
    assert_eq!(log.messages[0].at_unix_ms, Some(1_700_000_000_001));
    assert_eq!(log.messages[1].speaker, Speaker::Agent);
    assert_eq!(log.messages[1].model, Some(AgentModel::ALL[0]));
    assert_eq!(log.messages[1].at_unix_ms, Some(1_700_000_000_002));
    assert_eq!(log.messages[2].speaker, Speaker::System);
    assert_eq!(log.messages[2].text, "System note");
    assert_eq!(log.messages[3].speaker, Speaker::Failure);
    assert_eq!(log.messages[3].text, "Recorded refusal");
}

#[test]
fn seed_cli_validation_rejects_invalid_inputs_and_preserves_host_exclusion() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();

    let mut help_stdout = Vec::new();
    run_cli_with_io(
        ["--help"],
        &mut Cursor::new(Vec::<u8>::new()),
        &mut help_stdout,
    )
    .expect("--help succeeds");
    let help_text = String::from_utf8(help_stdout).unwrap();
    assert!(help_text.contains("seeddesk-mutator-seed"));
    assert!(help_text.contains("--spec FILE"));

    // Relative worktree path is refused.
    assert!(seed_chat(
        &repository,
        &SeedChatSpec {
            worktree: Some(PathBuf::from("relative/worktree")),
            ..SeedChatSpec::default()
        },
    )
    .is_err());

    // Malformed identity is refused.
    assert!(seed_chat(
        &repository,
        &SeedChatSpec {
            id: Some("not-a-chat-id".to_owned()),
            ..SeedChatSpec::default()
        },
    )
    .is_err());

    // Duplicate identity refuses without overwriting.
    let fixed = "0000000000000000000000000000a202";
    seed_chat(
        &repository,
        &SeedChatSpec {
            id: Some(fixed.to_owned()),
            ..SeedChatSpec::default()
        },
    )
    .expect("first seed succeeds");
    assert!(seed_chat(
        &repository,
        &SeedChatSpec {
            id: Some(fixed.to_owned()),
            ..SeedChatSpec::default()
        },
    )
    .is_err());

    // Model on a non-assistant message or "mixed" on an assistant message is refused.
    assert!(seed_chat(
        &repository,
        &SeedChatSpec {
            messages: vec![SeedMessage {
                role: SeedRole::User,
                text: "hi".to_owned(),
                model: Some(AgentModel::ALL[0].context_key().to_owned()),
                at_unix_ms: None,
            }],
            ..SeedChatSpec::default()
        },
    )
    .is_err());
    assert!(seed_chat(
        &repository,
        &SeedChatSpec {
            messages: vec![SeedMessage {
                role: SeedRole::Assistant,
                text: "hi".to_owned(),
                model: Some("mixed".to_owned()),
                at_unix_ms: None,
            }],
            ..SeedChatSpec::default()
        },
    )
    .is_err());

    // Unknown JSON fields and mixed --spec + inline flags are refused.
    let mut discard = Vec::new();
    assert!(run_cli_with_io(
        ["--repo", repository.to_str().unwrap(), "--spec", "-"],
        &mut Cursor::new(br#"{"unexpected": true}"#.to_vec()),
        &mut discard,
    )
    .is_err());
    assert!(run_cli_with_io(
        [
            "--repo",
            repository.to_str().unwrap(),
            "--spec",
            "-",
            "--title",
            "Conflict",
        ],
        &mut Cursor::new(b"{}".to_vec()),
        &mut discard,
    )
    .is_err());

    // Non-repository path is refused cleanly.
    let not_a_repo = temporary.path().join("plain-dir");
    fs::create_dir_all(&not_a_repo).unwrap();
    assert!(seed_chat(&not_a_repo, &SeedChatSpec::default()).is_err());

    // The VM-only binary name is never classified as a production generation
    // application installed onto a host or packaged into a Try preview.
    assert_eq!(
        seeddesk_core::canonical_build::generation_application_name("seeddesk_vm_mutator_seed"),
        None
    );
}

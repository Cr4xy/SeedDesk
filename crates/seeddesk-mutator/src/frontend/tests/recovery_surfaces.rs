use super::*;
use crate::frontend::headless::{HeadlessMutator, ManualDraftWorker};
use crate::frontend::state::{establish_draft_ownership, execute_frontend_draft_operation};

fn select_two_chats(window: &mut HeadlessMutator, first: &str, second: &str) -> (usize, usize) {
    let a = window.store_chat(&first.repeat(32));
    let b = window.store_chat(&second.repeat(32));
    window.mutator.chat_selection.chats = vec![
        window.mutator.chats[a].identity().to_owned(),
        window.mutator.chats[b].identity().to_owned(),
    ];
    (a, b)
}

fn open_broadcast_window(first: &str, second: &str) -> (HeadlessMutator, usize) {
    let mut window = HeadlessMutator::open();
    let a = window.store_chat(&first.repeat(32));
    let b = window.store_chat(&second.repeat(32));
    window.mutator.select_chat(a);
    window.mutator.chat_selection.chats = vec![
        window.mutator.chats[a].identity().to_owned(),
        window.mutator.chats[b].identity().to_owned(),
    ];
    (window, a)
}

fn open_recovery_window(identity: &str, problem: Option<&str>) -> HeadlessMutator {
    let (temporary, root) = test_repository_with_providers();
    HeadlessMutator::open_with_recovery(
        temporary,
        root,
        Some(identity.to_owned()),
        problem.map(str::to_owned),
    )
}

fn unclaimed_ownership(
    identity: &str,
    problem: &str,
) -> crate::guardian::GuardianRecoveryOwnership {
    crate::guardian::GuardianRecoveryOwnership {
        identity: identity.to_owned(),
        lease: None,
        problem: Some(problem.to_owned()),
    }
}

#[track_caller]
fn saved_broadcast_text(store: &ChatStore, identity: &str) -> String {
    crate::read_frontend_draft_file(store, identity)
        .unwrap()
        .broadcast
        .unwrap()
        .text
}

#[test]
fn the_closing_ui_turn_consumes_a_drop_reader_and_saves_its_attachment() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let index = window.store_chat(&"a".repeat(32));
    window.mutator.select_chat(index);
    let identity = window.mutator.chats[index].identity().to_owned();
    let source = window.mutator.project_root.join("closing-drop.txt");
    seeddesk_atomic_file::write(&source, b"complete dropped content").unwrap();
    let worker = ManualDraftWorker::install(&mut window);
    window.focus();
    let position = (
        (f64::from(window.mutator.sidebar_width) + f64::from(window.mutator.width)) / 2.0,
        f64::from(window.mutator.height) / 2.0,
    );
    window.drag_over(
        format!("file://{}\r\n", source.display()).as_bytes(),
        position,
    );
    window.release_drag();
    assert!(window.mutator.pending_file_drops.contains(&identity));
    window.mutator.close_window();
    assert!(!window.mutator.exit);
    let drops = crate::frontend::headless::Lane::Drops;
    assert_eq!(window.run(drops), identity);
    window.deliver(drops);
    window.whole_turn();
    assert!(!window.mutator.pending_file_drops.contains(&identity));
    while let Some(result) = worker.execute_next(&window) {
        worker.results.send(result).unwrap();
        window.whole_turn();
    }
    assert!(window.mutator.exit);
    assert!(!window.mutator.pending_attachment_chats.contains(&identity));
    let saved = crate::read_frontend_draft_file(
        &window.mutator.chat_store,
        &window.mutator.draft_checkpoint.frontend,
    )
    .unwrap();
    assert!(!saved.chats[&identity].text.is_empty());
    assert!(window.host_request().is_none());
}

#[test]
fn failed_startup_ownership_keeps_typing_live_and_retries_only_after_an_edit() {
    seeddesk_test_seal::seal_test!();
    let identity = "550e8400-e29b-41d4-a716-446655440067";
    let mut window = open_recovery_window(identity, Some("permission denied"));
    assert!(!window.mutator.draft_ownership_ready);
    let warning = window.mutator.notice.clone();
    assert!(warning
        .as_deref()
        .unwrap()
        .contains("Unsent text cannot be kept for recovery yet"));
    let worker = ManualDraftWorker::install(&mut window);
    assert!(worker.requests.try_recv().is_err());
    let mut ownership = unclaimed_ownership(identity, "permission denied");
    let lease_path = window
        .mutator
        .chat_store
        .directory
        .join(format!(".frontend-recovery-lease-{identity}.lock"));
    fs::create_dir(&lease_path).unwrap();
    let mut ready = false;
    select_two_chats(&mut window, "a", "b");
    window.focus();
    assert!(window.mutator.multi_selection_shown());
    window.press_key(Keysym::a, Some("first edit"));
    window.mutator.poll_frontend_drafts();
    let request = worker.requests.try_recv().unwrap();
    assert!(!establish_draft_ownership(
        &request,
        &mut ready,
        &worker.results,
        || ownership.claim(&window.mutator.chat_store, identity)
    ));
    window.mutator.poll_frontend_drafts();
    assert_eq!(window.mutator.notice, warning);
    assert_eq!(window.mutator.broadcast.input.text(), "first edit");
    for _ in 0..8 {
        window.mutator.poll_frontend_drafts();
    }
    window.advance(Duration::from_secs(120));
    window.mutator.poll_frontend_drafts();
    assert!(
        worker.requests.try_recv().is_err(),
        "no timer or polling retries ownership"
    );
    assert!(
        !crate::frontend_draft_v3_path(&window.mutator.chat_store, identity)
            .unwrap()
            .exists()
    );
    fs::remove_dir(&lease_path).unwrap();
    window.press_key(Keysym::a, Some(" latest"));
    window.mutator.poll_frontend_drafts();
    let request = worker.requests.try_recv().unwrap();
    assert!(establish_draft_ownership(
        &request,
        &mut ready,
        &worker.results,
        || ownership.claim(&window.mutator.chat_store, identity)
    ));
    let result =
        execute_frontend_draft_operation(&window.mutator.chat_store, request, Duration::ZERO);
    worker.deliver(&mut window, result);
    assert!(window.mutator.draft_ownership_ready);
    assert!(window.mutator.notice.is_none());
    assert_eq!(
        saved_broadcast_text(&window.mutator.chat_store, identity),
        "first edit latest"
    );
}

#[test]
fn a_lease_less_window_never_adopts_or_overwrites_a_record_that_appears_later() {
    seeddesk_test_seal::seal_test!();
    let identity = "550e8400-e29b-41d4-a716-446655440068";
    let mut window = open_recovery_window(identity, Some("permission denied"));
    let worker = ManualDraftWorker::install(&mut window);
    let path = crate::frontend_draft_v3_path(&window.mutator.chat_store, identity).unwrap();
    seeddesk_atomic_file::write(&path, b"another window's unreadable bytes").unwrap();
    let mut ownership = unclaimed_ownership(identity, "permission denied");
    let mut ready = false;
    select_two_chats(&mut window, "a", "b");
    window.focus();
    assert!(window.mutator.multi_selection_shown());
    window.press_key(Keysym::a, Some("our separate in-memory edit"));
    window.mutator.poll_frontend_drafts();
    let request = worker.requests.try_recv().unwrap();
    assert!(!establish_draft_ownership(
        &request,
        &mut ready,
        &worker.results,
        || ownership.claim(&window.mutator.chat_store, identity)
    ));
    window.mutator.poll_frontend_drafts();
    assert!(ownership.lease.is_none());
    assert_eq!(
        fs::read(path).unwrap(),
        b"another window's unreadable bytes"
    );
    assert_eq!(
        window.mutator.broadcast.input.text(),
        "our separate in-memory edit"
    );
    assert!(worker.requests.try_recv().is_err());
}

#[test]
fn unreadable_wishlist_recovery_is_kept_while_a_fresh_window_posts_discards_and_closes() {
    seeddesk_test_seal::seal_test!();
    use crate::harness_wishlist::{Contributor, WishlistStore};
    let (temporary, root) = test_repository_with_providers();
    let chat_store = ChatStore::open(&root).unwrap();
    let old = "550e8400-e29b-41d4-a716-446655440069";
    let path = super::super::wishlist_drafts::wishlist_recovery_path(&chat_store, old).unwrap();
    seeddesk_atomic_file::write(&path, b"unreadable wishlist recovery").unwrap();
    let lease = crate::claim_available_frontend_recovery(&chat_store).unwrap();
    assert_ne!(lease.identity, old);
    let mut window =
        HeadlessMutator::open_with_recovery(temporary, root, Some(lease.identity.clone()), None);
    assert!(!window.mutator.wishlist_recovery_unreadable);
    window.mutator.refresh_recovery_records();
    window.settle_filesystem();
    let row = window
        .mutator
        .settings
        .recovery
        .rows
        .iter()
        .find(|row| row.identity == old)
        .unwrap();
    assert!(row.description.contains("Saved"));
    assert!(row
        .description
        .contains("wishlist comments could not be read"));
    assert!(!row.description.contains(old));
    let store = WishlistStore::open(&chat_store.shared_state_directory).unwrap();
    let a = store
        .add(
            Contributor::chat(&"a".repeat(32)),
            "A",
            "Gap",
            "Keep",
            "Help",
        )
        .unwrap()
        .id;
    let b = store
        .add(
            Contributor::chat(&"b".repeat(32)),
            "B",
            "Gap",
            "Keep",
            "Help",
        )
        .unwrap()
        .id;
    window.mutator.open_wishlist_entry(&a);
    window.settle_filesystem();
    window
        .mutator
        .insert_wishlist_comment_text("post this comment");
    window.mutator.write_wishlist_comment();
    window.settle_filesystem();
    window.mutator.open_wishlist_entry(&b);
    window.settle_filesystem();
    window
        .mutator
        .insert_wishlist_comment_text("discard this unsent comment");
    window.mutator.discard_wishlist_comment();
    window.mutator.close_window();
    window.settle_draft_store();
    assert!(window.mutator.exit);
    assert_eq!(fs::read(path).unwrap(), b"unreadable wishlist recovery");
    assert_eq!(
        store
            .entries()
            .unwrap()
            .iter()
            .find(|entry| entry.id == a)
            .unwrap()
            .comments
            .len(),
        1
    );
}

#[test]
fn a_restored_shared_video_failure_is_reported_when_the_field_is_first_shown() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let a = window.store_chat(&"a".repeat(32));
    let b = window.store_chat(&"b".repeat(32));
    let owner = window.mutator.chats[a].identity().to_owned();
    let path = window
        .mutator
        .chat_store
        .attachment_directory(&owner)
        .unwrap()
        .join("broken.mp4");
    seeddesk_atomic_file::write(&path, b"invalid video").unwrap();
    let mark = char::from_u32(PICTURE_MARK_FIRST).unwrap();
    let mut item = picture(mark, path.to_str().unwrap(), 10, 10);
    item.video = true;
    window.mutator.broadcast.pictures.push(item);
    window.mutator.broadcast.input.insert_str(&mark.to_string());
    let worker = ManualDraftWorker::install(&mut window);
    window.mutator.close_window();
    worker.finish_all(&mut window);
    assert!(window.mutator.exit);
    let mut restored = window.reopen_recovery();
    assert!(restored.mutator.restored_broadcast_notice.is_some());
    assert!(restored
        .mutator
        .broadcast
        .input
        .text()
        .contains(path.to_str().unwrap()));
    restored.mutator.chat_selection.chats =
        vec![owner, window.mutator.chats[b].identity().to_owned()];
    restored.mutator.poll_frontend_drafts();
    assert!(restored
        .mutator
        .notice
        .as_deref()
        .unwrap()
        .contains("The preview of a video"));
    assert!(restored.mutator.restored_broadcast_notice.is_none());
    restored.mutator.notice = None;
    restored.mutator.poll_frontend_drafts();
    assert!(restored.mutator.notice.is_none());
}

#[test]
fn the_actual_ui_turn_consumes_close_checkpoint_and_directory_fence_replies() {
    seeddesk_test_seal::seal_test!();
    for words in ["", "whole é unsent\nshared message"] {
        let mut window = HeadlessMutator::open();
        window.mutator.broadcast.input.insert_str(words);
        let worker = ManualDraftWorker::install(&mut window);
        window.mutator.close_window();
        assert!(window.mutator.workers.filesystem.close_requested);
        assert!(!window.mutator.exit);
        let first = worker.execute_next(&window).unwrap();
        let fence = if words.is_empty() {
            first
        } else {
            assert!(matches!(
                first,
                FrontendDraftOperationResult::Checkpointed { .. }
            ));
            worker.results.send(first).unwrap();
            // Drive the real production turn, without the manual helper
            // polling drafts on its behalf. Completion is an explicit input.
            window.whole_turn();
            assert!(
                !window.mutator.exit,
                "close still waits for the final fence"
            );
            worker
                .execute_next(&window)
                .expect("the UI turn must adopt the saved draft and request its fence")
        };
        assert!(matches!(
            fence,
            FrontendDraftOperationResult::RecoveryFenced { error: None, .. }
        ));
        worker.results.send(fence).unwrap();
        window.whole_turn();
        assert!(
            window.mutator.exit,
            "the completed fence must end the window"
        );
        assert_eq!(window.mutator.broadcast.input.text(), words);
        let restored = crate::read_frontend_draft_file(
            &window.mutator.chat_store,
            &window.mutator.draft_checkpoint.frontend,
        )
        .unwrap();
        assert_eq!(
            restored
                .broadcast
                .as_ref()
                .map_or("", |draft| draft.text.as_str()),
            words
        );
        assert!(window.host_request().is_none());
    }
}

#[test]
fn shared_unicode_draft_survives_close_and_reassembly_without_dispatch() {
    seeddesk_test_seal::seal_test!();
    let (mut window, a) = open_broadcast_window("a", "b");
    window.mutator.insert_broadcast_text("é first\nsecond\n");
    window.mutator.broadcast.input.place_caret(0, false);
    window.mutator.broadcast.input.place_caret(2, true);
    let private_before = window.mutator.chats[a].chat.input.clone();
    let worker = ManualDraftWorker::install(&mut window);
    window.mutator.close_window();
    assert!(!window.mutator.exit);
    let old = worker.execute_next(&window).unwrap();
    window.mutator.broadcast.input.move_to_end(false);
    window.mutator.insert_broadcast_text("later");
    worker.deliver(&mut window, old);
    assert!(
        !window.mutator.exit,
        "an old acknowledgment cannot close a newer draft"
    );
    let latest = worker.execute_next(&window).unwrap();
    worker.deliver(&mut window, latest);
    assert!(
        !window.mutator.exit,
        "the final directory fence is still held"
    );
    let fence = worker.execute_next(&window).unwrap();
    assert!(matches!(
        fence,
        FrontendDraftOperationResult::RecoveryFenced { error: None, .. }
    ));
    worker.deliver(&mut window, fence);
    assert!(window.mutator.exit);
    assert_eq!(window.mutator.chats[a].chat.input, private_before);
    assert!(window.host_request().is_none());
    let mut reopened = window.reopen_recovery();
    assert_eq!(
        reopened.mutator.broadcast.input.text(),
        "é first\nsecond\nlater"
    );
    assert_ne!(
        reopened
            .mutator
            .guardian_hosts
            .as_ref()
            .unwrap()
            .guardian_epoch,
        reopened.mutator.draft_checkpoint.frontend
    );
    assert!(reopened.host_request().is_none());
}

#[test]
fn failed_close_fence_and_disconnected_saver_keep_the_complete_shared_editor() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_broadcast_window("a", "b");
    window.mutator.insert_broadcast_text("whole\nunsent text");
    let worker = ManualDraftWorker::install(&mut window);
    window.mutator.close_window();
    let saved = worker.execute_next(&window).unwrap();
    worker.deliver(&mut window, saved);
    let FrontendDraftOperation::FenceRecovery { revision } = worker.requests.try_recv().unwrap()
    else {
        panic!("close needs its final fence")
    };
    worker.deliver(
        &mut window,
        FrontendDraftOperationResult::RecoveryFenced {
            revision,
            error: Some("disk full".to_owned()),
        },
    );
    assert!(!window.mutator.exit);
    assert!(!window.mutator.workers.filesystem.close_requested);
    assert_eq!(window.mutator.broadcast.input.text(), "whole\nunsent text");
    assert!(window
        .mutator
        .notice
        .as_ref()
        .unwrap()
        .contains("disk full"));
    window.mutator.close_window();
    let fence = worker.execute_next(&window).unwrap();
    worker.deliver(&mut window, fence);
    assert!(window.mutator.exit);

    let (mut other, _) = open_broadcast_window("c", "d");
    other
        .mutator
        .insert_broadcast_text("kept after worker death");
    let worker = ManualDraftWorker::install(&mut other);
    other.mutator.close_window();
    drop(worker);
    other.mutator.poll_frontend_drafts();
    assert!(!other.mutator.exit);
    assert!(!other.mutator.workers.filesystem.close_requested);
    assert!(other
        .mutator
        .notice
        .as_ref()
        .unwrap()
        .contains("saver stopped"));
    assert_eq!(
        other.mutator.broadcast.input.text(),
        "kept after worker death"
    );
}

#[test]
fn unchanged_frames_do_not_rebuild_or_write_a_growing_shared_checkpoint() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_broadcast_window("a", "b");
    window
        .mutator
        .insert_broadcast_text(&"many bytes ".repeat(1024));
    let worker = ManualDraftWorker::install(&mut window);
    worker.finish_all(&mut window);
    let revision = window.mutator.draft_checkpoint.revision;
    for _ in 0..16 {
        window.mutator.frames.invalidate();
        window.mutator.poll_frontend_drafts();
    }
    assert!(worker.requests.try_recv().is_err());
    assert_eq!(window.mutator.draft_checkpoint.revision, revision);
    window.mutator.broadcast.input.place_caret(0, false);
    window.mutator.poll_frontend_drafts();
    let request = worker.requests.try_recv().unwrap();
    let FrontendDraftOperation::Checkpoint { checkpoint, .. } = &request else {
        panic!("caret movement is a changed projection")
    };
    assert_eq!(checkpoint.broadcast.as_ref().unwrap().caret, 0);
    let result =
        execute_frontend_draft_operation(&window.mutator.chat_store, request, Duration::ZERO);
    worker.deliver(&mut window, result);
}

#[test]
fn unsupported_complete_recovery_is_preserved_and_never_overwritten() {
    let (_temporary, store) = test_chat_store();
    let frontend = "550e8400-e29b-41d4-a716-446655440614";
    let path = crate::frontend_draft_v3_path(&store, frontend).unwrap();
    let bytes = br#"{"schema":99,"frontend":"550e8400-e29b-41d4-a716-446655440614","revision":7,"chats":{}}"#;
    seeddesk_atomic_file::write(&path, bytes).unwrap();
    let restored =
        restore_frontend_drafts(&store, frontend, &test_font(), video_thumbnail).unwrap();
    assert!(restored.problem.as_ref().unwrap().contains("unreadable"));
    let mut saved = DurableFrontendDraftFile::empty(frontend);
    saved.include_unsent_surfaces();
    saved.revision = 1;
    assert!(replace_frontend_draft_file(&store, 0, &saved).is_err());
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn recovery_ownership_keeps_distinct_closed_windows_and_explicit_discard_isolated() {
    let (_temporary, store) = test_chat_store();
    let a = "550e8400-e29b-41d4-a716-446655440611";
    let b = "550e8400-e29b-41d4-a716-446655440612";
    for (identity, words) in [(a, "window A"), (b, "window B")] {
        let mut saved = DurableFrontendDraftFile::empty(identity);
        saved.include_unsent_surfaces();
        saved.revision = 1;
        saved.broadcast = Some(crate::DurableEditorDraft {
            text: words.to_owned(),
            caret: words.len(),
            anchor: words.len(),
            pictures: Vec::new(),
            stages: Vec::new(),
        });
        replace_frontend_draft_file(&store, 0, &saved).unwrap();
        crate::retire_frontend_draft(&store, identity).unwrap();
    }
    let owned_a = crate::try_claim_frontend_recovery(&store, a)
        .unwrap()
        .unwrap();
    assert!(crate::try_claim_frontend_recovery(&store, a)
        .unwrap()
        .is_none());
    assert!(crate::discard_frontend_recovery(&store, a).is_err());
    let owned_b = crate::claim_available_frontend_recovery(&store).unwrap();
    assert_eq!(owned_b.identity, b);
    assert_eq!(saved_broadcast_text(&store, a), "window A");
    drop(owned_b);
    crate::discard_frontend_recovery(&store, b).unwrap();
    assert!(read_frontend_draft_file(&store, a).unwrap().has_content());
    assert!(!read_frontend_draft_file(&store, b).unwrap().has_content());
    drop(owned_a);
    assert_eq!(
        crate::claim_available_frontend_recovery(&store)
            .unwrap()
            .identity,
        a
    );
}

fn lease_less_close_window() -> (HeadlessMutator, ManualDraftWorker, String) {
    let identity = uuid::Uuid::new_v4().hyphenated().to_string();
    let mut window = open_recovery_window(&identity, Some("storage unavailable"));
    let worker = ManualDraftWorker::install(&mut window);
    select_two_chats(&mut window, "a", "b");
    window.focus();
    assert!(worker.requests.try_recv().is_err());
    (window, worker, identity)
}

#[test]
fn close_after_a_failed_ownership_claim_retries_and_keeps_text_until_durable() {
    seeddesk_test_seal::seal_test!();
    let (mut window, worker, identity) = lease_less_close_window();
    let mut ready = false;
    window.press_key(Keysym::a, Some("typed before ownership"));
    window.mutator.poll_frontend_drafts();
    let request = worker.requests.try_recv().unwrap();
    assert!(matches!(request, FrontendDraftOperation::Checkpoint { .. }));
    assert!(!establish_draft_ownership(
        &request,
        &mut ready,
        &worker.results,
        || anyhow::bail!("disk still unavailable")
    ));
    window.mutator.poll_frontend_drafts();
    assert!(worker.requests.try_recv().is_err());
    assert!(window.mutator.draft_projection_fingerprint.is_none());
    assert!(!window.mutator.frontend_drafts_close_fenced());
    window.mutator.close_window();
    let request = worker.requests.try_recv().unwrap();
    assert!(
        matches!(request, FrontendDraftOperation::Checkpoint { .. }),
        "close must retry the save, never only a fence"
    );
    assert!(!establish_draft_ownership(
        &request,
        &mut ready,
        &worker.results,
        || anyhow::bail!("disk still unavailable")
    ));
    window.mutator.poll_frontend_drafts();
    assert!(!window.mutator.exit);
    assert!(!window.mutator.workers.filesystem.close_requested);
    assert!(window
        .mutator
        .notice
        .as_deref()
        .unwrap()
        .contains("disk still unavailable"));
    assert_eq!(
        window.mutator.broadcast.input.text(),
        "typed before ownership"
    );
    assert!(worker.requests.try_recv().is_err());
    window.mutator.close_window();
    let request = worker.requests.try_recv().unwrap();
    assert!(matches!(request, FrontendDraftOperation::Checkpoint { .. }));
    let mut ownership = unclaimed_ownership(&identity, "disk still unavailable");
    assert!(establish_draft_ownership(
        &request,
        &mut ready,
        &worker.results,
        || ownership.claim(&window.mutator.chat_store, &identity)
    ));
    worker
        .results
        .send(execute_frontend_draft_operation(
            &window.mutator.chat_store,
            request,
            Duration::ZERO,
        ))
        .unwrap();
    worker.finish_all(&mut window);
    assert!(window.mutator.exit);
    assert!(
        window.mutator.notice.is_none(),
        "the successful claim cleared its old failure"
    );
    assert_eq!(
        saved_broadcast_text(&window.mutator.chat_store, &identity),
        "typed before ownership"
    );
}

#[test]
fn a_busy_recovery_claim_keeps_its_notice_and_waits_for_the_next_request() {
    seeddesk_test_seal::seal_test!();
    let (mut window, worker, _) = lease_less_close_window();
    let warning = window.mutator.notice.clone();
    window.press_key(Keysym::a, Some("retained while busy"));
    window.mutator.poll_frontend_drafts();
    let request = worker.requests.try_recv().unwrap();
    let mut ready = false;
    assert!(!establish_draft_ownership(
        &request,
        &mut ready,
        &worker.results,
        || Err(crate::guardian::GuardianRequestError::new(
            crate::guardian::GuardianRequestFailure::Busy,
            "busy lifecycle"
        )
        .into())
    ));
    window.mutator.poll_frontend_drafts();
    assert_eq!(window.mutator.notice, warning);
    assert!(worker.requests.try_recv().is_err());
    window.mutator.close_window();
    assert!(matches!(
        worker.requests.try_recv().unwrap(),
        FrontendDraftOperation::Checkpoint { .. }
    ));
    assert_eq!(window.mutator.broadcast.input.text(), "retained while busy");
}

#[test]
fn every_file_of_one_drop_is_attached_in_turn_and_a_refused_one_is_named() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let index = window.store_chat(&"b".repeat(32));
    window.mutator.select_chat(index);
    let identity = window.mutator.chats[index].identity().to_owned();
    let root = window.mutator.project_root.clone();
    for name in ["first.txt", "third.txt"] {
        seeddesk_atomic_file::write(root.join(name), name.as_bytes()).unwrap();
    }
    // The other two are gone by the time they are copied.
    let uris = ["first.txt", "second.txt", "third.txt", "fourth.txt"]
        .map(|name| format!("file://{}\r\n", root.join(name).display()))
        .concat();
    let worker = ManualDraftWorker::install(&mut window);
    window.focus();
    let position = (
        (f64::from(window.mutator.sidebar_width) + f64::from(window.mutator.width)) / 2.0,
        f64::from(window.mutator.height) / 2.0,
    );
    window.drag_over(uris.as_bytes(), position);
    window.release_drag();
    let drops = crate::frontend::headless::Lane::Drops;
    assert_eq!(window.run(drops), identity);
    window.deliver(drops);
    window.mutator.poll_file_drops();

    let mut staged = 0;
    window.mutator.poll_frontend_drafts();
    while let Some(result) = worker.execute_next(&window) {
        staged += usize::from(matches!(
            result,
            FrontendDraftOperationResult::AttachmentStaged { .. }
        ));
        if !window.mutator.dropped_files.is_empty() {
            assert!(
                window.mutator.pending_attachment_chats.contains(&identity),
                "the message can be sent while files of the drop are missing"
            );
        }
        worker.deliver(&mut window, result);
        // The refused file holds the next checkpoint back a moment.
        window.advance(Duration::from_secs(2));
        window.mutator.poll_frontend_drafts();
    }
    assert_eq!(staged, 2);
    assert!(window.mutator.dropped_files.is_empty());
    assert!(!window.mutator.pending_attachment_chats.contains(&identity));

    let chat = &window.mutator.chats[index].chat;
    let attached = chat.input.text().split_whitespace().collect::<Vec<_>>();
    assert_eq!(attached.len(), 2, "{attached:?}");
    assert!(attached[0].ends_with("-first.txt") && attached[1].ends_with("-third.txt"));
    for (path, name) in attached.iter().zip(["first.txt", "third.txt"]) {
        let source = crate::attachments::draft_attachment_source(std::path::Path::new(path));
        assert_eq!(std::fs::read(source.unwrap()).unwrap(), name.as_bytes());
    }
    let notice = window
        .mutator
        .notice
        .as_deref()
        .expect("the refusal is told");
    assert!(
        notice.starts_with("2 dropped files were not attached;")
            && notice.contains("“second.txt”")
            && notice.contains("“fourth.txt”"),
        "{notice}"
    );
}

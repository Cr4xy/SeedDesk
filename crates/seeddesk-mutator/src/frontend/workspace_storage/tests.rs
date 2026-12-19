use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::tests_prelude::*;

#[test]
fn manager_storage_wait_keeps_input_live_and_coalesces_newer_landings() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let identity = "00000000000000000000000000000051";
    let index = window.store_chat(identity);
    window.mutator.select_chat(index);
    window.attach_host(index);
    window.focus();
    // What opening the chat asked of the disk is done, so that only
    // housekeeping's writes wait in the lane from here on.
    window.settle_filesystem();
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot.proposals = vec![test_proposal(
        &format!("mutator/{identity}/chat-1"),
        ProposalStatus::Landed {
            canonical_oid: "a".repeat(40),
        },
    )];
    window.mutator.queue_manager_storage(&snapshot);

    // The window's disk lane holds every transaction until this thread runs
    // it, so housekeeping touches neither store yet: input stays live, and
    // closing waits for both the pending and the coalesced writes.
    window.mutator.poll_manager_storage();
    assert!(window.mutator.workers.filesystem.pending("manager-storage"));
    // Every manager snapshot queues this write. A label would take the open
    // chat's status line whenever the write is slow, which the reader never
    // asked about; however quick it is, it carries none.
    assert_eq!(window.mutator.workers.filesystem.carried_label(), None);

    snapshot.proposals[0].status = ProposalStatus::Landed {
        canonical_oid: "b".repeat(40),
    };
    for _ in 0..20 {
        window.mutator.queue_manager_storage(&snapshot);
        window.mutator.poll_manager_storage();
    }
    assert_eq!(
        window.mutator.workers.manager_storage.queued.landings.len(),
        1
    );
    assert_eq!(
        window
            .mutator
            .workers
            .manager_storage
            .queued
            .merged
            .chats
            .len(),
        1
    );
    assert!(window.mutator.chats[index].chat.merged.is_none());
    assert!(window
        .mutator
        .chat_store
        .read_chat_merged(identity)
        .is_none());
    window.press_key(Keysym::x, Some("x"));
    assert_eq!(window.mutator.chats[index].chat.input.text(), "x");
    window.draw();
    assert!(window.mutator.workers.manager_storage.job.is_pending());
    window.mutator.close_window();
    assert!(!window.mutator.exit);
    assert_eq!(
        window.mutator.workers.filesystem.label(),
        Some("Saving before closing…")
    );

    window.finish_manager_storage();
    assert_eq!(
        window.mutator.chats[index].chat.merged.as_deref(),
        Some("b".repeat(40).as_str())
    );
    assert_eq!(
        window.mutator.chat_store.read_chat_merged(identity),
        Some("b".repeat(40))
    );
    let submission = crate::landing_wait::Submission {
        commit: snapshot.proposals[0].commit_oid.clone(),
        repositories: Vec::new(),
    };
    let exact = window
        .mutator
        .chat_store
        .read_landed_submission(identity, &submission)
        .unwrap()
        .unwrap();
    assert!(
        exact.landed_oid.is_some(),
        "the exact source survives proposal archival"
    );
    window.settle_draft_store();
    assert!(window.mutator.exit);
}

#[test]
fn manager_storage_retries_failures_without_regressing_observed_landing() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let identity = "00000000000000000000000000000052";
    let index = window.store_chat(identity);
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot.proposals = vec![test_proposal(
        &format!("mutator/{identity}/chat-1"),
        ProposalStatus::Landed {
            canonical_oid: "a".repeat(40),
        },
    )];
    window.mutator.queue_manager_storage(&snapshot);
    let request = mem::take(&mut window.mutator.workers.manager_storage.queued);
    window.mutator.workers.manager_storage.in_flight = request;
    let (sender, receiver) = mpsc::sync_channel(1);
    window.mutator.workers.manager_storage.job.receiver = Some(receiver);
    sender
        .send(Err(anyhow::anyhow!("fixture storage failure")))
        .unwrap();
    let polled_at = seeddesk_core::clock::behaviour();
    window.mutator.poll_manager_storage();
    assert!(!window.mutator.workers.manager_storage.job.is_pending());
    assert_eq!(
        window.mutator.workers.manager_storage.queued.landings.len(),
        1
    );
    assert!(
        window.mutator.workers.manager_storage.next_attempt
            >= polled_at + MANAGER_STORAGE_RETRY_INTERVAL
    );
    assert!(window.mutator.chats[index].chat.merged.is_none());

    // A newer sidecar observation must survive a delayed successful reply.
    window
        .mutator
        .chat_store
        .write_chat_merged(identity, &"c".repeat(40))
        .unwrap();
    window.mutator.chats[index].chat.merged = Some("c".repeat(40));
    window.advance(MANAGER_STORAGE_RETRY_INTERVAL);
    window.finish_manager_storage();
    assert_eq!(
        window.mutator.chats[index].chat.merged,
        Some("c".repeat(40))
    );
    assert_eq!(
        window.mutator.chat_store.read_chat_merged(identity),
        Some("c".repeat(40))
    );
    assert!(window.mutator.workers.manager_storage.queued.is_empty());
}

/// Guards filling an agent's done mark solely from the Merge Manager reporting that exact commit
/// landed, since the manager retires proposals within hours and dead-host chats have no host left
/// to see it.
#[test]
fn a_landing_of_the_marked_commit_fills_an_agents_done_mark() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let identity = "00000000000000000000000000000053";
    let index = window.store_chat(identity);
    let marked = "c".repeat(40);
    let mark = crate::ChatDone::by_agent(1, false, &marked);
    let store = window.mutator.chat_store.clone();
    store.write_chat_done(identity, Some(&mark)).unwrap();
    window.mutator.chats[index].chat.done = Some(mark);

    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    let mut other = test_proposal(
        &format!("mutator/{identity}/chat-1"),
        ProposalStatus::Landed {
            canonical_oid: "a".repeat(40),
        },
    );
    other.commit_oid = "d".repeat(40);
    snapshot.proposals = vec![other];
    window.mutator.queue_manager_storage(&snapshot);
    window.finish_manager_storage();
    assert!(
        !window.mutator.chats[index]
            .chat
            .done
            .as_ref()
            .unwrap()
            .finished(),
        "a landing of another commit leaves the mark waiting"
    );
    assert!(!store.read_chat_done(identity).unwrap().finished());

    snapshot.proposals[0].commit_oid = marked;
    window.mutator.queue_manager_storage(&snapshot);
    window.finish_manager_storage();
    let filled = store
        .read_chat_done(identity)
        .expect("the mark stays, filled");
    assert!(filled.finished());
    assert_eq!(window.mutator.chats[index].chat.done, Some(filled));
    assert!(
        window
            .mutator
            .workers
            .manager_storage
            .queued
            .done_landings
            .is_empty(),
        "a filled mark is asked for no more"
    );
}

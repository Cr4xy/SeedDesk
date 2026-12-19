//! What the window lends to coordinator trees in the Test Worker Pool.

use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::landing_wait::{LandingWaitWire, Until, WaitedChat, WakeOn};
use crate::{ChildGateMode, ChildSetting};

const ROOT: &str = "0000000000000000000000000000c001";
const OTHER: &str = "0000000000000000000000000000c002";
const MIDDLE: &str = "0000000000000000000000000000c003";
const LEAF: &str = "0000000000000000000000000000c004";

fn window() -> HeadlessMutator {
    let mut window = HeadlessMutator::open();
    for chat in [ROOT, OTHER, MIDDLE, LEAF] {
        window.store_chat(chat);
    }
    child(&mut window, MIDDLE, ROOT, None);
    child(&mut window, LEAF, MIDDLE, None);
    window
}

fn index(window: &HeadlessMutator, chat: &str) -> usize {
    window.chat_index_of(chat)
}

fn waiting_for(chat: &str, coordinator: bool) -> LandingWaitWire {
    LandingWaitWire {
        coordinator,
        children: false,
        wake_on: WakeOn::All,
        until: Until::Landed,
        parked: true,
        chats: vec![WaitedChat::waiting(chat)],
    }
}

fn child(window: &mut HeadlessMutator, chat: &str, parent: &str, taken_over: Option<u64>) {
    let mut record = ChildSetting::new(parent, ChildGateMode::NoGates, true);
    record.start_automatically = false;
    record.taken_over = taken_over;
    window
        .mutator
        .chat_store
        .write_child_setting(chat, &record)
        .unwrap();
    let at = index(window, chat);
    window.mutator.chats[at].chat.child = Some(record);
}

fn choices(window: &mut HeadlessMutator, chat: &str, high: bool, side: bool) {
    let at = index(window, chat);
    window.mutator.chats[at].chat.high_priority = high;
    window.mutator.chats[at].chat.side_queue = side;
    window
        .mutator
        .chat_store
        .write_chat_high_priority(chat, high)
        .unwrap();
    window
        .mutator
        .chat_store
        .write_chat_side_queue(chat, side)
        .unwrap();
}

/// A chat's `standing.json` as Mutator publishes it: its queue under both
/// fields, for gates from branches older than the rename.
fn sandbox_standing(queue: &str, priority: serde_json::Value) -> serde_json::Value {
    let mut standing =
        serde_json::json!({"schema_version": 1, "queue": queue, "priority": priority});
    standing[seeddesk_workflow::sdscheduler_ipc::LEGACY_QUEUE_FIELD] = queue.into();
    standing
}

/// A prioritize update as Mutator sends it: its queue under both fields, for a
/// service still running from before the rename.
fn standing_update(id: u64, priority: serde_json::Value, queue: &str) -> serde_json::Value {
    let mut update = serde_json::json!({"id": id, "priority": priority, "queue": queue});
    update[seeddesk_workflow::sdscheduler_ipc::LEGACY_QUEUE_FIELD] = queue.into();
    update
}

fn publish(window: &mut HeadlessMutator) {
    window.mutator.publish_queue_places();
    window.settle_filesystem();
}

/// The standing the window publishes for `chat`, as its queue loans decide it
/// over the whole working list.
fn standing(window: &HeadlessMutator, chat: &str) -> crate::store::SchedulerChatStanding {
    let indices: Vec<usize> = (0..window.mutator.chats.len()).collect();
    let places: Vec<Option<u32>> = crate::frontend::navigation::working_list_places(
        window
            .mutator
            .chats
            .iter()
            .map(|entry| (entry.identity(), entry.chat.archived || entry.chat.deleting)),
    )
    .map(|(_, place)| place)
    .collect();
    window.mutator.queue_loans_for(&indices, &places)[index(window, chat)]
        .authority
        .clone()
        .unwrap()
}

#[test]
fn scheduler_publication_keeps_raw_receiver_and_ultimate_donor_together() {
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    choices(&mut window, OTHER, true, true);
    choices(&mut window, LEAF, false, true);
    let at = index(&window, OTHER);
    window.mutator.chats[at].shared.created_unix_ms = 12_345;
    window.mutator.chats[at].shared.landing_wait = Some(waiting_for(MIDDLE, false));
    publish(&mut window);
    let read_sandbox = |window: &HeadlessMutator, chat: &str| {
        serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(window.mutator.chat_store.sandbox_standing_path(chat)).unwrap(),
        )
        .unwrap()
    };
    // Gates read only the chat's sandbox standing; no whole standing record
    // is written beside the chat's log any more.
    for chat in [ROOT, OTHER, MIDDLE, LEAF] {
        assert!(!window
            .mutator
            .chat_store
            .scheduler_standing_path(chat)
            .exists());
    }
    let leaf = standing(&window, LEAF);
    assert_eq!(leaf.category, 2);
    assert_eq!(leaf.row, Some(3));
    // Coordinator trees inherit their root's queue (ROOT is on main), never the
    // child's ignored own side choice or an external wait donor's queue.
    assert_eq!(leaf.effective_queue(), "main");
    assert_eq!(leaf.priority, vec![0, 100, -2, -1, -3, -4]);
    let donor = leaf.effective.unwrap();
    assert_eq!((donor.category, donor.row), (0, Some(1)));
    assert_eq!(donor.origin.as_slice(), OTHER.as_bytes());
    assert_eq!(donor.arrived_unix_ms, Some(12_345));
    assert_eq!(
        read_sandbox(&window, LEAF),
        sandbox_standing("main", serde_json::json!([0, 100, -2, -1, -3, -4]))
    );
    let root = standing(&window, ROOT);
    assert_eq!(root.category, 2);
    assert_eq!(root.row, Some(0));
    assert_eq!(root.effective_queue(), "main");
    assert_eq!(root.priority, vec![0, 100, -2, -1]);
    assert_eq!(root.effective, leaf.effective);
    assert_eq!(
        read_sandbox(&window, ROOT),
        sandbox_standing("main", serde_json::json!([0, 100, -2, -1]))
    );
    let middle = standing(&window, MIDDLE);
    assert_eq!(middle.priority, vec![0, 100, -2, -1, -3]);
    assert_eq!(
        read_sandbox(&window, MIDDLE)["priority"],
        serde_json::json!([0, 100, -2, -1, -3])
    );
    // Removing the donation exposes the coordinator's own complete raw
    // tuple. Neither a synthetic row nor the donor's queue survives.
    window.mutator.chats[at].shared.landing_wait = None;
    publish(&mut window);
    let leaf = standing(&window, LEAF);
    let donor = leaf.effective.unwrap();
    assert_eq!((donor.category, donor.row), (2, Some(0)));
    assert_eq!(donor.origin.as_slice(), ROOT.as_bytes());
    assert_eq!(leaf.effective_queue(), "main");
    assert_eq!(leaf.priority, vec![0, 0, -1, -3, -4]);
    assert_eq!(
        read_sandbox(&window, LEAF),
        sandbox_standing("main", serde_json::json!([0, 0, -1, -3, -4]))
    );
    choices(&mut window, ROOT, false, true);
    publish(&mut window);
    assert_eq!(read_sandbox(&window, ROOT)["queue"], "side");
    assert_eq!(read_sandbox(&window, MIDDLE)["queue"], "side");
    assert_eq!(read_sandbox(&window, LEAF)["queue"], "side");
    // A gate from a branch older than the rename reads the queue from the older key.
    assert_eq!(
        read_sandbox(&window, LEAF)[seeddesk_workflow::sdscheduler_ipc::LEGACY_QUEUE_FIELD],
        "side"
    );
    assert_eq!(
        read_sandbox(&window, ROOT)["priority"],
        serde_json::json!([0, 0, -1])
    );
    assert_eq!(
        read_sandbox(&window, MIDDLE)["priority"],
        serde_json::json!([0, 0, -1, -3])
    );
    assert_eq!(
        read_sandbox(&window, LEAF)["priority"],
        serde_json::json!([0, 0, -1, -3, -4])
    );
}

#[test]
fn sync_sdscheduler_chat_standings_matches_chat_id_for_app_only_chats_and_pushes_tuples() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};
    seeddesk_test_seal::seal_test!();
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    let socket = seeddesk_workflow::sdscheduler_ipc::repo_socket_path(shared);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let received_updates: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let updates_srv = Arc::clone(&received_updates);
    let handle = std::thread::spawn(move || {
        loop {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 {
                // `is_listening` probes the socket without writing a request.
                continue;
            }
            let req: serde_json::Value = serde_json::from_str(&line).unwrap();
            let command = req
                .get("command")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let reply = match command {
                "status" => serde_json::json!({
                    "done": true,
                    "protocol_version": 1,
                    "features": ["priority_tuples"],
                    "slots": 4,
                    "draining": false,
                    "active": [{
                        "id": 11,
                        "worktree": "/home/user/projects/SeedDesk/.git/seeddesk/canonical",
                        "chat_id": LEAF,
                        "priority": [0, 0, -1],
                        "queue": "main"
                    }],
                    "waiting": [
                        {
                            "id": 12,
                            "worktree": format!("/tmp/worktrees/chat-9-{ROOT}/SeedDesk"),
                            "chat_id": ROOT,
                            "priority": [0, 0, -1],
                            "queue": "main"
                        },
                        {
                            "id": 13,
                            "worktree": format!("/tmp/worktrees/chat-9-{ROOT}/SeedDesk"),
                            "priority": [0, 0, -1],
                            "queue": "main"
                        }
                    ],
                    "queues": {},
                    "runs": [],
                    "machines": []
                }),
                "prioritize" => {
                    *updates_srv.lock().unwrap() = req["updates"].as_array().cloned().unwrap();
                    serde_json::json!({"done": true, "updated": 2})
                }
                _ => serde_json::json!({"done": true}),
            };
            stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
            if command == "prioritize" {
                break;
            }
        }
    });
    crate::frontend::navigation::sync_sdscheduler_chat_standings(
        shared,
        &[
            (LEAF.to_owned(), "side".to_owned(), vec![0, 100, -1, -3, -4]),
            (ROOT.to_owned(), "side".to_owned(), vec![0, 100, -1]),
        ],
    );
    handle.join().unwrap();
    let updates = received_updates.lock().unwrap();
    assert_eq!(updates.len(), 2);
    assert_eq!(
        updates[0],
        standing_update(11, serde_json::json!([0, 100, -1, -3, -4]), "side")
    );
    assert_eq!(
        updates[1],
        standing_update(12, serde_json::json!([0, 100, -1]), "side")
    );
}

/// Read the bytes the Python pool consumes, not the window's cached answer.
fn placement(window: &HeadlessMutator, chat: &str) -> Option<(u8, Option<u32>, bool, Option<u32>)> {
    let bytes = std::fs::read(window.mutator.chat_store.priority_path(chat)).unwrap();
    let loan = bytes.get(14..37)?;
    if loan[0] != b'L' {
        return None;
    }
    let digits =
        |range: std::ops::Range<usize>| std::str::from_utf8(&loan[range]).unwrap().parse().ok();
    Some((loan[1], digits(2..12), loan[12] == b'S', digits(13..23)))
}

#[test]
fn a_two_level_tree_queues_at_its_root_for_its_whole_life() {
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    // A child's own better class and different queue remain its choices,
    // while the tree queues in the ordinary root's main queue.
    choices(&mut window, MIDDLE, true, true);
    publish(&mut window);
    let store = &window.mutator.chat_store;
    for (chat, order) in [(ROOT, 0), (MIDDLE, 2), (LEAF, 3)] {
        assert_eq!(store.read_chat_queue_place(chat), Some(0));
        assert_eq!(
            placement(&window, chat),
            Some((b'C', Some(0), false, Some(order)))
        );
    }
    assert!(store.read_chat_high_priority(MIDDLE));
    assert!(store.read_chat_side_queue(MIDDLE));
    assert_eq!(store.read_chat_queue_place(OTHER), Some(1));
    assert_eq!(placement(&window, OTHER), None);
    assert!(window
        .mutator
        .chats
        .iter()
        .all(|entry| entry.shared.landing_wait.is_none()));
}

#[test]
fn a_priority_root_lends_its_class_and_side_queue_to_every_level() {
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    choices(&mut window, ROOT, true, true);
    publish(&mut window);
    for (chat, order) in [(ROOT, 0), (MIDDLE, 2), (LEAF, 3)] {
        assert_eq!(
            placement(&window, chat),
            Some((b'H', Some(0), true, Some(order)))
        );
    }
    let store = &window.mutator.chat_store;
    for chat in [MIDDLE, LEAF] {
        assert_eq!(
            store.read_chat_lent_class(chat),
            Some(CHAT_LENT_HIGH_PRIORITY_MARK)
        );
        assert!(!store.read_chat_high_priority(chat));
        assert!(!store.read_chat_side_queue(chat));
    }
    // A later press changes the next published placement, without touching
    // any child's choices.
    choices(&mut window, ROOT, false, false);
    publish(&mut window);
    assert_eq!(
        placement(&window, LEAF),
        Some((b'C', Some(0), false, Some(3)))
    );
}

#[test]
fn taking_over_a_child_cuts_its_link_and_its_descendants_follow_it() {
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    choices(&mut window, ROOT, true, false);
    choices(&mut window, MIDDLE, false, true);
    publish(&mut window);
    assert_eq!(
        placement(&window, LEAF),
        Some((b'H', Some(0), false, Some(3)))
    );
    child(&mut window, MIDDLE, ROOT, Some(100));
    publish(&mut window);
    assert_eq!(placement(&window, ROOT), None);
    for (chat, order) in [(MIDDLE, 2), (LEAF, 3)] {
        assert_eq!(
            placement(&window, chat),
            Some((b'C', Some(2), true, Some(order)))
        );
        assert_eq!(
            window.mutator.chat_store.read_chat_queue_place(chat),
            Some(2)
        );
    }
    // Removing the remaining child record clears the loan whole.
    let at = index(&window, LEAF);
    window.mutator.chats[at].chat.child = None;
    publish(&mut window);
    assert_eq!(placement(&window, MIDDLE), None);
    assert_eq!(placement(&window, LEAF), None);
    assert_eq!(
        window.mutator.chat_store.read_chat_queue_place(LEAF),
        Some(3)
    );
    assert_eq!(window.mutator.chat_store.read_chat_lent_class(LEAF), None);
}

#[test]
fn the_persons_order_within_a_tree_is_published_beside_its_shared_row() {
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    publish(&mut window);
    let from = index(&window, LEAF);
    let to = index(&window, MIDDLE);
    window
        .mutator
        .rearrange_chats(|chats| move_range_in_list(chats, from, 1, to));
    publish(&mut window);
    assert_eq!(
        placement(&window, LEAF),
        Some((b'C', Some(0), false, Some(2)))
    );
    assert_eq!(
        placement(&window, MIDDLE),
        Some((b'C', Some(0), false, Some(3)))
    );
}

#[test]
fn a_wait_for_any_member_lends_to_the_whole_tree_through_the_existing_rule() {
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    choices(&mut window, OTHER, true, true);
    let at = index(&window, OTHER);
    window.mutator.chats[at].shared.landing_wait = Some(waiting_for(LEAF, false));
    publish(&mut window);
    for (chat, order) in [(ROOT, 0), (MIDDLE, 2), (LEAF, 3)] {
        assert_eq!(
            placement(&window, chat),
            Some((b'H', Some(0), false, Some(order)))
        );
    }
    // Wait lending still preserves the borrower's queue; the tree's root
    // determines that queue. Ending the wait removes only its loan.
    window.mutator.chats[at].shared.landing_wait = None;
    publish(&mut window);
    assert_eq!(
        placement(&window, LEAF),
        Some((b'C', Some(0), false, Some(3)))
    );
}

#[test]
fn malformed_cycles_and_missing_parents_lend_no_invented_root() {
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    child(&mut window, ROOT, LEAF, None);
    publish(&mut window);
    for (chat, order) in [(ROOT, 0), (MIDDLE, 2), (LEAF, 3)] {
        assert_eq!(placement(&window, chat), None);
        assert_eq!(
            window.mutator.chat_store.read_chat_queue_place(chat),
            Some(order)
        );
    }
    child(&mut window, LEAF, "ffffffffffffffffffffffffffffffff", None);
    publish(&mut window);
    // The observed leaf is now the root of the remaining chain.
    for (chat, order) in [(ROOT, 0), (MIDDLE, 2), (LEAF, 3)] {
        assert_eq!(
            placement(&window, chat),
            Some((b'C', Some(3), false, Some(order)))
        );
    }
}

#[test]
fn publication_acknowledges_each_entry_and_waits_for_success() {
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    window.settle_filesystem();
    let executor = window.take_disk_queue();
    let broken = window.mutator.chat_store.priority_path(OTHER);
    if broken.exists() {
        std::fs::remove_file(&broken).unwrap();
    }
    std::fs::create_dir(&broken).unwrap();
    window.mutator.publish_queue_places();
    let first = executor.execute_next().unwrap();
    // Admission is not acknowledgement. The outstanding key coalesces calls.
    window.mutator.publish_queue_places();
    assert!(executor.execute_next().is_none());
    executor.deliver(first);
    window.mutator.poll_filesystem();
    assert_eq!(
        window.mutator.chat_store.read_chat_queue_place(ROOT),
        Some(0)
    );
    assert!(window
        .mutator
        .notice
        .as_deref()
        .unwrap()
        .contains("Test Worker Pool"));
    std::fs::remove_dir(&broken).unwrap();
    window.advance(Duration::from_secs(120));
    window.mutator.publish_queue_places();
    assert!(executor.execute_next().is_none()); // A permanent refusal is shown once.
    choices(&mut window, OTHER, true, true); // A changed mark retries immediately.
    window.mutator.publish_queue_places();
    step_disk(&mut window, &executor);
    assert_eq!(
        window.mutator.chat_store.read_chat_queue_place(OTHER),
        Some(1)
    );
    assert!(window.mutator.chat_store.read_chat_high_priority(OTHER));
    assert!(window.mutator.chat_store.read_chat_side_queue(OTHER));
    let bytes = std::fs::read(window.mutator.chat_store.priority_path(ROOT)).unwrap();
    window.mutator.publish_queue_places();
    assert!(executor.execute_next().is_none());
    assert_eq!(
        std::fs::read(window.mutator.chat_store.priority_path(ROOT)).unwrap(),
        bytes
    );
}

#[test]
fn publication_retries_only_failed_entries_on_the_bounded_clock() {
    use crate::frontend::metadata_publication::{
        PublicationBook, PublicationKind as K, PublicationValue as V,
    };
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let mut book = PublicationBook::default();
    let value = V::Queue(
        crate::wait_graph::QueueLoan {
            place: Some(0),
            ..Default::default()
        },
        false,
        false,
        false,
    );
    let newer = V::Queue(
        crate::wait_graph::QueueLoan {
            place: Some(1),
            ..Default::default()
        },
        true,
        true,
        false,
    );
    let mut now = seeddesk_core::clock::behaviour();
    let desired = || {
        vec![
            (ROOT.to_owned(), value.clone()),
            (OTHER.to_owned(), value.clone()),
        ]
    };
    assert_eq!(book.due(K::Queue, desired(), now).len(), 2);
    book.settle(K::Queue, OTHER, value.clone(), Ok(()), now, false);
    let mut notices = 0;
    for wait in [1, 2, 4, 8, 16, 30, 30, 30] {
        let failure = Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
        notices += usize::from(
            book.settle(K::Queue, ROOT, value.clone(), failure, now, false)
                .is_some(),
        );
        window.advance(Duration::from_secs(wait) - Duration::from_millis(1));
        now = seeddesk_core::clock::behaviour();
        assert!(book.due(K::Queue, desired(), now).is_empty());
        window.advance(Duration::from_millis(1));
        now = seeddesk_core::clock::behaviour();
        assert_eq!(
            book.due(K::Queue, desired(), now),
            vec![(ROOT.to_owned(), value.clone())]
        );
    }
    assert_eq!(notices, 1);
    let permanent = book
        .settle(
            K::Queue,
            ROOT,
            value.clone(),
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into()),
            now,
            false,
        )
        .unwrap();
    assert!(
        !permanent.1,
        "a permanent refusal replaces an earlier retrying notice"
    );
    assert!(book
        .settle(
            K::Queue,
            ROOT,
            value.clone(),
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into()),
            now,
            false
        )
        .is_none());
    assert!(book.due(K::Queue, desired(), now).is_empty());
    // An old success acknowledges its actual tuple, not the newer desire.
    assert_eq!(
        book.due(K::Queue, vec![(ROOT.to_owned(), newer.clone())], now)
            .len(),
        1
    );
    book.settle(K::Queue, ROOT, value.clone(), Ok(()), now, false);
    assert_eq!(
        book.due(K::Queue, vec![(ROOT.to_owned(), newer.clone())], now),
        vec![(ROOT.to_owned(), newer.clone())]
    );
    book.settle(K::Queue, ROOT, newer.clone(), Ok(()), now, false);
    assert!(book.unchanged(K::Queue, [(ROOT, newer.clone())], now));
    assert!(!book.unchanged(K::Queue, [(ROOT, value)], now));
    assert!(!book.unchanged(
        K::Queue,
        [(ROOT, newer.clone()), (OTHER, newer.clone())],
        now
    ));
    assert!(!book.unchanged(K::Queue, [], now));
    assert!(book
        .due(K::Queue, vec![(ROOT.to_owned(), newer.clone())], now)
        .is_empty());
    book.due(K::Queue, Vec::new(), now);
    assert_eq!(
        book.due(K::Queue, vec![(ROOT.to_owned(), newer)], now)
            .len(),
        1
    );
}

#[test]
fn publication_capacity_recovers_and_deletion_does_not_recreate_priority_bytes() {
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    window.settle_filesystem();
    let executor = window.take_disk_queue();
    fill_filesystem_queue(&mut window, "hold");
    window.mutator.publish_queue_places();
    for _ in 0..128 {
        executor.deliver(executor.execute_next().unwrap());
    }
    window.mutator.poll_filesystem();
    window.mutator.publish_queue_places();
    assert!(executor.execute_next().is_none());
    let at = index(&window, OTHER);
    window.mutator.chats[at].chat.deleting = true;
    let deleted = window.mutator.chat_store.priority_path(OTHER);
    if deleted.exists() {
        std::fs::remove_file(&deleted).unwrap();
    }
    window.mutator.publish_queue_places();
    step_disk(&mut window, &executor);
    assert!(!deleted.exists());
    window.advance(Duration::from_secs(1));
    window.mutator.publish_queue_places();
    step_disk(&mut window, &executor);
    assert_eq!(
        window.mutator.chat_store.read_chat_queue_place(ROOT),
        Some(0)
    );
    assert!(!deleted.exists());
    window.mutator.publish_queue_places();
    assert!(executor.execute_next().is_none());
}

#[test]
fn publication_notices_replace_retry_promises_and_strip_admission_instructions() {
    use crate::frontend::metadata_publication::{PublicationKind as K, PublicationValue as V};
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    let value = V::Repair(false, Some(0), false, false, false);
    window.mutator.scheduler_publications.due(
        K::Repair,
        vec![(ROOT.into(), value.clone())],
        seeddesk_core::clock::behaviour(),
    );
    for _ in 0..6 {
        window.mutator.finish_metadata_publication(
            K::Repair,
            vec![(
                ROOT.into(),
                value.clone(),
                Err(anyhow::anyhow!(
                    "Mutator is still saving earlier changes. {}",
                    crate::frontend::filesystem::ADMISSION_RETRY_INSTRUCTION
                )),
            )],
            true,
        );
    }
    let notice = window.mutator.notice.as_deref().unwrap();
    assert!(notice.contains("It keeps trying."));
    assert!(!notice.contains("try again"));
    assert!(!notice.contains(".."));
    window.mutator.finish_metadata_publication(
        K::Repair,
        vec![(
            ROOT.into(),
            value,
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into()),
        )],
        false,
    );
    let notice = window.mutator.notice.as_deref().unwrap();
    assert!(notice.contains("Change its queue choice to try again."));
    assert!(!notice.contains("It keeps trying."));
}

#[test]
fn unchanged_publication_failures_wait_without_rebuilding_the_desire() {
    use crate::frontend::metadata_publication::{
        PublicationBook, PublicationKind as K, PublicationValue as V,
    };
    seeddesk_test_seal::seal_test!();
    let mut book = PublicationBook::default();
    let now = seeddesk_core::clock::behaviour();
    let value = V::Repair(false, Some(0), false, false, false);
    let newer = V::Repair(true, Some(0), false, false, false);
    book.due(K::Repair, vec![(ROOT.into(), value.clone())], now);
    book.settle(
        K::Repair,
        ROOT,
        value.clone(),
        Err(std::io::Error::from_raw_os_error(libc::ENOSPC).into()),
        now,
        false,
    );
    assert!(book.unchanged(K::Repair, [(ROOT, value.clone())], now));
    assert!(book.unchanged(
        K::Repair,
        [(ROOT, value.clone())],
        now + Duration::from_millis(999)
    ));
    assert!(!book.unchanged(
        K::Repair,
        [(ROOT, value.clone())],
        now + Duration::from_secs(1)
    ));
    assert!(!book.unchanged(K::Repair, [(ROOT, newer.clone())], now));
    book.settle(
        K::Repair,
        ROOT,
        value.clone(),
        Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into()),
        now,
        false,
    );
    assert!(book.unchanged(K::Repair, [(ROOT, value)], now + Duration::from_secs(3600)));
    assert!(!book.unchanged(K::Repair, [(ROOT, newer.clone())], now));
    assert_eq!(
        book.due(K::Repair, vec![(ROOT.into(), newer.clone())], now),
        [(ROOT.into(), newer)]
    );
}

#[test]
fn a_coordinator_message_wait_ignores_manager_outcomes_and_preserves_ring_wakes() {
    use seeddesk_workflow::merge_manager_protocol::ProposalStatus;
    seeddesk_test_seal::seal_test!();
    let mut window = window();
    let child = index(&window, MIDDLE);
    let parent = index(&window, ROOT);
    window.mutator.chats[child].shared.landing_wait = Some(waiting_for(ROOT, true));
    window.report_merge_manager_holding(vec![crate::tests_prelude::test_proposal(
        &format!("mutator/{ROOT}/chat-3"),
        ProposalStatus::Landed {
            canonical_oid: "d".repeat(40),
        },
    )]);
    let snapshot = window
        .mutator
        .merge_manager_model
        .snapshot
        .as_deref()
        .unwrap();
    let records = window
        .mutator
        .waited_chat_records(&window.mutator.chats[child], snapshot);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].chat, ROOT);
    assert!(
        records[0].landed_oid.is_none()
            && !records[0].pending
            && !records[0].done
            && records[0].stopped.is_none()
    );
    // A parent that waits for this child's unfinished work closes a real ring,
    // even when the manager retains a historical landing of the parent.
    window.mutator.chats[parent].shared.landing_wait = Some(LandingWaitWire {
        coordinator: false,
        children: true,
        parked: true,
        wake_on: WakeOn::Any,
        until: Until::Landed,
        chats: vec![WaitedChat::waiting(MIDDLE)],
    });
    let graph = window.mutator.wait_graph();
    window.mutator.waiting_rings.follow(&graph, |_| false);
    let snapshot = window
        .mutator
        .merge_manager_model
        .snapshot
        .as_deref()
        .unwrap();
    let records = window
        .mutator
        .waited_chat_records(&window.mutator.chats[child], snapshot);
    assert!(records[0]
        .stopped
        .as_deref()
        .unwrap()
        .starts_with(crate::wait_graph::RING_REASON));
}

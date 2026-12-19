//! A sidebar of chat rows in every state a row can show at once, kept as a
//! picture so the row's design can be looked at as a whole.

use super::*;
use crate::frontend::chat_state::{project_authoritative_gate_progress, ObservedGate};
use crate::frontend::headless::HeadlessMutator;
use crate::{CoordinatorSetter, CoordinatorSetting, MIN_SIDEBAR_WIDTH};

const WORKING: &str = "0000000000000000000000000000b001";
const READY: &str = "0000000000000000000000000000b002";
const PRIORITY: &str = "0000000000000000000000000000b003";
const CARD: &str = "0000000000000000000000000000b004";
const PREVIEW: &str = "0000000000000000000000000000b005";
const EXCUSED: &str = "0000000000000000000000000000b006";
const CONFLICT: &str = "0000000000000000000000000000b007";
const FOCUSED: &str = "0000000000000000000000000000b008";
const MIXED: &str = "0000000000000000000000000000b009";
const FRESH: &str = "0000000000000000000000000000b00a";

fn index_of(headless: &HeadlessMutator, identity: &str) -> usize {
    headless
        .mutator
        .chats
        .iter()
        .position(|entry| entry.identity() == identity)
        .expect("the window lists the chat")
}

fn spend(headless: &mut HeadlessMutator, identity: &str, usd: f64, bytes: u64) {
    let index = index_of(headless, identity);
    let entry = &mut headless.mutator.chats[index];
    entry.chat.absorb_sidebar_spend(&crate::ChatSpend {
        claude_usd: usd,
        codex_usd: BTreeMap::new(),
    });
    entry.shared.storage.record(
        crate::ChatStorageReading {
            phase: seeddesk_workflow::worktree_storage::peaks::StoragePhase::Workspace,
            allocated_bytes: bytes,
            worktree_allocated_bytes: bytes,
            filesystem_allocated_bytes: BTreeMap::new(),
            worktree_filesystem_device: 0,
            worktree_directory_inode: 0,
            worktree_directory_ctime: 0,
            worktree_directory_ctime_nsec: 0,
        },
        seeddesk_core::clock::behaviour(),
    );
}

fn running_gate(headless: &mut HeadlessMutator, identity: &str, observed: ObservedGate) {
    let index = index_of(headless, identity);
    headless.attach_host(index);
    let entry = &mut headless.mutator.chats[index];
    project_authoritative_gate_progress(
        &mut entry.shared.authoritative_gate_progress,
        ObservedGate {
            running: true,
            elapsed_millis: Some(95_000),
            ..observed
        },
        seeddesk_core::clock::behaviour(),
    );
}

pub(super) fn gallery() -> HeadlessMutator {
    let mut headless = HeadlessMutator::open();
    let store = headless.mutator.chat_store.clone();
    store
        .write_coordinator_setting(
            WORKING,
            &CoordinatorSetting {
                enabled: true,
                inherit_subagent_limits: false,
                allowed: BTreeSet::from(["mixed".to_owned()]),
                set_by: CoordinatorSetter::Person,
            },
        )
        .unwrap();
    store.write_chat_auto_merge(READY, true).unwrap();
    for (identity, title) in [
        (WORKING, "Redesign the chat rows"),
        (READY, "Fix the tray icon order"),
        (PRIORITY, "Soak test on the new kernel"),
        (CARD, "Explore the VM lab boot path"),
        (PREVIEW, "Make menus open faster"),
        (EXCUSED, "Idea: a calmer attention sign"),
        (CONFLICT, "Port the clipboard to the shared crate"),
        (FOCUSED, "Profile the transcript scroller"),
        (MIXED, "Compare three takes on drag and drop"),
        (FRESH, "New chat"),
    ] {
        let index = if identity == MIXED {
            headless.store_mixed_chat(identity)
        } else {
            headless.store_chat(identity)
        };
        headless.mutator.chats[index].chat.custom_name = Some(title.to_owned());
    }

    let branch = |identity: &str| format!("mutator/{identity}/chat-1");
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot.proposals = vec![
        test_proposal(&branch(READY), ProposalStatus::Queued),
        test_proposal(
            &branch(CARD),
            ProposalStatus::Integrated {
                integration_oid: "b".repeat(40),
            },
        ),
        test_proposal(
            &branch(CONFLICT),
            ProposalStatus::Conflict {
                repositories: Vec::new(),
                operation_id: "11111111-2222-4333-8444-555555555555".to_owned(),
                integration_oid: "a".repeat(40),
                notice: None,
            },
        ),
    ];
    headless.mutator.merge_manager_model.snapshot = Some(Arc::new(snapshot));

    running_gate(
        &mut headless,
        WORKING,
        ObservedGate {
            authoritative: true,
            ..ObservedGate::default()
        },
    );
    {
        let index = index_of(&headless, WORKING);
        headless.mutator.chats[index].chat.status = ChatStatus::Streaming;
    }
    spend(&mut headless, WORKING, 12.48, 21_400_000_000);

    {
        let index = index_of(&headless, READY);
        headless.attach_host(index);
        headless.mutator.chats[index].chat.status = ChatStatus::Ready;
        headless.mutator.chats[index].chat.completed_turns = 3;
    }
    spend(&mut headless, READY, 3.10, 9_800_000_000);

    {
        let index = index_of(&headless, PRIORITY);
        headless.attach_host(index);
        let entry = &mut headless.mutator.chats[index];
        entry.chat.high_priority = true;
        entry.chat.side_queue = true;
        entry.chat.status = ChatStatus::Waiting;
        entry.shared.vm = Some(VmStatusWire {
            phase: "ready".to_owned(),
            detail: None,
            revision_oid: None,
            incarnation: None,
            accepted: false,
            profile: None,
            grant_available: false,
            release_available: true,
            failure: None,
            archived: false,
        });
    }
    spend(&mut headless, PRIORITY, 41.75, 38_200_000_000);

    {
        let index = index_of(&headless, CARD);
        headless.mutator.chats[index].shared.pending_soak = Some(test_soak_consent_wire());
    }
    spend(&mut headless, CARD, 0.004, 640_000_000);

    {
        let index = index_of(&headless, PREVIEW);
        headless.mutator.chats[index].chat.merged = Some("1".repeat(40));
    }
    spend(&mut headless, PREVIEW, 7.02, 14_100_000_000);

    {
        let index = index_of(&headless, EXCUSED);
        headless.mutator.chats[index].chat.excuse = Some(ChatExcuse::Forever);
        headless.mutator.chats[index].chat.merged = Some("2".repeat(40));
    }

    {
        let index = index_of(&headless, CONFLICT);
        headless.attach_host(index);
        headless.mutator.chats[index].chat.status = ChatStatus::Failed("gone".to_owned());
    }
    spend(&mut headless, CONFLICT, 18.30, 26_000_000_000);

    running_gate(
        &mut headless,
        FOCUSED,
        ObservedGate {
            diagnostic: Some(RunningDiagnosticWire::FocusedCommand),
            ..ObservedGate::default()
        },
    );
    spend(&mut headless, FOCUSED, 1.50, 2_300_000_000);

    headless.settle_filesystem();
    headless.resize(INITIAL_WIDTH, 900);
    headless.draw();
    headless
}

#[test]
fn every_state_a_chat_row_reports_at_once() {
    seeddesk_test_seal::seal_test!();
    let mut headless = gallery();
    headless.keep_frame("default sidebar");
    headless.mutator.set_sidebar_width(MIN_SIDEBAR_WIDTH);
    headless.keep_frame("narrowest sidebar");
    headless.mutator.set_sidebar_width(360);
    headless.keep_frame("wide sidebar");
    headless.set_scale(2.0);
    headless.keep_frame("wide sidebar at twice the scale");
}

fn row_point(headless: &HeadlessMutator, identity: &str) -> (f64, f64) {
    let index = index_of(headless, identity);
    let top = headless
        .mutator
        .chat_row_top(index)
        .expect("the row is on screen");
    (
        f64::from(SIDEBAR_PADDING + 60),
        f64::from(top + chat_row_height() / 2),
    )
}

fn rest(headless: &mut HeadlessMutator, by: Duration) {
    headless.advance(by);
    headless.mutator.dwell_on_chat_row();
}

fn card_texts(headless: &HeadlessMutator, identity: &str) -> Vec<String> {
    let index = index_of(headless, identity);
    let mutator = &headless.mutator;
    let entry = &mutator.chats[index];
    let merge = crate::ChatMergeIndicator::for_chat(
        mutator.merge_manager_model.snapshot.as_deref(),
        entry.identity(),
        entry.chat.merged.is_some(),
        crate::chat_change_is_running(entry, mutator.running_generation()),
    );
    let leading = crate::chat_leading_indicator(
        entry.awaits_person_card(),
        mutator.archive_open,
        entry.chat.archived,
        entry.workspace_is_unreclaimed(),
        entry.candidate_advisory().is_some(),
        entry.chat.excuse.is_some(),
    );
    let tree_spends = crate::tree_spends(&mutator.chats);
    crate::chat_row_facts(
        entry,
        tree_spends.get(&index),
        merge,
        leading,
        now_unix_ms(),
        None,
    )
    .into_iter()
    .map(|fact| fact.text)
    .collect()
}

#[test]
fn a_rows_card_says_in_words_everything_its_signs_say() {
    seeddesk_test_seal::seal_test!();
    let headless = gallery();
    let working = card_texts(&headless, WORKING);
    for expected in [
        "Coordinator: it starts and steers chats of its own",
        "Its gate is running",
        "19.9 GB on disk",
        "An estimated $12.48 spent so far",
    ] {
        assert!(
            working.iter().any(|text| text == expected),
            "{expected:?} is missing from {working:?}"
        );
    }
    let index = index_of(&headless, WORKING);
    assert!(
        working.contains(&headless.mutator.chats[index].chat.agent.full_label()),
        "the card names the model in full: {working:?}"
    );
    let priority = card_texts(&headless, PRIORITY);
    for expected in [
        "Priority chat: its gates, tests and guests start first",
        "Side queue: about half of the test workers",
        "It holds a VM lab you granted",
        "41.75",
    ] {
        assert!(
            priority.iter().any(|text| text.contains(expected)),
            "{expected:?} is missing from {priority:?}"
        );
    }
    let card = card_texts(&headless, CARD);
    assert_eq!(
        card[0], "A card in this chat is waiting for your press",
        "what asks for the reader comes first: {card:?}"
    );
    assert!(card
        .iter()
        .any(|text| text == "Merged by the Merge Manager, not landed yet"));
    assert!(card
        .iter()
        .any(|text| text == "An estimated <$0.01 spent so far"));
    let ready = card_texts(&headless, READY);
    assert!(ready
        .iter()
        .any(|text| text == "Queued with the Merge Manager"));
    assert!(ready
        .iter()
        .any(|text| text == "Auto merge: its accepted work is merged without a press"));
    assert!(card_texts(&headless, CONFLICT)
        .iter()
        .any(|text| text.starts_with("Conflict:")));
    assert!(card_texts(&headless, EXCUSED)
        .iter()
        .any(|text| text == "Not counted as waiting for you"));
    assert!(card_texts(&headless, FOCUSED)
        .iter()
        .any(|text| text == "A focused command is running for it"));
}

#[test]
fn a_resting_pointer_raises_the_rows_card_and_a_press_puts_it_away() {
    seeddesk_test_seal::seal_test!();
    let mut headless = gallery();
    let point = row_point(&headless, WORKING);
    headless.point_at(point);
    rest(&mut headless, Duration::ZERO);
    rest(
        &mut headless,
        crate::CHAT_ROW_CARD_DELAY - Duration::from_millis(1),
    );
    assert_eq!(
        headless.mutator.shown_chat_row_card(),
        None,
        "a pointer passing over a row raises nothing"
    );
    rest(&mut headless, Duration::from_millis(1));
    let (index, row) = headless
        .mutator
        .shown_chat_row_card()
        .expect("a pointer resting on a row raises its card");
    assert_eq!(headless.mutator.chats[index].identity(), WORKING);
    assert_eq!(Some(row.y), headless.mutator.chat_row_top(index));
    headless.keep_frame("card of a working coordinator");
    let frame = headless.window_frame();
    let sidebar = headless.mutator.sidebar_width;
    let beside = Area {
        x: sidebar + 4,
        y: row.y - 60,
        width: 360,
        height: row.height + 120,
    };
    assert!(
        frame.count_color(Some(beside), crate::chat_menu_fill_color(), 0) > 1_000,
        "the card stands beside the sidebar, level with its row"
    );
    assert!(
        frame.count_color(Some(beside), crate::chat_coordinator_color(), 0) > 0,
        "the card shows the row's own glyph beside its words"
    );

    let other = row_point(&headless, PRIORITY);
    headless.point_at(other);
    rest(&mut headless, Duration::ZERO);
    assert_eq!(headless.mutator.shown_chat_row_card(), None);
    rest(&mut headless, crate::CHAT_ROW_CARD_DELAY);
    let (index, _) = headless
        .mutator
        .shown_chat_row_card()
        .expect("the second row's card stands");
    assert_eq!(headless.mutator.chats[index].identity(), PRIORITY);
    headless.keep_frame("card of a high priority chat in the side queue");

    // A press chooses the chat, and the card stays away while the pointer
    // stays on the row.
    headless.click(other);
    rest(&mut headless, crate::CHAT_ROW_CARD_DELAY * 3);
    assert_eq!(headless.mutator.shown_chat_row_card(), None);
    headless.keep_frame("a pressed row raises no card");

    headless.point_at(point);
    rest(&mut headless, Duration::ZERO);
    rest(&mut headless, crate::CHAT_ROW_CARD_DELAY);
    assert!(headless.mutator.shown_chat_row_card().is_some());
    headless.point_at((f64::from(INITIAL_WIDTH) - 40.0, 500.0));
    rest(&mut headless, crate::CHAT_ROW_CARD_DELAY);
    assert_eq!(headless.mutator.shown_chat_row_card(), None);
}

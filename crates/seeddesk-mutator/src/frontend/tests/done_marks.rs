//! Tests for `crate::done`: row flag (sharing the gate-mark slot), card attribution, row menu
//! toggle, agent `mark_done` tool, and clearing on the next message.

use super::hosted::{await_message_taken, chat_with_an_open_worktree, codex_answer, projection};
use super::hosted_coordinators::call;
use super::*;
use crate::done::DoneBy;
use crate::frontend::headless::HeadlessMutator;
use crate::{
    chat_gate_glyph, chat_row_facts, ChatDone, ChatFact, ChatFactSign, ChatGlyph,
    ChatLeadingIndicator,
};

/// How far the session's clock moves between two of the window's turns
/// while a test waits for the store or a host.
const STEP: Duration = Duration::from_millis(250);

fn row_point(window: &HeadlessMutator, row: usize) -> (f64, f64) {
    (
        f64::from(window.mutator.sidebar_width / 2),
        f64::from(
            chat_list_row_top(
                row,
                window.mutator.sidebar_first_visible,
                window.mutator.settings.maintainer_mode,
            ) + chat_row_height() / 2,
        ),
    )
}

fn take_menu_item(window: &mut HeadlessMutator, item: ChatMenuItem) {
    window.secondary_click(row_point(window, 0));
    let menu = window
        .mutator
        .chat_menu
        .clone()
        .expect("a secondary press on a chat row opens its menu");
    let area = chat_menu_layout(&menu, window.mutator.width, window.mutator.height)
        .area_of(item)
        .unwrap_or_else(|| panic!("the menu offers {item:?}: {:?}", menu.items));
    window.click_area(area);
    window.settle_filesystem();
    assert!(window.mutator.chat_menu.is_none());
}

fn gate_fact(window: &HeadlessMutator, index: usize) -> Option<ChatFact> {
    let entry = &window.mutator.chats[index];
    let gate = chat_gate_glyph(entry)?;
    chat_row_facts(
        entry,
        None,
        None,
        ChatLeadingIndicator::Status,
        crate::now_unix_ms(),
        None,
    )
    .into_iter()
    .find(|fact| fact.sign == ChatFactSign::Glyph(gate))
}

/// Exercise the window's reservation policy on its recorded destination,
/// independently of asynchronous capacity and allocated-size scans.
fn growth_reservation(window: &HeadlessMutator, index: usize) -> u64 {
    let storage = window.mutator.chats[index]
        .shared
        .directory
        .parent()
        .unwrap()
        .to_path_buf();
    let mut locations = vec![crate::WorktreeStorageLocation {
        base: storage.parent().unwrap().to_path_buf(),
        storage,
        is_default: true,
        placement_candidate: true,
        filesystem_device: None,
        available_bytes: Some(100 * 1024 * 1024 * 1024),
        growth_reservation_bytes: 0,
        shared_growth_reservation_bytes: 0,
        projected_available_bytes: None,
        unavailable_reason: None,
        unsafe_base: None,
    }];
    let projections = crate::workspace::stored_worktree_growth_projections(
        &window.mutator.chat_store,
        &locations,
    )
    .unwrap();
    crate::workspace::apply_worktree_growth_reservations(&mut locations, projections);
    locations[0].growth_reservation_bytes
}

/// The person marks a chat done from its row menu and takes the mark back;
/// a mark its host writes is taken up in the window, hollow while the work
/// it names has still to land, and the card says who said so.
#[test]
fn the_row_menu_marks_a_chat_done_and_the_flag_says_who_said_so() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut window = HeadlessMutator::open_in(temporary, repository);
    let identity = "00000000000000000000000000000d07";
    let chat = window.store_chat(identity);
    window.mutator.select_chat(chat);
    window.focus();
    let store = window.mutator.chat_store.clone();
    assert_eq!(chat_gate_glyph(&window.mutator.chats[chat]), None);

    assert_eq!(growth_reservation(&window, chat), 20 * 1024 * 1024 * 1024);
    take_menu_item(&mut window, ChatMenuItem::Done(true));
    assert_eq!(growth_reservation(&window, chat), 0);
    let done = store
        .read_chat_done(identity)
        .expect("Mark done stores the person's mark");
    assert_eq!(done.by, DoneBy::Person);
    assert!(done.finished(), "the person's own word is filled at once");
    assert_eq!(window.mutator.chats[chat].chat.done.as_ref(), Some(&done));
    assert_eq!(
        chat_gate_glyph(&window.mutator.chats[chat]),
        Some(ChatGlyph::Done { landed: true })
    );
    let fact = gate_fact(&window, chat).expect("the card names the flag");
    assert!(
        fact.text.starts_with("Done: you marked it finished"),
        "{}",
        fact.text
    );

    take_menu_item(&mut window, ChatMenuItem::Done(false));
    assert_eq!(store.read_chat_done(identity), None);
    assert_eq!(window.mutator.chats[chat].chat.done, None);
    assert_eq!(growth_reservation(&window, chat), 20 * 1024 * 1024 * 1024);
    assert_eq!(chat_gate_glyph(&window.mutator.chats[chat]), None);

    let mark = ChatDone::by_agent(crate::now_unix_ms(), false, &"c".repeat(40));
    store.write_chat_done(identity, Some(&mark)).unwrap();
    window.run_until_time_passes("the window to take up the agent's mark", STEP, |window| {
        window.mutator.chats[chat].chat.done.is_some()
    });
    assert_eq!(window.mutator.chats[chat].chat.done.as_ref(), Some(&mark));
    assert_eq!(growth_reservation(&window, chat), 0);
    assert_eq!(
        chat_gate_glyph(&window.mutator.chats[chat]),
        Some(ChatGlyph::Done { landed: false }),
        "an agent's mark is hollow while its work has still to land"
    );
    let fact = gate_fact(&window, chat).unwrap();
    assert!(
        fact.text
            .starts_with("Done once its work lands: its agent says the task is finished"),
        "{}",
        fact.text
    );
    // The menu offers the way back from any mark.
    take_menu_item(&mut window, ChatMenuItem::Done(false));
    assert_eq!(store.read_chat_done(identity), None);
}

/// Uses the real `mark_done` tool: host refuses uncommitted worktree changes, stores a commit-bound
/// hollow mark until landed, and clears it on the next delivered message.
#[test]
fn an_agent_marks_its_chat_done_and_the_next_message_takes_the_mark_away() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_hosted(temporary, repository);
    headless.report_idle_merge_manager();
    let (index, identity) = chat_with_an_open_worktree(&mut headless);
    let store = headless.mutator.chat_store.clone();
    let worktree = headless.mutator.chats[index].shared.worktree.clone();

    seeddesk_atomic_file::write(worktree.join("unfinished.txt"), "work in progress\n").unwrap();
    let refused = mark_done(&mut headless, &identity);
    assert_eq!(refused["is_error"], true, "{refused}");
    assert!(
        refused["text"][0]
            .as_str()
            .is_some_and(|text| text.contains("uncommitted changes")),
        "{refused}"
    );
    assert_eq!(store.read_chat_done(&identity), None);

    run_git(&worktree, &["add", "unfinished.txt"]);
    run_git(&worktree, &["commit", "-q", "-m", "The chat's work."]);
    let head = test_git_stdout(&worktree, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_owned();
    let marked = mark_done(&mut headless, &identity);
    assert_eq!(marked["is_error"], false, "{marked}");
    assert_eq!(marked["structured"]["finished"], false, "{marked}");
    let mark = store
        .read_chat_done(&identity)
        .expect("the host stores the agent's mark");
    assert_eq!(mark.by, DoneBy::Agent);
    assert_eq!(mark.revision.as_deref(), Some(head.as_str()));
    assert!(!mark.finished(), "the committed work has not landed yet");
    let watched = identity.clone();
    headless.run_until_time_passes("the window to draw the hollow flag", STEP, |headless| {
        headless
            .mutator
            .chats
            .iter()
            .find(|entry| entry.identity() == watched)
            .and_then(chat_gate_glyph)
            == Some(ChatGlyph::Done { landed: false })
    });
    assert_eq!(growth_reservation(&headless, index), 0);

    // Whatever reaches the agent next may be new work.
    headless.focus();
    headless.type_text("One more thing");
    headless.press_key(Keysym::Return, None);
    await_message_taken(&mut headless, &identity, "One more thing");
    let answer = codex_answer("One more thing");
    headless.run_until_time_passes("the agent to answer the message", STEP, |headless| {
        projection(headless, &watched)
            .iter()
            .any(|(speaker, text)| *speaker == Speaker::Agent && *text == answer)
    });
    assert_eq!(store.read_chat_done(&identity), None);
    headless.run_until_time_passes("the window to take the flag away", STEP, |headless| {
        headless
            .mutator
            .chats
            .iter()
            .find(|entry| entry.identity() == watched)
            .is_some_and(|entry| entry.chat.done.is_none())
    });
    assert_eq!(
        growth_reservation(&headless, index),
        seeddesk_workflow::worktree_storage::placement::allowance_at(
            headless.mutator.chats[index].shared.created_unix_ms,
            crate::now_unix_ms(),
        ),
        "new input restores only the remaining allowance, not a fresh hour"
    );
}

fn mark_done(headless: &mut HeadlessMutator, identity: &str) -> serde_json::Value {
    call(
        headless,
        identity,
        crate::done::TOOL_NAME,
        serde_json::json!({ "done": true }),
    )
}

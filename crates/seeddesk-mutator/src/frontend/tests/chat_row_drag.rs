use super::*;
use crate::frontend::headless::HeadlessMutator;

fn stored_places(headless: &HeadlessMutator) -> Vec<(String, Option<u32>)> {
    headless
        .mutator
        .chats
        .iter()
        .map(|entry| (entry.identity().to_owned(), entry.chat.order))
        .collect()
}

fn linked_from(headless: &HeadlessMutator, identity: &str) -> Vec<String> {
    headless.mutator.chats[headless.chat_index_of(identity)]
        .chat
        .pictures
        .iter()
        .filter_map(|picture| picture.chat.as_ref())
        .map(|link| link.identity.clone())
        .collect()
}

fn drag_fixture() -> (HeadlessMutator, Vec<String>) {
    let mut headless = HeadlessMutator::open();
    let chats: Vec<_> = (0..6)
        .map(|n| headless.store_chat(&format!("0000000000000000000000000000e{n:03}")))
        .collect();
    headless.resize(INITIAL_WIDTH, 1200);
    headless.focus();
    headless.draw();
    let ids: Vec<String> = chats
        .iter()
        .map(|&index| headless.mutator.chats[index].identity().to_owned())
        .collect();
    let open = headless.chat_index_of(&ids[5]);
    headless.click(headless.chat_row_center(open));
    headless.settle_filesystem();
    assert_eq!(
        headless.mutator.active_chat,
        Some(headless.chat_index_of(&ids[5]))
    );
    (headless, ids)
}

fn in_conversation(headless: &HeadlessMutator) -> (f64, f64) {
    (
        f64::from(headless.mutator.sidebar_width + 200),
        f64::from(headless.mutator.height / 2),
    )
}

fn rows(count: i32) -> f64 {
    f64::from(count * (chat_row_height() + CHAT_ROW_GAP))
}

fn in_message_field(headless: &HeadlessMutator) -> (f64, f64) {
    middle(message_field_area(
        headless.mutator.sidebar_width,
        headless.mutator.width as i32,
        headless.mutator.height as i32,
        headless.mutator.field_rows(),
    ))
}

/// A link drop starts on a sidebar row and ends on the message field. It
/// must not be mistaken for a click that pressed and released that field.
#[test]
fn a_chat_dropped_into_the_message_field_links_it_in_single_and_selected_chats() {
    seeddesk_test_seal::seal_test!();
    for multiple in [false, true] {
        let (mut headless, ids) = drag_fixture();
        if multiple {
            headless.hold_modifiers(Modifiers {
                ctrl: true,
                ..Modifiers::default()
            });
            headless.click(headless.chat_row_center(headless.chat_index_of(&ids[4])));
            headless.hold_modifiers(Modifiers::default());
            assert!(headless.mutator.multi_selection_shown());
        }
        headless.draw();
        let found = headless.visible_chat_identities();
        let from = headless.chat_row_center(headless.chat_index_of(&ids[1]));
        let to = in_message_field(&headless);
        assert_eq!(
            headless.mutator.click_target(to),
            Some(ClickTarget::MessageField)
        );
        headless.press_and_hold(from);
        headless.carry(from, to);
        assert!(headless
            .mutator
            .chat_link_drag_view()
            .unwrap()
            .target
            .is_some());
        headless.let_go(to);
        headless.settle_filesystem();

        let links = if multiple {
            headless
                .mutator
                .broadcast
                .pictures
                .iter()
                .filter_map(|picture| picture.chat.as_ref())
                .map(|link| link.identity.clone())
                .collect::<Vec<_>>()
        } else {
            linked_from(&headless, &ids[5])
        };
        assert_eq!(links, [ids[1].clone()], "multiple={multiple}");
        assert_eq!(headless.visible_chat_identities(), found);
        assert!(headless.mutator.pointer_drag.is_none());
    }
}

#[test]
fn a_link_drop_into_a_recently_displaced_field_stays_blocked_until_it_settles() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, ids) = drag_fixture();
    // Establish the open chat's field before observing an automatic move.
    headless.draw();
    let from = headless.chat_row_center(headless.chat_index_of(&ids[1]));
    let conversation = in_conversation(&headless);
    headless.press_and_hold(from);
    headless.carry(from, conversation);

    // Observe the field at a new size alongside an automatic notice arrival,
    // using the same layout observation that protects arriving questions.
    headless.mutator.dragged_field_rows = headless.mutator.field_rows() + 1;
    headless.mutator.notice = Some(crate::frontend::notice::Notice::raw(
        "An automatic notice arrived.".to_owned(),
    ));
    headless.draw();
    let to = in_message_field(&headless);
    assert!(headless.mutator.question_pointer_blocked(to));
    headless.let_go(to);
    assert!(linked_from(&headless, &ids[5]).is_empty());
    assert!(headless.mutator.pointer_drag.is_none());

    headless.advance(seeddesk_ui::appearance::TARGET_SETTLE);
    assert!(!headless.mutator.question_pointer_blocked(to));
    headless.sweep(from, to);
    headless.settle_filesystem();
    assert_eq!(linked_from(&headless, &ids[5]), [ids[1].clone()]);
}

/// Dragging down the list then into the conversation restores the original list order as soon as
/// the pointer enters the conversation, and dropping there stores no reorder.
#[test]
fn a_chat_moved_down_the_list_and_dropped_into_the_conversation_keeps_its_place() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, ids) = drag_fixture();
    let found = headless.visible_chat_identities();
    let places = stored_places(&headless);
    let from = headless.chat_row_center(headless.chat_index_of(&ids[1]));
    let below = (from.0, from.1 + rows(2));
    let conversation = in_conversation(&headless);

    headless.press_and_hold(from);
    headless.carry(from, below);
    assert_eq!(
        headless.visible_chat_identities(),
        [0, 2, 3, 1, 4, 5].map(|n| ids[n].clone()),
        "over the sidebar the chat moves through the list"
    );

    headless.carry(below, conversation);
    assert_eq!(
        headless.visible_chat_identities(),
        found,
        "over the conversation the list stands as the press found it"
    );
    assert!(headless.mutator.carried_chat_rows().is_none());
    let view = headless
        .mutator
        .chat_link_drag_view()
        .expect("the chat is carried as a link");
    assert!(
        view.target.is_some(),
        "the open conversation takes the drop"
    );
    headless.draw();
    assert_eq!(headless.mutator.last_render_error, None);

    headless.let_go(conversation);
    headless.settle_filesystem();
    assert_eq!(headless.visible_chat_identities(), found);
    assert_eq!(
        stored_places(&headless),
        places,
        "a drop into the conversation stores no move"
    );
    assert_eq!(linked_from(&headless, &ids[5]), [ids[1].clone()]);
    assert_eq!(headless.mutator.chat_drag_origin, None);
}

/// Dropping a chat into a message creates a bidirectional link once kept or sent, recorded beside
/// the chat's log with that message; an unsent badge in the field or the same link as text links
/// nothing.
#[test]
fn a_chat_dropped_into_a_kept_message_links_the_two_chats() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, ids) = drag_fixture();
    let store = headless.mutator.chat_store.clone();
    let from = headless.chat_row_center(headless.chat_index_of(&ids[1]));
    let conversation = in_conversation(&headless);
    headless.press_and_hold(from);
    headless.carry(from, conversation);
    headless.let_go(conversation);
    headless.settle_filesystem();
    assert_eq!(linked_from(&headless, &ids[5]), [ids[1].clone()]);
    assert!(
        store.read_chat_links(&ids[5]).unwrap().links.is_empty(),
        "a badge still in the field links nothing"
    );

    headless.focus();
    headless.type_text(" decides what you propose.");
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
    let links = store.read_chat_links(&ids[5]).unwrap();
    assert_eq!(links.links.len(), 1, "{links:?}");
    assert_eq!(links.links[0].chat, ids[1]);
    assert!(
        links.links[0]
            .message
            .contains(&format!("(chat:{})", ids[1]))
            && links.links[0]
                .message
                .ends_with("decides what you propose."),
        "{links:?}"
    );
    for (one, other) in [(&ids[1], &ids[5]), (&ids[5], &ids[1])] {
        assert!(matches!(
            crate::chat_links::link_between(&store, one, other),
            Some(crate::chat_links::ChatLink::Person { written_in, .. }) if written_in == ids[5]
        ));
    }

    headless.type_text(&format!("Also see [that chat](chat:{})", ids[2]));
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
    assert_eq!(
        store.read_chat_links(&ids[5]).unwrap().links.len(),
        1,
        "a link typed as text links nothing"
    );
    assert_eq!(
        crate::chat_links::link_between(&store, &ids[2], &ids[5]),
        None
    );
}

#[test]
fn a_chat_drifting_sideways_in_the_sidebar_still_moves_through_the_list() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, ids) = drag_fixture();
    let from = headless.chat_row_center(headless.chat_index_of(&ids[1]));
    let drifted = (from.0 + 40.0, from.1 + 2.0);
    assert!(drifted.0 < f64::from(headless.mutator.sidebar_width));
    let below = (drifted.0, from.1 + rows(2));

    headless.press_and_hold(from);
    headless.carry(from, drifted);
    assert!(
        headless.mutator.chat_link_drag_view().is_none(),
        "a row that is still over the sidebar is not a link"
    );
    headless.carry(drifted, below);
    headless.let_go(below);
    headless.settle_filesystem();

    assert_eq!(
        headless.visible_chat_identities(),
        [0, 2, 3, 1, 4, 5].map(|n| ids[n].clone())
    );
    assert!(linked_from(&headless, &ids[5]).is_empty());
}

#[test]
fn a_chat_carried_into_the_conversation_and_back_moves_through_the_list_again() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, ids) = drag_fixture();
    let from = headless.chat_row_center(headless.chat_index_of(&ids[1]));
    let conversation = in_conversation(&headless);
    let below = (from.0, from.1 + rows(3));

    headless.press_and_hold(from);
    headless.carry(from, conversation);
    assert!(headless.mutator.chat_link_drag_view().is_some());
    headless.carry(conversation, below);
    assert!(
        headless.mutator.chat_link_drag_view().is_none(),
        "back over the sidebar the chat is no longer a link"
    );
    assert!(headless.mutator.carried_chat_rows().is_some());
    headless.let_go(below);
    headless.settle_filesystem();

    assert_eq!(
        headless.visible_chat_identities(),
        [0, 2, 3, 4, 1, 5].map(|n| ids[n].clone())
    );
    assert!(linked_from(&headless, &ids[5]).is_empty());
    let moved = headless.chat_index_of(&ids[1]);
    assert_eq!(
        headless.mutator.chats[moved].chat.order,
        Some(u32::try_from(moved).unwrap()),
        "the move is stored"
    );
}

/// Releasing over the list eases the row into its slot (fast at first, gentle at the end) with the
/// drag order active from release on, then stops requesting frames once settled.
#[test]
fn a_chat_let_go_over_the_list_glides_into_its_slot() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, ids) = drag_fixture();
    let from = headless.chat_row_center(headless.chat_index_of(&ids[1]));
    let to = (from.0, from.1 + rows(2) + rows(1) / 3.0);
    headless.press_and_hold(from);
    headless.carry(from, to);
    let held = headless.mutator.carried_chat_rows().expect("carried").top;
    headless.let_go(to);
    assert!(headless.mutator.carried_chat_rows().is_none());
    assert_eq!(
        headless.visible_chat_identities(),
        [0, 2, 3, 1, 4, 5].map(|n| ids[n].clone())
    );
    let slot = headless
        .mutator
        .chat_row_top(headless.chat_index_of(&ids[1]))
        .unwrap();
    assert!(held > slot, "let go below its slot: {held} {slot}");
    let settling = || headless.mutator.settling_chat_rows();
    assert_eq!(settling().expect("gliding").top, held);
    let now = seeddesk_core::clock::behaviour();
    assert!(headless.mutator.next_animation_frame(now).is_some());

    headless.advance(CHAT_DROP_SETTLE / 2);
    headless.mutator.settle_dropped_chats();
    let halfway = headless
        .mutator
        .settling_chat_rows()
        .expect("still gliding")
        .top;
    assert!(
        slot < halfway && halfway - slot < (held - slot) / 2,
        "past half the way at half the time: {held} {halfway} {slot}"
    );

    headless.advance(CHAT_DROP_SETTLE / 2);
    headless.mutator.settle_dropped_chats();
    assert!(headless.mutator.settling_chat_rows().is_none());
    assert!(headless.mutator.settling_chat_drop.is_none());
    assert_eq!(
        headless.visible_chat_identities(),
        [0, 2, 3, 1, 4, 5].map(|n| ids[n].clone())
    );
}

#[test]
fn a_chat_let_go_over_its_slot_stands_there_and_a_press_ends_a_glide() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, ids) = drag_fixture();
    let from = headless.chat_row_center(headless.chat_index_of(&ids[1]));
    let to = (from.0, from.1 + rows(2));
    headless.press_and_hold(from);
    headless.carry(from, to);
    headless.let_go(to);
    assert!(headless.mutator.settling_chat_drop.is_none());

    let from = headless.chat_row_center(headless.chat_index_of(&ids[0]));
    let to = (from.0, from.1 + rows(1) + rows(1) / 3.0);
    headless.press_and_hold(from);
    headless.carry(from, to);
    headless.let_go(to);
    assert!(headless.mutator.settling_chat_rows().is_some());
    let other = headless.chat_row_center(headless.chat_index_of(&ids[4]));
    headless.press_and_hold(other);
    assert!(headless.mutator.settling_chat_drop.is_none());
    headless.let_go(other);
}

#[test]
fn a_chat_carried_away_and_back_to_its_row_is_not_a_click() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, ids) = drag_fixture();
    let found = headless.visible_chat_identities();
    let from = headless.chat_row_center(headless.chat_index_of(&ids[1]));
    let conversation = in_conversation(&headless);

    headless.press_and_hold(from);
    headless.carry(from, conversation);
    headless.carry(conversation, from);
    headless.let_go(from);
    headless.settle_filesystem();

    assert_eq!(headless.visible_chat_identities(), found);
    assert_eq!(
        headless.mutator.active_chat,
        Some(headless.chat_index_of(&ids[5])),
        "the open chat stays open"
    );
    assert!(linked_from(&headless, &ids[5]).is_empty());
}

/// A prepared chat inserts at the end of its parent's descent: past the parent's fan-out, earlier
/// descendants, and their fan-outs, skipping hidden chats without letting them break or extend the
/// run.
#[test]
fn a_prepared_chat_joins_the_end_of_its_parents_descent() {
    let row = |identity, spawned_by, group, shown| ListedDescent {
        identity,
        spawned_by,
        group,
        shown,
    };
    let rows = [row("p", None, None, true), row("x", None, None, true)];
    assert_eq!(below_the_descent_of(&rows, "p"), Some(1));
    assert_eq!(below_the_descent_of(&rows, "x"), Some(2));
    // A parent standing in a fan-out keeps that block whole.
    let rows = [
        row("p", None, Some("g"), true),
        row("q", None, Some("g"), true),
        row("x", None, None, true),
    ];
    assert_eq!(below_the_descent_of(&rows, "p"), Some(2));
    // Every chat descending from the parent is passed, however far down the
    // line, together with its fan-out — whose copies started by hand carry
    // no descent marker of their own.
    let rows = [
        row("p", None, None, true),
        row("b", Some("p"), Some("h"), true),
        row("b2", None, Some("h"), true),
        row("c", Some("b"), None, true),
        row("x", None, None, true),
    ];
    assert_eq!(below_the_descent_of(&rows, "p"), Some(4));
    assert_eq!(
        below_the_descent_of(&rows, "b"),
        Some(4),
        "a child's own descent ends where the parent's does here"
    );
    // A chat the working list does not show is passed over on the way, and
    // the new chats go in ahead of the ones that follow the last shown chat
    // of the descent.
    let rows = [
        row("p", None, None, true),
        row("h", None, None, false),
        row("b", Some("p"), None, true),
        row("a", None, None, false),
        row("x", None, None, true),
    ];
    assert_eq!(below_the_descent_of(&rows, "p"), Some(3));
    // The run ends at the first shown chat outside the descent: a child the
    // reader dragged away from its parent is not followed there.
    let rows = [
        row("p", None, None, true),
        row("x", None, None, true),
        row("b", Some("p"), None, true),
    ];
    assert_eq!(below_the_descent_of(&rows, "p"), Some(1));
    // Markers that name each other end the walk up the line rather than
    // holding it there.
    let rows = [
        row("p", None, None, true),
        row("b", Some("c"), None, true),
        row("c", Some("b"), None, true),
    ];
    assert_eq!(below_the_descent_of(&rows, "p"), Some(1));
    // A parent the working list does not show places nothing.
    let rows = [row("p", None, None, false), row("x", None, None, true)];
    assert_eq!(below_the_descent_of(&rows, "p"), None);
    assert_eq!(below_the_descent_of(&rows, "absent"), None);
}

fn prepared_by(headless: &mut HeadlessMutator, child: &str, parent: &str) {
    let index = headless.chat_index_of(child);
    headless.mutator.chats[index].chat.spawned_by = Some(parent.to_owned());
}

fn press_prepare(
    headless: &mut HeadlessMutator,
    parent: &str,
    request_id: &str,
    chats: usize,
) -> Vec<String> {
    let request = prepared_chat_consent_projection_for_fleet(
        request_id.to_owned(),
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        PreparedFleet {
            own: chats,
            also: Vec::new(),
        },
        "Take the second half of the plan and implement it.",
        u64::MAX,
    );
    let first_chat_id = headless.mutator.next_chat_id;
    assert!(headless
        .mutator
        .show_prepared_chat_placeholders(parent, &request, first_chat_id));
    (0..chats)
        .map(|index| prepared_chat_target_identity_at(parent, request_id, index))
        .collect()
}

fn arranged(headless: &HeadlessMutator) -> Vec<String> {
    headless
        .mutator
        .chats
        .iter()
        .map(|entry| entry.identity().to_owned())
        .collect()
}

/// Asserts every shown working chat's stored place matches its top-down index in the working list;
/// archived chats are not renumbered and keep their test-assigned places.
fn stored_as_arranged(headless: &HeadlessMutator) {
    let store = &headless.mutator.chat_store;
    let working = headless
        .mutator
        .chats
        .iter()
        .filter(|entry| !(entry.chat.archived || entry.chat.deleting));
    for (place, entry) in working.enumerate() {
        let identity = entry.identity();
        assert_eq!(
            store.read_chat_order(identity),
            Some(u32::try_from(place).unwrap()),
            "chat {identity} was not stored where it is listed"
        );
    }
}

/// Prepared chats insert under their parent's descent and persist their order so all windows and
/// the Test Worker Pool agree; host publication arriving mid-write must not revert the list.
#[test]
fn a_prepared_chat_is_listed_under_the_chat_that_prepared_it() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let [parent, earlier, grandchild, archived, unrelated] =
        ["a", "b", "c", "d", "e"].map(|letter| letter.repeat(32));
    for identity in [&parent, &earlier, &grandchild, &archived, &unrelated] {
        headless.store_chat(identity);
    }
    prepared_by(&mut headless, &earlier, &parent);
    prepared_by(&mut headless, &grandchild, &earlier);
    let at = headless.chat_index_of(&archived);
    headless.mutator.chats[at].chat.archived = true;
    let frozen = headless.mutator.chat_store.read_chat_order(&archived);

    // A fan-out of two goes in as one block after the whole descent; the
    // archived chat stands after the whole working list, and its stored
    // place is left as it was.
    let fan_out = press_prepare(
        &mut headless,
        &parent,
        "d0ffb3c2-5e6a-4b7c-8d9e-0f1a2b3c4d5e",
        2,
    );
    assert_eq!(
        arranged(&headless),
        [
            &parent,
            &earlier,
            &grandchild,
            &fan_out[0],
            &fan_out[1],
            &unrelated,
            &archived
        ]
        .map(String::clone)
    );
    headless.settle_filesystem();
    stored_as_arranged(&headless);
    assert_eq!(
        headless.mutator.chat_store.read_chat_order(&archived),
        frozen
    );

    // A chat the earlier child prepares goes under that child's own descent,
    // ahead of the parent's fan-out. The host publishes it while the window's
    // arrangement is still waiting for the disk.
    let (release, held) = mpsc::channel();
    headless
        .mutator
        .filesystem(
            "held-test".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving…"),
            move || held.recv_timeout(Duration::from_secs(30)).unwrap(),
            |_, ()| {},
        )
        .unwrap();
    let nested = press_prepare(
        &mut headless,
        &earlier,
        "7a3e9f10-2b4c-4d5e-8f60-718293a4b5c6",
        1,
    );
    let expected = vec![
        parent.clone(),
        earlier.clone(),
        grandchild.clone(),
        nested[0].clone(),
        fan_out[0].clone(),
        fan_out[1].clone(),
        unrelated.clone(),
        archived.clone(),
    ];
    assert_eq!(arranged(&headless), expected);
    let store = headless.mutator.chat_store.clone();
    drop(
        store
            .create_recorder(&test_created_record(&nested[0], now_unix_ms()))
            .unwrap(),
    );
    let loaded = open_chat_log(&store.log_path(&nested[0])).unwrap().unwrap();
    assert!(headless
        .mutator
        .adopt_discovered_chat(&nested[0], shared_entry_from_log(&store, loaded)));
    headless.mutator.arrange_arrived_chats();
    assert_eq!(
        arranged(&headless),
        expected,
        "the published chat was laid out by the places its arrangement replaces"
    );
    release.send(()).unwrap();
    headless.settle_filesystem();
    stored_as_arranged(&headless);
    assert_eq!(
        headless.mutator.chat_store.read_chat_order(&archived),
        frozen
    );
    headless.mutator.rearrange_chats(arrange_chats);
    assert_eq!(arranged(&headless), expected);
    assert_eq!(
        headless.visible_chat_identities(),
        expected
            .iter()
            .filter(|identity| **identity != archived)
            .cloned()
            .collect::<Vec<_>>()
    );
}

fn archive_control_of(headless: &HeadlessMutator, identity: &str) -> (f64, f64) {
    let index = headless.chat_index_of(identity);
    let row = headless
        .mutator
        .visible_chats()
        .iter()
        .position(|&listed| listed == index)
        .expect("the chat is listed");
    let top = crate::chat_list_row_top(
        row,
        headless.mutator.sidebar_first_visible,
        headless.mutator.settings.maintainer_mode,
    );
    middle(crate::chat_row_button_band(
        headless.mutator.sidebar_width,
        top,
    ))
}

fn record_in_store(
    headless: &HeadlessMutator,
    identity: &str,
    created_unix_ms: u64,
    archived: bool,
) {
    let store = &headless.mutator.chat_store;
    drop(
        store
            .create_recorder(&test_created_record(identity, created_unix_ms))
            .expect("record the test chat"),
    );
    if archived {
        store
            .write_chat_archived(identity, true)
            .expect("record the test chat as archived");
    }
}

/// Two working chats in a window tall enough to list them all, answering
/// their identities. Both are newer than every chat the tests adopt later.
fn archive_fixture() -> (HeadlessMutator, [String; 2]) {
    let mut headless = HeadlessMutator::open();
    let chats = [
        "0000000000000000000000000000a000",
        "0000000000000000000000000000a001",
    ]
    .map(|identity| {
        let index = headless.store_chat(identity);
        headless.mutator.chats[index].identity().to_owned()
    });
    headless.resize(INITIAL_WIDTH, 1200);
    headless.focus();
    headless.draw();
    (headless, chats)
}

/// Discovery adopts older archived chats while the archive button is held; because archived chats
/// stay unlisted after the working list, the pressed row stays under the pointer so release still
/// clicks it (matching a restart's pass over a long archive).
#[test]
fn an_archive_press_released_on_its_chat_archives_it_after_older_chats_arrive() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, [pressed, kept]) = archive_fixture();
    let control = archive_control_of(&headless, &pressed);
    let before = headless.chat_index_of(&pressed);
    assert_eq!(
        headless.mutator.click_target(control),
        Some(ClickTarget::ArchiveChat(before))
    );
    headless.press_and_hold(control);

    let arrived: Vec<String> = (0..3)
        .map(|n| format!("0000000000000000000000000000b{n:03}"))
        .collect();
    for (created, identity) in (1..).zip(&arrived) {
        record_in_store(&headless, identity, created, true);
    }
    headless.observe_store();
    let after = headless.chat_index_of(&pressed);
    assert_eq!(after, before, "archived chats stand after the working list");
    for identity in &arrived {
        assert!(headless.chat_index_of(identity) > headless.chat_index_of(&kept));
    }
    assert_eq!(
        archive_control_of(&headless, &pressed),
        control,
        "the row has not moved under the pointer"
    );
    assert_eq!(
        headless.mutator.click_target(control),
        Some(ClickTarget::ArchiveChat(after))
    );

    headless.let_go(control);
    assert!(headless.mutator.window_question.is_none());
    headless.settle_filesystem();
    assert!(headless.mutator.chat_store.read_chat_archived(&pressed));
    assert!(
        headless.mutator.chats[headless.chat_index_of(&pressed)]
            .chat
            .archived
    );
    assert!(!headless.mutator.chat_store.read_chat_archived(&kept));
}

/// An older working chat arriving while the archive button is held shifts the pressed row down so
/// release hits the new chat at the same index; identity mismatch must prevent archiving either
/// chat.
#[test]
fn an_archive_press_released_over_another_chat_archives_nothing() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, [pressed, kept]) = archive_fixture();
    let control = archive_control_of(&headless, &pressed);
    let before = headless.chat_index_of(&pressed);
    headless.press_and_hold(control);

    let arrived = "0000000000000000000000000000b000";
    record_in_store(&headless, arrived, 1, false);
    headless.observe_store();
    assert_eq!(headless.chat_index_of(arrived), before);
    assert_eq!(headless.chat_index_of(&pressed), before + 1);
    assert_eq!(
        archive_control_of(&headless, arrived),
        control,
        "the arrived chat's row has taken the pointer's place"
    );
    assert_eq!(
        headless.mutator.click_target(control),
        Some(ClickTarget::ArchiveChat(before)),
        "the target under the pointer names the pressed chat's old place"
    );

    headless.let_go(control);
    headless.settle_filesystem();
    assert!(headless.mutator.window_question.is_none());
    for identity in [arrived, pressed.as_str(), kept.as_str()] {
        assert!(
            !headless.mutator.chat_store.read_chat_archived(identity),
            "{identity} was archived"
        );
        assert!(
            !headless.mutator.chats[headless.chat_index_of(identity)]
                .chat
                .archived
        );
    }
}

#[test]
fn a_row_press_opens_its_chat_after_the_list_is_rearranged_under_it() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, ids) = drag_fixture();
    let pressed = &ids[1];
    let from = headless.chat_row_center(headless.chat_index_of(pressed));
    headless.press_and_hold(from);
    headless.mutator.rearrange_chats(|chats| chats.reverse());
    assert_ne!(
        headless.chat_index_of(pressed),
        1,
        "the rearrangement renumbered the pressed chat"
    );
    headless.let_go(from);
    headless.settle_filesystem();
    assert_eq!(
        headless.mutator.active_chat,
        Some(headless.chat_index_of(pressed))
    );
}

fn archive_as_history(headless: &mut HeadlessMutator, identity: &str, frozen: u32) {
    let store = headless.mutator.chat_store.clone();
    store.write_chat_archived(identity, true).unwrap();
    for stored in store.write_chat_orders(&[(identity, frozen)]) {
        stored.unwrap();
    }
    let at = headless.chat_index_of(identity);
    let entry = &mut headless.mutator.chats[at];
    entry.chat.archived = true;
    entry.chat.set_sidebar_order(frozen);
    entry.shared.workspace_present = false;
    entry.shared.liveness = SharedLiveness::Dormant;
    entry.shared.storage.stop_refreshing();
}

fn history_fixture(identities: &[String], archived: &[(&str, u32)]) -> HeadlessMutator {
    let mut headless = HeadlessMutator::open();
    for identity in identities {
        headless.store_chat(identity);
    }
    for &(identity, frozen) in archived {
        archive_as_history(&mut headless, identity, frozen);
    }
    headless.mutator.rearrange_chats(arrange_chats);
    headless.mutator.store_chat_order();
    headless.settle_filesystem();
    stored_as_arranged(&headless);
    for &(identity, _) in archived {
        let at = headless.chat_index_of(identity);
        let entry = &mut headless.mutator.chats[at];
        entry.shared.settled_workspace_cleanup = Some(WorkspaceCleanupInputs::of(entry));
    }
    headless.resize(INITIAL_WIDTH, 1200);
    headless.focus();
    headless.draw();
    headless
}

fn move_row(headless: &mut HeadlessMutator, identity: &str, to: (f64, f64)) {
    let from = headless.chat_row_center(headless.chat_index_of(identity));
    headless.press_and_hold(from);
    headless.carry(from, to);
    headless.let_go(to);
    headless.settle_filesystem();
}

/// Reordering the working list stores only working-list indices from the top and never rewrites
/// archived sidecars or notifies windows, keeping settled archive history untouched regardless of
/// archive size.
#[test]
fn moving_a_chat_through_the_list_leaves_the_archive_alone() {
    seeddesk_test_seal::seal_test!();
    let ids: Vec<String> = (0..6)
        .map(|n| format!("0000000000000000000000000000c{n:03}"))
        .collect();
    let archived = [(ids[1].as_str(), 900), (ids[3].as_str(), 0)];
    let mut headless = history_fixture(&ids, &archived);
    assert_eq!(
        headless.visible_chat_identities(),
        [0, 2, 4, 5].map(|n| ids[n].clone())
    );
    let settled = |headless: &HeadlessMutator| {
        let maintained = headless.mutator.chats.maintenance_indices();
        archived
            .iter()
            .all(|(identity, _)| !maintained.contains(&headless.chat_index_of(identity)))
    };
    assert!(
        settled(&headless),
        "the fixture's archive is settled history"
    );
    let mut watch =
        crate::events::store::StoreWatch::new(headless.mutator.chat_store.clone()).unwrap();

    let top = headless.chat_row_center(headless.chat_index_of(&ids[0]));
    move_row(&mut headless, &ids[5], top);

    assert_eq!(
        headless.visible_chat_identities(),
        [5, 0, 2, 4].map(|n| ids[n].clone())
    );
    stored_as_arranged(&headless);
    let store = headless.mutator.chat_store.clone();
    for (identity, frozen) in archived {
        assert_eq!(store.read_chat_order(identity), Some(frozen));
        assert_eq!(
            headless.mutator.chats[headless.chat_index_of(identity)]
                .chat
                .order,
            Some(frozen)
        );
    }
    let changes = watch.take().unwrap();
    assert!(
        changes.chats.contains(&ids[5]),
        "the moved chat's place was published"
    );
    for (identity, _) in archived {
        assert!(
            !changes.chats.contains(identity),
            "archived chat {identity} was told it changed"
        );
    }
    headless.mutator.note_store_changes(changes);
    assert!(settled(&headless), "the move woke the archive");
}

/// Archived chats' stored places (even at index 0) never pull working chats back: working fan-outs
/// with an archived member, working children of archived coordinators, and coordinators with an
/// archived intermediate child stay where dragged across arrivals, relayouts, and store reloads.
#[test]
fn an_archived_chat_does_not_pull_working_chats_back_to_its_place() {
    seeddesk_test_seal::seal_test!();
    let ids: Vec<String> = (0..10)
        .map(|n| format!("0000000000000000000000000000d{n:03}"))
        .collect();
    let mut headless = HeadlessMutator::open();
    for identity in &ids {
        headless.store_chat(identity);
    }
    let store = headless.mutator.chat_store.clone();
    // A fan-out of three, the middle one of which is archived.
    for identity in &ids[0..3] {
        store.write_chat_group(identity, &ids[0]).unwrap();
        let at = headless.chat_index_of(identity);
        headless.mutator.chats[at].chat.group = Some(ids[0].clone());
    }
    // An archived coordinator with one working chat it started.
    let mut record = crate::ChildSetting::new(&ids[3], crate::ChildGateMode::NoGates, true);
    record.start_automatically = false;
    store.write_child_setting(&ids[4], &record).unwrap();
    let at = headless.chat_index_of(&ids[4]);
    headless.mutator.chats[at].chat.child = Some(record);
    // A working coordinator with an archived child, which itself started a
    // working one: that chat's line reaches the coordinator through the
    // archived chat between them.
    for (child, parent) in [(8, 7), (9, 8)] {
        let mut record =
            crate::ChildSetting::new(&ids[parent], crate::ChildGateMode::NoGates, true);
        record.start_automatically = false;
        store.write_child_setting(&ids[child], &record).unwrap();
        let at = headless.chat_index_of(&ids[child]);
        headless.mutator.chats[at].chat.child = Some(record);
    }
    archive_as_history(&mut headless, &ids[8], 0);
    archive_as_history(&mut headless, &ids[1], 0);
    archive_as_history(&mut headless, &ids[3], 0);
    headless.mutator.rearrange_chats(arrange_chats);
    headless.mutator.store_chat_order();
    headless.settle_filesystem();
    headless.resize(INITIAL_WIDTH, 1200);
    headless.focus();
    headless.draw();
    assert_eq!(
        headless.visible_chat_identities(),
        [0, 2, 4, 5, 6, 7, 9].map(|n| ids[n].clone())
    );

    let top = headless.chat_row_center(headless.chat_index_of(&ids[0]));
    move_row(&mut headless, &ids[7], top);
    assert_eq!(
        headless.visible_chat_identities(),
        [7, 9, 0, 2, 4, 5, 6].map(|n| ids[n].clone())
    );
    // A chat carried out from under its coordinator comes back to it, though
    // the chat that started it is archived.
    let bottom = headless.chat_row_center(headless.chat_index_of(&ids[6]));
    move_row(&mut headless, &ids[9], bottom);
    assert_eq!(
        headless.visible_chat_identities(),
        [7, 9, 0, 2, 4, 5, 6].map(|n| ids[n].clone())
    );
    let bottom = headless.chat_row_center(headless.chat_index_of(&ids[6]));
    move_row(&mut headless, &ids[0], bottom);
    let bottom = headless.chat_row_center(headless.chat_index_of(&ids[2]));
    move_row(&mut headless, &ids[4], bottom);
    let moved = [7, 9, 5, 6, 0, 2, 4].map(|n| ids[n].clone());
    assert_eq!(headless.visible_chat_identities(), moved);
    stored_as_arranged(&headless);
    for identity in [&ids[1], &ids[3], &ids[8]] {
        assert_eq!(store.read_chat_order(identity), Some(0));
    }
    let (reloaded, _) = restore_stored_chats(&store).unwrap();
    assert_eq!(
        reloaded
            .iter()
            .filter(|entry| !entry.chat.archived)
            .map(|entry| entry.identity().to_owned())
            .collect::<Vec<_>>(),
        moved
    );

    let arrived = "0000000000000000000000000000d100";
    record_in_store(&headless, arrived, 1, false);
    headless.observe_store();
    let mut expected = moved.to_vec();
    expected.push(arrived.to_owned());
    assert_eq!(headless.visible_chat_identities(), expected);
    headless.mutator.arrange_arrived_chats();
    assert_eq!(headless.visible_chat_identities(), expected);
    headless.mutator.rearrange_chats(|chats| {
        sort_chats_by_creation(chats);
        arrange_chats(chats);
    });
    assert_eq!(headless.visible_chat_identities(), expected);
}

/// Unarchiving returns a chat to its frozen index (or list end if out of range) and persists the
/// working list there so subsequent chat arrivals or relayouts do not move it.
#[test]
fn an_unarchived_chat_keeps_its_place_in_the_working_list() {
    seeddesk_test_seal::seal_test!();
    for (frozen, restored) in [(1, [0, 3, 1, 2]), (900, [0, 1, 2, 3])] {
        let ids: Vec<String> = (0..4)
            .map(|n| format!("0000000000000000000000000000e{n:03}"))
            .collect();
        let mut headless = history_fixture(&ids, &[(ids[3].as_str(), frozen)]);
        assert_eq!(
            headless.visible_chat_identities(),
            [0, 1, 2].map(|n| ids[n].clone())
        );

        let at = headless.chat_index_of(&ids[3]);
        headless.mutator.set_chat_archived(at, false);
        let restored = restored.map(|n| ids[n].clone());
        assert_eq!(
            headless.visible_chat_identities(),
            restored,
            "the row returns on the press"
        );
        headless.settle_filesystem();
        assert!(!headless.mutator.chat_store.read_chat_archived(&ids[3]));
        assert_eq!(headless.visible_chat_identities(), restored);
        stored_as_arranged(&headless);

        let arrived = "0000000000000000000000000000e100";
        record_in_store(&headless, arrived, 1, false);
        headless.observe_store();
        let mut expected = restored.to_vec();
        expected.push(arrived.to_owned());
        assert_eq!(headless.visible_chat_identities(), expected);
        headless.mutator.rearrange_chats(|chats| {
            sort_chats_by_creation(chats);
            arrange_chats(chats);
        });
        assert_eq!(headless.visible_chat_identities(), expected);
    }
}

/// A chat the window brings back by itself while a row is held waits for the
/// press to end, which stores the order even when the press was only a click.
#[test]
fn a_chat_unarchived_while_a_row_is_held_is_stored_once_the_press_ends() {
    seeddesk_test_seal::seal_test!();
    let ids: Vec<String> = (0..4)
        .map(|n| format!("0000000000000000000000000000f{n:03}"))
        .collect();
    let mut headless = history_fixture(&ids, &[(ids[3].as_str(), 1)]);
    let held = headless.chat_row_center(headless.chat_index_of(&ids[0]));
    headless.press_and_hold(held);
    let at = headless.chat_index_of(&ids[3]);
    headless.mutator.set_chat_archived(at, false);
    headless.settle_filesystem();
    let store = headless.mutator.chat_store.clone();
    assert_eq!(
        store.read_chat_order(&ids[1]),
        Some(1),
        "nothing is stored yet"
    );
    headless.let_go(held);
    headless.settle_filesystem();
    assert_eq!(
        headless.visible_chat_identities(),
        [0, 3, 1, 2].map(|n| ids[n].clone())
    );
    stored_as_arranged(&headless);
}

#[test]
fn a_refused_archive_puts_the_row_back_after_the_list_was_laid_out() {
    seeddesk_test_seal::seal_test!();
    let ids: Vec<String> = (0..4)
        .map(|n| format!("0000000000000000000000000000a{n:03}"))
        .collect();
    let mut headless = history_fixture(&ids, &[]);
    let at = headless.chat_index_of(&ids[1]);
    // Something retained, so the press archives the chat rather than taking
    // the wholly-empty deletion path.
    headless.mutator.chats[at].chat.custom_name = Some("Kept".to_owned());
    // A non-file destination makes the real atomic publication fail.
    fs::create_dir(headless.mutator.chat_store.archived_path(&ids[1])).unwrap();
    headless.mutator.set_chat_archived(at, true);
    headless.mutator.arrange_arrived_chats();
    assert_eq!(
        headless.visible_chat_identities(),
        [0, 2, 3].map(|n| ids[n].clone())
    );
    headless.settle_filesystem();
    assert_eq!(headless.visible_chat_identities(), ids);
    stored_as_arranged(&headless);
}

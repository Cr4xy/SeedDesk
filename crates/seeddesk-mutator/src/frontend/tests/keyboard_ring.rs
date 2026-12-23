//! Keyboard-ring and screen-reader invariants: F6 walks clickable controls, Tab walks active-card
//! buttons, granting buttons require holding Enter 1s after ring focus, and screen readers cannot
//! activate granting actions.

use super::*;
use crate::frontend::headless::HeadlessMutator;
use seeddesk_ui::accessibility as engine;

/// How often the window's loop turns while a key is held.
const TURN: Duration = Duration::from_millis(20);

fn ask_to_archive(window: &mut HeadlessMutator, identity: &str) -> usize {
    let chat = window.store_started_chat(identity, "Keep this one around.");
    window.mutator.select_chat(chat);
    window.mutator.window_question = Some(WindowQuestion::Archive(ArchiveConfirmation {
        scroll: 0,
        chats: vec![crate::ConcernedChat {
            chat: window.mutator.chats[chat].identity().to_owned(),
            title: window.mutator.chats[chat].chat.title(),
            concerns: vec![ArchiveConcern::Working],
            keeps_worktree: false,
        }],
    }));
    window.mutator.frames.invalidate();
    window.settle();
    chat
}

fn control_of(window: &HeadlessMutator, target: ClickTarget) -> ReachableControl {
    window
        .mutator
        .ring_controls()
        .into_iter()
        .find(|control| control.target == target)
        .unwrap_or_else(|| panic!("the ring cannot reach {target:?}"))
}

#[test]
fn f6_walks_every_control_a_click_reaches_and_escape_gives_the_keyboard_back() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let chat = window.store_started_chat("0000000000000000000000000000a11c", "Walk me.");
    window.mutator.select_chat(chat);
    window.focus();

    // Tab alone belongs to whatever has the caret while no card stands.
    window.press_key(Keysym::Tab, None);
    assert!(window.mutator.key_ring.is_none(), "Tab started the ring");

    let controls = window.mutator.ring_controls();
    assert!(
        controls.len() > 3,
        "the open chat has more than three controls: {controls:?}"
    );
    for control in &controls {
        assert_eq!(
            window.mutator.resolve_click_target(middle(control.area)),
            Some(control.target),
            "a press on the middle of {control:?} reaches something else"
        );
        assert!(!control.on_card, "no card stands: {control:?}");
    }

    // A screen reader is given the message's whole text, not only who
    // wrote it.
    let description = window.mutator.reader_description();
    assert!(
        description["nodes"]
            .as_array()
            .expect("a node list")
            .iter()
            .any(|node| node["role"] == "article" && node["value"]["text"] == "Walk me."),
        "the message's text is not described: {description}"
    );

    window.press_key(Keysym::F6, None);
    assert_eq!(ring_target(&window), Some(controls[0].target));
    window.press_key(Keysym::Tab, None);
    assert_eq!(ring_target(&window), Some(controls[1].target));
    window.press_key(Keysym::Down, None);
    assert_eq!(ring_target(&window), Some(controls[2].target));
    window.press_key(Keysym::ISO_Left_Tab, None);
    assert_eq!(ring_target(&window), Some(controls[1].target));
    window.press_key(Keysym::End, None);
    assert_eq!(
        ring_target(&window),
        controls.last().map(|control| control.target)
    );
    window.press_key(Keysym::Tab, None);
    assert_eq!(
        ring_target(&window),
        Some(controls[0].target),
        "the ring goes round"
    );
    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.key_ring.is_none(), "Escape kept the ring");

    // Any key the ring does not use gives the keyboard back and is
    // answered as usual.
    window.press_key(Keysym::F6, None);
    assert!(window.mutator.key_ring.is_some());
    window.press_key(Keysym::a, Some("a"));
    assert!(
        window.mutator.key_ring.is_none(),
        "a typed letter kept the ring"
    );
}

#[test]
fn a_card_grants_only_to_enter_held_a_whole_second_on_its_button() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    window.focus();
    let chat = ask_to_archive(&mut window, "0000000000000000000000000000a11d");

    // The card never takes the keyboard by itself, and Enter held from
    // before the ring reached the button counts for nothing.
    assert!(window.mutator.key_ring.is_none());
    window.hold_key(Keysym::Return, None);
    window.press_key(Keysym::Tab, None);
    let controls = window.mutator.ring_controls();
    assert!(
        !controls.is_empty() && controls.iter().all(|control| control.on_card),
        "while the card stands the ring walks only its buttons: {controls:?}"
    );
    for target in [
        ClickTarget::ConfirmArchive,
        ClickTarget::DeclineWindowQuestion,
    ] {
        assert!(
            controls.iter().any(|control| control.target == target),
            "the ring cannot reach {target:?}: {controls:?}"
        );
    }
    walk_ring_to(&mut window, ClickTarget::ConfirmArchive);
    window.hold_for(Duration::from_millis(1500), TURN);
    window.release_key();
    assert!(
        window.mutator.window_question.is_some(),
        "Enter held from before the ring stood on the button archived"
    );

    // A press, Space included, grants nothing.
    window.press_key(Keysym::Return, None);
    window.press_key(Keysym::space, Some(" "));
    assert!(window.mutator.window_question.is_some());

    window.hold_key(Keysym::Return, None);
    window.hold_for(Duration::from_millis(900), TURN);
    assert!(
        window
            .mutator
            .key_ring
            .as_ref()
            .is_some_and(|ring| ring.hold.is_some() && (0.8..1.0).contains(&ring.filled)),
        "the held Enter is not filling the button's bar: {:?}",
        window.mutator.key_ring
    );
    window.release_key();
    assert!(window.mutator.window_question.is_some());
    assert!(window
        .mutator
        .key_ring
        .as_ref()
        .is_some_and(|ring| ring.hold.is_none()));

    window.hold_key(Keysym::Return, None);
    window.hold_for(Duration::from_millis(1100), TURN);
    assert!(
        window.mutator.window_question.is_none(),
        "Enter held a whole second did not answer the card"
    );
    assert!(window.mutator.chats[chat].chat.archived);
    window.release_key();
}

#[test]
fn an_enter_hold_cannot_prepare_a_replacement_chats_card() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    window.focus();
    let a = window.store_started_chat("0000000000000000000000000000a120", "First request.");
    let b = window.store_started_chat("0000000000000000000000000000a121", "Second request.");
    for (index, request) in [(a, "request-a"), (b, "request-b")] {
        window.attach_host(index);
        window.mutator.chats[index].shared.pending_prepared_chat =
            Some(prepared_chat_consent_projection(
                request.to_owned(),
                ChatAgent::chosen(AgentModel::CodexSol),
                request,
                2_000,
            ));
    }
    window.mutator.select_chat(a);
    window.draw();
    assert!(window.mutator.active_prepared_chat_consent_is_presented());
    walk_ring_to(&mut window, ClickTarget::CreatePreparedChat);
    window.hold_key(Keysym::Return, None);
    window.hold_for(Duration::from_millis(400), TURN);

    // The Prepare-chat shade leaves chat rows live for pointer navigation.
    let at = (
        40.0,
        f64::from(window.mutator.chat_row_top(b).unwrap()) + 10.0,
    );
    assert_eq!(
        window.mutator.resolve_click_target(at),
        Some(ClickTarget::Chat(b))
    );
    window.click(at);
    window.draw();
    assert_eq!(window.mutator.active_chat, Some(b));
    assert!(window.mutator.active_prepared_chat_consent_is_presented());
    window.hold_for(Duration::from_millis(700), TURN);
    window.release_key();

    assert!(window.mutator.chats[a]
        .shared
        .unanswered_prepared_chat()
        .is_some());
    assert!(window.mutator.chats[b]
        .shared
        .unanswered_prepared_chat()
        .is_some());
    while let Some(request) = window.host_request() {
        assert!(
            !matches!(
                request.command,
                ChatHostWireCommand::PreparedChatDecision { .. }
            ),
            "the old hold dispatched a decision for the replacement card"
        );
    }
}

#[test]
fn a_screen_reader_reads_the_ring_and_presses_only_what_grants_nothing() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    window.focus();
    let chat = ask_to_archive(&mut window, "0000000000000000000000000000a11e");
    // Shift+Tab enters the card from its far end.
    window.press_key(Keysym::ISO_Left_Tab, None);
    assert_eq!(
        ring_target(&window),
        window
            .mutator
            .ring_controls()
            .last()
            .map(|control| control.target)
    );
    walk_ring_to(&mut window, ClickTarget::ConfirmArchive);

    let description = window.mutator.reader_description();
    let nodes = description["nodes"].as_array().expect("a node list");
    let focused = nodes
        .iter()
        .filter(|node| node["interaction"]["focused"] == true)
        .collect::<Vec<_>>();
    assert_eq!(focused.len(), 1, "one control is focused: {focused:?}");
    assert_eq!(focused[0]["role"], "button");
    assert!(
        focused[0]["label"]
            .as_str()
            .is_some_and(|label| label.ends_with("hold Enter for one second")),
        "the reader is not told how the button is pressed: {:?}",
        focused[0]
    );

    let confirm = control_of(&window, ClickTarget::ConfirmArchive);
    let target = reader_target_at(&window, middle(confirm.area));
    assert!(!window.mutator.reader_press(&target, &engine::Action::Press));
    assert!(
        window.mutator.window_question.is_some(),
        "a screen reader archived the chat"
    );

    let cancel = control_of(&window, ClickTarget::DeclineWindowQuestion);
    let target = reader_target_at(&window, middle(cancel.area));
    assert!(!window
        .mutator
        .reader_press_if(&target, &engine::Action::Press, || false));
    assert!(
        window.mutator.window_question.is_some(),
        "a retired batch cannot cancel the current dialog"
    );
    assert!(window.mutator.reader_press(&target, &engine::Action::Press));
    assert!(window.mutator.window_question.is_none());
    assert!(!window.mutator.chats[chat].chat.archived);
}

fn plan_work(headless: &mut HeadlessMutator, identity: &str) -> usize {
    let items = (0..12)
        .map(|item| serde_json::json!({"title": format!("Step {item}")}))
        .collect::<Vec<_>>();
    write_test_plan(
        headless,
        identity,
        serde_json::json!({"sections": [{"title": "Work", "items": items}]}),
        &[],
    );
    headless.observe_store();
    let index = headless.chat_index_of(identity);
    headless.mutator.select_chat(index);
    index
}

fn painted_fingerprint(headless: &HeadlessMutator) -> u64 {
    let mutator = &headless.mutator;
    let layout = crate::mutator_frame_layout(mutator.width, mutator.height, mutator.scale).unwrap();
    let mut plan = FramePlan::default();
    let mut canvas = Canvas::planning(layout.width, layout.height, mutator.scale, &mut plan);
    mutator.paint_frame_calls(&mut canvas, crate::now_unix_ms());
    plan.fingerprint()
}

/// The blink of the caret on screen is painted, and never described afresh.
fn assert_the_reader_holds_the_caret_still(headless: &mut HeadlessMutator, surface: &str) {
    let painted = painted_fingerprint(headless);
    let described = headless.mutator.frame_plan().unwrap().fingerprint();
    headless.mutator.caret_shown = !headless.mutator.caret_shown;
    assert_ne!(
        painted_fingerprint(headless),
        painted,
        "{surface} paints no caret to hold still"
    );
    assert_eq!(
        headless.mutator.frame_plan().unwrap().fingerprint(),
        described,
        "{surface} describes the window afresh at every blink"
    );
}

/// Screen-reader description builds the plan card once per pass (not per queried control) and omits
/// the thinking-indicator bounce so working agents do not spam the reader at 4 Hz.
#[test]
fn the_reader_builds_one_plan_card_and_holds_the_thinking_bounce_still() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let identity = "0000000000000000000000000000f22b";
    let index = headless.store_started_chat(identity, "Plan the work.");
    headless.attach_host(index);
    let index = plan_work(&mut headless, identity);
    headless.mutator.chats[index].chat.status = ChatStatus::Streaming;
    headless.mutator.animate_thinking();
    assert!(headless.mutator.thinking_step.is_some());
    headless.draw();
    assert!(headless.mutator.plan_card().is_some());

    let builds = headless.mutator.plan_card_hold.builds.get();
    let inventory = headless.mutator.window_inventory();
    assert!(!inventory.controls.is_empty());
    assert!(
        headless.mutator.plan_card_hold.builds.get() - builds <= 2,
        "one card for planning the frame and one for every place asked"
    );

    let described = headless.mutator.frame_plan().unwrap().fingerprint();
    for _ in 0..3 {
        let before = headless.mutator.thinking_step;
        headless.advance(super::damage::thinking_step());
        headless.mutator.animate_thinking();
        assert_ne!(headless.mutator.thinking_step, before);
        assert_eq!(
            headless.mutator.frame_plan().unwrap().fingerprint(),
            described
        );
    }
    headless.mutator.caret_shown = !headless.mutator.caret_shown;
    assert_eq!(
        headless.mutator.frame_plan().unwrap().fingerprint(),
        described
    );
}

#[test]
fn the_reader_holds_the_caret_of_every_field_still() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let identity = "0000000000000000000000000000f22c";
    headless.store_started_chat(identity, "Plan the work.");
    plan_work(&mut headless, identity);
    headless.focus();

    headless.mutator.open_find();
    assert!(headless.mutator.find.is_some());
    assert_the_reader_holds_the_caret_still(&mut headless, "the find bar");
    headless.mutator.close_find();

    headless.mutator.open_plan_view(None);
    headless.mutator.open_plan_view_find();
    assert!(headless
        .mutator
        .active_plan_view()
        .is_some_and(|panel| panel.find.is_some()));
    assert_the_reader_holds_the_caret_still(&mut headless, "the plan view");
}

/// A reader that goes away and comes back is told the window afresh, even
/// when both happen between two turns of the loop and the window shows
/// exactly what it showed.
#[test]
fn a_reader_that_comes_back_is_told_the_window_again() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let chat = headless.store_started_chat("0000000000000000000000000000f22e", "Read me.");
    headless.mutator.select_chat(chat);
    headless.focus();
    headless.mutator.screen_reader = Some(ScreenReader::detached());
    let wanted = |headless: &HeadlessMutator, wanted| {
        let reader = headless.mutator.screen_reader.as_ref().unwrap();
        reader.session().set_wanted(wanted);
    };
    let told = |headless: &HeadlessMutator| {
        let reader = headless.mutator.screen_reader.as_ref().unwrap();
        reader.session().window_snapshot(1).is_some()
    };

    wanted(&headless, true);
    headless.mutator.serve_screen_reader();
    assert!(told(&headless), "the first activation is described");

    wanted(&headless, false);
    headless.mutator.serve_screen_reader();
    assert!(!told(&headless), "a reader that left holds nothing");
    wanted(&headless, true);
    headless.advance(Duration::from_secs(1));
    headless.mutator.serve_screen_reader();
    assert!(told(&headless), "the second activation is described");

    // Off and on again before the loop turns: nothing was served between.
    wanted(&headless, false);
    wanted(&headless, true);
    assert!(!told(&headless));
    headless.advance(Duration::from_secs(1));
    headless.mutator.serve_screen_reader();
    assert!(told(&headless), "a coalesced activation is described");

    // And again while a description is already due.
    wanted(&headless, false);
    wanted(&headless, true);
    headless.mutator.mark_reader_changed();
    headless.advance(Duration::from_secs(1));
    headless.mutator.serve_screen_reader();
    assert!(told(&headless));
}

/// A hit test measures the header a fixed few times however many of the
/// conversation's controls it asks, and an inspection little more.
#[test]
fn a_hit_test_measures_the_header_a_fixed_few_times() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let identity = "0000000000000000000000000000f22f";
    headless.store_started_chat(identity, "Plan the work.");
    plan_work(&mut headless, identity);
    headless.focus();
    let mutator = &headless.mutator;
    let (mut hit, mut inspected) = (0, 0);
    let mut reached_conversation = false;
    for y in (4..mutator.height).step_by(40) {
        for x in (4..mutator.width).step_by(40) {
            let position = (f64::from(x), f64::from(y));
            let before = crate::header_layouts_measured();
            let target = mutator.resolve_click_target(position);
            let resolved = crate::header_layouts_measured();
            assert_eq!(mutator.widget_inspection(position).1, target);
            reached_conversation |= target == Some(ClickTarget::Transcript);
            hit = hit.max(resolved - before);
            inspected = inspected.max(crate::header_layouts_measured() - resolved);
        }
    }
    assert!(
        reached_conversation,
        "no place falls through every control to the conversation"
    );
    assert!(hit <= 12, "{hit} header layouts in one hit test");
    assert!(
        inspected <= 24,
        "{inspected} header layouts in one inspection"
    );

    let measured = mutator.conversation_geometry();
    assert_eq!(
        measured.header,
        HeaderLayout::new(mutator.sidebar_width, mutator.width)
    );
    assert_eq!(measured.top, mutator.transcript_top());
    assert_eq!(measured.field_rows, mutator.field_rows());
    assert_eq!(measured.field_limit, mutator.field_row_limit());
    assert_eq!(
        measured.viewport.is_some(),
        mutator.question_viewport().is_some()
    );
    assert_eq!(
        mutator.question_transcript_height_in(&measured),
        mutator.question_transcript_height()
    );
}

#[test]
fn mutator_reader_exports_editable_fields_and_keeps_readonly_controls_non_editable() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let chat = headless.store_started_chat("0000000000000000000000000000a11e", "Read me.");
    headless.mutator.select_chat(chat);
    headless.focus();

    fn query(
        bridge: &mut engine::Bridge,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<engine::Value>,
    ) -> engine::Message {
        let mut call = engine::Message::call(":1.7", path, interface, member, body);
        call.serial = 1;
        call.sender = Some(":1.8".into());
        match bridge.handle(&call) {
            engine::Reply::Message(reply) => reply,
            _ => panic!("expected synchronous AT-SPI query reply"),
        }
    }

    fn walk(
        bridge: &mut engine::Bridge,
        path: &str,
        out: &mut Vec<(String, u32, String, [u32; 2])>,
    ) {
        let children: Vec<String> = query(bridge, path, engine::ACCESSIBLE, "GetChildren", vec![])
            .body[0]
            .as_items()
            .unwrap()
            .iter()
            .map(|r| r.as_items().unwrap()[1].as_str().unwrap().to_owned())
            .collect();
        for child in children {
            let name = query(
                bridge,
                &child,
                "org.freedesktop.DBus.Properties",
                "Get",
                vec![
                    engine::Value::Str(engine::ACCESSIBLE.into()),
                    engine::Value::Str("Name".into()),
                ],
            )
            .body[0]
                .as_str()
                .unwrap()
                .to_owned();
            let role = query(bridge, &child, engine::ACCESSIBLE, "GetRole", vec![]).body[0]
                .as_u64()
                .unwrap() as u32;
            let role_name = query(bridge, &child, engine::ACCESSIBLE, "GetRoleName", vec![]).body
                [0]
            .as_str()
            .unwrap()
            .to_owned();
            let state_reply = query(bridge, &child, engine::ACCESSIBLE, "GetState", vec![]);
            let words = state_reply.body[0].as_items().unwrap();
            out.push((
                name,
                role,
                role_name,
                [
                    words[0].as_u64().unwrap() as u32,
                    words[1].as_u64().unwrap() as u32,
                ],
            ));
            walk(bridge, &child, out);
        }
    }

    let has = |states: [u32; 2], bit: u32| states[bit as usize / 32] & (1 << (bit % 32)) != 0;

    let snapshot = headless
        .mutator
        .reader_window(headless.mutator.window_inventory());
    let mut bridge = engine::Bridge::new(":1.7", "Mutator");
    bridge.update(&[snapshot]);
    let mut nodes = Vec::new();
    walk(&mut bridge, engine::ROOT, &mut nodes);
    assert!(
        nodes.iter().all(|node| !has(node.3, engine::STATE_DEFUNCT)),
        "no Mutator control may be defunct: {nodes:#?}"
    );

    let frame = nodes
        .iter()
        .find(|node| node.1 == 23)
        .expect("Mutator frame");
    assert!(has(frame.3, engine::STATE_ENABLED));
    assert!(!has(frame.3, engine::STATE_EDITABLE));

    let composer = nodes
        .iter()
        .find(|node| node.0 == "Message field")
        .unwrap_or_else(|| panic!("missing Message field in {nodes:#?}"));
    assert_eq!((composer.1, composer.2.as_str()), (79, "entry"));
    assert!(has(composer.3, engine::STATE_ENABLED));
    assert!(has(composer.3, engine::STATE_EDITABLE));

    let buttons: Vec<_> = nodes.iter().filter(|node| node.1 == 43).collect();
    assert!(!buttons.is_empty());
    assert!(buttons
        .iter()
        .all(|node| !has(node.3, engine::STATE_EDITABLE)));

    let article = nodes
        .iter()
        .find(|node| node.1 == 109)
        .unwrap_or_else(|| panic!("missing transcript article in {nodes:#?}"));
    assert_eq!(article.2, "article");
    assert!(!has(article.3, engine::STATE_EDITABLE));
}

#[test]
fn f6_goes_from_one_part_of_the_window_to_the_next_and_tab_from_control_to_control() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let chat = window.store_started_chat("0000000000000000000000000000a120", "Jump about.");
    window.mutator.chats[chat]
        .chat
        .messages
        .push(test_message(Speaker::Agent, "```rust\nfn main() {}\n```"));
    window.mutator.chats[chat].chat.invalidate_layout();
    window.mutator.select_chat(chat);
    window.focus();
    window.draw();
    let controls = window.mutator.ring_controls();
    let sidebar = window.mutator.sidebar_width;
    let copy = controls
        .iter()
        .find(|control| matches!(control.target, ClickTarget::TranscriptCode(_)))
        .expect("the copy control is in the ring with no pointer near it")
        .clone();
    assert_eq!(copy.label, "Copy code block");

    window.press_key(Keysym::F6, None);
    assert_eq!(ring_target(&window), Some(controls[0].target));
    assert!(controls[0].area.x < sidebar, "the chat list comes first");
    window.press_key(Keysym::Tab, None);
    assert_eq!(ring_target(&window), Some(controls[1].target));
    assert!(controls[1].area.x < sidebar);

    let mut landed = Vec::new();
    for _ in 0..4 {
        window.press_key(Keysym::F6, None);
        landed.push(ring_target(&window).unwrap());
    }
    let header = crate::header_height(sidebar, window.mutator.width);
    let area = |target: ClickTarget| {
        controls
            .iter()
            .find(|control| control.target == target)
            .unwrap()
            .area
    };
    assert!(
        area(landed[0]).x >= sidebar && area(landed[0]).y < header,
        "then the header: {landed:?}"
    );
    assert!(
        area(landed[1]).x >= sidebar
            && area(landed[1]).y >= header
            && landed[1] != ClickTarget::MessageField,
        "then the conversation: {landed:?}"
    );
    assert_eq!(landed[2], ClickTarget::MessageField, "then the message");
    assert_eq!(landed[3], controls[0].target, "and round to the chat list");

    for wanted in [landed[2], landed[1], landed[0], landed[3]] {
        shift_key(&mut window, Keysym::F6);
        assert_eq!(ring_target(&window), Some(wanted), "Shift+F6 goes back");
    }
    window.press_key(Keysym::Escape, None);
    shift_key(&mut window, Keysym::F6);
    assert_eq!(
        ring_target(&window),
        Some(ClickTarget::MessageField),
        "Shift+F6 enters at the last part"
    );

    // The ring presses Copy as a pointer does, and a reader is told of it.
    walk_ring_to(&mut window, copy.target);
    window.press_key(Keysym::Return, None);
    assert_eq!(window.copied_text().as_deref(), Some("fn main() {}"));
    let description = window.mutator.reader_description();
    assert!(
        description["nodes"]
            .as_array()
            .expect("a node list")
            .iter()
            .any(|node| node["role"] == "button" && node["label"] == "Copy code block"),
        "the copy control is not described: {description}"
    );
}

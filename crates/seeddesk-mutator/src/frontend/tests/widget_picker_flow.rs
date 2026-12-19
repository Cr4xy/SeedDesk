//! Exercises the Mutator's Point control, surface inspector, and rich draft sent via a real chat
//! host to the sandboxed provider.
//! Mutator only implements the broker half of the widget protocol; modal selection and input
//! ownership are tested in HeadlessSession.

use super::*;
use crate::frontend::headless::{newest_exchanged, HeadlessMutator};
use seeddesk_core::widget_inspection::{
    validate_widget_payload, WidgetInspection, WidgetSelection, MAX_WIDGET_PAYLOAD_PART_BYTES,
};

fn point_button(headless: &HeadlessMutator) -> Area {
    headless
        .mutator
        .widget_target_geometry(
            ClickTarget::PointAtWidget,
            (0.0, 0.0),
            headless.mutator.width as i32,
            headless.mutator.height as i32,
        )
        .2
}

fn inspect_point_button(headless: &mut HeadlessMutator) -> WidgetSelection {
    let button = point_button(headless);
    let point = (
        f64::from(button.x + button.width / 2),
        f64::from(button.y + button.height / 2),
    );
    let answer = headless.inspect_widget(point);
    let payload = answer
        .payload
        .expect("the Mutator's registered provider answered its own button");
    validate_widget_payload(
        &payload,
        WidgetPoint {
            x: point.0,
            y: point.1,
        },
    )
    .unwrap();
    assert_eq!(payload.build_id, build_id());
    assert_eq!(
        payload
            .nodes
            .iter()
            .map(|node| node.role.as_str())
            .collect::<Vec<_>>(),
        ["window", "header", "button"],
        "the provider must describe window, header and control"
    );
    assert_eq!(payload.nodes[0].label, "Mutator window");
    let button_node = payload.nodes.last().unwrap();
    assert_eq!(button_node.label, "Point at...");
    assert_eq!(button_node.role, "button");
    assert!(button_node.interactive);
    assert_eq!(button_node.region, widget_region(button));
    assert!(button_node
        .sources
        .iter()
        .any(|source| source.purpose == WidgetSourcePurpose::Definition));
    for source in payload.nodes.iter().flat_map(|node| &node.sources) {
        assert_eq!(source.build_id, build_id());
        assert!(source.file.starts_with("crates/seeddesk-mutator/src/"));
        assert!(source.line > 0 && source.column > 0);
    }
    assert_eq!(
        answer.chunks > 0,
        serde_json::to_string(&payload).unwrap().len() > MAX_WIDGET_PAYLOAD_PART_BYTES
    );
    WidgetSelection {
        selected: payload.nodes.len() - 1,
        window: Some(41),
        inspection: WidgetInspection {
            application_id: "mutator".to_owned(),
            build_id: payload.build_id,
            desktop_ancestors: 0,
            nodes: payload.nodes,
        },
    }
}

#[test]
fn the_point_control_sends_its_own_compiler_stamped_hierarchy_through_the_chat_host() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_hosted(temporary, repository);
    let (index, identity) = hosted::chat_after_a_first_turn(&mut headless);
    headless.type_text("Make this button greener:");
    let original = headless.mutator.chats[index].chat.input.text().to_owned();
    let button = point_button(&headless);

    headless.click_area(button);
    let first = headless
        .mutator
        .widget_pick
        .clone()
        .expect("Point requested a picker");
    headless.click_area(button);
    assert_eq!(
        headless.mutator.widget_pick.as_ref(),
        Some(&first),
        "another press replaced the live pick"
    );
    headless.complete_widget_pick(None);
    assert!(headless.mutator.widget_pick.is_none());
    assert_eq!(headless.mutator.chats[index].chat.input.text(), original);
    assert!(headless.mutator.chats[index].chat.pictures.is_empty());

    headless.click_area(button);
    let selection = inspect_point_button(&mut headless);
    let mut invalid = selection.clone();
    invalid.selected = invalid.inspection.nodes.len();
    headless.complete_widget_pick(Some(invalid));
    assert!(headless.mutator.widget_pick.is_none());
    assert!(headless
        .mutator
        .notice
        .as_deref()
        .unwrap()
        .contains("invalid widget pointer"));
    assert_eq!(headless.mutator.chats[index].chat.input.text(), original);
    assert!(headless.mutator.chats[index].chat.pictures.is_empty());

    headless.click_area(button);
    headless.complete_widget_pick(Some(selection.clone()));
    assert!(headless.mutator.widget_pick.is_none());
    let chat = &headless.mutator.chats[index].chat;
    assert_eq!(
        chat.pictures.len(),
        1,
        "the completed picker attached more than one rich item"
    );
    let item = &chat.pictures[0];
    assert_eq!(item.widget, Some(selection.clone()));
    let mark = item.mark;
    assert_eq!(chat.input.text(), format!("{original} {mark} "));

    // The provider's own durable input record fences delivery. The test does
    // not call the formatter to manufacture its expected provider message.
    let before = headless.hosted().provider_input_log();
    headless.press_key(Keysym::Return, None);
    headless.await_submission(
        &identity,
        "the pointed message to reach the provider and finish its turn",
        |headless| {
            let inputs = headless.hosted().provider_input_log();
            let Some(message) = inputs
                .strip_prefix(&before)
                .and_then(|new| new.strip_suffix('\n'))
            else {
                return false;
            };
            !message.is_empty()
                && newest_exchanged(&hosted::projection(headless, &identity))
                    == Some(&(Speaker::Agent, hosted::codex_answer(message)))
                && !headless.mutator.chats[index].agent_is_running()
        },
    );
    let inputs = headless.hosted().provider_input_log();
    let message = inputs
        .strip_prefix(&before)
        .and_then(|new| new.strip_suffix('\n'))
        .expect("one complete widget message follows the first turn");
    assert!(message.starts_with(
        "Make this button greener: [SeedDesk widget pointer: application=mutator build="
    ));
    assert!(message.contains(&format!("build={} selected=3/3", build_id())));
    assert!(message.contains("Point at... (button, interactive selected) [application-supplied]"));
    assert!(message.contains("definition: crates/seeddesk-mutator/src/"));
    for node in &selection.inspection.nodes {
        assert!(
            message.contains(&node.label),
            "the provider lost {}",
            node.label
        );
        for source in &node.sources {
            let location = format!(
                "{}: {}:{}:{} (build {})",
                source.purpose.label(),
                source.file,
                source.line,
                source.column,
                source.build_id
            );
            assert!(
                message.contains(&location),
                "the provider lost source {location}"
            );
        }
    }
    assert!(
        !message.contains(mark),
        "the private draft mark escaped to the provider"
    );
    let records = hosted::transcript(&headless, &identity);
    let sent = hosted::texts(&records, "user");
    assert_eq!(sent.len(), 2, "one press sent more than one widget message");
    assert_eq!(sent.last().map(String::as_str), Some(message));
    assert!(
        hosted::projection(&headless, &identity)
            .iter()
            .any(|(speaker, text)| {
                *speaker == Speaker::Agent && text == &hosted::codex_answer(message)
            }),
        "the real provider did not answer the resolved widget message"
    );
}

/// A pointed-widget message titles the chat with its resolved description held to the protocol
/// bound, keeping the window inventory whole.
/// Controls (including header and title bar, listed last) are preserved first when truncating, and
/// the payload marks itself short.
#[test]
fn a_pointed_widget_in_the_conversation_keeps_the_window_inventory_whole() {
    use seeddesk_core::widget_inspection::{
        validate_widget_inventory_payload, WidgetInventoryNode, WidgetInventoryPayload,
        MAX_WIDGET_INVENTORY_NODES, MAX_WIDGET_LABEL_CHARS,
    };
    use std::collections::BTreeSet;
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let build = "0123456789abcdef0123456789abcdef01234567";
    let node = |label: &str, role: &str, line| WidgetNode {
        label: label.to_owned(),
        role: role.to_owned(),
        interactive: role == "button",
        sources: [WidgetSourcePurpose::Draw, WidgetSourcePurpose::HitTest]
            .into_iter()
            .map(|purpose| WidgetSource {
                build_id: build.to_owned(),
                file: "apps/calculator/src/paint.rs".to_owned(),
                line,
                column: 9,
                purpose,
            })
            .collect(),
        region: WidgetRegion::logical(WidgetRect {
            x: 10,
            y: 20,
            width: 80,
            height: 30,
        }),
    };
    let mark = next_picture_mark(&[]).unwrap();
    let item = DraftPicture {
        mark,
        widget: Some(WidgetSelection {
            inspection: WidgetInspection {
                application_id: "calculator".to_owned(),
                build_id: build.to_owned(),
                desktop_ancestors: 0,
                nodes: vec![
                    node("Calculator", "window", 100),
                    node("Keypad", "group", 200),
                    node("7 key", "button", 300),
                ],
            },
            window: Some(7),
            selected: 2,
        }),
        chat: None,
        wishlist: None,
        path: PathBuf::new(),
        video: false,
        width: 80,
        height: 20,
        image: Thumbnail::new(1, 1, vec![0, 0, 0]),
    };
    let opening = "Mach diesen Button bitte grün.";
    let sent = resolve_pictures(&format!("{opening} {mark}"), &[item]);
    assert!(sent.contains("[SeedDesk widget pointer: application=calculator"));
    let index = headless.store_started_chat("0000000000000000000000000000f7f7", &sent);
    headless.focus();
    headless.mutator.select_chat(index);
    headless.draw();

    let inventory = headless.mutator.window_inventory();
    let named = |role: &str, label: &str| {
        inventory
            .nodes
            .iter()
            .any(|node| node.role == role && node.label == label)
    };
    assert!(named("badge", "7 key"), "the pointed widget is shown");
    let row = inventory
        .nodes
        .iter()
        .find(|node| node.role == "list_item" && node.label.starts_with(opening))
        .expect("the chat's row is named by its title");
    assert_eq!(row.label.chars().count(), MAX_WIDGET_LABEL_CHARS);
    assert!(row.label.ends_with('…'));
    for (role, label) in [
        ("button", "Point at..."),
        ("button", "Take Over..."),
        ("window_control", "Close"),
    ] {
        assert!(named(role, label), "the inventory lost {role} {label:?}");
    }

    let whole: WidgetInventoryPayload = serde_json::from_str(
        &headless
            .mutator
            .widget_inventory_payload(MAX_WIDGET_INVENTORY_NODES)
            .expect("the window answers its inventory"),
    )
    .unwrap();
    validate_widget_inventory_payload(&whole).unwrap();
    assert!(whole.nodes_complete);
    assert_eq!(whole.nodes, inventory.nodes);

    // Room for exactly the controls and the levels holding them: every
    // control is kept, every reading goes, and the answer says it is short.
    let mut needed = BTreeSet::new();
    for (index, node) in inventory.nodes.iter().enumerate() {
        if node.interaction.interactive {
            let mut at = Some(index);
            while let Some(level) = at {
                needed.insert(level);
                at = inventory.nodes[level].parent;
            }
        }
    }
    assert!(needed.len() < inventory.nodes.len());
    let short: WidgetInventoryPayload = serde_json::from_str(
        &headless
            .mutator
            .widget_inventory_payload(needed.len())
            .unwrap(),
    )
    .unwrap();
    validate_widget_inventory_payload(&short).unwrap();
    assert!(!short.nodes_complete);
    assert_eq!(short.nodes_total, Some(inventory.nodes.len()));
    assert_eq!(short.nodes.len(), needed.len());
    let kept = |node: &WidgetInventoryNode| {
        short
            .nodes
            .iter()
            .any(|other| other.role == node.role && other.label == node.label)
    };
    for (index, node) in inventory.nodes.iter().enumerate() {
        assert_eq!(
            kept(node),
            needed.contains(&index),
            "{} {:?}",
            node.role,
            node.label
        );
    }
}

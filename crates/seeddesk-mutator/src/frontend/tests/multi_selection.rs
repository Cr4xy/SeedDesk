use super::*;
use crate::frontend::headless::HeadlessMutator;

fn press_row(h: &mut HeadlessMutator, index: usize, ctrl: bool, shift: bool) {
    let pos = h.chat_row_center(index);
    h.hold_modifiers(Modifiers {
        ctrl,
        shift,
        ..Modifiers::default()
    });
    h.click(pos);
    h.hold_modifiers(Modifiers::default());
    h.settle_filesystem();
}

fn press_named(h: &mut HeadlessMutator, id: &str, ctrl: bool, shift: bool) {
    press_row(h, h.chat_index_of(id), ctrl, shift);
}

#[track_caller]
fn take_menu_item(h: &mut HeadlessMutator, index: usize, item: ChatMenuItem) {
    h.take_chat_menu_item(h.chat_row_center(index), item);
}

fn take_named(h: &mut HeadlessMutator, id: &str, item: ChatMenuItem) {
    take_menu_item(h, h.chat_index_of(id), item);
}

fn selected(h: &HeadlessMutator) -> Vec<String> {
    h.mutator
        .selected_chat_indices()
        .into_iter()
        .map(|i| h.mutator.chats[i].identity().to_owned())
        .collect()
}

fn identities(h: &HeadlessMutator, indices: &[usize]) -> Vec<String> {
    indices
        .iter()
        .map(|&i| h.mutator.chats[i].identity().to_owned())
        .collect()
}

fn store_series(h: &mut HeadlessMutator, prefix: &str, count: usize) -> Vec<usize> {
    (0..count)
        .map(|n| h.store_chat(&format!("{prefix}{n:03}")))
        .collect()
}

fn chat_group(h: &HeadlessMutator, id: &str) -> Option<String> {
    h.mutator.chats[h.chat_index_of(id)].chat.group.clone()
}

fn pending_text(h: &HeadlessMutator, idx: usize) -> Option<&str> {
    h.mutator.chats[idx]
        .shared
        .pending_submission
        .as_ref()
        .map(|p| p.text.as_str())
}

fn drag_fixture() -> (HeadlessMutator, Vec<String>) {
    let mut h = HeadlessMutator::open();
    let chats = store_series(&mut h, "0000000000000000000000000000d", 6);
    h.resize(INITIAL_WIDTH, 1200);
    h.focus();
    h.draw();
    let ids = identities(&h, &chats);
    (h, ids)
}

fn drag_named_rows(h: &mut HeadlessMutator, id: &str, rows: i32) {
    let from = h.chat_row_center(h.chat_index_of(id));
    let to = (from.0, from.1 + f64::from(rows) * stride());
    h.sweep(from, to);
    h.settle_filesystem();
}

fn in_order(ids: &[String], order: [usize; 6]) -> Vec<String> {
    order.map(|n| ids[n].clone()).to_vec()
}

fn stride() -> f64 {
    f64::from(chat_row_height() + CHAT_ROW_GAP)
}

fn held_drag(h: &HeadlessMutator) -> ChatDrag {
    let Some(DragTarget::ChatRow(drag)) = h.mutator.pointer_drag else {
        panic!("the chat drag is still held");
    };
    drag
}

fn list_fixture(count: usize) -> (HeadlessMutator, Vec<String>, usize) {
    let mut h = HeadlessMutator::open();
    let chats = store_series(&mut h, "0000000000000000000000000000c", count);
    h.resize(INITIAL_WIDTH, 900);
    h.focus();
    h.draw();
    let ids = identities(&h, &chats);
    assert_eq!(h.visible_chat_identities(), ids);
    let capacity = h.mutator.sidebar_capacity();
    assert!((6..12).contains(&capacity), "capacity={capacity}");
    (h, ids, capacity)
}

fn select_run(h: &mut HeadlessMutator, ids: &[String]) {
    h.mutator.show_selected_chats(ChatSelection {
        chats: ids.to_vec(),
        anchor: ids.first().cloned(),
    });
    h.settle_filesystem();
    h.draw();
}

fn grouped_fixture() -> (HeadlessMutator, Vec<String>, String) {
    let (mut h, ids) = drag_fixture();
    press_named(&mut h, &ids[1], false, false);
    press_named(&mut h, &ids[3], false, true);
    take_named(&mut h, &ids[1], ChatMenuItem::Group);
    press_named(&mut h, &ids[5], false, false);
    let group = h
        .mutator
        .chat_store
        .read_chat_group(&ids[1])
        .expect("grouped");
    assert_eq!(h.visible_chat_identities(), ids);
    (h, ids, group)
}

fn host_requests<T>(
    h: &mut HeadlessMutator,
    kind: impl Fn(&ChatHostWireCommand) -> Option<T>,
) -> Vec<(FrontendHostOperationRequest, T)> {
    let mut found = Vec::new();
    while let Some(req) = h.host_request() {
        if let Some(what) = kind(&req.command) {
            found.push((req, what));
        }
    }
    found.sort_by(|a, b| a.0.identity.cmp(&b.0.identity));
    found
}

fn vm_in(phase: &str) -> VmStatusWire {
    VmStatusWire {
        phase: phase.to_owned(),
        detail: None,
        revision_oid: None,
        incarnation: None,
        accepted: false,
        profile: None,
        grant_available: false,
        release_available: true,
        failure: None,
        archived: false,
    }
}

fn held_shared_opening() -> (
    HeadlessMutator,
    [usize; 2],
    super::super::filesystem::FilesystemExecutor,
) {
    let mut w = HeadlessMutator::open_with_guardian_and_providers();
    let first = w.store_chat("0000000000000000000000000000b217");
    let second = w.store_chat("0000000000000000000000000000b218");
    w.focus();
    w.draw();
    press_row(&mut w, first, false, false);
    press_row(&mut w, second, true, false);
    w.settle_filesystem();
    w.settle_filesystem();
    let executor = w.take_disk_queue();
    (w, [first, second], executor)
}

#[test]
fn selection_and_row_drag_rules() {
    seeddesk_test_seal::seal_test!();

    // Adjacent selected chats drag together from any row, with no group created.
    for grabbed in 1..=3 {
        let (mut h, ids) = drag_fixture();
        press_named(&mut h, &ids[1], false, false);
        press_named(&mut h, &ids[3], false, true);
        drag_named_rows(&mut h, &ids[grabbed], -1);
        assert_eq!(
            h.visible_chat_identities(),
            in_order(&ids, [1, 2, 3, 0, 4, 5]),
            "grab {grabbed}"
        );
        drag_named_rows(&mut h, &ids[grabbed], 3);
        assert_eq!(
            h.visible_chat_identities(),
            in_order(&ids, [0, 4, 5, 1, 2, 3])
        );
        assert_eq!(selected(&h), ids[1..=3]);
        assert!(h.mutator.multi_selection_shown());
        for (place, id) in h.visible_chat_identities().iter().enumerate() {
            assert_eq!(h.mutator.chat_store.read_chat_order(id), Some(place as u32));
            assert_eq!(h.mutator.chat_store.read_chat_group(id), None);
            assert_eq!(chat_group(&h, id), None);
        }
    }

    // Separated selection and unselected-row drags keep individual movement.
    struct SimpleDragCase {
        name: &'static str,
        select: &'static [usize],
        dragged: usize,
        delta: i32,
        order: [usize; 6],
        selected_after: &'static [usize],
    }
    const SIMPLE_DRAGS: &[SimpleDragCase] = &[
        SimpleDragCase {
            name: "separated selection drags individually",
            select: &[1, 3],
            dragged: 3,
            delta: -3,
            order: [3, 0, 1, 2, 4, 5],
            selected_after: &[3, 1],
        },
        SimpleDragCase {
            name: "dragging unselected leaves selected block alone",
            select: &[1, 2],
            dragged: 0,
            delta: 5,
            order: [1, 2, 3, 4, 5, 0],
            selected_after: &[1, 2],
        },
    ];
    for case in SIMPLE_DRAGS {
        let (mut h, ids) = drag_fixture();
        for (i, &slot) in case.select.iter().enumerate() {
            press_named(&mut h, &ids[slot], i > 0, false);
        }
        drag_named_rows(&mut h, &ids[case.dragged], case.delta);
        assert_eq!(
            h.visible_chat_identities(),
            in_order(&ids, case.order),
            "{}",
            case.name
        );
        let want_sel: Vec<_> = case
            .selected_after
            .iter()
            .map(|&n| ids[n].clone())
            .collect();
        assert_eq!(selected(&h), want_sel, "{}", case.name);
    }

    // A selected drag overlapping a named group keeps the group intact without adding extra chats.
    {
        let (mut h, ids) = drag_fixture();
        press_named(&mut h, &ids[1], false, false);
        press_named(&mut h, &ids[2], true, false);
        take_named(&mut h, &ids[1], ChatMenuItem::Group);
        let group = h.mutator.chat_store.read_chat_group(&ids[1]).unwrap();
        press_named(&mut h, &ids[2], false, false);
        press_named(&mut h, &ids[3], true, false);
        drag_named_rows(&mut h, &ids[3], -1);
        assert_eq!(
            h.visible_chat_identities(),
            in_order(&ids, [1, 2, 3, 0, 4, 5])
        );
        assert_eq!(selected(&h), ids[2..=3]);
        for id in &ids[1..=2] {
            assert_eq!(
                h.mutator.chat_store.read_chat_group(id),
                Some(group.clone())
            );
        }
        assert_eq!(h.mutator.chat_store.read_chat_group(&ids[3]), None);
    }

    // Scrolled selection lifts archived-bridged rows and closes up only working rows.
    {
        let (mut h, ids) = drag_fixture();
        let hidden = h.chat_index_of(&ids[2]);
        h.mutator.chats[hidden].chat.archived = true;
        press_named(&mut h, &ids[1], false, false);
        press_named(&mut h, &ids[3], true, false);
        h.mutator.sidebar_first_visible = 2;
        let pressed = h.chat_index_of(&ids[3]);
        let from = h.chat_row_center(pressed);
        h.mutator.begin_chat_row_drag(pressed, from);
        h.mutator.handle_pointer_drag((from.0, from.1 + 5.0));
        let carried = h.mutator.carried_chat_rows().expect("selection lifts");
        assert_eq!(
            identities(&h, &carried.block.collect::<Vec<_>>()),
            ids[1..=3]
        );
        let drag = held_drag(&h);
        assert_eq!(drag.rows, 2);
        assert_eq!(
            (drag.first_row, drag.grab),
            (1, f64::from(chat_row_height() / 2))
        );
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.mutator.end_pointer_drag(false);
    }

    {
        let mut h = HeadlessMutator::open();
        let chats = store_series(&mut h, "0000000000000000000000000000a", 5);
        h.focus();
        h.draw();
        let ids = identities(&h, &chats);

        press_row(&mut h, chats[1], false, false);
        assert_eq!(h.mutator.active_chat, Some(chats[1]));
        assert!(!h.mutator.multi_selection_shown());

        struct SelectStep {
            slot: usize,
            ctrl: bool,
            shift: bool,
            expected: &'static [usize],
        }
        const STEPS: &[SelectStep] = &[
            SelectStep {
                slot: 3,
                ctrl: true,
                shift: false,
                expected: &[1, 3],
            },
            SelectStep {
                slot: 4,
                ctrl: false,
                shift: true,
                expected: &[3, 4],
            },
            SelectStep {
                slot: 1,
                ctrl: true,
                shift: true,
                expected: &[1, 2, 3, 4],
            },
            SelectStep {
                slot: 2,
                ctrl: true,
                shift: false,
                expected: &[1, 3, 4],
            },
        ];
        for step in STEPS {
            press_row(&mut h, chats[step.slot], step.ctrl, step.shift);
            assert!(h.mutator.multi_selection_shown());
            assert_eq!(h.mutator.active_chat, None);
            let want: Vec<_> = step.expected.iter().map(|&n| ids[n].clone()).collect();
            assert_eq!(selected(&h), want);
        }

        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        assert_eq!(h.mutator.chat_panes().expect("panes").1.len(), 3);

        press_row(&mut h, chats[0], false, false);
        assert!(!h.mutator.multi_selection_shown());
        assert_eq!(h.mutator.active_chat, Some(chats[0]));
        assert!(h.mutator.chat_panes().is_none());

        press_row(&mut h, chats[0], true, false);
        assert_eq!(h.mutator.active_chat, Some(chats[0]));
        assert!(!h.mutator.multi_selection_shown());
    }

    // Pane title opens its chat alone, and every press on panes/waiting strips lands inside inspection boxes.
    {
        let mut h = HeadlessMutator::open();
        let first = h.store_chat("0000000000000000000000000000b101");
        let second = h.store_chat("0000000000000000000000000000b102");
        h.focus();
        h.draw();
        press_row(&mut h, first, false, false);
        press_row(&mut h, second, true, false);
        h.mutator.chats[second].shared.questions =
            vec![crate::questions::QuestionCard::asked_with_tool(
                vec![crate::questions::Question {
                    id: "q1".to_owned(),
                    header: String::new(),
                    text: "Which one?".to_owned(),
                    options: Vec::new(),
                }],
                true,
                None,
            )
            .unwrap()];
        h.settle_attention();
        h.draw();
        let (_, panes) = h.mutator.chat_panes().expect("both chats shown");
        let waiting = panes.iter().find(|p| p.chat == second).unwrap();
        let strip = waiting.layout.waiting.expect("waiting strip");
        assert_eq!(
            h.mutator.resolve_click_target(middle(strip)),
            Some(ClickTarget::ChatPane(second))
        );
        assert_eq!(
            h.mutator.click_target(middle(waiting.layout.title)),
            Some(ClickTarget::ChatPane(second))
        );
        let pointer = h.mutator.pointer_position.unwrap();
        assert!(h.mutator.chat_pane_at(pointer).is_none());
        let mut found = BTreeMap::new();
        for pane in &panes {
            found.extend(assert_inspection_covers_every_press(
                &h,
                probe_grid(pane.layout.pane, 7)
                    .into_iter()
                    .chain(probe_grid(pane.layout.title, 5))
                    .chain(
                        pane.layout
                            .waiting
                            .into_iter()
                            .flat_map(|s| probe_grid(s, 5)),
                    ),
                "the panes of two selected chats",
            ));
        }
        for target in [
            ClickTarget::ChatPane(first),
            ClickTarget::ChatPane(second),
            ClickTarget::PaneBody,
        ] {
            assert!(found.contains_key(&format!("{target:?}")), "{found:?}");
        }
        let title = waiting.layout.title;
        h.click_area(title);
        assert!(!h.mutator.multi_selection_shown());
        assert_eq!(h.mutator.active_chat, Some(second));
    }
}

#[test]
fn row_menu_grouping_and_store_observation() {
    seeddesk_test_seal::seal_test!();

    // Row menu acts on every selected chat; disabled Duplicate keeps menu open; outside row opens single menu.
    {
        let mut h = HeadlessMutator::open();
        let first = h.store_chat("0000000000000000000000000000c001");
        let second = h.store_chat("0000000000000000000000000000c002");
        let outside = h.store_chat("0000000000000000000000000000c003");
        h.focus();
        h.draw();
        press_row(&mut h, first, false, false);
        press_row(&mut h, second, true, false);

        h.secondary_click(h.chat_row_center(second));
        let menu = h.mutator.chat_menu.clone().expect("menu opens");
        assert_eq!(menu.targets.len(), 2);
        assert!(menu.items.contains(&ChatMenuItem::Duplicate));
        assert!(!menu.offers(ChatMenuItem::Duplicate));
        assert!(menu.items.contains(&ChatMenuItem::Group));
        let (_, dup) = crate::chat_menu_layout(&menu, h.mutator.width, h.mutator.height)
            .items
            .into_iter()
            .find(|(item, _)| *item == ChatMenuItem::Duplicate)
            .unwrap();
        h.click_area(dup);
        assert!(h.mutator.chat_menu.is_some());
        assert!(h.mutator.picker.is_none());
        h.mutator.close_chat_menu();

        take_menu_item(&mut h, first, ChatMenuItem::Priority(true));
        for chat in [first, second] {
            assert!(h.mutator.chats[chat].chat.high_priority);
            assert!(h
                .mutator
                .chat_store
                .read_chat_high_priority(h.mutator.chats[chat].identity()));
        }
        assert!(!h.mutator.chats[outside].chat.high_priority);

        h.mutator.chats[first].chat.auto_merge = true;
        take_menu_item(&mut h, second, ChatMenuItem::AutoMerge(false));
        for chat in [first, second] {
            assert!(!h.mutator.chats[chat].chat.auto_merge);
        }
        take_menu_item(&mut h, second, ChatMenuItem::AutoMerge(true));
        for chat in [first, second] {
            assert!(h.mutator.chats[chat].chat.auto_merge);
            assert!(h
                .mutator
                .chat_store
                .read_chat_auto_merge(h.mutator.chats[chat].identity()));
        }

        h.secondary_click(h.chat_row_center(outside));
        let menu = h.mutator.chat_menu.clone().expect("menu opens");
        assert_eq!(menu.targets, vec![menu.chat.clone()]);
        assert!(menu.disabled.is_empty());
        assert!(!menu.items.contains(&ChatMenuItem::Group));
    }

    // Grouping snaps members together, joins existing groups, and dissolves singletons on Ungroup.
    {
        let mut h = HeadlessMutator::open();
        let names = [
            "0000000000000000000000000000d001",
            "0000000000000000000000000000d002",
            "0000000000000000000000000000d003",
            "0000000000000000000000000000d004",
        ];
        for name in names {
            h.store_chat(name);
        }
        h.focus();
        h.draw();
        assert_eq!(
            h.visible_chat_identities(),
            names.map(str::to_owned).to_vec()
        );

        press_named(&mut h, names[0], false, false);
        press_named(&mut h, names[2], true, false);
        take_named(&mut h, names[0], ChatMenuItem::Group);
        let group = chat_group(&h, names[0]).expect("grouped");
        assert_eq!(chat_group(&h, names[2]), Some(group.clone()));
        assert_ne!(group, names[0]);
        assert_eq!(
            h.visible_chat_identities(),
            vec![names[0], names[2], names[1], names[3]]
        );
        let store = h.mutator.chat_store.clone();
        assert_eq!(store.read_chat_group(names[2]), Some(group.clone()));
        assert_eq!(store.read_chat_order(names[2]), Some(1));

        press_named(&mut h, names[2], false, false);
        press_named(&mut h, names[3], true, false);
        take_named(&mut h, names[3], ChatMenuItem::Group);
        assert_eq!(chat_group(&h, names[3]), Some(group.clone()));
        assert_eq!(
            h.visible_chat_identities(),
            vec![names[0], names[2], names[3], names[1]]
        );

        press_named(&mut h, names[3], false, false);
        take_named(&mut h, names[3], ChatMenuItem::Ungroup);
        assert_eq!(chat_group(&h, names[3]), None);
        assert_eq!(store.read_chat_group(names[3]), None);
        assert_eq!(chat_group(&h, names[0]), Some(group.clone()));
        assert_eq!(
            h.visible_chat_identities(),
            vec![names[0], names[2], names[3], names[1]]
        );

        take_named(&mut h, names[2], ChatMenuItem::Ungroup);
        for name in names {
            assert_eq!(chat_group(&h, name), None);
            assert_eq!(store.read_chat_group(name), None);
        }
    }

    {
        let mut h = HeadlessMutator::open();
        let first = "0000000000000000000000000000e001";
        let second = "0000000000000000000000000000e002";
        h.store_chat(first);
        h.store_chat(second);
        h.draw();
        let observe = |h: &mut HeadlessMutator, serial: u64| {
            let queries = [first, second]
                .map(|n| h.mutator.chat_sidecar_query(h.chat_index_of(n)))
                .to_vec();
            observe_sidecar_queries(h, serial, queries, BTreeSet::new(), true);
        };
        let store = h.mutator.chat_store.clone();
        let group = "0000000000000000000000000000e0ff";
        store.write_chat_group(first, group).unwrap();
        store.write_chat_group(second, group).unwrap();
        observe(&mut h, 1);
        for name in [first, second] {
            assert_eq!(chat_group(&h, name).as_deref(), Some(group));
        }
        let regrouped = "0000000000000000000000000000e0fe";
        store.write_chat_group(first, regrouped).unwrap();
        store.clear_chat_group(second).unwrap();
        observe(&mut h, 2);
        assert_eq!(chat_group(&h, first).as_deref(), Some(regrouped));
        assert_eq!(chat_group(&h, second), None);
    }
}

#[test]
fn broadcast_field_drops_mixed_handover_and_many_panes() {
    seeddesk_test_seal::seal_test!();

    // Shared field writes to every selected chat without overwriting private drafts, and empty Enter starts prepared openings.
    {
        let mut h = HeadlessMutator::open_with_guardian_and_providers();
        let talking = h.store_started_chat("0000000000000000000000000000f001", "Begin");
        let also = h.store_started_chat("0000000000000000000000000000f002", "Begin too");
        let fresh = h.store_chat("0000000000000000000000000000f003");
        h.focus();
        h.draw();

        press_row(&mut h, talking, false, false);
        h.type_text("my own words");
        press_row(&mut h, also, true, false);
        press_row(&mut h, fresh, true, false);
        assert!(h.mutator.multi_selection_shown());
        assert_eq!(h.mutator.broadcast.input.text(), "");

        h.type_text("Hello, all of you");
        assert_eq!(h.mutator.broadcast.input.text(), "Hello, all of you");
        assert_eq!(h.mutator.chats[talking].chat.input.text(), "my own words");
        h.press_key(Keysym::Return, None);
        h.settle_filesystem();
        for chat in [talking, also] {
            assert_eq!(pending_text(&h, chat), Some("Hello, all of you"));
        }
        assert_eq!(h.mutator.chats[talking].chat.input.text(), "my own words");
        assert_eq!(
            h.mutator.chats[fresh].chat.prepared,
            vec!["Hello, all of you".to_owned()]
        );
        assert_eq!(h.mutator.broadcast.input.text(), "");

        h.press_key(Keysym::Return, None);
        assert!(h.mutator.chats[fresh].shared.pending_submission.is_some());
    }

    {
        let mut h = HeadlessMutator::open_with_guardian_and_providers();
        let talking = h.store_started_chat("0000000000000000000000000000f101", "Begin");
        let also = h.store_started_chat("0000000000000000000000000000f102", "Begin too");
        let linked = h.store_chat("0000000000000000000000000000f103");
        h.resize(INITIAL_WIDTH, 1200);
        h.focus();
        h.draw();
        press_row(&mut h, talking, false, false);
        press_row(&mut h, also, true, false);
        assert!(h.mutator.multi_selection_shown());

        let from = h.chat_row_center(linked);
        let over = (
            f64::from(h.mutator.sidebar_width + 200),
            f64::from(h.mutator.height / 2),
        );
        h.press_and_hold(from);
        h.carry(from, over);
        assert!(h
            .mutator
            .chat_link_drag_view()
            .expect("chat link drag")
            .target
            .is_some());
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.let_go(over);
        h.settle_filesystem();

        assert_eq!(selected(&h), identities(&h, &[talking, also]));
        let id = h.mutator.chats[linked].identity().to_owned();
        let links: Vec<_> = h
            .mutator
            .broadcast
            .pictures
            .iter()
            .filter_map(|p| p.chat.as_ref().map(|l| l.identity.clone()))
            .collect();
        assert_eq!(links, [id.as_str()]);
        for chat in [talking, also] {
            assert!(h.mutator.chats[chat].chat.pictures.is_empty());
        }
        let message = h.mutator.broadcast.draft_message();
        assert!(
            message.starts_with("[Chat: ") && message.ends_with(&format!("](chat:{id})")),
            "{message:?}"
        );

        h.press_key(Keysym::Return, None);
        h.settle_filesystem();
        for chat in [talking, also] {
            assert_eq!(pending_text(&h, chat), Some(message.as_str()));
        }
        assert!(h.mutator.broadcast.pictures.is_empty());
    }

    // One handover model row appears while any selected chat is mixed and vanishes once none is.
    {
        let mut h = HeadlessMutator::open_with_providers();
        let ordinary = h.store_chat("00000000000000000000000000001001");
        let mixed = h.store_mixed_chat("00000000000000000000000000001002");
        h.focus();
        h.draw();
        press_row(&mut h, ordinary, false, false);
        press_row(&mut h, mixed, true, false);
        h.settle();
        assert!(h.mutator.broadcast.agent.is_mixed());
        let (model, area) = crate::handover_layout(
            h.mutator.sidebar_width,
            i32::try_from(h.mutator.width).unwrap(),
            i32::try_from(h.mutator.height).unwrap(),
            h.mutator.field_rows(),
            &h.mutator.shown_handover_models().unwrap(),
        )[0];
        assert_eq!(
            h.mutator.click_target(middle(area)),
            Some(ClickTarget::HandTurn(model))
        );
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);

        press_row(&mut h, mixed, true, false);
        let third = h.store_chat("00000000000000000000000000001003");
        h.draw();
        press_row(&mut h, third, true, false);
        h.settle();
        assert!(h.mutator.multi_selection_shown());
        assert!(!h.mutator.broadcast.agent.is_mixed());
    }

    // Many selected chats tighten pane density and wheel-scroll only the hovered pane.
    {
        let mut h = HeadlessMutator::open();
        let long: String = (0..60).map(|line| format!("line {line}\n")).collect();
        let chats: Vec<_> = (0..12)
            .map(|n| h.store_started_chat(&format!("0000000000000000000000000000{n:04x}"), &long))
            .collect();
        h.focus();
        h.draw();
        let ids = identities(&h, &chats);
        select_run(&mut h, &ids);
        assert_eq!(h.mutator.last_render_error, None);
        let (density, panes) = h.mutator.chat_panes().expect("panes shown");
        assert_eq!(panes.len(), 12);
        assert!(density > crate::PaneDensity::Normal, "{density:?}");

        let before: Vec<_> = panes
            .iter()
            .map(|p| h.mutator.chats[p.chat].chat.scroll)
            .collect();
        h.wheel(middle(panes[0].layout.transcript), -3);
        let after: Vec<_> = panes
            .iter()
            .map(|p| h.mutator.chats[p.chat].chat.scroll)
            .collect();
        assert_ne!(after[0], before[0]);
        assert_eq!(&after[1..], &before[1..]);
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
    }
}

#[test]
fn header_stop_settings_and_vm_controls_act_on_selection() {
    seeddesk_test_seal::seal_test!();

    // Stop acts only on running selected chats and hides when all selected chats are at rest.
    {
        let mut h = HeadlessMutator::open();
        let chats: Vec<_> = (1..=5)
            .map(|n| h.store_started_chat(&format!("0000000000000000000000000000e00{n}"), "Begin"))
            .collect();
        let [first, second, resting, outside, quiet] = chats.try_into().unwrap();
        h.focus();
        h.draw();
        for chat in [first, second, outside] {
            h.attach_host(chat);
            h.mutator.chats[chat].chat.status = ChatStatus::Streaming;
            assert!(h.mutator.chats[chat].agent_is_running());
        }
        for chat in [resting, quiet] {
            h.attach_host(chat);
            h.mutator.chats[chat].chat.status = ChatStatus::Ready;
            assert!(!h.mutator.chats[chat].agent_is_running());
        }
        press_row(&mut h, first, false, false);
        press_row(&mut h, second, true, false);
        press_row(&mut h, resting, true, false);
        assert!(h.mutator.multi_selection_shown());
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        assert!(h.mutator.header_stop_is_offered());
        let stop = crate::header_stop_area(h.mutator.sidebar_width, h.mutator.width, false);
        assert_eq!(
            h.mutator.click_target(middle(stop)),
            Some(ClickTarget::StopAgent)
        );
        h.keep_frame("selection-stop");
        let stopped = |h: &mut HeadlessMutator| {
            host_requests(h, |cmd| {
                matches!(cmd, ChatHostWireCommand::Stop).then_some(())
            })
            .into_iter()
            .map(|(req, ())| req.identity)
            .collect::<Vec<_>>()
        };
        let _ = stopped(&mut h);
        h.click_area(stop);
        assert_eq!(stopped(&mut h), identities(&h, &[first, second]));

        press_row(&mut h, resting, false, false);
        press_row(&mut h, quiet, true, false);
        assert!(h.mutator.multi_selection_shown());
        assert!(!h.mutator.header_stop_is_offered());
        assert_ne!(
            h.mutator.click_target(middle(stop)),
            Some(ClickTarget::StopAgent)
        );
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
    }

    {
        let mut h = HeadlessMutator::open();
        h.mutator.settings.enabled_providers = Backend::ALL.into();
        let codex = h.store_chat("0000000000000000000000000000e101");
        let claude = h.store_chat("0000000000000000000000000000e102");
        let gemini = h.store_chat("0000000000000000000000000000e103");
        let outside = h.store_chat("0000000000000000000000000000e104");
        for (chat, model) in [
            (codex, AgentModel::CodexSol),
            (claude, AgentModel::ClaudeOpus),
            (gemini, AgentModel::GeminiNeon),
            (outside, AgentModel::ClaudeOpus),
        ] {
            h.mutator.chats[chat].chat.agent = ChatAgent::chosen(model);
            h.attach_host(chat);
            h.mutator.chats[chat].shared.owner_active = true;
        }
        h.focus();
        h.draw();
        press_row(&mut h, codex, false, false);
        press_row(&mut h, claude, true, false);
        press_row(&mut h, gemini, true, false);
        assert!(h.mutator.multi_selection_shown());
        h.draw();

        let control = h.mutator.chat_settings_control_area();
        assert_eq!(
            h.mutator.click_target(middle(control)),
            Some(ClickTarget::ChatSettings)
        );
        h.click_area(control);
        h.settle_filesystem();
        let menu = h
            .mutator
            .active_chat_settings_menu()
            .expect("settings menu");
        let mut chats = identities(&h, &[codex, claude, gemini]);
        chats.sort_unstable();
        assert_eq!(menu.chats, chats);
        assert!(menu.subagent_choices);
        assert_eq!(menu.shown.limit, Some(None));
        assert_eq!(menu.models, None);
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.keep_frame("selection-settings");

        let twenty = SUBAGENT_LIMIT_CHOICES
            .iter()
            .position(|l| *l == Some(20))
            .unwrap();
        let chip = chat_settings_menu_layout(&menu, h.mutator.width, h.mutator.height)
            .subagent_chips
            .into_iter()
            .find(|(choice, _)| *choice == twenty)
            .unwrap()
            .1;
        h.click_area(chip);
        h.settle_filesystem();
        let limit = |h: &HeadlessMutator, chat: usize| {
            h.mutator
                .chat_store
                .read_subagent_limit(h.mutator.chats[chat].identity())
                .unwrap()
                .limit
        };
        assert_eq!(limit(&h, codex), Some(20));
        assert_eq!(limit(&h, claude), Some(20));
        assert_eq!(limit(&h, gemini), None);
        assert_eq!(limit(&h, outside), None);
        assert_eq!(
            h.mutator.active_chat_settings_menu().unwrap().shown.limit,
            Some(Some(20))
        );

        h.mutator.chats[codex].chat.subagent_limit.limit = Some(5);
        assert_eq!(
            h.mutator.active_chat_settings_menu().unwrap().shown.limit,
            None
        );

        let offered = PickerGrid::offering(&h.mutator.settings.enabled_providers)
            .choices()
            .next()
            .expect("offered model");
        let key = offered.key().to_owned();
        let make_coordinator = |h: &mut HeadlessMutator, chat: usize| {
            let id = h.mutator.chats[chat].identity().to_owned();
            let change = CoordinatorChange::SwitchOn { own: key.clone() };
            h.mutator.chats[chat].chat.coordinator = h
                .mutator
                .chat_store
                .change_coordinator_setting(&id, &change)
                .unwrap();
        };
        make_coordinator(&mut h, codex);
        let menu = h.mutator.active_chat_settings_menu().unwrap();
        assert!(menu.shown.switch_mixed() && !menu.shown.switched_on() && menu.models.is_some());
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.keep_frame("selection-some-coordinators");

        make_coordinator(&mut h, claude);
        make_coordinator(&mut h, gemini);
        let menu = h.mutator.active_chat_settings_menu().unwrap();
        assert!(menu.shown.switched_on() && menu.shown.allows(&key));
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.keep_frame("selection-coordinators");
        let stored = |h: &HeadlessMutator, chat: usize| {
            h.mutator
                .chat_store
                .read_coordinator_setting(h.mutator.chats[chat].identity())
                .unwrap()
                .unwrap()
        };

        let codex_id = h.mutator.chats[codex].identity().to_owned();
        h.mutator.chats[codex].chat.coordinator = h
            .mutator
            .chat_store
            .change_coordinator_setting(
                &codex_id,
                &CoordinatorChange::InheritSubagentLimits { enabled: true },
            )
            .unwrap();
        let menu = h.mutator.active_chat_settings_menu().unwrap();
        assert_eq!(menu.shown.inherit_subagent_limits, 1);
        assert!(!menu.shown.inherits_subagent_limits());
        let inherit = chat_settings_menu_layout(&menu, h.mutator.width, h.mutator.height)
            .inherit_subagent_limits
            .unwrap();
        h.click_area(inherit);
        h.settle_filesystem();
        for chat in [codex, claude, gemini] {
            assert!(stored(&h, chat).inherit_subagent_limits);
        }
        assert!(h
            .mutator
            .active_chat_settings_menu()
            .unwrap()
            .shown
            .inherits_subagent_limits());
        assert!(h
            .mutator
            .chat_store
            .read_coordinator_setting(h.mutator.chats[outside].identity())
            .unwrap()
            .is_none());
        h.click_area(inherit);
        h.settle_filesystem();
        for chat in [codex, claude, gemini] {
            assert!(!stored(&h, chat).inherit_subagent_limits);
        }

        let toggle = chat_settings_menu_layout(&menu, h.mutator.width, h.mutator.height)
            .model_toggles
            .into_iter()
            .find(|(choice, _)| *choice == offered)
            .unwrap()
            .1;
        h.click_area(toggle);
        h.settle_filesystem();
        for chat in [codex, claude, gemini] {
            assert!(!stored(&h, chat).allows(&key) && stored(&h, chat).enabled);
        }

        let switch = chat_settings_menu_layout(
            &h.mutator.active_chat_settings_menu().unwrap(),
            h.mutator.width,
            h.mutator.height,
        )
        .switch;
        h.click_area(switch);
        h.settle_filesystem();
        for chat in [codex, claude, gemini] {
            assert!(!stored(&h, chat).enabled);
            assert!(
                !h.mutator.chats[chat]
                    .chat
                    .coordinator
                    .as_ref()
                    .unwrap()
                    .enabled
            );
        }

        let _ = host_requests(&mut h, |_| Some(()));
        h.click_area(switch);
        let requests = host_requests(&mut h, |cmd| match cmd {
            ChatHostWireCommand::CoordinatorDecision { decision } => Some(decision.clone()),
            _ => None,
        });
        assert_eq!(
            requests
                .iter()
                .map(|(r, _)| r.identity.clone())
                .collect::<Vec<_>>(),
            chats
        );
        assert!(requests
            .iter()
            .all(|(_, d)| *d == CoordinatorDecisionWire::SwitchOn));
        assert_eq!(
            h.mutator.active_chat_settings_menu().unwrap().pressed,
            Some(CoordinatorDecisionWire::SwitchOn)
        );
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.keep_frame("selection-switching-on");
        let mut requests = requests.into_iter();
        let answer = |h: &mut HeadlessMutator, req: FrontendHostOperationRequest| {
            h.mutator
                .chat_store
                .change_coordinator_setting(
                    &req.identity,
                    &CoordinatorChange::SwitchOn { own: key.clone() },
                )
                .unwrap();
            accept_host_command_and_poll(h, req, "done");
            h.settle_filesystem();
        };
        answer(&mut h, requests.next().unwrap().0);
        assert!(h
            .mutator
            .active_chat_settings_menu()
            .unwrap()
            .pressed
            .is_some());
        for (req, _) in requests {
            answer(&mut h, req);
        }
        let menu = h.mutator.active_chat_settings_menu().unwrap();
        assert_eq!(menu.pressed, None);
        assert!(menu.shown.switched_on());

        press_row(&mut h, outside, false, false);
        assert!(h.mutator.active_chat_settings_menu().is_none());
    }

    // Header VM control grants missing VMs, blocks repeat presses while pending, and releases all once granted.
    {
        let mut h = HeadlessMutator::open();
        let ready = h.store_chat("0000000000000000000000000000e201");
        let first = h.store_chat("0000000000000000000000000000e202");
        let second = h.store_chat("0000000000000000000000000000e203");
        let outside = h.store_chat("0000000000000000000000000000e204");
        for chat in [ready, first, second, outside] {
            h.attach_host(chat);
            h.mutator.chats[chat].shared.owner_active = true;
        }
        h.mutator.chats[ready].shared.vm = Some(vm_in("ready"));
        h.focus();
        h.draw();
        press_row(&mut h, ready, false, false);
        press_row(&mut h, first, true, false);
        press_row(&mut h, second, true, false);
        assert!(h.mutator.multi_selection_shown());

        assert_eq!(
            h.mutator.vm_control_view().expect("vm control").label,
            "Grant VMs"
        );
        let control = crate::header_vm_area(
            h.mutator.sidebar_width,
            h.mutator.width,
            false,
            h.mutator.header_stop_is_offered(),
            false,
        );
        assert_eq!(
            h.mutator.click_target(middle(control)),
            Some(ClickTarget::VmControl)
        );
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.keep_frame("selection-grant-vms");

        let vm_decisions = |h: &mut HeadlessMutator| {
            host_requests(h, |cmd| match cmd {
                ChatHostWireCommand::VmControl { action, .. } => Some(*action),
                _ => None,
            })
            .into_iter()
            .map(|(r, a)| (r.identity, a))
            .collect::<Vec<_>>()
        };
        let _ = vm_decisions(&mut h);
        // The label stays the same when one recipient already got its VM.
        // Releasing this press must not grant the remaining chat a VM.
        h.press_and_hold(middle(control));
        h.mutator.chats[first].shared.vm = Some(vm_in("ready"));
        h.mutator.frames.invalidate();
        h.draw();
        h.let_go(middle(control));
        assert!(vm_decisions(&mut h).is_empty());
        h.mutator.chats[first].shared.vm = None;
        h.mutator.frames.invalidate();
        h.draw();
        h.click_area(control);
        assert_eq!(
            vm_decisions(&mut h),
            identities(&h, &[first, second])
                .into_iter()
                .map(|c| (c, VmControlActionWire::Grant))
                .collect::<Vec<_>>()
        );
        assert_eq!(h.mutator.vm_control_view().unwrap().label, "Granting VMs");
        h.click_area(control);
        assert!(vm_decisions(&mut h).is_empty());

        for chat in [first, second] {
            h.mutator.chats[chat].shared.vm = Some(vm_in("waiting"));
        }
        assert_eq!(h.mutator.vm_control_view().unwrap().label, "Take VMs away");
        h.mutator.frames.invalidate();
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.keep_frame("selection-take-vms-away");
        h.click_area(control);
        assert_eq!(
            vm_decisions(&mut h),
            identities(&h, &[ready, first, second])
                .into_iter()
                .map(|c| (c, VmControlActionWire::Release))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn stacked_list_and_grouped_drag_geometry_and_scrolling() {
    seeddesk_test_seal::seal_test!();

    // Tall selection closes up into one row, travels down, and opens around the held row.
    {
        let (mut h, ids, _) = list_fixture(24);
        select_run(&mut h, &ids[0..12]);
        let pressed = h.chat_row_center(h.chat_index_of(&ids[3]));
        let to = (pressed.0, pressed.1 + 4.0 * stride());
        h.press_and_hold(pressed);
        h.carry(pressed, to);
        let carried = h.mutator.carried_chat_rows().expect("carried");
        assert_eq!(
            identities(
                &h,
                &h.mutator
                    .visible_chats()
                    .into_iter()
                    .filter(|i| carried.block.contains(i))
                    .collect::<Vec<_>>()
            ),
            ids[0..12]
        );
        assert_eq!(carried.first_row, 0);
        assert_eq!(carried.top, crate::chat_list_row_top(4, 0, false));
        let expected = [&ids[12..16], &ids[0..12], &ids[16..]].concat();
        assert_eq!(h.visible_chat_identities(), expected);
        h.draw();
        h.keep_frame("a twelve-chat stack over a shorter list");
        assert_eq!(h.mutator.last_render_error, None);

        h.let_go(to);
        h.settle_filesystem();
        assert_eq!(h.visible_chat_identities(), expected);
        assert_eq!(selected(&h), ids[0..12]);
        for (place, id) in h.visible_chat_identities().iter().enumerate() {
            assert_eq!(h.mutator.chat_store.read_chat_order(id), Some(place as u32));
        }
        assert_eq!(h.mutator.sidebar_first_visible, 0);
        assert_eq!(h.chat_row_center(h.chat_index_of(&ids[3])), to);
    }

    // Picking up and dropping in place restores list order and scroll position.
    {
        let (mut h, ids, _) = list_fixture(24);
        select_run(&mut h, &ids[6..18]);
        h.mutator.sidebar_first_visible = 5;
        h.draw();
        let found = h.visible_chat_identities();
        let pressed = h.chat_row_center(h.chat_index_of(&ids[9]));
        let nudged = (pressed.0, pressed.1 + 6.0);
        h.press_and_hold(pressed);
        h.carry(pressed, nudged);
        let carried = h.mutator.carried_chat_rows().expect("carried");
        assert_eq!(carried.first_row, 2);
        assert_eq!(carried.top, crate::chat_list_row_top(9, 5, false) + 6);
        assert_eq!(held_drag(&h).grab, f64::from(chat_row_height() / 2));
        assert_eq!(h.visible_chat_identities(), found);
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.let_go(nudged);
        h.settle_filesystem();
        assert_eq!(h.visible_chat_identities(), found);
        assert_eq!(h.mutator.sidebar_first_visible, 5);
    }

    // Stack started above pointer catches up at the top edge and moves down immediately on reversal.
    {
        let (mut h, ids, _) = list_fixture(24);
        select_run(&mut h, &ids[0..12]);
        let pressed = h.chat_row_center(h.chat_index_of(&ids[5]));
        let grip = pressed.1 - f64::from(crate::chat_list_row_top(5, 0, false));
        let up = (pressed.0, pressed.1 - 3.0 * stride());
        h.press_and_hold(pressed);
        h.carry(pressed, up);
        let drag = held_drag(&h);
        assert_eq!(drag.grab, up.1 - f64::from(chat_list_top(false)));
        assert_eq!(drag.top(), f64::from(chat_list_top(false)));
        assert_eq!(h.visible_chat_identities(), ids);

        let down = (up.0, up.1 + 2.0 * stride());
        h.carry(up, down);
        assert_eq!(
            h.mutator.carried_chat_rows().unwrap().top,
            crate::chat_list_row_top(2, 0, false)
        );
        let moved = [&ids[12..14], &ids[0..12], &ids[14..]].concat();
        assert_eq!(h.visible_chat_identities(), moved);
        assert!(held_drag(&h).grab > grip);
        h.let_go(down);
        h.settle_filesystem();
        assert_eq!(h.visible_chat_identities(), moved);
    }

    // Wheel scrolls the closed-up list under a held stack.
    {
        let (mut h, ids, capacity) = list_fixture(24);
        select_run(&mut h, &ids[0..12]);
        let pressed = h.chat_row_center(h.chat_index_of(&ids[0]));
        let held = (pressed.0, pressed.1 + 2.0 * stride());
        h.press_and_hold(pressed);
        h.carry(pressed, held);
        assert_eq!(h.visible_chat_identities()[2], ids[0]);
        h.wheel(held, 2);
        let first = held_drag(&h).first_row;
        assert!((1..=13 - capacity).contains(&first), "scrolled to {first}");
        assert_eq!(h.visible_chat_identities()[first + 2], ids[0]);
        h.let_go(held);
        h.settle_filesystem();
        assert_eq!(h.visible_chat_identities()[first + 2], ids[0]);
        assert_eq!(h.mutator.sidebar_first_visible, first);
    }

    {
        let (mut h, ids, _) = grouped_fixture();
        let from = h.chat_row_center(h.chat_index_of(&ids[2]));
        let to = (from.0, from.1 + 3.0 * stride());
        h.press_and_hold(from);
        h.carry(from, to);
        let carried = h.mutator.carried_chat_rows().expect("carried");
        assert_eq!(carried.block.len(), 3);
        assert_eq!(carried.pressed, h.chat_index_of(&ids[2]));
        h.draw();
        h.keep_frame("a three-chat fan-out carried as one stack");
        assert_eq!(h.mutator.last_render_error, None);
        h.let_go(to);
        h.settle_filesystem();
        assert_eq!(
            h.visible_chat_identities(),
            in_order(&ids, [0, 4, 5, 1, 2, 3])
        );
        assert_eq!(crate::carried_stack_count_label(3), "3 chats");
    }
    {
        let (mut h, ids, group) = grouped_fixture();
        let from = h.chat_row_center(h.chat_index_of(&ids[3]));
        let to = (from.0, from.1 - 2.0 * stride());
        h.press_and_hold(from);
        h.carry(from, to);
        let carried = h.mutator.carried_chat_rows().expect("carried");
        assert_eq!(
            identities(&h, &carried.block.clone().collect::<Vec<_>>()),
            [ids[3].clone()]
        );
        assert!(carried.inside_group);
        let order = in_order(&ids, [0, 3, 1, 2, 4, 5]);
        assert_eq!(h.visible_chat_identities(), order);
        h.keep_frame("a grouped chat held at the top of its group");
        let slot = Area {
            x: 0,
            y: crate::chat_list_row_top(1, carried.first_row, false),
            width: SIDEBAR_PADDING,
            height: chat_row_height(),
        };
        assert!(
            h.window_frame()
                .count_color(Some(slot), chat_group_color(&group), 0)
                > 0
        );
        h.let_go(to);
        h.settle_filesystem();
        assert_eq!(h.visible_chat_identities(), order);
        for (place, id) in order.iter().enumerate() {
            assert_eq!(h.mutator.chat_store.read_chat_order(id), Some(place as u32));
        }
        for id in &ids[1..=3] {
            assert_eq!(
                h.mutator.chat_store.read_chat_group(id),
                Some(group.clone())
            );
        }
    }
    {
        let (mut h, ids, _) = grouped_fixture();
        let from = h.chat_row_center(h.chat_index_of(&ids[3]));
        let inside = (from.0, from.1 - 2.0 * stride());
        let above = (from.0, from.1 - 3.0 * stride());
        h.press_and_hold(from);
        h.carry(from, inside);
        assert_eq!(
            h.visible_chat_identities(),
            in_order(&ids, [0, 3, 1, 2, 4, 5])
        );
        h.carry(inside, above);
        let carried = h.mutator.carried_chat_rows().expect("carried");
        assert_eq!(
            identities(&h, &carried.block.clone().collect::<Vec<_>>()),
            ids[1..=3]
        );
        assert!(!carried.inside_group);
        assert_eq!(carried.pressed, h.chat_index_of(&ids[3]));
        h.let_go(above);
        h.settle_filesystem();
        assert_eq!(
            h.visible_chat_identities(),
            in_order(&ids, [1, 2, 3, 0, 4, 5])
        );
    }
    {
        let (mut h, ids, _) = grouped_fixture();
        let from = h.chat_row_center(h.chat_index_of(&ids[1]));
        let away = (from.0, from.1 + 3.0 * stride());
        let back = (from.0, from.1 + stride());
        h.press_and_hold(from);
        h.carry(from, away);
        assert_eq!(held_drag(&h).rows, 3);
        assert_eq!(
            h.visible_chat_identities(),
            in_order(&ids, [0, 4, 1, 2, 3, 5])
        );
        h.carry(away, back);
        assert_eq!(held_drag(&h).rows, 1);
        assert_eq!(
            h.visible_chat_identities(),
            in_order(&ids, [0, 2, 1, 3, 4, 5])
        );
        h.let_go(back);
        h.settle_filesystem();
        assert_eq!(
            h.visible_chat_identities(),
            in_order(&ids, [0, 2, 1, 3, 4, 5])
        );
    }

    // Holding a stack past the list end scrolls at normal then fast cadence up to the last closed-up row.
    {
        let (mut h, ids, capacity) = list_fixture(40);
        let closed_up = 29;
        select_run(&mut h, &ids[0..12]);
        let pressed = h.chat_row_center(h.chat_index_of(&ids[0]));
        let last = f64::from(crate::chat_list_row_top(capacity - 1, 0, false));
        let past = (
            pressed.0,
            last + pressed.1 - f64::from(chat_list_top(false)) + stride() / 2.0,
        );
        h.press_and_hold(pressed);
        h.carry(pressed, past);
        assert_eq!(held_drag(&h).first_row, 0);
        h.mutator.scroll_held_chat_stack();
        assert_eq!(held_drag(&h).first_row, 0);
        for scrolled in 1..=3 {
            h.advance(CHAT_DRAG_SCROLL_INTERVAL);
            h.mutator.scroll_held_chat_stack();
            assert_eq!(held_drag(&h).first_row, scrolled);
            assert_eq!(h.visible_chat_identities()[scrolled + capacity - 1], ids[0]);
        }
        let further = (past.0, past.1 + stride());
        h.carry(past, further);
        for scrolled in 4..=5 {
            h.advance(CHAT_DRAG_FAST_SCROLL_INTERVAL);
            h.mutator.scroll_held_chat_stack();
            assert_eq!(held_drag(&h).first_row, scrolled);
        }
        for _ in 0..closed_up {
            h.advance(CHAT_DRAG_FAST_SCROLL_INTERVAL);
            h.mutator.scroll_held_chat_stack();
        }
        assert_eq!(held_drag(&h).first_row, closed_up - capacity);
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.let_go(further);
        h.settle_filesystem();
        assert_eq!(
            h.visible_chat_identities(),
            [&ids[12..], &ids[0..12]].concat()
        );
        assert_eq!(selected(&h), ids[0..12]);
    }
}

#[test]
fn shared_and_private_opening_durability_retries_and_caret_motion() {
    seeddesk_test_seal::seal_test!();

    // Busy gating until every prepared write completes, then accepts a second opening.
    {
        let (mut w, chats, exec) = held_shared_opening();
        w.type_text("One opening for both");
        w.press_key(Keysym::Return, None);
        assert!(w.mutator.broadcast_busy());
        w.type_text("ignored while saving");
        w.press_key(Keysym::Return, None);
        assert_eq!(w.mutator.broadcast.input.text(), "One opening for both");
        let mut prepared_writes = 0;
        while let Some(c) = exec.execute_next() {
            prepared_writes += usize::from(c.0.starts_with("prepared:"));
            exec.deliver(c);
            w.mutator.poll_filesystem();
            if prepared_writes < 2 {
                assert!(w.mutator.broadcast_busy());
                assert_eq!(w.mutator.broadcast.input.text(), "One opening for both");
            }
        }
        assert_eq!(prepared_writes, 2);
        assert!(!w.mutator.broadcast_busy());
        assert_eq!(w.mutator.broadcast.input.text(), "");
        assert!(exec.execute_next().is_none());
        for i in chats {
            assert_eq!(w.mutator.chats[i].chat.prepared, ["One opening for both"]);
            assert_eq!(
                w.mutator
                    .chat_store
                    .read_chat_prepared(w.mutator.chats[i].identity()),
                ["One opening for both"]
            );
        }
        w.type_text("The second opening");
        w.press_key(Keysym::Return, None);
        drain_disk_queue(&mut w, &exec);
        for i in chats {
            assert_eq!(
                w.mutator.chats[i].chat.prepared,
                ["One opening for both", "The second opening"]
            );
        }
    }

    // Shared opening never spends a fresh chat's private rich draft.
    {
        let (mut w, [first, _], exec) = held_shared_opening();
        let mark = char::from_u32(PICTURE_MARK_FIRST).unwrap();
        let chat = &mut w.mutator.chats[first].chat;
        chat.input = Editor::with_text(format!("private {mark}"));
        chat.input_history
            .try_paste(&mut chat.input, " with undo")
            .unwrap();
        chat.pictures
            .push(picture(mark, "/state/private.png", 10, 10));
        let before = chat.draft_projection_snapshot().unwrap();
        w.type_text("shared opening");
        w.press_key(Keysym::Return, None);
        drain_disk_queue(&mut w, &exec);
        assert!(w.mutator.chats[first]
            .chat
            .matches_draft_projection(&before));
        assert_eq!(
            w.mutator.chats[first].chat.pictures[0].path,
            PathBuf::from("/state/private.png")
        );
        assert_eq!(w.mutator.chats[first].chat.prepared, ["shared opening"]);
    }

    // Retry sends only to the failed destination.
    {
        let (mut w, [first, second], exec) = held_shared_opening();
        let failed = w
            .mutator
            .chat_store
            .prepared_path(w.mutator.chats[second].identity());
        fs::create_dir(&failed).unwrap();
        w.type_text("keep until both have it");
        w.press_key(Keysym::Return, None);
        drain_disk_queue(&mut w, &exec);
        assert!(!w.mutator.broadcast_busy());
        assert_eq!(w.mutator.broadcast.input.text(), "keep until both have it");
        let notice = w.mutator.notice.as_deref().unwrap();
        assert!(notice.contains("Not sent to 1 chat yet."));
        assert!(notice.contains("The message stays here; press Enter"));
        assert_eq!(
            w.mutator.chats[first].chat.prepared,
            ["keep until both have it"]
        );
        assert!(w.mutator.chats[second].chat.prepared.is_empty());
        fs::remove_dir(&failed).unwrap();
        w.press_key(Keysym::Return, None);
        let expected_key = format!("prepared:{}", w.mutator.chats[second].identity());
        let mut prepared_keys = Vec::new();
        while let Some(c) = exec.execute_next() {
            if c.0.starts_with("prepared:") {
                prepared_keys.push(c.0.clone());
            }
            exec.deliver(c);
            w.mutator.poll_filesystem();
        }
        assert_eq!(prepared_keys, [expected_key]);
        assert_eq!(w.mutator.broadcast.input.text(), "");
        for i in [first, second] {
            assert_eq!(
                w.mutator.chats[i].chat.prepared,
                ["keep until both have it"]
            );
        }
    }

    // Admission refusal preserves text and receipts for retry.
    {
        let (mut w, [first, second], exec) = held_shared_opening();
        for n in 0..126 {
            assert!(w
                .mutator
                .filesystem(
                    format!("fill:{n}"),
                    crate::frontend::filesystem::ProgressLabel::silent(),
                    || (),
                    |_, ()| {},
                )
                .unwrap());
        }
        w.type_text("admit one, retain the other");
        w.press_key(Keysym::Return, None);
        drain_disk_queue(&mut w, &exec);
        assert_eq!(
            w.mutator.chats[first].chat.prepared,
            ["admit one, retain the other"]
        );
        assert!(w.mutator.chats[second].chat.prepared.is_empty());
        assert_eq!(
            w.mutator.broadcast.input.text(),
            "admit one, retain the other"
        );
        w.press_key(Keysym::Return, None);
        drain_disk_queue(&mut w, &exec);
        for i in [first, second] {
            assert_eq!(
                w.mutator.chats[i].chat.prepared,
                ["admit one, retain the other"]
            );
        }
    }

    // Shared opening waits behind a private preparation without spending it.
    {
        let (mut w, [first, second], exec) = held_shared_opening();
        w.mutator.chats[first].chat.input = Editor::with_text("private opening".to_owned());
        w.mutator
            .prepare_message(first, "private opening".to_owned());
        w.type_text("shared after private");
        w.press_key(Keysym::Return, None);
        assert!(w.mutator.broadcast_busy());
        drain_disk_queue(&mut w, &exec);
        assert_eq!(
            w.mutator.chats[first].chat.prepared,
            ["private opening", "shared after private"]
        );
        assert_eq!(
            w.mutator.chats[second].chat.prepared,
            ["shared after private"]
        );
        assert_eq!(w.mutator.broadcast.input.text(), "");
    }

    // Retry uses latest edit and selection while keeping successful receipts.
    {
        let (mut w, [first, second], exec) = held_shared_opening();
        let failed = w
            .mutator
            .chat_store
            .prepared_path(w.mutator.chats[second].identity());
        fs::create_dir(&failed).unwrap();
        w.type_text("first attempt");
        w.press_key(Keysym::Return, None);
        drain_disk_queue(&mut w, &exec);
        let third = w.store_chat("0000000000000000000000000000b219");
        w.mutator.chat_selection.chats = identities(&w, &[first, third]);
        w.mutator.insert_broadcast_text(" updated");
        fs::remove_dir(failed).unwrap();
        w.mutator.send_to_selected_chats();
        drain_disk_queue(&mut w, &exec);
        assert_eq!(w.mutator.chats[first].chat.prepared, ["first attempt"]);
        assert!(w.mutator.chats[second].chat.prepared.is_empty());
        assert_eq!(
            w.mutator.chats[third].chat.prepared,
            ["first attempt updated"]
        );
        assert!(w.mutator.broadcast.input.text().is_empty());
    }

    // Completing after navigating to one chat clears without a missing-recipient banner.
    {
        let (mut w, [first, second], exec) = held_shared_opening();
        w.type_text("delivered while navigating");
        w.press_key(Keysym::Return, None);
        w.mutator.select_chat(first);
        assert!(w.mutator.chat_selection.chats.is_empty());
        drain_disk_queue(&mut w, &exec);
        assert!(w.mutator.broadcast.input.text().is_empty());
        assert!(w
            .mutator
            .notice
            .as_deref()
            .is_none_or(|t| !t.starts_with("Not sent to ")));
        for i in [first, second] {
            assert_eq!(
                w.mutator.chats[i].chat.prepared,
                ["delivered while navigating"]
            );
        }
    }

    // Caret motion or click while busy does not retain delivered text.
    enum BusyCaretAction {
        KeyLeft,
        ClickField,
    }
    struct BusyCaretCase {
        name: &'static str,
        text: &'static str,
        action: BusyCaretAction,
    }
    const BUSY_CARET_CASES: &[BusyCaretCase] = &[
        BusyCaretCase {
            name: "key left",
            text: "caret motion",
            action: BusyCaretAction::KeyLeft,
        },
        BusyCaretCase {
            name: "pointer click",
            text: "caret click",
            action: BusyCaretAction::ClickField,
        },
    ];
    for case in BUSY_CARET_CASES {
        let (mut w, _, exec) = held_shared_opening();
        w.type_text(case.text);
        w.press_key(Keysym::Return, None);
        match case.action {
            BusyCaretAction::KeyLeft => {
                w.press_key(Keysym::Left, None);
                assert_eq!(
                    w.mutator.broadcast.input.caret(),
                    case.text.len() - 1,
                    "{}",
                    case.name
                );
            }
            BusyCaretAction::ClickField => {
                w.draw();
                let field = message_field_area(
                    w.mutator.sidebar_width,
                    w.mutator.width as i32,
                    w.mutator.height as i32,
                    w.mutator.field_rows(),
                );
                w.click((
                    f64::from(field.x + 16),
                    f64::from(field.y + INPUT_FIELD_PADDING + 4),
                ));
                assert!(
                    w.mutator.broadcast.input.caret() < case.text.len(),
                    "{}",
                    case.name
                );
            }
        }
        drain_disk_queue(&mut w, &exec);
        assert!(w.mutator.broadcast.input.text().is_empty(), "{}", case.name);
    }

    // Private opening completes once after Alt+Down releases undo.
    {
        let (mut w, [first, _], exec) = held_shared_opening();
        w.mutator.select_chat(first);
        w.type_text("private opening");
        w.press_key(Keysym::Return, None);
        w.hold_modifiers(Modifiers {
            alt: true,
            ..Modifiers::default()
        });
        w.press_key(Keysym::Down, None);
        w.hold_modifiers(Modifiers::default());
        assert_ne!(w.mutator.active_chat, Some(first));
        drain_disk_queue(&mut w, &exec);
        assert!(w.mutator.chats[first].chat.input.text().is_empty());
        assert_eq!(w.mutator.chats[first].chat.prepared, ["private opening"]);
    }
}

#[test]
fn thinking_animation_suppression_across_panels_selection_and_modals() {
    seeddesk_test_seal::seal_test!();

    let panels: [fn(&mut Mutator); 5] = [
        Mutator::open_wishlist,
        Mutator::open_flake_hunt,
        Mutator::open_release_gate,
        Mutator::open_test_jobs,
        Mutator::open_chat_search,
    ];
    for open in panels {
        let mut h = HeadlessMutator::open();
        let idx = h.store_chat("0000000000000000000000000000f229");
        h.attach_host(idx);
        h.mutator.transition_active_chat(Some(idx));
        h.mutator.chats[idx].chat.status = ChatStatus::Streaming;
        h.mutator.animate_thinking();
        let visible = h.mutator.thinking_step.expect("visible working chat");
        h.advance(Duration::from_millis(100));
        h.mutator.animate_thinking();
        assert_ne!(h.mutator.thinking_step, Some(visible));

        open(&mut h.mutator);
        assert_eq!(h.mutator.active_chat, Some(idx));
        assert_eq!(h.mutator.thinking_indicator_step(), None);
        h.mutator.animate_thinking();
        h.mutator.frames.clear();
        for _ in 0..4 {
            h.advance(Duration::from_millis(100));
            h.mutator.animate_thinking();
            assert!(!h.mutator.frames.is_dirty());
        }
        h.mutator.transition_active_chat(Some(idx));
        h.mutator.animate_thinking();
        assert!(h.mutator.thinking_step.is_some());
        assert!(h.mutator.frames.is_dirty());
    }

    let mut w = HeadlessMutator::open();
    w.focus();
    w.mutator.settings.enabled_providers = Backend::ALL.into();
    let first = w.store_started_chat(
        "0000000000000000000000000000f22a",
        "A recorded message for the template",
    );
    let second = w.store_chat("0000000000000000000000000000f22b");
    w.attach_host(first);
    w.mutator.transition_active_chat(Some(first));
    w.mutator.chats[first].chat.status = ChatStatus::Streaming;
    let sel = identities(&w, &[first, second]);
    w.mutator.chat_selection.chats = sel.clone();
    w.mutator.active_chat = None;
    assert_eq!(w.mutator.shown_chat_indices().len(), 2);
    w.mutator.animate_thinking();
    let step = w
        .mutator
        .thinking_step
        .expect("visible selected chat working");
    w.advance(Duration::from_millis(100));
    w.mutator.animate_thinking();
    assert_ne!(w.mutator.thinking_step, Some(step));
    w.mutator.open_test_jobs();
    assert!(w.mutator.test_jobs.is_some());
    assert_eq!(w.mutator.thinking_indicator_step(), None);
    w.mutator.animate_thinking();
    w.mutator.frames.clear();
    w.advance(Duration::from_millis(100));
    w.mutator.animate_thinking();
    assert!(!w.mutator.frames.is_dirty());
    w.mutator.transition_active_chat(Some(first));
    w.mutator.chat_selection.chats = sel;
    w.mutator.active_chat = None;
    assert_eq!(w.mutator.shown_chat_indices().len(), 2);
    w.mutator.animate_thinking();
    assert!(w.mutator.thinking_step.is_some());
    assert!(w.mutator.frames.is_dirty());

    w.mutator.end_chat_selection(None);
    w.mutator.transition_active_chat(Some(first));
    assert!(w.mutator.thinking_indicator_step().is_some());
    w.mutator.open_picker();
    assert!(w.mutator.picker.is_some());
    assert_eq!(w.mutator.thinking_indicator_step(), None);
    w.press_key(Keysym::Escape, None);
    assert!(w.mutator.picker.is_none());
    w.mutator.transition_active_chat(Some(first));
    w.mutator.begin_template_naming();
    assert!(w.mutator.template_dialog.is_some());
    assert_eq!(w.mutator.thinking_indicator_step(), None);
    w.mutator.close_template_dialog();
    w.mutator.chats[first].shared.pending_diagnostic = Some(test_diagnostic_consent_wire());
    assert!(w.mutator.modal_consent_open());
    assert_eq!(w.mutator.thinking_indicator_step(), None);
}

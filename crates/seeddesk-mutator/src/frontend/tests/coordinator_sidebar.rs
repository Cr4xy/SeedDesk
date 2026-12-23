//! Coordinator trees on the sidebar (`crate::ui::view::sidebar::tree` and
//! `frontend/chat_trees.rs`).

use super::*;
use crate::frontend::headless::{DeskFrame, HeadlessMutator};
use crate::questions::{Question, QuestionCard};
use crate::{
    chat_badge_accent_color, chat_change_is_running, chat_coordinator_color, chat_group_color,
    chat_lineage_color, chat_row_line, chat_tree_indent, chat_tree_toggle_color,
    chat_tree_toggle_reach, tree_spends, ChatGlyph, ChatMergeIndicator, ChatRowPlaced,
    ChildGateMode, ChildSetting, CoordinatorSetter, ListedChatRow, CHAT_DRAG_THRESHOLD,
    CHAT_GLYPH_TOP, CHAT_LINEAGE_TAB, CHAT_LINEAGE_TRUNK, CHAT_ROW_TEXT_LEFT, CHAT_TREE_INDENT,
    CHAT_TREE_TOGGLE_BAND, DEFAULT_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH,
};

const LEAF: &str = "0000000000000000000000000000a001";
const SECOND: &str = "0000000000000000000000000000a002";
const OTHER: &str = "0000000000000000000000000000a003";
const MIDDLE: &str = "0000000000000000000000000000a004";
const ROOT: &str = "0000000000000000000000000000a005";
const LONE: &str = "0000000000000000000000000000a006";
const PREPARED: &str = "0000000000000000000000000000a007";

fn make_coordinator(store: &ChatStore, identity: &str) {
    seed_coordinator(store, identity, CoordinatorSetter::Person);
}

fn make_child(store: &ChatStore, child: &str, parent: &str) {
    seed_child(store, child, parent, ChildGateMode::NoGates, false);
}

fn take_over_child(headless: &mut HeadlessMutator, identity: &str) {
    let index = headless.chat_index_of(identity);
    headless.mutator.chats[index]
        .chat
        .child
        .as_mut()
        .expect("the child keeps its record")
        .taken_over = Some(1);
}

fn tree_window() -> HeadlessMutator {
    tree_window_with(|_| {}, &[])
}

fn tree_window_with(prepare: impl FnOnce(&ChatStore), also: &[&str]) -> HeadlessMutator {
    let mut headless = HeadlessMutator::open();
    let store = headless.mutator.chat_store.clone();
    make_coordinator(&store, ROOT);
    make_coordinator(&store, MIDDLE);
    make_child(&store, MIDDLE, ROOT);
    make_child(&store, SECOND, ROOT);
    make_child(&store, LEAF, MIDDLE);
    prepare(&store);
    for identity in [LEAF, SECOND, OTHER, MIDDLE, ROOT].iter().chain(also) {
        headless.store_chat(identity);
    }
    headless.mutator.arrange_arrived_chats();
    headless.settle_filesystem();
    headless.resize(INITIAL_WIDTH, 1200);
    headless.draw();
    headless
}

fn index_of(headless: &HeadlessMutator, identity: &str) -> usize {
    headless.chat_index_of(identity)
}

fn scrolling_window(active_last: bool) -> (HeadlessMutator, Vec<String>, (f64, f64)) {
    let mut headless = HeadlessMutator::open();
    headless.resize(INITIAL_WIDTH, 600);
    let identities = (1..=40).map(|id| format!("{id:032x}")).collect::<Vec<_>>();
    make_coordinator(&headless.mutator.chat_store, &identities[0]);
    for (index, identity) in identities.iter().enumerate() {
        headless.store_recorded_chat(&test_created_record(identity, index as u64 + 1), &[]);
    }
    let active = if active_last { identities.len() - 1 } else { 0 };
    headless.mutator.transition_active_chat(Some(active));
    headless.mutator.ensure_active_chat_visible();
    let pointer = (
        80.0,
        f64::from(crate::chat_list_top(headless.mutator.settings.maintainer_mode) + 10),
    );
    headless.wheel(pointer, if active_last { -12 } else { 12 });
    assert!(headless.mutator.sidebar_first_visible > 0);
    assert!(!sidebar_page(&headless).contains(&identities[active]));
    (headless, identities, pointer)
}

fn sidebar_page(headless: &HeadlessMutator) -> Vec<String> {
    let capacity = sidebar_chat_capacity(
        usage_adjusted_height(
            headless.mutator.height,
            headless.mutator.usage.len(),
            headless.mutator.settings.maintainer_mode,
        ),
        headless.mutator.settings.maintainer_mode,
    );
    headless
        .mutator
        .visible_chats()
        .into_iter()
        .skip(headless.mutator.sidebar_first_visible)
        .take(capacity)
        .map(|index| headless.mutator.chats[index].identity().to_owned())
        .collect()
}

fn shown(headless: &HeadlessMutator) -> Vec<(String, usize)> {
    headless
        .mutator
        .visible_chat_rows()
        .into_iter()
        .map(|row: ListedChatRow| {
            (
                headless.mutator.chats[row.index].identity().to_owned(),
                row.depth,
            )
        })
        .collect()
}

fn tree(rows: &[(&str, usize)]) -> Vec<(String, usize)> {
    rows.iter()
        .map(|(identity, depth)| ((*identity).to_owned(), *depth))
        .collect()
}

fn fold_point(headless: &HeadlessMutator, identity: &str) -> (f64, f64) {
    let index = index_of(headless, identity);
    let top = headless
        .mutator
        .chat_row_top(index)
        .expect("the chat's row is on screen");
    let left = SIDEBAR_PADDING + headless.mutator.chat_row_indent(index);
    (
        f64::from(left + 6),
        f64::from(top + crate::chat_row_height() / 2),
    )
}

fn arranged_and_stored(headless: &HeadlessMutator) -> Vec<String> {
    let store = &headless.mutator.chat_store;
    headless
        .mutator
        .chats
        .iter()
        .enumerate()
        .map(|(place, entry)| {
            assert_eq!(
                store.read_chat_order(entry.identity()),
                Some(u32::try_from(place).unwrap()),
                "chat {} is not stored where it is listed",
                entry.identity()
            );
            entry.identity().to_owned()
        })
        .collect()
}

fn listed_as(identities: &[&str]) -> Vec<String> {
    identities
        .iter()
        .map(|identity| (*identity).to_owned())
        .collect()
}

fn carried_stack(headless: &mut HeadlessMutator, identity: &str) -> (DeskFrame, Area) {
    let from = headless.chat_row_center(index_of(headless, identity));
    let to = (from.0, from.1 + CHAT_DRAG_THRESHOLD * 2.0);
    let before = shown(headless);
    headless.press_and_hold(from);
    headless.carry(from, to);
    let carried = headless
        .mutator
        .carried_chat_rows()
        .expect("the row is carried");
    headless.draw();
    let frame = headless.window_frame();
    headless.let_go(to);
    headless.settle_filesystem();
    assert_eq!(shown(headless), before);
    let stack = Area {
        x: 0,
        y: carried.top - crate::chat_row_height() / 2,
        width: headless.mutator.sidebar_width,
        height: crate::chat_row_height() * 2,
    };
    (frame, stack)
}

fn set_folded(headless: &mut HeadlessMutator, identity: &str, folded: bool) {
    let index = index_of(headless, identity);
    if headless.mutator.chats[index].chat.subtree_collapsed != folded {
        headless.click(fold_point(headless, identity));
        headless.settle_filesystem();
    }
    assert_eq!(headless.mutator.chats[index].chat.subtree_collapsed, folded);
}

fn question() -> Question {
    Question {
        id: "q1".to_owned(),
        header: String::new(),
        text: "May this chat add a VM check?".to_owned(),
        options: Vec::new(),
    }
}

fn resting_tree() -> HeadlessMutator {
    let mut headless = HeadlessMutator::open();
    let store = headless.mutator.chat_store.clone();
    make_coordinator(&store, ROOT);
    make_coordinator(&store, MIDDLE);
    make_child(&store, MIDDLE, ROOT);
    make_child(&store, SECOND, ROOT);
    make_child(&store, LEAF, MIDDLE);
    for identity in [ROOT, MIDDLE, SECOND, LEAF, OTHER] {
        headless.store_started_chat(identity, "Take this on.");
    }
    headless.mutator.arrange_arrived_chats();
    headless.settle_filesystem();
    headless
}

fn calling(headless: &mut HeadlessMutator) -> BTreeSet<String> {
    headless.settle_attention();
    headless
        .mutator
        .attention_chats()
        .into_iter()
        .map(|index| headless.mutator.chats[index].identity().to_owned())
        .collect()
}

fn set_of(identities: &[&str]) -> BTreeSet<String> {
    identities
        .iter()
        .map(|identity| (*identity).to_owned())
        .collect()
}

fn set_working(headless: &mut HeadlessMutator, identity: &str, working: bool) {
    let index = index_of(headless, identity);
    if headless.mutator.chats[index].shared.host.is_none() {
        headless.attach_host(index);
    }
    headless.mutator.chats[index].chat.status = if working {
        ChatStatus::Streaming
    } else {
        ChatStatus::Ready
    };
}

fn second_line(headless: &HeadlessMutator, index: usize, hovered: bool) -> Vec<ChatRowPlaced> {
    let mutator = &headless.mutator;
    let entry = &mutator.chats[index];
    let merge = ChatMergeIndicator::for_chat(
        mutator.merge_manager_model.snapshot.as_deref(),
        entry.identity(),
        entry.chat.merged.is_some(),
        chat_change_is_running(entry, mutator.running_generation()),
    );
    chat_row_line(
        &mutator.font,
        mutator.sidebar_width,
        mutator.chat_row_indent(index),
        mutator.chat_row_top(index).expect("the row is on screen"),
        hovered,
        entry,
        tree_spends(&mutator.chats).get(&index),
        merge,
    )
}

fn assert_apart(placed: &[ChatRowPlaced], left: i32, right: i32, case: &str) {
    for (at, piece) in placed.iter().enumerate() {
        assert!(
            piece.x >= left && piece.end() <= right,
            "{case}: {piece:?} leaves the row's line ({left}..{right})"
        );
        for other in &placed[at + 1..] {
            assert!(
                piece.end() <= other.x || other.end() <= piece.x,
                "{case}: {piece:?} runs into {other:?}"
            );
        }
    }
}

fn spend_fact(headless: &HeadlessMutator, identity: &str) -> Option<String> {
    let mutator = &headless.mutator;
    let index = index_of(headless, identity);
    let tree_spends = tree_spends(&mutator.chats);
    crate::chat_row_facts(
        &mutator.chats[index],
        tree_spends.get(&index),
        None,
        crate::ChatLeadingIndicator::Status,
        0,
        None,
    )
    .into_iter()
    .find(|fact| fact.sign == crate::ChatFactSign::Spend)
    .map(|fact| fact.text)
}

fn row_cost(headless: &HeadlessMutator, identity: &str) -> Vec<String> {
    second_line(headless, index_of(headless, identity), false)
        .iter()
        .filter_map(ChatRowPlaced::text)
        .filter(|text| text.contains('$') || text.ends_with('¢'))
        .map(str::to_owned)
        .collect()
}

fn chat_list_probes(headless: &HeadlessMutator) -> Vec<(i32, i32)> {
    let sidebar = headless.mutator.sidebar_width;
    let rows = headless.mutator.sidebar_slots().len();
    let xs: Vec<i32> = (0..sidebar).step_by(4).chain([sidebar - 1]).collect();
    (0..rows)
        .flat_map(|row| {
            let top = crate::chat_list_row_top(
                row,
                headless.mutator.sidebar_first_visible,
                headless.mutator.settings.maintainer_mode,
            );
            let bottom = top + crate::chat_row_height() - 1;
            [
                top,
                top + 1,
                top + crate::chat_row_height() / 2,
                bottom - 1,
                bottom,
                bottom + 1,
            ]
        })
        .flat_map(move |y| xs.clone().into_iter().map(move |x| (x, y)))
        .collect()
}

#[test]
fn scrolled_sidebar_preserves_viewport_on_child_order_and_prepared_rows() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, identities, pointer) = scrolling_window(false);
    let store = headless.mutator.chat_store.clone();
    for (number, steps) in [1, -2, 1].into_iter().enumerate() {
        headless.wheel(pointer, steps);
        // Rows only arrive once the pointer has left them.
        headless.point_away();
        let page = sidebar_page(&headless);
        let first = headless.mutator.sidebar_first_visible;
        let child = format!("{:032x}", 100 + number);
        make_child(&store, &child, &identities[0]);
        drop(
            store
                .create_recorder(&test_created_record(&child, 100))
                .unwrap(),
        );
        if number == 1 {
            headless.mutator.await_chat(child.clone());
            headless.read_awaited_chats();
        } else {
            headless.observe_store();
        }
        assert_eq!(sidebar_page(&headless), page);
        assert_eq!(headless.mutator.sidebar_first_visible, first + 1);
        assert_eq!(
            headless.mutator.active_entry().unwrap().identity(),
            identities[0]
        );
        headless.settle_filesystem();
        headless.observe_store();
        assert_eq!(sidebar_page(&headless), page);
    }

    let page = sidebar_page(&headless);
    let first = headless.mutator.sidebar_first_visible;
    let request = prepared_chat_consent_projection_for_fleet(
        "d0ffb3c2-5e6a-4b7c-8d9e-0f1a2b3c4d5e".to_owned(),
        ChatAgent::chosen(AgentModel::CodexSol),
        PreparedFleet {
            own: 2,
            also: Vec::new(),
        },
        "Implement the requested change.",
        u64::MAX,
    );
    assert!(headless
        .mutator
        .show_prepared_chat_placeholders(&identities[0], &request, 100));
    assert_eq!(sidebar_page(&headless), page);
    assert_eq!(headless.mutator.sidebar_first_visible, first + 2);
    headless.settle_filesystem();
    let targets: Vec<String> = (0..2)
        .map(|number| prepared_chat_target_identity_at(&identities[0], &request.request_id, number))
        .collect();
    let pending = |headless: &HeadlessMutator, identity: &str| {
        headless.mutator.chats.by_identity(identity).map(|entry| {
            matches!(
                entry.shared.liveness,
                SharedLiveness::PreparedChatPending { .. }
            )
        })
    };
    assert_eq!(pending(&headless, &targets[0]), Some(true));
    assert_eq!(pending(&headless, &targets[1]), Some(true));
    drop(
        store
            .create_recorder(&test_created_record(&targets[0], 100))
            .unwrap(),
    );
    headless.read_awaited_chats();
    assert_eq!(sidebar_page(&headless), page);
    assert_eq!(headless.mutator.sidebar_first_visible, first + 2);
    assert_eq!(pending(&headless, &targets[0]), Some(false));
    assert_eq!(pending(&headless, &targets[1]), Some(true));
    assert_eq!(
        headless
            .mutator
            .awaited_chats
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        targets[1..]
    );
    headless.settle_filesystem();
    headless.observe_store();
    assert_eq!(sidebar_page(&headless), page);

    let now = seeddesk_core::clock::Watchdog::named("mutator.awaited_chat").now();
    *headless.mutator.awaited_chats.get_mut(&targets[1]).unwrap() = now;
    headless.mutator.poll_awaited_chats();
    assert_eq!(pending(&headless, &targets[1]), None);
    assert!(headless.mutator.awaited_chats.is_empty());
    assert!(headless.mutator.notice.is_some());

    let selected = index_of(&headless, &identities[1]);
    headless.mutator.select_chat(selected);
    assert!(sidebar_page(&headless).contains(&identities[1]));

    let (mut headless, identities, _) = scrolling_window(true);
    let store = headless.mutator.chat_store.clone();
    let page = sidebar_page(&headless);
    let first = headless.mutator.sidebar_first_visible;
    for (place, identity) in identities[1..].iter().chain(&identities[..1]).enumerate() {
        store.write_chat_order(identity, place as u32).unwrap();
    }
    headless.observe_store();
    assert_eq!(sidebar_page(&headless), page);
    assert_eq!(headless.mutator.sidebar_first_visible, first - 1);
    assert_eq!(
        headless.mutator.active_entry().unwrap().identity(),
        identities[39]
    );
}

#[test]
fn coordinator_tree_placement_indent_folding_and_dragging() {
    seeddesk_test_seal::seal_test!();
    const ABOVE: &str = "0000000000000000000000000000b001";
    const PARENT: &str = "0000000000000000000000000000b002";
    const BELOW: &str = "0000000000000000000000000000b003";
    const EARLIER: &str = "0000000000000000000000000000b004";
    const NEW: &str = "0000000000000000000000000000b005";
    const LATE: &str = "0000000000000000000000000000b006";
    const AFTERWARDS: &str = "0000000000000000000000000000b007";
    let mut headless = HeadlessMutator::open();
    let store = headless.mutator.chat_store.clone();
    make_coordinator(&store, PARENT);
    let started = |identity: &str| {
        store.write_chat_spawned_by(identity, PARENT).unwrap();
        make_child(&store, identity, PARENT);
    };
    let appear = |identity: &str| {
        drop(
            store
                .create_recorder(&test_created_record(identity, now_unix_ms()))
                .unwrap(),
        );
    };
    started(EARLIER);
    for identity in [ABOVE, PARENT, BELOW, EARLIER] {
        headless.store_chat(identity);
    }
    headless.mutator.arrange_arrived_chats();
    headless.settle_filesystem();
    assert_eq!(
        arranged_and_stored(&headless),
        listed_as(&[ABOVE, PARENT, EARLIER, BELOW])
    );

    started(NEW);
    appear(NEW);
    headless.observe_store();
    headless.settle_filesystem();
    assert_eq!(
        arranged_and_stored(&headless),
        listed_as(&[ABOVE, PARENT, EARLIER, NEW, BELOW])
    );

    appear(LATE);
    headless.observe_store();
    headless.settle_filesystem();
    assert_eq!(
        headless.mutator.chats.last().map(|e| e.identity()),
        Some(LATE)
    );
    started(LATE);
    headless.observe_store();
    headless.settle_filesystem();
    assert_eq!(
        arranged_and_stored(&headless),
        listed_as(&[ABOVE, PARENT, EARLIER, NEW, LATE, BELOW])
    );

    headless.resize(INITIAL_WIDTH, 1200);
    headless.draw();
    let from = headless.chat_row_center(index_of(&headless, NEW));
    let up = (
        from.0,
        from.1 - f64::from(crate::chat_row_height() + crate::CHAT_ROW_GAP),
    );
    headless.sweep(from, up);
    headless.settle_filesystem();
    let moved = listed_as(&[ABOVE, PARENT, NEW, EARLIER, LATE, BELOW]);
    assert_eq!(arranged_and_stored(&headless), moved);
    appear(AFTERWARDS);
    headless.observe_store();
    headless.settle_filesystem();
    assert_eq!(
        headless
            .mutator
            .chats
            .iter()
            .map(|e| e.identity().to_owned())
            .filter(|id| id != AFTERWARDS)
            .collect::<Vec<_>>(),
        moved
    );

    let mut headless = tree_window();
    assert_eq!(
        shown(&headless),
        tree(&[(OTHER, 0), (ROOT, 0), (SECOND, 1), (MIDDLE, 1), (LEAF, 2)])
    );
    let sidebar = headless.mutator.sidebar_width;
    let fill = themed(|palette| palette.sidebar.row_fill);
    let frame = headless.window_frame();
    for (identity, depth) in [(ROOT, 0), (SECOND, 1), (MIDDLE, 1), (LEAF, 2)] {
        let index = index_of(&headless, identity);
        let indent = chat_tree_indent(depth, sidebar);
        assert_eq!(indent, CHAT_TREE_INDENT * i32::try_from(depth).unwrap());
        let top = headless.mutator.chat_row_top(index).unwrap();
        assert_eq!(
            headless
                .mutator
                .painted_control_area(ClickTarget::Chat(index)),
            Some(Area {
                x: SIDEBAR_PADDING + indent,
                y: top,
                width: sidebar - SIDEBAR_PADDING * 2 - indent,
                height: crate::chat_row_height(),
            })
        );
    }
    let guide = frame.count(
        Some(Area {
            x: SIDEBAR_PADDING,
            y: headless
                .mutator
                .chat_row_top(index_of(&headless, ROOT))
                .unwrap()
                + crate::chat_row_height(),
            width: CHAT_TREE_INDENT,
            height: (crate::chat_row_height() + crate::CHAT_ROW_GAP) * 2,
        }),
        |color| color != themed(|palette| palette.sidebar.background) && color != fill,
    );
    assert!(guide > 0, "a guide joins the tree's rows");

    let opened_before = headless.mutator.active_chat;
    headless.click(fold_point(&headless, MIDDLE));
    headless.settle_filesystem();
    assert_eq!(
        shown(&headless),
        tree(&[(OTHER, 0), (ROOT, 0), (SECOND, 1), (MIDDLE, 1)])
    );
    assert_eq!(headless.mutator.active_chat, opened_before);
    headless.click(fold_point(&headless, ROOT));
    headless.settle_filesystem();
    assert_eq!(shown(&headless), tree(&[(OTHER, 0), (ROOT, 0)]));
    let store = headless.mutator.chat_store.clone();
    assert!(store.read_chat_subtree_collapsed(ROOT));
    assert!(store.read_chat_subtree_collapsed(MIDDLE));
    assert!(!store.read_chat_subtree_collapsed(SECOND));

    let mut headless = headless.reopen();
    headless.observe_store();
    headless.resize(INITIAL_WIDTH, 1200);
    headless.draw();
    assert_eq!(shown(&headless), tree(&[(OTHER, 0), (ROOT, 0)]));

    headless.click(fold_point(&headless, ROOT));
    headless.settle_filesystem();
    assert_eq!(
        shown(&headless),
        tree(&[(OTHER, 0), (ROOT, 0), (SECOND, 1), (MIDDLE, 1)])
    );
    headless.click(fold_point(&headless, MIDDLE));
    headless.settle_filesystem();
    assert_eq!(
        shown(&headless),
        tree(&[(OTHER, 0), (ROOT, 0), (SECOND, 1), (MIDDLE, 1), (LEAF, 2)])
    );
    assert!(!store.read_chat_subtree_collapsed(ROOT));
    assert!(!store.read_chat_subtree_collapsed(MIDDLE));

    headless.click(fold_point(&headless, SECOND));
    headless.settle_filesystem();
    assert_eq!(
        headless.mutator.active_chat,
        Some(index_of(&headless, SECOND))
    );

    headless.click(fold_point(&headless, ROOT));
    headless.settle_filesystem();
    assert_eq!(shown(&headless), tree(&[(OTHER, 0), (ROOT, 0)]));
    let leaf = index_of(&headless, LEAF);
    headless.mutator.select_chat(leaf);
    headless.settle_filesystem();
    assert_eq!(headless.mutator.active_chat, Some(leaf));
    assert!(shown(&headless).contains(&(LEAF.to_owned(), 2)));
    assert!(!store.read_chat_subtree_collapsed(ROOT));

    let from = headless.chat_row_center(index_of(&headless, ROOT));
    let up = (
        from.0,
        from.1 - f64::from(crate::chat_row_height() + crate::CHAT_ROW_GAP),
    );
    headless.press_and_hold(from);
    headless.carry(from, up);
    assert_eq!(headless.mutator.carried_chat_rows().unwrap().block.len(), 4);
    headless.let_go(up);
    headless.settle_filesystem();
    assert_eq!(
        shown(&headless),
        tree(&[(ROOT, 0), (SECOND, 1), (MIDDLE, 1), (LEAF, 2), (OTHER, 0)])
    );
    let from = headless.chat_row_center(index_of(&headless, SECOND));
    let below = (
        from.0,
        from.1 + 3.0 * f64::from(crate::chat_row_height() + crate::CHAT_ROW_GAP),
    );
    headless.sweep(from, below);
    headless.settle_filesystem();
    assert_eq!(
        shown(&headless),
        tree(&[(ROOT, 0), (MIDDLE, 1), (LEAF, 2), (SECOND, 1), (OTHER, 0)])
    );
}

#[test]
fn descent_threads_folded_drag_stacks_and_fan_out_brackets() {
    seeddesk_test_seal::seal_test!();
    let mut headless = tree_window_with(
        |store| {
            for prepared in [ROOT, SECOND, LEAF, LONE] {
                store.write_chat_spawned_by(prepared, OTHER).unwrap();
            }
            store.write_chat_spawned_by(PREPARED, MIDDLE).unwrap();
        },
        &[LONE, PREPARED],
    );
    assert_eq!(
        shown(&headless),
        tree(&[
            (OTHER, 0),
            (ROOT, 0),
            (SECOND, 1),
            (MIDDLE, 1),
            (LEAF, 2),
            (LONE, 0),
            (PREPARED, 0),
        ])
    );
    for sidebar in [DEFAULT_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH] {
        headless.mutator.set_sidebar_width(sidebar);
        headless.draw();
        let frame = headless.window_frame();
        let thread = |area: Area| frame.count_color(Some(area), chat_lineage_color(), 0);
        let pixel = |x: i32, y: i32| {
            frame
                .pixel(u32::try_from(x).unwrap(), u32::try_from(y).unwrap())
                .0
        };
        let row = |identity: &str, depth: usize| {
            let index = index_of(&headless, identity);
            let indent = headless.mutator.chat_row_indent(index);
            assert_eq!(indent, chat_tree_indent(depth, sidebar));
            let top = headless.mutator.chat_row_top(index).unwrap();
            (
                SIDEBAR_PADDING + indent,
                indent,
                top + crate::chat_row_height() / 2,
            )
        };
        let toggle = |edge: i32, middle: i32| Area {
            x: edge,
            y: middle - chat_tree_toggle_reach(),
            width: CHAT_TREE_TOGGLE_BAND / 2,
            height: chat_tree_toggle_reach() * 2 + 1,
        };
        for (identity, depth) in [
            (ROOT, 0),
            (SECOND, 1),
            (MIDDLE, 1),
            (LEAF, 2),
            (LONE, 0),
            (PREPARED, 0),
            (OTHER, 0),
        ] {
            let (edge, indent, middle) = row(identity, depth);
            assert_eq!(pixel(edge - 1, middle), chat_lineage_color());
            assert_eq!(
                thread(Area {
                    x: SIDEBAR_PADDING,
                    y: middle - CHAT_LINEAGE_TRUNK / 2,
                    width: indent,
                    height: CHAT_LINEAGE_TRUNK / 2 - 1,
                }),
                0
            );
        }
        for (identity, depth) in [(SECOND, 1), (LEAF, 2), (LONE, 0), (PREPARED, 0)] {
            let (edge, _, middle) = row(identity, depth);
            assert!(
                thread(Area {
                    x: edge,
                    y: middle - CHAT_LINEAGE_TAB / 2,
                    width: CHAT_LINEAGE_TAB,
                    height: CHAT_LINEAGE_TAB,
                }) >= usize::try_from(CHAT_LINEAGE_TAB * CHAT_LINEAGE_TAB / 2).unwrap()
            );
        }
        for (identity, depth) in [(OTHER, 0), (MIDDLE, 1)] {
            let (edge, _, middle) = row(identity, depth);
            for y in [
                middle - CHAT_LINEAGE_TRUNK / 2 + 1,
                middle + CHAT_LINEAGE_TRUNK / 2 - 2,
            ] {
                assert_eq!(pixel(edge + CHAT_LINEAGE_TAB / 2, y), chat_lineage_color());
            }
        }
        for (identity, depth) in [(ROOT, 0), (MIDDLE, 1)] {
            let (edge, _, middle) = row(identity, depth);
            assert_eq!(thread(toggle(edge, middle)), 0);
            assert!(frame.count_color(Some(toggle(edge, middle)), chat_tree_toggle_color(), 0) > 0);
        }
    }

    let mut headless = tree_window();
    for sidebar in [DEFAULT_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH] {
        headless.mutator.set_sidebar_width(sidebar);
        headless.draw();
        set_folded(&mut headless, ROOT, false);
        let (open, stack) = carried_stack(&mut headless, ROOT);
        assert!(open.count_color(Some(stack), chat_badge_accent_color(), 0) > 0);
        set_folded(&mut headless, ROOT, true);
        assert_eq!(shown(&headless), tree(&[(OTHER, 0), (ROOT, 0)]));
        let (folded, _) = carried_stack(&mut headless, ROOT);
        assert_eq!(folded.differing_pixels(&open, Some(stack)), 0);
        let (alone, stack) = carried_stack(&mut headless, OTHER);
        assert_eq!(
            alone.count_color(Some(stack), chat_badge_accent_color(), 0),
            0
        );
    }

    const FAN: &str = "0000000000000000000000000000f001";
    let mut headless = tree_window_with(
        |store| {
            for member in [OTHER, ROOT] {
                store.write_chat_group(member, FAN).unwrap();
            }
        },
        &[],
    );
    let bracket = chat_group_color(FAN);
    let (open, stack) = carried_stack(&mut headless, ROOT);
    assert!(open.count_color(Some(stack), bracket, 0) > 0);
    set_folded(&mut headless, ROOT, true);
    let (folded, _) = carried_stack(&mut headless, ROOT);
    assert_eq!(folded.differing_pixels(&open, Some(stack)), 0);
}

#[test]
fn coordinator_attention_routing_takeover_and_auto_merge() {
    seeddesk_test_seal::seal_test!();
    let mut headless = resting_tree();
    assert_eq!(calling(&mut headless), set_of(&[ROOT, OTHER]));

    let leaf = index_of(&headless, LEAF);
    headless.mutator.chats[leaf].shared.questions =
        vec![
            QuestionCard::asked_with_tool(vec![question()], false, Some(ROOT.to_owned())).unwrap(),
        ];
    assert_eq!(calling(&mut headless), set_of(&[ROOT, OTHER]));
    headless.mutator.chats[leaf].shared.questions =
        vec![QuestionCard::asked_with_tool(vec![question()], true, None).unwrap()];
    assert_eq!(calling(&mut headless), set_of(&[ROOT, LEAF, OTHER]));
    let mut passed_up =
        QuestionCard::asked_with_tool(vec![question()], false, Some(ROOT.to_owned())).unwrap();
    passed_up.routing.holder = None;
    headless.mutator.chats[leaf].shared.questions = vec![passed_up];
    assert_eq!(calling(&mut headless), set_of(&[ROOT, LEAF, OTHER]));
    headless.mutator.chats[leaf].shared.questions.clear();

    set_working(&mut headless, LEAF, true);
    assert_eq!(calling(&mut headless), set_of(&[OTHER]));
    let root = index_of(&headless, ROOT);
    headless.mutator.chats[root].shared.questions =
        vec![QuestionCard::asked_with_tool(vec![question()], false, None).unwrap()];
    assert_eq!(calling(&mut headless), set_of(&[ROOT, OTHER]));
    headless.mutator.chats[root].shared.questions.clear();

    set_working(&mut headless, SECOND, true);
    set_working(&mut headless, LEAF, false);
    assert_eq!(calling(&mut headless), set_of(&[OTHER]));
    set_working(&mut headless, SECOND, false);
    let second = index_of(&headless, SECOND);
    headless.mutator.chats[second].shared.provider_parked = true;
    assert_eq!(calling(&mut headless), set_of(&[OTHER]));
    headless.mutator.chats[second].shared.provider_parked = false;
    assert_eq!(calling(&mut headless), set_of(&[ROOT, OTHER]));

    set_working(&mut headless, LEAF, true);
    headless.mutator.chats[leaf].chat.archived = true;
    assert_eq!(calling(&mut headless), set_of(&[ROOT, OTHER]));
    headless.mutator.chats[leaf].chat.archived = false;
    set_working(&mut headless, LEAF, false);

    set_working(&mut headless, SECOND, true);
    assert_eq!(calling(&mut headless), set_of(&[OTHER]));
    take_over_child(&mut headless, SECOND);
    assert_eq!(calling(&mut headless), set_of(&[ROOT, OTHER]));
    set_working(&mut headless, SECOND, false);
    assert_eq!(calling(&mut headless), set_of(&[ROOT, SECOND, OTHER]));

    let mut headless = tree_window_with(
        |store| {
            store
                .write_child_setting(
                    SECOND,
                    &ChildSetting {
                        lands_itself: true,
                        ..ChildSetting::new(ROOT, ChildGateMode::Mandatory, false)
                    },
                )
                .unwrap();
            for chat in [ROOT, SECOND, LEAF] {
                store.write_chat_auto_merge(chat, true).unwrap();
            }
        },
        &[],
    );
    let in_effect = |headless: &mut HeadlessMutator| {
        headless.observe_store();
        headless.mutator.reconcile_changed_chat_models();
        [ROOT, SECOND, LEAF].map(|chat| {
            let entry = &headless.mutator.chats[index_of(headless, chat)];
            let glyph = crate::chat_row_suffixes(entry, None)
                .iter()
                .any(|suffix| suffix.glyph == Some(ChatGlyph::AutoMerge));
            assert_eq!(glyph, entry.auto_merge_in_effect(), "{chat}");
            entry.auto_merge_in_effect()
        })
    };
    assert_eq!(in_effect(&mut headless), [true, true, false]);
    let store = headless.mutator.chat_store.clone();
    store.write_chat_auto_merge(ROOT, false).unwrap();
    assert_eq!(in_effect(&mut headless), [false, false, false]);
    let second = index_of(&headless, SECOND);
    assert!(headless.mutator.chats[second].chat.auto_merge);
    assert!(headless.mutator.chats[second]
        .auto_merge_press(None)
        .is_none());
    store.write_chat_auto_merge(ROOT, true).unwrap();
    assert_eq!(in_effect(&mut headless), [true, true, false]);
}

#[test]
fn row_second_line_layout_tree_spend_and_inspector_hit_boxes() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let store = headless.mutator.chat_store.clone();
    make_coordinator(&store, ROOT);
    store.write_chat_auto_merge(ROOT, true).unwrap();
    let index = headless.store_chat(ROOT);
    {
        let entry = &mut headless.mutator.chats[index];
        entry.chat.merged = Some("1".repeat(40));
        entry.chat.absorb_sidebar_spend(&crate::ChatSpend {
            claude_usd: 37.90,
            codex_usd: BTreeMap::new(),
        });
        entry.shared.storage.record(
            crate::ChatStorageReading {
                phase: seeddesk_workflow::worktree_storage::peaks::StoragePhase::Workspace,
                allocated_bytes: 15_800_000_000,
                worktree_allocated_bytes: 15_800_000_000,
                filesystem_allocated_bytes: BTreeMap::new(),
                worktree_filesystem_device: 0,
                worktree_directory_inode: 0,
                worktree_directory_ctime: 0,
                worktree_directory_ctime_nsec: 0,
            },
            seeddesk_core::clock::behaviour(),
        );
    }
    headless.resize(INITIAL_WIDTH, 700);
    headless.mutator.set_sidebar_width(MIN_SIDEBAR_WIDTH);
    headless.draw();

    let left = SIDEBAR_PADDING + CHAT_ROW_TEXT_LEFT;
    let right = |headless: &HeadlessMutator| headless.mutator.sidebar_width - SIDEBAR_PADDING;
    let narrow = second_line(&headless, index, false);
    assert_apart(&narrow, left, right(&headless), "the narrowest sidebar");
    assert_eq!(
        narrow
            .iter()
            .filter_map(ChatRowPlaced::glyph)
            .collect::<Vec<_>>(),
        [ChatGlyph::Coordinator, ChatGlyph::AutoMerge]
    );
    assert!(narrow
        .iter()
        .all(|piece| !piece.text().is_some_and(|text| text.ends_with('G'))));

    let frame = headless.window_frame();
    let top = headless.mutator.chat_row_top(index).unwrap();
    let band = Area {
        x: left,
        y: top + CHAT_GLYPH_TOP,
        width: right(&headless) - left,
        height: crate::chat_glyph_size(),
    };
    assert!(frame.count_color(Some(band), chat_coordinator_color(), 0) > 0);
    let merge = ChatMergeIndicator::for_chat(
        None,
        ROOT,
        true,
        chat_change_is_running(
            &headless.mutator.chats[index],
            headless.mutator.running_generation(),
        ),
    )
    .expect("a landed chat has a merge state");
    assert!(
        frame.count_color(
            Some(Area {
                x: right(&headless) - 26,
                y: top + crate::CHAT_MERGE_DISC_TOP,
                width: crate::CHAT_MERGE_DISC_SIZE,
                height: crate::CHAT_MERGE_DISC_SIZE,
            }),
            merge.color(),
            0,
        ) > 0
    );
    assert_eq!(frame.count_color(Some(band), merge.color(), 0), 0);

    let middle = (
        f64::from(left + 10),
        f64::from(top + crate::chat_row_height() / 2),
    );
    headless.point_at(middle);
    headless.draw();
    let control = crate::chat_row_button_band(headless.mutator.sidebar_width, top);
    assert_apart(
        &second_line(&headless, index, true),
        left,
        control.x,
        "a hovered row",
    );
    headless.point_at((f64::from(INITIAL_WIDTH) - 10.0, 10.0));

    for width in [
        MIN_SIDEBAR_WIDTH,
        MIN_SIDEBAR_WIDTH + 24,
        DEFAULT_SIDEBAR_WIDTH,
        crate::MAX_SIDEBAR_WIDTH,
    ] {
        headless.mutator.set_sidebar_width(width);
        assert_apart(
            &second_line(&headless, index, false),
            left,
            right(&headless),
            &format!("a {width} sidebar"),
        );
    }
    headless.draw();
    let wide = second_line(&headless, index, false);
    assert_eq!(
        wide.iter()
            .filter_map(ChatRowPlaced::glyph)
            .collect::<Vec<_>>(),
        [ChatGlyph::Coordinator, ChatGlyph::AutoMerge]
    );
    assert_eq!(
        wide.iter()
            .filter_map(ChatRowPlaced::text)
            .collect::<Vec<_>>(),
        [
            headless.mutator.chats[index].chat.agent.short_label(),
            "$38",
            "15G"
        ]
    );

    let mut headless = tree_window();
    headless.turn_on_maintainer_mode();
    let sidebar = headless.mutator.sidebar_width;
    let width = i32::try_from(headless.mutator.width).unwrap();
    let height = i32::try_from(headless.mutator.height).unwrap();
    for (identity, depth) in [(SECOND, 1), (MIDDLE, 1), (LEAF, 2)] {
        let index = index_of(&headless, identity);
        let top = headless.mutator.chat_row_top(index).unwrap();
        let indent = chat_tree_indent(depth, sidebar);
        assert!(indent > 0);
        for x in [
            SIDEBAR_PADDING,
            SIDEBAR_PADDING + indent / 2,
            SIDEBAR_PADDING + indent - 1,
        ] {
            let position = (
                f64::from(x) + 0.5,
                f64::from(top + crate::chat_row_height() / 2) + 0.5,
            );
            assert_eq!(
                headless.mutator.resolve_click_target(position),
                Some(ClickTarget::Chat(index))
            );
            let (label, role, area) = headless.mutator.widget_target_geometry(
                ClickTarget::Chat(index),
                position,
                width,
                height,
            );
            assert_eq!(label, headless.mutator.chats[index].chat.title());
            assert_eq!(role, "list_item");
            assert_eq!(area, crate::chat_list_row_band(sidebar, top));
        }
    }
    let rows: Vec<usize> = [OTHER, ROOT, SECOND, MIDDLE, LEAF]
        .iter()
        .map(|identity| index_of(&headless, identity))
        .collect();
    let whole_sidebar = Area {
        x: 0,
        y: 0,
        width: sidebar,
        height,
    };
    let found = assert_inspection_covers_every_press(
        &headless,
        chat_list_probes(&headless)
            .into_iter()
            .chain(probe_grid(whole_sidebar, 10)),
        "a coordinator tree",
    );
    assert!(found.contains_key("NewApp") && found.contains_key("ReviewPrButton"));
    let new_app = crate::new_app_button_area(sidebar);
    let review_pr = crate::review_pr_button_area(sidebar);
    assert_eq!(
        headless.mutator.resolve_click_target((
            f64::from(new_app.x + new_app.width) - 0.5,
            f64::from(new_app.y) + 0.5
        )),
        Some(ClickTarget::NewApp)
    );
    assert_eq!(
        headless
            .mutator
            .resolve_click_target((f64::from(review_pr.x) + 0.5, f64::from(review_pr.y) + 0.5)),
        Some(ClickTarget::ReviewPrButton)
    );
    for &idx in &rows {
        assert!(found.contains_key(&format!("{:?}", ClickTarget::Chat(idx))));
        assert!(found.contains_key(&format!("{:?}", ClickTarget::ArchiveChat(idx))));
    }

    let other = index_of(&headless, OTHER);
    headless.mutator.transition_active_chat(Some(other));
    headless
        .mutator
        .template_store
        .save("Alpha", "First message")
        .unwrap();
    headless.mutator.templates = headless.mutator.template_store.load().unwrap();
    headless.mutator.open_template_picker();
    headless.draw();
    let found = assert_inspection_covers_every_press(
        &headless,
        chat_list_probes(&headless),
        "a coordinator tree beside the template chooser",
    );
    for &idx in &rows {
        assert!(found.contains_key(&format!("{:?}", ClickTarget::Chat(idx))));
        assert!(!found.contains_key(&format!("{:?}", ClickTarget::ArchiveChat(idx))));
    }
    headless.mutator.template_dialog = None;

    headless.mutator.select_chat(other);
    headless.attach_host(other);
    headless.mutator.chats[other].shared.pending_prepared_chat =
        Some(prepared_chat_consent_projection(
            "tree-rows-beside-a-prepare-card".to_owned(),
            ChatAgent::chosen(AgentModel::CodexSol),
            "Take the second half of the plan.",
            2000,
        ));
    headless.draw();
    assert!(headless.mutator.active_pending_prepared_chat().is_some());
    let found = assert_inspection_covers_every_press(
        &headless,
        chat_list_probes(&headless),
        "a coordinator tree beside a Prepare-chat card",
    );
    for &idx in &rows {
        assert!(found.contains_key(&format!("{:?}", ClickTarget::Chat(idx))));
        assert!(!found.contains_key(&format!("{:?}", ClickTarget::ArchiveChat(idx))));
    }
    headless.mutator.chats[other].shared.pending_prepared_chat = None;

    for (identity, usd) in [
        (ROOT, 1.0),
        (MIDDLE, 2.0),
        (SECOND, 4.0),
        (LEAF, 0.5),
        (OTHER, 16.0),
    ] {
        let idx = index_of(&headless, identity);
        headless.mutator.chats[idx]
            .chat
            .absorb_sidebar_spend(&crate::ChatSpend {
                claude_usd: usd,
                codex_usd: BTreeMap::new(),
            });
    }
    let second = index_of(&headless, SECOND);
    headless.mutator.chats[second].chat.archived = true;
    take_over_child(&mut headless, LEAF);
    headless.mutator.set_sidebar_width(crate::MAX_SIDEBAR_WIDTH);
    headless.draw();

    assert_eq!(row_cost(&headless, ROOT), ["$7.5"]);
    assert_eq!(row_cost(&headless, MIDDLE), ["$2.5"]);
    assert_eq!(row_cost(&headless, OTHER), ["$16"]);
    let root_fact = spend_fact(&headless, ROOT).unwrap();
    assert!(root_fact.contains("$7.50") && root_fact.contains("$1.00") && root_fact.contains("3"));
    let middle_fact = spend_fact(&headless, MIDDLE).unwrap();
    assert!(
        middle_fact.contains("$2.50") && middle_fact.contains("$2.00") && middle_fact.contains("1")
    );
    assert!(spend_fact(&headless, LEAF).unwrap().contains("$0.50"));

    set_folded(&mut headless, ROOT, true);
    headless.draw();
    assert_eq!(row_cost(&headless, ROOT), ["$7.5"]);
    let root = index_of(&headless, ROOT);
    assert_eq!(
        headless.mutator.chats[root].chat.spend.label().as_deref(),
        Some("$1.00")
    );
    assert_eq!(
        crate::total_chat_spend_label(
            headless
                .mutator
                .chats
                .iter()
                .map(|entry| (&entry.chat.spend, &entry.chat.spend_availability))
        ),
        "$23.50"
    );
}

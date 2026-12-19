//! The plan card (`frontend/plan_card.rs`, `ui/view/plan_card.rs`).

use super::hosted::chat_row;
use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::plan::finish::StepState;
use crate::plan::Status;
use crate::{ChildGateMode, ChildReport, PlanCardRow};
use serde_json::json;

const SOLO: &str = "00000000000000000000000000000a01";
const OTHER: &str = "00000000000000000000000000000a02";
const COORDINATOR: &str = "00000000000000000000000000000c00";
const CHILD: &str = "00000000000000000000000000000c01";
const REVIEWER: &str = "00000000000000000000000000000c02";
const COMMIT: &str = "abababababababababababababababababababab";
const FRAME_PLAN_CARD_BUILDS: u64 = 5;
const LONG_TITLE: &str = "Write the store that keeps every plan of every chat in one record \
    the host rewrites whole on each change, and read it back without trusting a word of it";

fn width(headless: &HeadlessMutator) -> i32 {
    i32::try_from(headless.mutator.width).unwrap()
}

fn tree_chat(number: u32) -> String {
    format!("{:032x}", 0xd000 + number)
}

fn plan_card_builds(headless: &HeadlessMutator) -> u64 {
    headless.mutator.plan_card_hold.builds.get()
}

fn plan_view_builds(headless: &HeadlessMutator) -> u64 {
    headless.mutator.plan_view_cache.borrow().builds
}

fn press_ctrl(headless: &mut HeadlessMutator, keysym: Keysym, text: &str) {
    headless.hold_modifiers(Modifiers {
        ctrl: true,
        ..Modifiers::default()
    });
    headless.press_key(keysym, Some(text));
    headless.hold_modifiers(Modifiers::default());
}

fn card_row(headless: &HeadlessMutator, id: &str) -> (usize, Area) {
    let card = headless.mutator.plan_card().unwrap();
    let lines = headless.mutator.plan_card_lines_now();
    let row = card
        .rows
        .iter()
        .position(|row| match row {
            PlanCardRow::Section { id: shown, .. } | PlanCardRow::Item { id: shown, .. } => {
                shown == id
            }
            PlanCardRow::More { .. } => false,
        })
        .unwrap_or_else(|| panic!("{id} is listed: {:?}", card.rows));
    (row, lines[row].area)
}

fn listed_items(headless: &HeadlessMutator) -> Vec<String> {
    headless
        .mutator
        .plan_card()
        .unwrap()
        .rows
        .iter()
        .filter_map(|row| match row {
            PlanCardRow::Item { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

fn open_solo_plan(headless: &mut HeadlessMutator) -> usize {
    headless.focus();
    let index = headless.store_started_chat(SOLO, "Build the plan tools.");
    headless.mutator.select_chat(index);
    write_test_plan(
        headless,
        SOLO,
        json!({
            "title": "Plan tools",
            "sections": [
                {"title": "Research", "items": [
                    {"title": "Read AGENTS.md completely", "status": "done",
                     "detail": "Every section of it, twice."},
                    {"title": "Map the tool route", "status": "done"}
                ]},
                {"title": "Build", "items": [
                    {"title": LONG_TITLE, "status": "doing",
                     "detail": "The store writes the record whole."},
                    {"title": "Draw the card", "depends_on": ["B1"]}
                ]}
            ]
        }),
        &[],
    );
    headless.observe_store();
    headless.draw();
    index
}

fn open_coordinator_tree(
    headless: &mut HeadlessMutator,
    others: u32,
    children: u32,
) -> Vec<String> {
    for other in 0..others {
        let index = headless.store_started_chat(&format!("{:032x}", 0xa000 + other), "Other.");
        headless.mutator.chats[index].chat.archived = true;
    }
    headless.store_started_chat(COORDINATOR, "Coordinate the waves.");
    let children = (1..=children).map(tree_chat).collect::<Vec<_>>();
    let grandchild = tree_chat(0);
    let coordinators = children
        .iter()
        .map(|child| (child, COORDINATOR))
        .chain([(&grandchild, children[0].as_str())]);
    for (chat, coordinator) in coordinators {
        seed_child(
            &headless.mutator.chat_store,
            chat,
            coordinator,
            ChildGateMode::Mandatory,
            false,
        );
        headless.store_started_chat(chat, "Build one part.");
    }
    let report = test_child_report(Some(COMMIT), None, true, "The part.", now_unix_ms());
    let store = &headless.mutator.chat_store;
    store.write_child_report(&grandchild, &report).unwrap();
    assert!(store
        .mark_child_report_integrated(&grandchild, &report)
        .unwrap());
    write_test_plan(
        headless,
        &children[0],
        json!({"sections": [{"title": "Part", "items": [
            {"title": "Merge the smaller part", "child": grandchild},
            {"title": "Write the change", "status": "doing"}
        ]}]}),
        &[&grandchild],
    );
    for child in &children[1..] {
        write_test_plan(
            headless,
            child,
            json!({"sections": [{"title": "Part", "items": [
                {"title": "Map the code", "status": "done"},
                {"title": "Write the change", "status": "doing"},
                {"title": "Report"}
            ]}]}),
            &[],
        );
    }
    let items = children
        .iter()
        .map(|child| json!({"title": "Build one part", "child": child}))
        .collect::<Vec<_>>();
    let bound = children.iter().map(String::as_str).collect::<Vec<_>>();
    write_test_plan(
        headless,
        COORDINATOR,
        json!({"sections": [
            {"title": "Research", "items": [{"title": "Read", "status": "done"}]},
            {"title": "Wave", "kind": "wave", "items": items},
            {"title": "Review", "items": [{"title": "Review the waves"}]}
        ]}),
        &bound,
    );
    headless.observe_store();
    let index = headless.chat_index_of(COORDINATOR);
    headless.mutator.select_chat(index);
    headless.draw();
    children
}

fn plan_read_summary(headless: &HeadlessMutator, chat: &str) -> crate::plan::PlanSummary {
    let store = &headless.mutator.chat_store;
    store
        .read_plan(chat)
        .unwrap()
        .unwrap()
        .summary(&|child| crate::plan_read_child_view(store, child))
}

fn plan_view_items(headless: &HeadlessMutator) -> Vec<(String, Status, Vec<String>)> {
    let model = headless.mutator.plan_view_model().unwrap();
    let mut items: Vec<(String, Status, Vec<String>)> = Vec::new();
    for line in model.lines.iter() {
        let Some(id) = line.item.clone() else {
            continue;
        };
        match (line.glyph, items.last_mut()) {
            (Some(status), _) => items.push((id, status, Vec::new())),
            (None, Some(item)) if item.0 == id => item.2.push(line.text.clone()),
            _ => {}
        }
    }
    items
}

fn assert_every_reader_agrees(
    headless: &HeadlessMutator,
    coordinator: usize,
    expected: [Status; 2],
) {
    let read = plan_read_summary(headless, COORDINATOR);
    assert_eq!(headless.mutator.plan_card().unwrap().summary, read);
    let entry = &headless.mutator.chats[coordinator];
    let row = crate::chat_plan_summary(&crate::chat_in(&headless.mutator.chats), entry).unwrap();
    assert_eq!(row, read);
    let statuses = plan_view_items(headless)
        .into_iter()
        .map(|(_, status, _)| status)
        .collect::<Vec<_>>();
    assert_eq!(statuses, expected);
}

fn plan_report(commit: Option<&str>) -> ChildReport {
    test_child_report(
        commit,
        commit.is_none().then_some(COMMIT),
        commit.is_some(),
        "The work.",
        now_unix_ms(),
    )
}

#[test]
fn plan_card_pinning_folding_interaction_copy_hover_and_view_cache() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let index = headless.store_started_chat(SOLO, "Build the plan tools.");
    headless.mutator.select_chat(index);
    headless.draw();
    assert!(headless.mutator.plan_card().is_none());
    let plain_top = headless.mutator.transcript_top();

    write_test_plan(
        &headless,
        SOLO,
        json!({
            "title": "Plan tools",
            "sections": [
                {"title": "Research", "items": [
                    {"title": "Read AGENTS.md completely", "status": "done"},
                    {"title": "Map the tool route", "status": "doing"}
                ]},
                {"title": "Build", "items": [
                    {"title": "Write the store"},
                    {"title": "Draw the card"}
                ]}
            ]
        }),
        &[],
    );
    headless.observe_store();
    let card = headless.mutator.plan_card().unwrap();
    assert_eq!(card.summary.line(), "1/4 · now A2 Map the tool route");
    assert!(!card.folded);
    assert_eq!(headless.mutator.transcript_top(), plain_top + card.band());
    assert_eq!(
        headless.mutator.find_bar_top(),
        headless.mutator.content_top() + card.band()
    );
    let listed: Vec<_> = card
        .rows
        .iter()
        .filter_map(|row| match row {
            PlanCardRow::Item { id, status, .. } => Some((id.as_str(), *status)),
            _ => None,
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("A1", Status::Done),
            ("A2", Status::Doing),
            ("B1", Status::Todo),
            ("B2", Status::Todo)
        ]
    );
    headless.draw();
    let area = card.area(
        headless.mutator.sidebar_width,
        width(&headless),
        headless.mutator.content_top(),
    );
    assert!(
        headless
            .window_frame()
            .count_color(Some(area), crate::plan_card_fill_color(), 0)
            > 0
    );
    let header = card.header(
        headless.mutator.sidebar_width,
        width(&headless),
        headless.mutator.content_top(),
    );
    headless.click(middle(header));
    assert!(headless.mutator.chats[index].chat.plan_folded);
    let folded = headless.mutator.plan_card().unwrap();
    assert!(folded.folded && folded.band() < card.band());
    assert_eq!(headless.mutator.transcript_top(), plain_top + folded.band());
    headless.click(middle(header));
    assert!(!headless.mutator.chats[index].chat.plan_folded);
    assert_eq!(headless.mutator.transcript_top(), plain_top + card.band());

    let mut headless = HeadlessMutator::open();
    let index = open_solo_plan(&mut headless);
    assert_eq!(listed_items(&headless), ["B1", "B2"]);
    let (_, research) = card_row(&headless, "A");
    headless.click(middle(research));
    assert_eq!(
        headless.mutator.chats[index].chat.plan_sections.get("A"),
        Some(&true)
    );
    assert_eq!(listed_items(&headless), ["A1", "A2", "B1", "B2"]);
    let card = headless.mutator.plan_card().unwrap();
    let PlanCardRow::Item { note, .. } = card
        .rows
        .iter()
        .find(|row| matches!(row, PlanCardRow::Item { id, .. } if id == "B2"))
        .unwrap()
    else {
        unreachable!();
    };
    assert_eq!(note, "needs B1");
    headless.click(middle(card_row(&headless, "A").1));
    assert_eq!(listed_items(&headless), ["B1", "B2"]);

    let (_, short) = card_row(&headless, "B2");
    headless.point_at(middle(short));
    assert!(headless.mutator.plan_card_hover_card().is_none());
    let (row, long) = card_row(&headless, "B1");
    assert!(headless.mutator.plan_card_lines_now()[row].truncated());
    headless.point_at(middle(long));
    let (_, heading, hover_lines) = headless.mutator.plan_card_hover_card().unwrap();
    assert_eq!(heading, "B1 · in progress");
    assert!(hover_lines
        .join(" ")
        .contains("without trusting a word of it"));

    // Sweeping rows copies full untruncated text; Escape or draft selection clears plan_selection.
    headless.sweep(
        (f64::from(long.x + 2), middle(long).1),
        (f64::from(short.x + short.width - 2), middle(short).1),
    );
    assert!(!headless.mutator.plan_view_open());
    press_ctrl(&mut headless, Keysym::c, "c");
    let text = pasted_window_text(&mut headless);
    assert!(text.contains(LONG_TITLE) && text.contains("B2 Draw the card — needs B1"));
    headless.press_key(Keysym::Escape, None);
    assert!(headless.mutator.chats[index].chat.plan_selection.is_none());

    headless.sweep(
        (f64::from(long.x + 2), middle(long).1),
        (f64::from(short.x + short.width - 2), middle(short).1),
    );
    headless.type_text("draft");
    press_ctrl(&mut headless, Keysym::a, "a");
    press_ctrl(&mut headless, Keysym::c, "c");
    assert_eq!(pasted_window_text(&mut headless), "draft");
    assert!(headless.mutator.chats[index].chat.plan_selection.is_none());

    // Clicking an item opens the whole plan view; cache stays warm across hover/wheel/draw.
    headless.click(middle(long));
    assert!(headless.mutator.plan_view_open());
    headless.draw();
    let model = headless.mutator.plan_view_model().unwrap();
    let texts: Vec<&str> = model.lines.iter().map(|line| line.text.as_str()).collect();
    assert!(texts.contains(&"Every section of it, twice."));
    assert!(texts.contains(&format!("B1  {LONG_TITLE}").as_str()));

    let before = plan_view_builds(&headless);
    let view_card = model.layout.card;
    for pos in [
        middle(view_card),
        middle(model.layout.copy),
        (
            f64::from(view_card.x + 4),
            f64::from(view_card.y + view_card.height - 4),
        ),
    ] {
        headless.point_at(pos);
        std::hint::black_box(headless.mutator.click_target(pos));
        headless.wheel(pos, 1);
        headless.mutator.frames.invalidate();
        headless.draw();
    }
    assert_eq!(plan_view_builds(&headless), before);
    let again = headless.mutator.plan_view_model().unwrap();
    assert!(std::sync::Arc::ptr_eq(&model.layout, &again.layout));

    press_ctrl(&mut headless, Keysym::f, "f");
    headless.type_text("STORE");
    let found = headless.mutator.plan_view_model().unwrap();
    assert!(found.matches.len() >= 2);
    let first = headless
        .mutator
        .active_plan_view()
        .unwrap()
        .find
        .as_ref()
        .unwrap()
        .current;
    headless.press_key(Keysym::Return, None);
    assert_eq!(
        headless
            .mutator
            .active_plan_view()
            .unwrap()
            .find
            .as_ref()
            .unwrap()
            .current,
        (first + 1) % found.matches.len()
    );
    headless.press_key(Keysym::Escape, None);
    assert!(headless.mutator.plan_view_open());
    assert!(headless.mutator.active_plan_view().unwrap().find.is_none());

    let layout = headless.mutator.plan_view_model().unwrap().layout;
    headless.click(middle(layout.copy));
    let all = pasted_window_text(&mut headless);
    assert!(all.starts_with("Plan tools\n"));
    assert!(all.contains("[x] A1  Read AGENTS.md completely"));
    assert!(all.contains("[>] B1  Write the store"));
    press_ctrl(&mut headless, Keysym::a, "a");
    press_ctrl(&mut headless, Keysym::c, "c");
    assert!(pasted_window_text(&mut headless).starts_with("A  Research — 2 of 2 done\n"));

    headless.click(middle(layout.pages[1].1));
    let activity = headless.mutator.plan_view_model().unwrap();
    assert!(activity.lines.iter().any(|line| line
        .text
        .ends_with("A1 added as done: Read AGENTS.md completely")));
    headless.click(middle(layout.pages[0].1));

    let builds_before_update = plan_view_builds(&headless);
    write_test_plan(&headless, SOLO, json!({"start": ["B2"]}), &[]);
    headless.observe_store();
    let changed = headless.mutator.plan_view_model().unwrap();
    assert_eq!(plan_view_builds(&headless), builds_before_update + 1);
    assert!(changed
        .lines
        .iter()
        .any(|line| line.item.as_deref() == Some("B2") && line.glyph == Some(Status::Doing)));

    headless.click((f64::from(layout.card.x + layout.card.width + 4), 300.0));
    assert!(!headless.mutator.plan_view_open());
    assert!(!headless.mutator.plan_view_cache.borrow().holds_text());
    assert!(headless.mutator.plan_card().is_some());

    // 3. Long plan view scrollbar pages on track click and drags thumb without selecting text.
    let mut headless = HeadlessMutator::open();
    headless.focus();
    let index = headless.store_started_chat(SOLO, "Build a long plan.");
    headless.mutator.select_chat(index);
    let items: Vec<_> = (0..80)
        .map(|item| json!({"title": format!("Step number {item:02}")}))
        .collect();
    write_test_plan(
        &headless,
        SOLO,
        json!({"title": "Long plan", "sections": [{"title": "Build", "items": items}]}),
        &[],
    );
    headless.observe_store();
    headless.mutator.open_plan_view(None);
    headless.draw();
    let scroll = |h: &HeadlessMutator| h.mutator.active_plan_view().unwrap().scroll;
    assert_eq!(scroll(&headless), 0);
    let bar = headless.mutator.scrollbar(ScrollBand::PlanView).unwrap();
    let (start, span) = bar.thumb().unwrap();
    let col = f64::from(bar.x + scrollbar_width() / 2);
    let below = bar.track_top + start + span + (bar.track_height - start - span) / 2;
    assert_eq!(
        headless.mutator.click_target((col, f64::from(below))),
        Some(ClickTarget::Scrollbar(ScrollBand::PlanView))
    );
    headless.click((col, f64::from(below)));
    assert_eq!(scroll(&headless), usize::try_from(bar.visible).unwrap());
    assert!(headless
        .mutator
        .active_plan_view()
        .unwrap()
        .selection
        .is_none());

    let bar = headless.mutator.scrollbar(ScrollBand::PlanView).unwrap();
    let (start, span) = bar.thumb().unwrap();
    headless.sweep(
        (col, f64::from(bar.track_top + start + span / 2)),
        (col, f64::from(bar.track_top + bar.track_height + 40)),
    );
    let maximum = headless
        .mutator
        .plan_view_model()
        .unwrap()
        .layout
        .max_scroll();
    assert_eq!(scroll(&headless), maximum);
    let bar = headless.mutator.scrollbar(ScrollBand::PlanView).unwrap();
    let (start, span) = bar.thumb().unwrap();
    headless.sweep(
        (col, f64::from(bar.track_top + start + span / 2)),
        (col, f64::from(bar.track_top - 40)),
    );
    assert_eq!(scroll(&headless), 0);
    assert!(headless.mutator.plan_view_open());
    assert!(headless
        .mutator
        .active_plan_view()
        .unwrap()
        .selection
        .is_none());
    assert_eq!(headless.mutator.last_render_error, None);
}

#[test]
fn coordinator_wave_tracking_finish_lines_and_sidecar_reread() {
    use seeddesk_locale::{presentation, Language, Preferences};
    seeddesk_test_seal::seal_test!();

    let mut headless = HeadlessMutator::open();
    let coordinator = headless.store_started_chat(COORDINATOR, "Coordinate the parser.");
    seed_child(
        &headless.mutator.chat_store,
        CHILD,
        COORDINATOR,
        ChildGateMode::Mandatory,
        false,
    );
    let child = headless.store_started_chat(CHILD, "Build the parser.");
    let other = headless.store_started_chat(OTHER, "Something else.");
    write_test_plan(
        &headless,
        CHILD,
        json!({"sections": [{"title": "Parser", "items": [
            {"title": "Write the lexer", "status": "done"},
            {"title": "Write the parser", "status": "doing"}
        ]}]}),
        &[],
    );
    write_test_plan(
        &headless,
        COORDINATOR,
        json!({"sections": [
            {"title": "Wave 1", "kind": "wave", "items": [
                {"title": "Build the parser", "child": CHILD}
            ]},
            {"title": "Review", "items": [
                {"title": "Review the parser"},
                {"title": "Land it"}
            ]}
        ]}),
        &[CHILD],
    );
    headless.observe_store();
    headless.mutator.select_chat(coordinator);
    headless.draw();

    let finish_states = |h: &HeadlessMutator| {
        h.mutator
            .plan_card()
            .unwrap()
            .finish
            .into_iter()
            .map(|step| (step.label, step.state))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        finish_states(&headless),
        [
            ("Gate", StepState::Waiting),
            ("Your press", StepState::Waiting),
            ("Landed", StepState::Waiting)
        ]
    );
    let card = headless.mutator.plan_card().unwrap();
    assert!(card
        .rows
        .iter()
        .all(|row| !matches!(row, PlanCardRow::Item { changed: true, .. })));
    let PlanCardRow::Item { status, note, .. } = &card.rows[1] else {
        panic!("expected wave item: {:?}", card.rows);
    };
    assert_eq!(*status, Status::Doing);
    assert!(note.ends_with("· working · 1/2 · now A2 Write the parser"));

    headless.mutator.select_chat(other);
    headless.advance(Duration::from_secs(60));
    write_test_plan(&headless, COORDINATOR, json!({"start": ["B1"]}), &[CHILD]);
    headless.observe_store();
    headless.mutator.select_chat(coordinator);
    headless.draw();
    let card = headless.mutator.plan_card().unwrap();
    let changed: Vec<_> = card
        .rows
        .iter()
        .filter_map(|row| match row {
            PlanCardRow::Item { id, changed, .. } => Some((id.as_str(), *changed)),
            _ => None,
        })
        .collect();
    assert_eq!(changed, [("A1", false), ("B1", true), ("B2", false)]);

    let lines = headless.mutator.plan_card_lines_now();
    let (row, _) = card_row(&headless, "A1");
    headless.click(middle(lines[row].link.expect("child name link")));
    assert_eq!(headless.mutator.active_chat, Some(child));

    headless.mutator.select_chat(coordinator);
    let report = plan_report(Some(COMMIT));
    let store = headless.mutator.chat_store.clone();
    store.write_child_report(CHILD, &report).unwrap();
    assert!(store.mark_child_report_integrated(CHILD, &report).unwrap());
    write_test_plan(
        &headless,
        COORDINATOR,
        json!({"done": ["B1", "B2"]}),
        &[CHILD],
    );
    headless.observe_store();
    let card = headless.mutator.plan_card().unwrap();
    let PlanCardRow::Section {
        done,
        total,
        folded,
        ..
    } = &card.rows[0]
    else {
        panic!("{:?}", card.rows);
    };
    assert_eq!((*done, *total, *folded), (1, 1, true));
    assert_eq!(card.summary.line(), "3/3 · all done");

    let entry = &headless.mutator.chats[coordinator];
    let summary =
        crate::chat_plan_summary(&crate::chat_in(&headless.mutator.chats), entry).unwrap();
    let leading = crate::chat_leading_indicator(
        entry.awaits_person_card(),
        headless.mutator.archive_open,
        entry.chat.archived,
        entry.workspace_is_present(),
        entry.candidate_advisory().is_some(),
        entry.chat.excuse.is_some(),
    );
    let facts = crate::chat_row_facts(entry, None, None, leading, now_unix_ms(), Some(&summary));
    assert!(facts.iter().any(|fact| fact.text == "Plan 3/3 · all done"));
    let row = chat_row(&headless, coordinator);
    let foot = Area {
        x: 0,
        y: row.1 as i32 + crate::chat_row_height() / 2 - 8,
        width: headless.mutator.sidebar_width,
        height: 8,
    };
    headless.draw();
    assert!(
        headless
            .window_frame()
            .count_color(Some(foot), crate::canon_color(), 0)
            > 0
    );

    headless.mutator.chats[coordinator].chat.merged = Some(COMMIT.to_owned());
    assert_eq!(
        finish_states(&headless),
        [
            ("Gate", StepState::Done),
            ("Your press", StepState::Done),
            ("Landed", StepState::Done)
        ]
    );
    headless.mutator.chats[child].shared.workspace_head_oid = COMMIT.to_owned();
    headless.mutator.select_chat(child);
    assert_eq!(
        finish_states(&headless),
        [
            ("Gate", StepState::Done),
            ("Reported", StepState::Done),
            ("Merged by coordinator", StepState::Done)
        ]
    );

    for gate_mode in ChildGateMode::ALL {
        let mut headless = HeadlessMutator::open();
        let coordinator = headless.store_started_chat(COORDINATOR, "Coordinate the review.");
        seed_child(
            &headless.mutator.chat_store,
            CHILD,
            COORDINATOR,
            gate_mode,
            false,
        );
        let child = headless.store_started_chat(CHILD, "Review the parser.");
        write_test_plan(
            &headless,
            CHILD,
            json!({"sections": [{"title": "Review", "items": [
                {"title": "Review the parser", "status": "done"}
            ]}]}),
            &[],
        );
        let mut report =
            test_child_report(None, Some(COMMIT), false, "No findings.", now_unix_ms());
        report.verified = "Read the parser.".to_owned();
        headless
            .mutator
            .chat_store
            .write_child_report(CHILD, &report)
            .unwrap();
        headless.observe_store();
        for (language, label) in [
            (Language::English, "review completed"),
            (Language::German, "Prüfung abgeschlossen"),
        ] {
            presentation::with_preferences(
                &Preferences {
                    language,
                    ..Preferences::default()
                },
                || {
                    headless.mutator.select_chat(coordinator);
                    headless.mutator.select_chat(child);
                    headless.draw();
                    let card = headless.mutator.plan_card().unwrap();
                    assert_eq!(
                        card.finish,
                        [crate::plan::finish::FinishStep {
                            label,
                            state: StepState::Done,
                            note: "nothing to merge".to_owned(),
                        }]
                    );
                    let area = card.area(
                        headless.mutator.sidebar_width,
                        width(&headless),
                        headless.mutator.content_top(),
                    );
                    assert!(
                        headless.window_frame().count_color(
                            Some(area),
                            crate::plan_card_fill_color(),
                            0
                        ) > 0
                    );
                },
            );
        }
    }

    // 3. Every reader of a wave agrees through report, integration, archive, and reopen;
    //    stale sidecar read colliding with a window bump is re-queued and read again.
    let mut headless = HeadlessMutator::open();
    let coordinator = headless.store_started_chat(COORDINATOR, "Coordinate the parser.");
    let store = headless.mutator.chat_store.clone();
    for chat in [REVIEWER, CHILD] {
        seed_child(&store, chat, COORDINATOR, ChildGateMode::Mandatory, true);
    }
    headless.store_started_chat(REVIEWER, "Review the seams.");
    let child_idx = headless.store_started_chat(CHILD, "Build the parser.");
    write_test_plan(
        &headless,
        COORDINATOR,
        json!({"sections": [
            {"title": "Wave 0", "kind": "wave", "items": [
                {"title": "Review the seams", "child": REVIEWER}
            ]},
            {"title": "Wave 1", "kind": "wave", "after": "A", "items": [
                {"title": "Build the parser", "child": CHILD}
            ]}
        ]}),
        &[REVIEWER, CHILD],
    );
    headless.observe_store();
    headless.mutator.select_chat(coordinator);
    headless.mutator.open_plan_view(None);
    let revision = headless.mutator.chats[coordinator]
        .chat
        .plan
        .as_ref()
        .unwrap()
        .revision;
    assert_every_reader_agrees(&headless, coordinator, [Status::Doing, Status::Doing]);

    let implementation = plan_report(Some(COMMIT));
    let review = plan_report(None);
    let builds = plan_view_builds(&headless);
    store.write_child_report(CHILD, &implementation).unwrap();
    headless.observe_store();
    assert_every_reader_agrees(&headless, coordinator, [Status::Doing, Status::Doing]);
    assert_eq!(plan_view_builds(&headless), builds + 1);

    assert!(store
        .mark_child_report_integrated(CHILD, &implementation)
        .unwrap());
    while headless.mutator.readiness.sidecars.pop().is_some() {}
    let query = headless.mutator.chat_sidecar_query(child_idx);
    headless.mutator.chats[child_idx]
        .chat
        .bump_sidecar_revision();
    observe_sidecar_queries(
        &mut headless,
        1,
        vec![query],
        BTreeSet::from([
            COORDINATOR.to_owned(),
            REVIEWER.to_owned(),
            CHILD.to_owned(),
        ]),
        false,
    );
    assert_eq!(
        headless.mutator.chats[child_idx]
            .chat
            .child
            .as_ref()
            .unwrap()
            .integrated,
        None
    );
    let mut queued = Vec::new();
    while let Some(id) = headless.mutator.readiness.sidecars.pop() {
        queued.push(id);
    }
    assert!(queued.iter().any(|id| id == CHILD));

    store.write_child_report(REVIEWER, &review).unwrap();
    headless.observe_store();
    assert_eq!(
        headless.mutator.chats[child_idx]
            .chat
            .child
            .as_ref()
            .unwrap()
            .integrated
            .as_deref(),
        Some(COMMIT)
    );
    assert_every_reader_agrees(&headless, coordinator, [Status::Done, Status::Done]);
    assert_eq!(
        plan_read_summary(&headless, COORDINATOR).line(),
        "2/2 · all done"
    );

    for chat in [REVIEWER, CHILD] {
        store.write_chat_archived(chat, true).unwrap();
    }
    headless.observe_store();
    for chat in [REVIEWER, CHILD] {
        assert!(
            headless
                .mutator
                .chats
                .by_identity(chat)
                .unwrap()
                .chat
                .archived
        );
    }
    assert_every_reader_agrees(&headless, coordinator, [Status::Done, Status::Done]);
    assert_eq!(
        headless.mutator.chats[coordinator]
            .chat
            .plan
            .as_ref()
            .unwrap()
            .revision,
        revision
    );

    let items = plan_view_items(&headless);
    for ((_, _, lines), standing) in items.iter().zip(["review completed", "merged"]) {
        assert!(lines
            .iter()
            .any(|line| line.ends_with(&format!("· done — its chat: {standing}"))));
    }
    headless.mutator.plan_view.as_mut().unwrap().page = crate::PlanViewPage::Activity;
    let activity = headless.mutator.plan_view_model().unwrap();
    for (id, title, standing) in [
        ("A1", "Review the seams", "review completed"),
        ("B1", "Build the parser", "merged"),
    ] {
        assert!(activity.lines.iter().any(|line| line
            .text
            .ends_with(&format!("{id} done: {title} — its chat: {standing}"))
            && line.glyph == Some(Status::Done)));
    }

    let mut headless = headless.reopen();
    headless.observe_store();
    let coordinator = headless.mutator.chats.index_of(COORDINATOR).unwrap();
    headless.mutator.select_chat(coordinator);
    headless.mutator.open_plan_view(None);
    assert_every_reader_agrees(&headless, coordinator, [Status::Done, Status::Done]);
    assert_eq!(
        headless.mutator.plan_card().unwrap().summary.line(),
        "2/2 · all done"
    );
}

#[test]
fn plan_card_build_budget_and_motion_coalescing() {
    seeddesk_test_seal::seal_test!();
    // 1. Each bound child is queried once regardless of fold-level trials.
    let identities = (1..=9).map(tree_chat).collect::<Vec<_>>();
    let wave = |chats: &[String]| {
        chats
            .iter()
            .map(|chat| json!({"title": "Build one part", "child": chat}))
            .collect::<Vec<_>>()
    };
    let update = crate::plan::tools::parse_update(&json!({"sections": [
        {"title": "Wave 1", "kind": "wave", "items": wave(&identities[..3])},
        {"title": "Wave 2", "kind": "wave", "items": wave(&identities[3..6])},
        {"title": "Wave 3", "kind": "wave", "items": wave(&identities[6..])},
        {"title": "Review", "items": [{"title": "Review"}, {"title": "Land"}]}
    ]}))
    .unwrap();
    let checked = crate::plan::Checked {
        now_unix_ms: 0,
        is_own_child: &|candidate| identities.iter().any(|chat| chat == candidate),
        is_on_branch: &|_| false,
    };
    let (plan, _) = crate::plan::Plan::new(0).apply(&update, &checked).unwrap();
    let asked = std::cell::RefCell::new(std::collections::BTreeMap::<String, usize>::new());
    let child = |chat: &str| {
        *asked.borrow_mut().entry(chat.to_owned()).or_default() += 1;
        Some(crate::CardChild {
            view: crate::plan::ChildView {
                standing: crate::plan::ChildStanding::Working,
                taken_over: false,
                reported_unix_ms: None,
                plan: None,
            },
            label: "Part".to_owned(),
        })
    };
    let card = crate::plan_card(
        &plan,
        &child,
        Vec::new(),
        &|_| String::new(),
        crate::PlanCardOptions {
            folded: false,
            capacity: 3,
            sections: &std::collections::BTreeMap::new(),
            marks_since: None,
        },
    );
    assert!(card
        .rows
        .iter()
        .any(|row| matches!(row, PlanCardRow::More { .. })));
    assert_eq!(card.summary.total, 11);
    assert_eq!(
        asked.into_inner(),
        identities
            .iter()
            .map(|chat| (chat.clone(), 1))
            .collect::<std::collections::BTreeMap<_, _>>()
    );

    // 2. Coordinator card builds once per hit-test/hover, bounded per frame, and coalesces pointer backlogs.
    let mut headless = HeadlessMutator::open();
    let children = open_coordinator_tree(&mut headless, 24, 12);
    let card = headless.mutator.plan_card().unwrap();
    assert_eq!(card.summary.total, 14);
    let notes: Vec<&str> = card
        .rows
        .iter()
        .filter_map(|row| match row {
            PlanCardRow::Item { note, .. } if !note.is_empty() => Some(note.as_str()),
            _ => None,
        })
        .collect();
    assert!(!notes.is_empty() && notes.len() <= children.len());
    assert!(notes[0].contains("· working · 1/2 · "));
    assert!(notes[1..]
        .iter()
        .all(|note| note.contains("· working · 1/3 · ")));

    let w = f64::from(headless.mutator.width);
    let h = f64::from(headless.mutator.height);
    let sidebar = (80.0, h * 0.6);
    let conversation = (
        (f64::from(headless.mutator.sidebar_width) + w) / 2.0,
        h * 0.7,
    );
    for position in [sidebar, conversation] {
        let before = plan_card_builds(&headless);
        std::hint::black_box(headless.mutator.click_target(position));
        assert_eq!(plan_card_builds(&headless) - before, 1);
    }
    headless.point_at(conversation);
    let before = plan_card_builds(&headless);
    headless.mutator.refresh_hover_marks();
    assert_eq!(plan_card_builds(&headless) - before, 1);

    headless.mutator.frames.invalidate();
    headless.settle();
    assert!(headless
        .mutator
        .frames
        .should_draw(!headless.mutator.first_configure));
    let before = plan_card_builds(&headless);
    headless.mutator.draw().unwrap();
    let frame = plan_card_builds(&headless) - before;
    assert!((2..=FRAME_PLAN_CARD_BUILDS).contains(&frame));

    let positions: Vec<_> = (0..40)
        .map(|step| (80.0, h * 0.2 + f64::from(step) * 8.0))
        .collect();
    headless.point_at((80.0, h * 0.1));
    let cost = |headless: &mut HeadlessMutator, positions: &[(f64, f64)]| {
        let turn = crate::frontend::operation_performance::begin_turn(
            headless.mutator.operation_context(),
            true,
        );
        let before = plan_card_builds(headless);
        headless.move_pointer_through(positions);
        let builds = plan_card_builds(headless) - before;
        drop(turn);
        let hit_tests = crate::frontend::operation_performance::take().report()["hit_test"]
            .as_ref()
            .map_or(0, |ht| ht.count);
        (hit_tests, builds)
    };
    let one = cost(&mut headless, &positions[..1]);
    assert!(one.0 > 0 && one.1 > 0);
    assert_eq!(cost(&mut headless, &positions[1..]), one);
    assert_eq!(headless.mutator.pointer_position, positions.last().copied());
    let hovered = headless.mutator.hovered;
    headless.mutator.refresh_hover_marks();
    assert_eq!(headless.mutator.hovered, hovered);
}

/// Root Finish shows this exact commit's own gate and offer; queued or landed manager work for an
/// earlier commit of the same chat is shown as earlier and never ticks the newer commit's gate.
#[test]
fn finish_marks_only_the_exact_commit_accepted() {
    use crate::frontend::chat_state::{project_authoritative_gate_progress, ObservedGate};
    seeddesk_test_seal::seal_test!();

    const EARLIER: &str = "1111111111111111111111111111111111111111";
    const CURRENT: &str = "2222222222222222222222222222222222222222";
    const EARLIER_LANDED: &str = "3333333333333333333333333333333333333333";
    const CURRENT_LANDED: &str = "4444444444444444444444444444444444444444";
    let mut headless = HeadlessMutator::open();
    let index = open_solo_plan(&mut headless);
    headless.attach_host(index);
    let branch = format!("mutator/{SOLO}/chat-1");
    let proposal = |commit: &str, status: ProposalStatus| {
        let mut proposal = test_proposal(&branch, status);
        proposal.commit_oid = commit.to_owned();
        proposal
    };
    let manager =
        |headless: &mut HeadlessMutator,
         proposals: Vec<seeddesk_workflow::merge_manager_protocol::ProposalRecord>| {
            let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
            snapshot.proposals = proposals;
            headless.mutator.merge_manager_model.snapshot = Some(Arc::new(snapshot));
        };
    let finish = |headless: &HeadlessMutator| {
        headless
            .mutator
            .plan_card()
            .unwrap()
            .finish
            .into_iter()
            .map(|step| (step.label, step.state, step.note))
            .collect::<Vec<_>>()
    };
    let step = |label: &'static str, state, note: &str| (label, state, note.to_owned());

    headless.mutator.chats[index].shared.workspace_head_oid = CURRENT.to_owned();
    manager(
        &mut headless,
        vec![proposal(EARLIER, ProposalStatus::Queued)],
    );
    project_authoritative_gate_progress(
        &mut headless.mutator.chats[index]
            .shared
            .authoritative_gate_progress,
        ObservedGate {
            running: true,
            authoritative: true,
            elapsed_millis: Some(30_000),
            ..ObservedGate::default()
        },
        seeddesk_core::clock::behaviour(),
    );
    assert_eq!(
        finish(&headless),
        [
            step("Gate", StepState::Running, "running"),
            step("Your press", StepState::Waiting, ""),
            step(
                "Landed",
                StepState::Waiting,
                "an earlier version is with the merge manager"
            ),
        ]
    );

    {
        let shared = &mut headless.mutator.chats[index].shared;
        shared.authoritative_gate_progress = None;
        shared.build_ready = true;
    }
    assert_eq!(
        finish(&headless)[0],
        step("Gate", StepState::Done, "accepted this commit")
    );
    headless.mutator.chats[index].shared.candidate_action = Some(CandidateAction::Try);
    assert_eq!(
        finish(&headless)[1..],
        [
            step(
                "Your press",
                StepState::Attention,
                "waiting for your press on Try this version"
            ),
            step(
                "Landed",
                StepState::Waiting,
                "an earlier version is with the merge manager"
            ),
        ]
    );

    headless.mutator.chats[index].shared.candidate_action = None;
    headless.mutator.chats[index].chat.merged = Some(EARLIER_LANDED.to_owned());
    manager(
        &mut headless,
        vec![
            proposal(
                EARLIER,
                ProposalStatus::Landed {
                    canonical_oid: EARLIER_LANDED.to_owned(),
                },
            ),
            proposal(CURRENT, ProposalStatus::Queued),
        ],
    );
    assert_eq!(
        finish(&headless),
        [
            step("Gate", StepState::Done, "accepted this commit"),
            step("Your press", StepState::Done, "with the merge manager"),
            step(
                "Landed",
                StepState::Waiting,
                "an earlier version landed as 333333333333"
            ),
        ]
    );

    headless.mutator.chats[index].chat.merged = Some(CURRENT_LANDED.to_owned());
    manager(
        &mut headless,
        vec![proposal(
            CURRENT,
            ProposalStatus::Landed {
                canonical_oid: CURRENT_LANDED.to_owned(),
            },
        )],
    );
    assert_eq!(
        finish(&headless)[2],
        step("Landed", StepState::Done, "as 444444444444")
    );

    // The chat commits again and the manager no longer retains the landing's
    // record: the landing marker is an earlier version while the new commit's
    // own gate runs, and the commit is not ticked accepted.
    {
        let shared = &mut headless.mutator.chats[index].shared;
        shared.workspace_head_oid = "5".repeat(40);
        shared.build_ready = false;
    }
    manager(&mut headless, Vec::new());
    project_authoritative_gate_progress(
        &mut headless.mutator.chats[index]
            .shared
            .authoritative_gate_progress,
        ObservedGate {
            running: true,
            authoritative: true,
            elapsed_millis: Some(5_000),
            ..ObservedGate::default()
        },
        seeddesk_core::clock::behaviour(),
    );
    assert_eq!(
        finish(&headless),
        [
            step("Gate", StepState::Running, "running"),
            step("Your press", StepState::Waiting, ""),
            step(
                "Landed",
                StepState::Waiting,
                "an earlier version landed as 444444444444"
            ),
        ]
    );
}

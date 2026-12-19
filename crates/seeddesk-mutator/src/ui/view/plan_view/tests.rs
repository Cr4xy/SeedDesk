use super::*;
use crate::plan::{ChildStanding, ChildView};
use crate::tests_prelude::test_font;
use serde_json::json;

const CHILD: &str = "00000000000000000000000000000c01";
const MINUTE: u64 = 60_000;

fn update(plan: Plan, at: u64, arguments: serde_json::Value) -> Plan {
    let update = crate::plan::tools::parse_update(&arguments).unwrap();
    let checked = crate::plan::Checked {
        now_unix_ms: at,
        is_own_child: &|candidate| candidate == CHILD,
        is_on_branch: &|_| true,
    };
    plan.apply(&update, &checked).unwrap().0
}

fn plan() -> Plan {
    let plan = update(
        Plan::new(0),
        0,
        json!({
            "title": "Plan tools",
            "sections": [
                {"title": "Research", "items": [
                    {"title": "Read AGENTS.md completely",
                     "detail": "The whole file.\nEvery section of it."},
                    {"title": "Map the tool route"}
                ]},
                {"title": "Build", "items": [
                    {"title": "Write the store", "depends_on": ["A2"]},
                    {"title": "Draw the card"},
                    {"title": "Build the parser", "child": CHILD}
                ]}
            ]
        }),
    );
    let plan = update(plan, 10 * MINUTE, json!({"start": ["A1"]}));
    let plan = update(
        plan,
        30 * MINUTE,
        json!({"evidence": [{"id": "A1", "evidence": "Read it twice.",
                             "commit": "abababababababababababababababababababab"}]}),
    );
    let plan = update(
        plan,
        40 * MINUTE,
        json!({"evidence": [{"id": "A2", "evidence": "The route is the host."}]}),
    );
    update(
        plan,
        50 * MINUTE,
        json!({"block": [{"id": "B2", "reason": "Waiting for the person."}]}),
    )
}

fn child(chat: &str) -> Option<CardChild> {
    (chat == CHILD).then(|| CardChild {
        view: ChildView {
            standing: ChildStanding::Working,
            taken_over: false,
            reported_unix_ms: None,
            plan: None,
        },
        label: "Parser".to_owned(),
    })
}

fn clock(at: u64) -> String {
    format!("t{}", at / MINUTE)
}

fn lines(plan: &Plan, page: PlanViewPage, marks_since: Option<u64>) -> Vec<PlanViewLine> {
    let context = PlanViewContext {
        child: &child,
        clock: &clock,
        marks_since,
    };
    plan_view_lines(plan, &[], page, &context)
}

fn texts(lines: &[PlanViewLine]) -> Vec<&str> {
    lines.iter().map(|line| line.text.as_str()).collect()
}

#[test]
fn the_plan_page_holds_every_item_whole_finished_sections_included() {
    let plan = plan();
    let lines = lines(&plan, PlanViewPage::Plan, None);
    let texts = texts(&lines);
    for expected in [
        "A  Research — 2 of 2 done",
        "A1  Read AGENTS.md completely",
        "The whole file.",
        "Every section of it.",
        "Evidence: Read it twice.",
        "Commit abababababababababababababababababababab, found on this chat's branch when the item was ticked",
        "Started t10 · finished t30 · took 20 min",
        "t0 · added as to do",
        "t10 · in progress",
        "t30 · done — Read it twice.",
        "Finished t40",
        "B1  Write the store",
        "Depends on A2 (done)",
        "Reason: Waiting for the person.",
        "Worked on in Parser · working",
        "t0 · added as to do",
        "now · in progress — its chat: working",
    ] {
        assert!(texts.contains(&expected), "{expected:?} in {texts:#?}");
    }
    let section = lines
        .iter()
        .find(|line| line.text.starts_with("A  Research"))
        .unwrap();
    assert_eq!(section.tone, PlanViewTone::Section);
    let blocked = lines
        .iter()
        .find(|line| line.text.starts_with("Reason: Waiting"))
        .unwrap();
    assert_eq!(blocked.tone, PlanViewTone::Attention);
    assert_eq!(blocked.item.as_deref(), Some("B2"));
    let link = lines
        .iter()
        .find(|line| line.text.starts_with("Worked on in"))
        .unwrap();
    assert_eq!(
        link.chat.as_deref(),
        Some(CHILD),
        "the child's line opens it"
    );
    let own = lines
        .iter()
        .find(|line| line.text.starts_with("A1  "))
        .unwrap();
    assert_eq!(own.glyph, Some(Status::Done));
}

#[test]
fn the_activity_page_lists_every_change_newest_first() {
    let plan = plan();
    let lines = lines(&plan, PlanViewPage::Activity, Some(35 * MINUTE));
    let events = lines
        .iter()
        .filter(|line| line.indent == 1)
        .map(|line| (line.text.as_str(), line.changed))
        .collect::<Vec<_>>();
    assert_eq!(
        &events[..5],
        [
            // What the bound chat is doing comes first: nothing in the
            // item's own history records it.
            (
                "now  B3 in progress: Build the parser — its chat: working",
                false
            ),
            ("t50  B2 blocked: Draw the card", true),
            ("t40  A2 done: Map the tool route", true),
            ("t30  A1 done: Read AGENTS.md completely", false),
            ("t10  A1 in progress: Read AGENTS.md completely", false),
        ],
    );
    assert!(
        events
            .iter()
            .any(|(text, _)| *text == "t0  B3 added as to do: Build the parser"),
        "{events:#?}"
    );
    let note = lines
        .iter()
        .position(|line| line.text == "t50  B2 blocked: Draw the card")
        .unwrap();
    assert_eq!(lines[note + 1].text, "Waiting for the person.");
}

#[test]
fn an_empty_activity_page_says_so() {
    let lines = lines(&Plan::new(0), PlanViewPage::Activity, None);
    assert_eq!(texts(&lines), ["Nothing has happened in this plan yet."]);
}

#[test]
fn find_ignores_case_and_never_splits_a_character() {
    assert_eq!(
        plan_view_matches_in("Write the store, the STORE", "store"),
        [10..15, 21..26]
    );
    assert_eq!(plan_view_matches_in("äbc äBC", "bc"), [2..4, 7..9]);
    assert!(plan_view_matches_in("anything", "").is_empty());
    let plan = plan();
    let lines = lines(&plan, PlanViewPage::Plan, None);
    let matches = plan_view_matches(&lines, "parser");
    assert!(
        matches
            .iter()
            .all(|(line, range)| lines[*line].text[range.clone()].eq_ignore_ascii_case("parser")),
        "{matches:?}"
    );
    assert!(matches.len() >= 2, "{matches:?}");
}

#[test]
fn a_long_line_wraps_and_a_position_finds_its_character_again() {
    let font = test_font();
    let long = "word ".repeat(80);
    let lines = vec![
        PlanViewLine::new("A  Section", PlanViewTone::Section, 0),
        PlanViewLine::new(long.trim_end(), PlanViewTone::Text, 2),
    ];
    let layout = plan_view_layout(&font, 200, 900, 600, 40, &lines, false);
    let rows = layout
        .rows
        .iter()
        .filter(|row| row.line == 1)
        .collect::<Vec<_>>();
    assert!(rows.len() > 1, "a line wider than the card wraps: {rows:?}");
    assert!(rows.iter().all(|row| row.x > layout.body.x));
    assert!(
        layout.card.y > 40,
        "the card stands under the chat's header, which ends at 40"
    );
    let second = layout.row_of(1, rows[1].range.start).unwrap();
    let area = layout.row_area(0, second).unwrap();
    let at = layout
        .position_at(
            &font,
            &lines,
            0,
            (f64::from(rows[1].x) + 1.0, f64::from(area.y + 2)),
        )
        .unwrap();
    assert_eq!(at.line, 1);
    assert_eq!(at.byte, rows[1].range.start);
    let below = layout
        .position_at(&font, &lines, 0, (0.0, f64::from(layout.card.y + 4000)))
        .unwrap();
    assert_eq!(
        below,
        TextPosition {
            line: 1,
            byte: lines[1].text.len()
        },
        "a sweep below the page reaches its end"
    );
    let selection = {
        let mut selection = LineSelection::begin(TextPosition { line: 0, byte: 0 });
        selection.drag_to(below);
        selection
    };
    assert_eq!(
        plan_view_selected_text(&lines, selection).unwrap(),
        format!("A  Section\n{}", long.trim_end()),
        "a sweep copies the lines, not the rows they wrap into"
    );
}

#[test]
fn a_press_finds_the_control_it_landed_on() {
    let font = test_font();
    let plan = plan();
    let lines = lines(&plan, PlanViewPage::Plan, None);
    let layout = plan_view_layout(&font, 200, 1200, 800, 40, &lines, true);
    let center = |area: Area| {
        (
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        )
    };
    assert_eq!(
        plan_view_control_at(&layout, &lines, 0, center(layout.close)),
        PlanViewControl::Close
    );
    assert_eq!(
        plan_view_control_at(&layout, &lines, 0, center(layout.pages[1].1)),
        PlanViewControl::Page(PlanViewPage::Activity)
    );
    assert_eq!(
        plan_view_control_at(&layout, &lines, 0, center(layout.copy)),
        PlanViewControl::Copy
    );
    assert_eq!(
        plan_view_control_at(&layout, &lines, 0, center(layout.find.unwrap())),
        PlanViewControl::FindField
    );
    assert_eq!(
        plan_view_control_at(&layout, &lines, 0, (210.0, 5.0)),
        PlanViewControl::Outside
    );
    let link = lines
        .iter()
        .position(|line| line.chat.is_some())
        .and_then(|line| layout.first_row_of(line))
        .unwrap();
    let scroll = link.saturating_sub(1);
    let area = layout.row_area(scroll, link).unwrap();
    assert_eq!(
        plan_view_control_at(&layout, &lines, scroll, center(area)),
        PlanViewControl::Chat(link)
    );
}

/// Previously, an item bound to a chat showed only that it was added to do,
/// however far its chat had got: a finished wave read as never started.
#[test]
fn a_bound_item_says_when_its_chat_finished_it_on_both_pages() {
    let plan = plan();
    let merged = |chat: &str| {
        (chat == CHILD).then(|| CardChild {
            view: ChildView {
                standing: ChildStanding::Merged,
                taken_over: false,
                reported_unix_ms: Some(45 * MINUTE),
                plan: None,
            },
            label: "Parser".to_owned(),
        })
    };
    let context = PlanViewContext {
        child: &merged,
        clock: &clock,
        marks_since: Some(42 * MINUTE),
    };
    let page = plan_view_lines(&plan, &[], PlanViewPage::Plan, &context);
    let own = page
        .iter()
        .position(|line| line.text.starts_with("B3  "))
        .unwrap();
    assert_eq!(page[own].glyph, Some(Status::Done));
    let history = page[own..]
        .iter()
        .take_while(|line| line.item.as_deref() == Some("B3"))
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>();
    assert!(
        history.ends_with(&["t0 · added as to do", "t45 · done — its chat: merged"]),
        "{history:#?}"
    );

    let activity = plan_view_lines(&plan, &[], PlanViewPage::Activity, &context);
    let events = activity
        .iter()
        .filter(|line| line.indent == 1)
        .map(|line| (line.text.as_str(), line.glyph, line.changed))
        .collect::<Vec<_>>();
    assert_eq!(
        &events[..2],
        [
            (
                "t50  B2 blocked: Draw the card",
                Some(Status::Blocked),
                true
            ),
            (
                "t45  B3 done: Build the parser — its chat: merged",
                Some(Status::Done),
                true
            ),
        ],
        "the chat's report takes its place by its time"
    );
}

#[test]
fn a_landed_self_landing_child_renders_done_and_localized_across_plan_card_and_view() {
    use seeddesk_locale::{presentation, Language, Preferences};

    presentation::with_preferences(&Preferences::default(), || {
        assert_eq!(
            crate::child_standing_words(&ChildStanding::Landed),
            "landed on canonical"
        );
    });
    let german = Preferences {
        language: Language::German,
        ..Preferences::default()
    };
    presentation::with_preferences(&german, || {
        assert_eq!(
            crate::child_standing_words(&ChildStanding::Landed),
            "auf canonical gelandet"
        );
    });

    let plan = plan();
    let landed = |chat: &str| {
        (chat == CHILD).then(|| CardChild {
            view: ChildView {
                standing: ChildStanding::Landed,
                taken_over: false,
                reported_unix_ms: Some(45 * MINUTE),
                plan: None,
            },
            label: "Parser".to_owned(),
        })
    };
    assert_eq!(
        crate::child_card_note(&landed(CHILD).unwrap()),
        "Parser · landed on canonical"
    );
    let card = crate::plan_card(
        &plan,
        &landed,
        Vec::new(),
        &clock,
        crate::PlanCardOptions {
            folded: false,
            capacity: 20,
            sections: &std::collections::BTreeMap::new(),
            marks_since: None,
        },
    );
    assert_eq!(card.summary.done, 3);
    assert_eq!(card.summary.total, 5);
    assert!(card.rows.iter().any(|row| matches!(
        row,
        crate::PlanCardRow::Item {
            id,
            status: Status::Done,
            note,
            ..
        } if id == "B3" && note == "Parser · landed on canonical"
    )));

    let context = PlanViewContext {
        child: &landed,
        clock: &clock,
        marks_since: Some(42 * MINUTE),
    };
    let page = plan_view_lines(&plan, &[], PlanViewPage::Plan, &context);
    let own = page
        .iter()
        .position(|line| line.text.starts_with("B3  "))
        .unwrap();
    assert_eq!(page[own].glyph, Some(Status::Done));
    let history = page[own..]
        .iter()
        .take_while(|line| line.item.as_deref() == Some("B3"))
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>();
    assert!(
        history.ends_with(&[
            "t0 · added as to do",
            "t45 · done — its chat: landed on canonical",
        ]),
        "{history:#?}"
    );

    let activity = plan_view_lines(&plan, &[], PlanViewPage::Activity, &context);
    let events = activity
        .iter()
        .filter(|line| line.indent == 1)
        .map(|line| (line.text.as_str(), line.glyph, line.changed))
        .collect::<Vec<_>>();
    assert_eq!(
        &events[..2],
        [
            (
                "t50  B2 blocked: Draw the card",
                Some(Status::Blocked),
                true
            ),
            (
                "t45  B3 done: Build the parser — its chat: landed on canonical",
                Some(Status::Done),
                true
            ),
        ],
    );
}

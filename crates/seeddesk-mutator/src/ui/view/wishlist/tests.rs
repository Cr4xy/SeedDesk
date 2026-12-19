use super::*;
use crate::harness_wishlist::Judgement;
use crate::tests_prelude::test_font;

fn wishlist_layout(
    panel: &WishlistPanel,
    sidebar: i32,
    width: u32,
    height: u32,
    top: i32,
    font: &Font,
) -> WishlistLayout {
    if let Some(entry) = panel.selected_entry() {
        let room = (i32::try_from(width).unwrap()
            - sidebar
            - 44
            - scrollbar_width()
            - WISHLIST_SCROLLBAR_GAP)
            .max(1);
        let key = wishlist_detail_key(panel, entry, font, room);
        if panel
            .detail_cache
            .borrow()
            .as_ref()
            .is_none_or(|detail| !detail.matches(&key))
        {
            let detail = build_wishlist_detail(panel, entry, font, key);
            *panel.detail_cache.borrow_mut() = Some(detail);
        }
    }
    super::wishlist_layout(panel, sidebar, width, height, top, font)
}

fn render_wishlist(
    canvas: &mut Canvas<'_>,
    dimensions: (u32, u32),
    font: &Font,
    sidebar: i32,
    top: i32,
    panel: &WishlistPanel,
    chrome: WishlistChrome,
) {
    wishlist_layout(panel, sidebar, dimensions.0, dimensions.1, top, font);
    super::render_wishlist(canvas, dimensions, font, sidebar, top, panel, chrome);
}

/// Only an entry's own DeleteRow control may overlap its Select row; it is laid out after the row
/// so clicks hit the control. Any other overlap is a layout fault.
fn controls_may_overlap(left: WishlistAction, right: WishlistAction) -> bool {
    matches!(
        (left, right),
        (WishlistAction::Select(row), WishlistAction::DeleteRow(control))
            | (WishlistAction::DeleteRow(control), WishlistAction::Select(row))
            if row == control
    )
}

#[derive(Debug)]
struct Listed {
    support: usize,
    chips: Vec<String>,
    meta: String,
    coordinator_support: usize,
}

fn listed(layout: &WishlistLayout) -> Vec<Listed> {
    layout
        .buttons
        .iter()
        .filter(|(action, _, _)| matches!(action, WishlistAction::Select(_)))
        .map(|(_, card, _)| {
            let inside = |area: &Area| area.y >= card.y && area.y < card.y + card.height;
            let meta = layout
                .lines
                .iter()
                .find(|row| row.kind == WishlistLineKind::Meta && inside(&row.area))
                .expect("every listed entry has a line of marks");
            Listed {
                support: layout
                    .tiles
                    .iter()
                    .find(|(tile, _)| inside(tile))
                    .expect("every listed entry has a support tile")
                    .1,
                chips: layout
                    .chips
                    .iter()
                    .filter(|(_, area, _)| inside(area))
                    .map(|(_, _, label)| label.clone())
                    .collect(),
                meta: meta.text.clone(),
                coordinator_support: meta.coordinator_support,
            }
        })
        .collect()
}

fn fixture() -> WishlistPanel {
    WishlistPanel {
        entries: [
            (
                "Explain a fixture's setup failure",
                "A failed fixture left its prerequisite outcomes unclear.",
                "Show each prerequisite and its recorded outcome in fixture inspection.",
                7,
            ),
            // Support deliberately follows neither age nor recency here: the
            // three orders this panel offers are three different sequences,
            // so no test can pass on more than the one it means to check.
            (
                "Compare a UI gesture across revisions",
                "Repeating a gesture by hand made the comparison uncertain.",
                "Retain a repeatable gesture with matching inputs and observations.",
                0,
            ),
            (
                "Inspect the test currently running",
                "The test runner was quiet while one test was still advancing.",
                "Expose the active test and its most recent progress evidence.",
                3,
            ),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (title, problem, improvement, votes))| Entry {
            id: format!("{:032x}", index + 1),
            title: title.to_owned(),
            problem: problem.to_owned(),
            improvement: improvement.to_owned(),
            benefit: "This would have made the cause easier to identify during the task."
                .to_owned(),
            creator: "a".repeat(32),
            creator_source: Source::Chat,
            created_unix_ms: 1_788_782_400_000 + index as u64 * 86_400_000,
            endorsements: (0..votes)
                .map(|vote| Judgement {
                    chat: format!("{:032x}", vote + 20),
                    reason: format!(
                        "Task {} encountered the same obstacle during validation.",
                        vote + 1
                    ),
                    // Every endorsement lands after every entry was created,
                    // and the least supported endorsed entry was supported
                    // last, so recency orders these rows as nothing else does.
                    created_unix_ms: 1_789_000_000_000
                        + index as u64 * 43_200_000
                        + vote as u64 * 3_600_000,
                    source: Source::Chat,
                })
                .collect(),
            objections: Vec::new(),
            comments: Vec::new(),
            preparation: None,
        })
        .collect(),
        ..WishlistPanel::default()
    }
}

#[test]
fn wishlist_rows_show_dates_and_additional_chat_counts_with_separate_actions() {
    let font = test_font();
    let mut panel = fixture();
    let layout = wishlist_layout(&panel, 260, 1100, 760, 100, &font);
    let shown = listed(&layout);
    assert!(shown
        .iter()
        .any(|entry| entry.support == 7 && entry.meta.contains("days old")));
    assert!(shown.iter().any(|entry| entry.support == 0));
    assert!(!layout
        .buttons
        .iter()
        .any(|(action, _, _)| matches!(action, WishlistAction::Delete | WishlistAction::Create)));
    panel.selected = Some(panel.entries[0].id.clone());
    for (width, height) in [(640, 480), (1100, 760), (1920, 1080)] {
        let layout = wishlist_layout(&panel, 260, width, height, 100, &font);
        assert!(layout
            .buttons
            .iter()
            .any(|(action, _, _)| *action == WishlistAction::Delete));
        assert!(layout
            .buttons
            .iter()
            .any(|(action, _, _)| *action == WishlistAction::Create));
        for (index, (action, area, _)) in layout.buttons.iter().enumerate() {
            assert!(area.x >= 260 && area.x + area.width <= width as i32);
            assert!(area.y >= 100 && area.y + area.height <= height as i32);
            for (other_action, other, _) in layout.buttons.iter().skip(index + 1) {
                assert!(
                    controls_may_overlap(*action, *other_action)
                        || area.x + area.width <= other.x
                        || other.x + other.width <= area.x
                        || area.y + area.height <= other.y
                        || other.y + other.height <= area.y,
                    "wishlist actions overlap"
                );
            }
        }
    }
}

#[test]
fn coordinator_approvals_add_a_separate_nonzero_count_without_changing_totals_or_sorting() {
    let font = test_font();
    let mut panel = fixture();
    panel.entries[0].endorsements[2].source = Source::MergeManagerRepair;
    panel.entries[0].objections.push(Judgement {
        chat: "b".repeat(32),
        reason: "Already available.".to_owned(),
        created_unix_ms: 1_789_200_000_000,
        source: Source::Chat,
    });
    panel.coordinators = std::iter::once(panel.entries[0].creator.clone())
        .chain(
            panel.entries[0].endorsements[..3]
                .iter()
                .map(|answer| answer.chat.clone()),
        )
        .chain(std::iter::once("b".repeat(32)))
        .collect();
    assert_eq!(panel.coordinator_endorsements(&panel.entries[0]), 2);
    let layout = wishlist_layout(&panel, 260, 1100, 760, 100, &font);
    let shown = listed(&layout);
    assert!(shown.iter().any(|entry| entry.support == 7
        && entry.chips == ["1 objection"]
        && entry.coordinator_support == 2));
    assert!(shown
        .iter()
        .any(|entry| entry.support == 0 && entry.coordinator_support == 0));
    panel.selected = Some(panel.entries[0].id.clone());
    for width in [640, 1100] {
        let layout = wishlist_layout(&panel, 260, width, 760, 100, &font);
        let row = layout
            .lines
            .iter()
            .find(|row| row.coordinator_support > 0)
            .unwrap();
        assert_eq!(row.coordinator_support, 2);
        assert!(
            text_width(&font, &row.text, row.kind.size()).ceil() as i32 <= row.text_width(&font),
            "coordinator count leaves {} pixels for {:?}",
            row.text_width(&font),
            row.text,
        );
        let room = wishlist_detail_room(260, width);
        let entry = panel.selected_entry().unwrap();
        let mut key = wishlist_detail_key(&panel, entry, &font, room);
        // Cross the two-to-three digit boundary independently of today's date.
        for days in [99, 100] {
            key.age = wishlist_age_text(0, days * 86_400_000);
            let detail = build_wishlist_detail(&panel, entry, &font, key.clone());
            let counts = &detail.lines[detail.counts_line];
            assert!(counts.text.contains(&key.age));
            let mut next = 0;
            for (index, range) in &detail.rows {
                if *index != detail.counts_line {
                    continue;
                }
                assert_eq!(range.start, next);
                let part = &counts.text[range.clone()];
                assert!(
                    text_width(&font, part, counts.kind.size()).ceil() as i32
                        <= row.text_width(&font),
                    "{days} days at width {width}: {part:?}",
                );
                next = range.end;
            }
            assert_eq!(next, counts.text.len());
        }
    }
    let mut ordinary = fixture();
    ordinary.entries.clone_from(&panel.entries);
    for order in [
        WishlistOrder::OldestFirst,
        WishlistOrder::MostEndorsed,
        WishlistOrder::NewestSupport,
    ] {
        panel.order = order;
        ordinary.order = order;
        panel.sort();
        ordinary.sort();
        assert_eq!(
            panel.entries, ordinary.entries,
            "coordinator support does not affect {order:?}"
        );
    }
}

#[test]
fn coordinator_counts_and_statement_icons_are_painted_in_the_sidebar_coordinator_colour() {
    let font = test_font();
    let mut panel = fixture();
    panel.coordinators = [
        panel.entries[0].creator.clone(),
        panel.entries[0].endorsements[0].chat.clone(),
    ]
    .into();
    let (width, height) = (1100_u32, 760_u32);
    let color = chat_coordinator_color();
    let ink = |pixels: &[u8], area: Area| {
        (area.y..area.y + area.height)
            .flat_map(|y| (area.x..area.x + area.width).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let offset = (y as usize * width as usize + x as usize) * 4;
                pixels[offset..offset + 4] == [color.2, color.1, color.0, 255]
            })
            .count()
    };
    let render = |panel: &WishlistPanel| {
        let mut pixels = vec![0_u8; width as usize * height as usize * 4];
        let mut canvas = Canvas::over(&mut pixels, width as i32, height as i32, 1.0);
        fill(&mut canvas, window_background_color());
        render_wishlist(
            &mut canvas,
            (width, height),
            &font,
            260,
            100,
            panel,
            WishlistChrome::default(),
        );
        pixels
    };
    let layout = wishlist_layout(&panel, 260, width, height, 100, &font);
    let pixels = render(&panel);
    for row in &layout.lines {
        let area = Area {
            x: row.area.x + row.area.width - 25,
            width: 25,
            ..row.area
        };
        assert_eq!(
            ink(&pixels, area) > 0,
            row.coordinator_support > 0,
            "only nonzero coordinator counts are pink"
        );
    }
    panel.selected = Some(panel.entries[0].id.clone());
    let total = wishlist_layout(&panel, 260, width, height, 100, &font).total;
    let mut observed = std::collections::BTreeSet::new();
    for scroll in 0..total {
        panel.scroll = scroll;
        let layout = wishlist_layout(&panel, 260, width, height, 100, &font);
        if !layout.buttons.iter().any(|(action, _, _)| {
            matches!(action, WishlistAction::OpenChat(index) if !observed.contains(index))
        }) {
            continue;
        }
        let pixels = render(&panel);
        for (action, area, _) in layout.buttons {
            if let WishlistAction::OpenChat(index) = action {
                let icon = Area {
                    x: area.x + 10,
                    width: chat_glyph_size(),
                    ..area
                };
                assert_eq!(
                    ink(&pixels, icon) > 0,
                    index <= 1,
                    "creator and supporting coordinator statements wear the same icon"
                );
                observed.insert(index);
            }
        }
    }
    assert_eq!(observed, (0..=7).collect());
}

#[test]
fn wishlist_toolbar_offers_every_order_side_by_side() {
    // A single control naming only "Oldest first" is why somebody looking at
    // the list concludes it cannot be ordered by support at all: every order
    // stands in sight, each under its own whole name.
    let font = test_font();
    let mut panel = fixture();
    for (width, height) in [(1100, 760), (1920, 1080)] {
        let layout = wishlist_layout(&panel, 260, width, height, 100, &font);
        let offered = layout
            .buttons
            .iter()
            .filter_map(|(action, area, label)| match action {
                WishlistAction::SortBy(order) => Some((*order, *area, label.clone())),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            offered
                .iter()
                .map(|(order, _, _)| *order)
                .collect::<Vec<_>>(),
            WishlistOrder::ALL,
            "the list toolbar offers every order"
        );
        for (order, area, label) in offered {
            assert_eq!(label, order.label());
            assert_eq!(
                &fit_text_prefix(&font, &label, (area.width - 12).max(1), 15.0),
                &label,
                "each order's name survives the drawing the toolbar actually does"
            );
        }
    }
    assert_eq!(
        WishlistOrder::ALL.map(WishlistOrder::label),
        ["Oldest first", "Most needed", "Recently needed"],
    );
    panel.selected = Some(panel.entries[0].id.clone());
    assert!(
        !wishlist_layout(&panel, 260, 1100, 760, 100, &font)
            .buttons
            .iter()
            .any(|(action, _, _)| matches!(action, WishlistAction::SortBy(_))),
        "an opened entry offers its own actions instead of the list's ordering"
    );
}

#[test]
fn wishlist_detail_pagination_reaches_every_supporting_chat_and_reason() {
    let font = test_font();
    let mut panel = fixture();
    panel.selected = Some(panel.entries[0].id.clone());
    let total = wishlist_layout(&panel, 260, 640, 480, 100, &font).total;
    let mut chats = std::collections::BTreeSet::new();
    let mut saw_last_reason = false;
    for scroll in 0..total {
        panel.scroll = scroll;
        let layout = wishlist_layout(&panel, 260, 640, 480, 100, &font);
        for (action, _, _) in &layout.buttons {
            if let WishlistAction::OpenChat(chat) = action {
                chats.insert(*chat);
            }
        }
        saw_last_reason |= layout
            .lines
            .iter()
            .any(|row| row.text.contains("Task 7 encountered"));
    }
    assert_eq!(chats, (0..=7).collect());
    assert!(saw_last_reason);
}

#[test]
fn wishlist_comments_are_separate_dated_replies_in_the_conversation() {
    let mut panel = fixture();
    let entry = &mut panel.entries[0];
    entry.endorsements.truncate(2);
    let time = entry.created_unix_ms;
    entry.endorsements[0].created_unix_ms = time + 40;
    entry.endorsements[1].created_unix_ms = time + 20;
    entry.objections.push(Judgement {
        chat: "b".repeat(32),
        reason: "This is already available.".to_owned(),
        created_unix_ms: time + 30,
        source: Source::Chat,
    });
    entry.comments = [
        (10, "First comment\nAnother line"),
        (25, "Middle comment"),
        (40, "Latest comment"),
    ]
    .into_iter()
    .map(|(offset, text)| Comment {
        text: text.to_owned(),
        created_unix_ms: time + offset,
    })
    .collect();
    let lines = wishlist_detail_lines(entry, &[]);
    let position = |text: &str| lines.iter().position(|line| line.text == text).unwrap();
    let order = [
        entry.benefit.as_str(),
        "Open original supporting chat ↗",
        "First comment",
        entry.endorsements[1].reason.as_str(),
        "Middle comment",
        entry.objections[0].reason.as_str(),
        entry.endorsements[0].reason.as_str(),
        "Latest comment",
    ]
    .map(position);
    assert!(order.windows(2).all(|pair| pair[0] < pair[1]));
    for comment in &entry.comments {
        let body = position(comment.text.lines().next().unwrap());
        let heading = &lines[body - 2];
        assert_eq!(heading.text, "Your comment");
        assert!(!heading.subdued && !heading.objecting && heading.chat.is_none());
        let date = &lines[body - 1];
        assert_eq!(
            date.text,
            crate::manager_event_timestamp(comment.created_unix_ms)
        );
        assert!(date.subdued && !date.objecting && date.chat.is_none());
    }
    assert_eq!(
        lines
            .iter()
            .filter_map(|line| line.chat)
            .collect::<Vec<_>>(),
        vec![0, 2, 3, 1],
        "chronological replies keep the original chat link indices"
    );
    for (index, identity) in [
        (0, entry.creator.as_str()),
        (1, entry.endorsements[0].chat.as_str()),
        (2, entry.endorsements[1].chat.as_str()),
        (3, entry.objections[0].chat.as_str()),
    ] {
        assert_eq!(wishlist_linked_chat(entry, index), Some(identity));
    }
    let mut selection = LineSelection::begin(TextPosition {
        line: position("First comment"),
        byte: 0,
    });
    selection.drag_to(TextPosition {
        line: position("Another line"),
        byte: "Another line".len(),
    });
    assert_eq!(
        try_selected_wishlist_text(entry, &[], Some(selection), 4096).unwrap(),
        entry.comments[0].text
    );
}

#[test]
fn wishlist_sorting_is_explicit_and_preserves_the_selected_identity() {
    let mut panel = fixture();
    panel.entries.reverse();
    let selected = panel.entries[0].id.clone();
    panel.selected = Some(selected.clone());
    panel.sort();
    assert!(panel
        .entries
        .windows(2)
        .all(|pair| pair[0].created_unix_ms <= pair[1].created_unix_ms));
    let by_age: Vec<_> = panel.entries.iter().map(|entry| entry.id.clone()).collect();
    panel.order = WishlistOrder::MostEndorsed;
    panel.sort();
    assert!(panel
        .entries
        .windows(2)
        .all(|pair| pair[0].endorsements.len() >= pair[1].endorsements.len()));
    let by_support: Vec<_> = panel.entries.iter().map(|entry| entry.id.clone()).collect();
    panel.order = WishlistOrder::NewestSupport;
    panel.sort();
    assert!(panel
        .entries
        .windows(2)
        .all(|pair| pair[0].latest_support_unix_ms() >= pair[1].latest_support_unix_ms()));
    assert!(
        panel.entries[0].endorsements.len() < panel.entries[1].endorsements.len(),
        "recency must order by when the last +1 arrived, not by how many there are"
    );
    assert!(panel.entries[2].endorsements.is_empty());
    assert_eq!(
        panel.entries[2].latest_support_unix_ms(),
        panel.entries[2].created_unix_ms
    );
    let by_recency: Vec<_> = panel.entries.iter().map(|entry| entry.id.clone()).collect();
    assert_ne!(
        by_age, by_support,
        "the three orders must be told apart, or none of the assertions above proves anything"
    );
    assert_ne!(by_age, by_recency);
    assert_ne!(by_support, by_recency);
    assert_eq!(panel.selected_entry().unwrap().id, selected);
    let area = wishlist_button_area(260);
    assert_eq!(
        sidebar_target(
            (f64::from(area.x + 5), f64::from(area.y + 5)),
            260,
            760,
            0,
            &[],
            false
        ),
        Some(ClickTarget::HarnessWishlist)
    );
    assert!(area.y + area.height < chat_list_top(true));
}

#[test]
fn wishlist_sidebar_origin_matches_the_vm_interaction_fixture() {
    // A drift here makes every VM chat-row click hit an unrelated control.
    // Check the shared fixture before an acceptance run reaches its VM layer.
    let fixture = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/vm/vm_acceptance/visual_constants.py"
    ));
    let origin = fixture
        .lines()
        .find_map(|line| line.strip_prefix("MUTATOR_CHAT_LIST_TOP = "))
        .and_then(|value| value.trim().parse::<i32>().ok())
        .expect("the VM fixture must declare its chat-list origin");
    assert_eq!(
        origin,
        chat_list_top(false),
        "update the shared VM sidebar geometry"
    );
}

/// Renders synthetic wishlist previews offline via the production renderer into
/// `SEEDDESK_APP_FRAME_DIR` (`frontend/headless/frames.rs`), touching no display, provider, or
/// shared wishlist.
#[test]
#[ignore = "manual wishlist rendering diagnostic"]
fn export_wishlist_preview() {
    let font = test_font();
    let keep = |name: &str, panel: &WishlistPanel, (width, height): (u32, u32)| {
        let mut pixels = vec![0_u8; width as usize * height as usize * 4];
        let mut canvas = Canvas::over(&mut pixels, width as i32, height as i32, 1.0);
        fill(&mut canvas, window_background_color());
        render_wishlist(
            &mut canvas,
            (width, height),
            &font,
            0,
            20,
            panel,
            WishlistChrome::default(),
        );
        crate::frontend::headless::frames::keep(name, &pixels, width, height)
            .expect("name the directory for the pictures in SEEDDESK_APP_FRAME_DIR");
    };
    let mut panel = fixture();
    for order in WishlistOrder::ALL {
        panel.order = order;
        panel.sort();
        keep(&format!("{order:?}").to_lowercase(), &panel, (1100, 760));
    }
    let mut panel = showcase();
    panel.sort();
    keep("list", &panel, (1100, 760));
    keep("list-narrow", &panel, (640, 520));
    // The entry a chat asks to implement, which a coordinator supported, one
    // chat objected to and the person commented on.
    panel.selected = Some(format!("{:032x}", 1));
    keep("entry", &panel, (1100, 760));
    keep("entry-narrow", &panel, (640, 520));
    for scroll in [16, 32] {
        panel.scroll = scroll;
        keep(&format!("entry-replies-{scroll}"), &panel, (1100, 760));
    }
    panel.scroll = 0;
    panel.selected = Some(format!("{:032x}", 3));
    keep("entry-carried", &panel, (1100, 760));
    panel.selected = None;
    panel.entries.clear();
    keep("empty", &panel, (1100, 760));
}

fn showcase() -> WishlistPanel {
    let day = 86_400_000;
    let now = crate::now_unix_ms();
    let judgement = |chat: u32, reason: &str, ago: u64| Judgement {
        chat: format!("{chat:032x}"),
        reason: reason.to_owned(),
        created_unix_ms: now - ago,
        source: Source::Chat,
    };
    let entry = |id: u32, title: &str, ago: u64, supporters: u32| Entry {
        id: format!("{id:032x}"),
        title: title.to_owned(),
        problem: "Coordinating the fresh-install footprint runs, each failed comparison \
            printed every unexpected difference as one JSON line, in the run log and in \
            the verdict file. Run 7's verdict held 412 such lines and the three that \
            mattered were buried among cache files."
            .to_owned(),
        improvement: "Group the verdict's unexpected differences by section, action and \
            path prefix, with a count and the first three paths of each group.\n\
            Verify it against a recorded verdict: the summary names every group and \
            its count matches the lines it replaces."
            .to_owned(),
        benefit: "The three meaningful differences would have been visible at once \
            instead of after reading the whole log."
            .to_owned(),
        creator: format!("{:032x}", 900 + id),
        creator_source: Source::Chat,
        created_unix_ms: now - ago,
        endorsements: (0..supporters)
            .map(|vote| {
                judgement(
                    100 * id + vote,
                    "Met the same wall while reading an uninstall verdict; grouping would \
                     have saved most of the reading.",
                    ago / 2 - u64::from(vote) * 3_600_000,
                )
            })
            .collect(),
        objections: Vec::new(),
        comments: Vec::new(),
        preparation: None,
    };
    let mut entries = vec![
        entry(
            1,
            "Group a fresh-install footprint verdict's unexpected differences by \
             section, action and path prefix",
            19 * day,
            9,
        ),
        entry(
            2,
            "Offer make fmt and make flake-gate-info in a chat that has only an \
             app-repository worktree",
            20 * day,
            5,
        ),
        entry(
            3,
            "Record the source actually compiled by each queued focused command phase",
            12 * day,
            4,
        ),
        entry(
            4,
            "Refuse inspect_gate park on an attempt that already refused or ended",
            4 * day,
            1,
        ),
        entry(
            5,
            "Show make tree-check's early-Clippy base and changed-file scope",
            5 * 3_600_000,
            0,
        ),
        entry(
            6,
            "Report bounded archive progress during third-party notice regeneration",
            13 * day,
            2,
        ),
    ];
    entries[0].objections.push(judgement(
        77,
        "The verdict already groups by section since the footprint rework; only the \
         path prefix is missing.",
        2 * day,
    ));
    entries[0].comments.push(Comment {
        text: "Keep the raw lines available behind the summary.".to_owned(),
        created_unix_ms: now - 3 * day,
    });
    entries[1].comments.push(Comment {
        text: "Yes please.".to_owned(),
        created_unix_ms: now - day,
    });
    entries[5]
        .objections
        .push(judgement(78, "Already reported per archive.", day));
    let carrier = "c".repeat(32);
    entries[2].preparation = serde_json::from_value(serde_json::json!({
        "identity": carrier,
        "chat_number": 41,
        "agent": serde_json::to_value(crate::PickerChoice::ALL[0].agent()).unwrap(),
        "base_oid": "c".repeat(40),
        "base_branch": "agent/example-mainbranch",
        "created": true,
        "adoption": {
            "plan": "Record the compiled revision beside each phase's log line.",
            "requested_unix_ms": now - day,
            "accepted_unix_ms": now - day,
        },
    }))
    .unwrap();
    let coordinators = [
        entries[0].endorsements[1].chat.clone(),
        format!("{:032x}", 901),
    ];
    WishlistPanel {
        requests: vec![WishlistRequestView {
            token: 0,
            available: true,
            entry: entries[0].id.clone(),
            chat: "e".repeat(32),
            title: "Footprint verdict tidy-up".to_owned(),
            key: "f".repeat(32),
            plan: "Add a grouped summary above the raw lines and keep the lines.".to_owned(),
        }],
        entries,
        coordinators: coordinators.into_iter().collect(),
        ..WishlistPanel::default()
    }
}

#[test]
fn wishlist_larger_text_keeps_pagination_and_actions_inside_small_windows() {
    use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot, TextSize};
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            appearance::adopt(Snapshot::default());
        }
    }
    let _restore = Restore;
    for size in TextSize::CHECKED {
        for face in InterfaceFont::ALL {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.text_size = size;
            snapshot.preferences.interface_font = face;
            appearance::adopt(snapshot);
            let font = test_font();
            for selected in [false, true] {
                let mut panel = fixture();
                if selected {
                    panel.selected = Some(panel.entries[0].id.clone());
                }
                let total = wishlist_layout(&panel, 260, 640, 480, 100, &font).total;
                for scroll in 0..total {
                    panel.scroll = scroll;
                    let layout = wishlist_layout(&panel, 260, 640, 480, 100, &font);
                    for (index, (action, area, _)) in layout.buttons.iter().enumerate() {
                        assert!(area.x >= 260 && area.x + area.width <= 640);
                        assert!(area.y >= 100 && area.y + area.height <= 480);
                        for (other_action, other, _) in layout.buttons.iter().skip(index + 1) {
                            assert!(
                                controls_may_overlap(*action, *other_action)
                                    || area.x + area.width <= other.x
                                    || other.x + other.width <= area.x
                                    || area.y + area.height <= other.y
                                    || other.y + other.height <= area.y,
                                "wishlist actions overlap at {size:?} / {face:?}"
                            );
                        }
                    }
                    for row in &layout.lines {
                        assert!(row.area.y >= 100 && row.area.y + row.area.height <= 480);
                        assert!(row.area.height >= appearance::metric(24));
                    }
                }
            }
        }
    }
}

/// An entry's age is read in the unit a reader can act on. A wishlist read in
/// the morning holds entries chats asked for overnight, and "0 days old" says
/// nothing about which of them arrived first.
#[test]
fn a_wishlist_entry_is_dated_in_hours_until_a_whole_day_has_passed() {
    let now = 1_789_000_000_000;
    let ago = |milliseconds: u64| wishlist_age_text(now - milliseconds, now);
    assert_eq!(ago(0), "less than an hour old");
    assert_eq!(ago(59 * 60_000), "less than an hour old");
    assert_eq!(ago(60 * 60_000), "1 hour old");
    assert_eq!(ago(7 * 3_600_000), "7 hours old");
    assert_eq!(ago(23 * 3_600_000 + 59 * 60_000), "23 hours old");
    assert_eq!(ago(24 * 3_600_000), "1 day old");
    assert_eq!(ago(47 * 3_600_000), "1 day old");
    assert_eq!(ago(48 * 3_600_000), "2 days old");
    assert_eq!(ago(9 * 86_400_000), "9 days old");
    // A clock that ran backwards is no reason to print a negative age.
    assert_eq!(
        wishlist_age_text(now + 86_400_000, now),
        "less than an hour old"
    );
}

/// The two counts are two answers. An entry chats needed and an entry a chat
/// found already built say different things, and one number would hide both.
#[test]
fn a_wishlist_row_counts_support_and_objection_apart() {
    let font = test_font();
    let mut panel = fixture();
    panel.entries[0].objections = vec![Judgement {
        chat: "b".repeat(32),
        reason: "The harness already reports this.".to_owned(),
        created_unix_ms: 1_789_100_000_000,
        source: Source::Chat,
    }];
    let shown = listed(&wishlist_layout(&panel, 260, 1100, 760, 100, &font));
    assert!(
        shown
            .iter()
            .any(|entry| entry.support == 7 && entry.chips == ["1 objection"]),
        "a listed entry says both counts"
    );
    assert!(
        shown
            .iter()
            .any(|entry| entry.support == 0 && entry.chips.is_empty()),
        "an entry nobody objected to says nothing about objections"
    );

    panel.selected = Some(panel.entries[0].id.clone());
    let opened = wishlist_detail_lines(&panel.entries[0], &[]);
    assert!(opened
        .iter()
        .any(|line| line.text.contains("7 chats needed it")
            && line.text.contains("1 found it wrong or already built")));
    assert!(opened
        .iter()
        .any(|line| line.text == "The harness already reports this."));
    assert_eq!(
        opened
            .iter()
            .filter_map(|line| line.chat)
            .collect::<Vec<_>>(),
        (0..=8).collect::<Vec<_>>(),
        "every chat that said something about the entry can be opened from it"
    );
    assert_eq!(
        wishlist_linked_chat(&panel.entries[0], 8),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        "the objecting chat stands after every supporting one"
    );
}

/// A sweep addresses the entry's own lines, so the clipboard is handed the
/// paragraph rather than the column this window happened to draw it in.
#[test]
fn a_swept_wishlist_entry_is_copied_in_its_own_lines() {
    let font = test_font();
    let mut panel = fixture();
    panel.entries[0].problem =
        "A failed fixture left its prerequisite outcomes unclear, and reading the \
         runner's own log did not say which prerequisite had failed or when."
            .to_owned();
    panel.selected = Some(panel.entries[0].id.clone());
    let entry = panel.entries[0].clone();
    let lines = wishlist_detail_lines(&entry, &[]);
    let problem = lines
        .iter()
        .position(|line| line.text.starts_with("A failed fixture"))
        .expect("the opened entry holds the problem it was asked about");

    // The paragraph wraps into several rows in a narrow window.
    let layout = wishlist_layout(&panel, 260, 640, 480, 100, &font);
    let rows = layout
        .lines
        .iter()
        .filter(|row| {
            row.source
                .as_ref()
                .is_some_and(|(line, _)| *line == problem)
        })
        .count();
    assert!(
        rows > 1,
        "the paragraph must be wrapped for this to prove anything"
    );

    let mut selection = LineSelection::begin(TextPosition {
        line: problem,
        byte: 0,
    });
    selection.drag_to(TextPosition {
        line: problem,
        byte: lines[problem].text.len(),
    });
    panel.selection = Some(selection);
    assert_eq!(
        try_selected_wishlist_text(&entry, &panel.requests, panel.selection, 4096).unwrap(),
        lines[problem].text,
        "the copy is the entry's line, without the breaks this window drew"
    );
    assert_eq!(
        try_selected_wishlist_text(&entry, &[], None, 4096).unwrap(),
        "",
        "nothing swept copies nothing"
    );
}

/// Objections use their own link action, marked text, and the failure colour instead of a
/// supporter's accent so readers tell them apart before reading the body.
#[test]
fn an_objection_is_drawn_apart_from_the_chats_that_supported_the_entry() {
    let font = test_font();
    let mut panel = fixture();
    panel.entries[0].objections = vec![Judgement {
        chat: "b".repeat(32),
        reason: "The harness already reports this.".to_owned(),
        created_unix_ms: 1_789_200_000_000,
        source: Source::Chat,
    }];
    panel.selected = Some(panel.entries[0].id.clone());

    let lines = wishlist_detail_lines(&panel.entries[0], &[]);
    let objecting: Vec<&str> = lines
        .iter()
        .filter(|line| line.objecting)
        .map(|line| line.text.as_str())
        .collect();
    assert!(
        objecting
            .iter()
            .any(|text| text.contains("Open objecting chat 1")),
        "the objection's link heads it: {objecting:?}"
    );
    assert!(
        objecting.contains(&"The harness already reports this."),
        "the objection's own reason is part of it: {objecting:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.objecting && line.text.contains("supporting chat")),
        "no supporting chat is marked as an answer against the entry"
    );

    // Every scroll position the panel can be read at keeps that distinction,
    // and the objection's link is never offered as a supporter's.
    let total = wishlist_layout(&panel, 260, 640, 480, 100, &font).total;
    let mut saw_objection_link = false;
    for scroll in 0..=total {
        panel.scroll = scroll;
        let layout = wishlist_layout(&panel, 260, 640, 480, 100, &font);
        for (action, _, label) in &layout.buttons {
            if label.contains("objecting") {
                saw_objection_link = true;
                assert!(
                    matches!(action, WishlistAction::OpenObjectingChat(_)),
                    "an objection's link carries its own action, not {action:?}"
                );
            }
            if label.contains("supporting chat") {
                assert!(
                    matches!(action, WishlistAction::OpenChat(_)),
                    "a supporting chat's link stays an ordinary one, not {action:?}"
                );
            }
        }
    }
    assert!(
        saw_objection_link,
        "the objection must be reachable at some scroll position"
    );
}

/// A Merge Manager repair that asked for an entry or answered it is named as
/// one, by the operation the merge manager's history names it by, and is
/// never offered as a chat to open: nothing would open.
#[test]
fn a_merge_manager_repair_is_named_rather_than_linked() {
    let font = test_font();
    let mut panel = fixture();
    let entry = &mut panel.entries[0];
    entry.creator = "33333333444445558666777777777777".to_owned();
    entry.creator_source = Source::MergeManagerRepair;
    entry.endorsements.truncate(1);
    entry.endorsements.push(Judgement {
        chat: "11111111222243338444555555555555".to_owned(),
        reason: "A repair met the same obstacle.".to_owned(),
        created_unix_ms: 1_789_300_000_000,
        source: Source::MergeManagerRepair,
    });
    entry.objections = vec![Judgement {
        chat: "22222222333344448555666666666666".to_owned(),
        reason: "The harness already reports this.".to_owned(),
        created_unix_ms: 1_789_400_000_000,
        source: Source::MergeManagerRepair,
    }];
    let entry = entry.clone();
    panel.selected = Some(entry.id.clone());

    let lines = wishlist_detail_lines(&entry, &[]);
    let texts = lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>();
    let heading = |text: &str| {
        lines
            .iter()
            .find(|line| line.text == text)
            .unwrap_or_else(|| panic!("{text} is missing from {texts:?}"))
    };
    assert!(
        texts
            .iter()
            .any(|text| text.contains("1 chat and 1 Merge Manager repair needed it")),
        "{texts:?}"
    );
    assert_eq!(
        heading("Original supporting Merge Manager repair").chat,
        None
    );
    heading("operation 33333333-4444-4555-8666-777777777777");
    assert_eq!(heading("Open supporting chat 1 ↗").chat, Some(1));
    assert_eq!(heading("Supporting Merge Manager repair 2").chat, None);
    let objecting = heading("Objecting Merge Manager repair 1");
    assert!(objecting.objecting);
    assert_eq!(objecting.chat, None);
    assert!(
        lines.iter().any(|line| line.objecting
            && line
                .text
                .contains("operation 22222222-3333-4444-8555-666666666666")),
        "{texts:?}"
    );
    assert_eq!(wishlist_linked_chat(&entry, 0), None);
    assert_eq!(
        wishlist_linked_chat(&entry, 1),
        Some(format!("{:032x}", 20).as_str())
    );
    assert_eq!(wishlist_linked_chat(&entry, 2), None);
    assert_eq!(wishlist_linked_chat(&entry, 3), None);

    let total = wishlist_layout(&panel, 260, 640, 480, 100, &font).total;
    for scroll in 0..=total {
        panel.scroll = scroll;
        let layout = wishlist_layout(&panel, 260, 640, 480, 100, &font);
        for (action, _, label) in &layout.buttons {
            assert!(
                !label.contains("Merge Manager repair"),
                "a repair is never a control, but {action:?} is labelled {label}"
            );
        }
    }
}

fn long_list() -> WishlistPanel {
    let mut panel = fixture();
    let listed = panel.entries.clone();
    panel.entries = (0..10)
        .flat_map(|round| {
            listed.iter().enumerate().map(move |(index, entry)| Entry {
                id: format!("{:032x}", round * 10 + index + 1),
                ..entry.clone()
            })
        })
        .collect();
    panel
}

fn areas_overlap(left: Area, right: Area) -> bool {
    left.x < right.x + right.width
        && right.x < left.x + left.width
        && left.y < right.y + right.height
        && right.y < left.y + left.height
}

/// Verifies the scrollbar sits in its own column clear of rows, delete controls, entry text, the
/// top toolbar, and bottom controls.
#[test]
fn a_wishlist_longer_than_its_panel_shows_a_scrollbar_clear_of_everything_else() {
    let font = test_font();
    for selected in [false, true] {
        let mut panel = long_list();
        if selected {
            panel.selected = Some(panel.entries[0].id.clone());
        }
        for (width, height) in [(640, 480), (1100, 760), (1920, 1080)] {
            let layout = wishlist_layout(&panel, 260, width, height, 100, &font);
            let bar = layout.scrollbar;
            assert!(
                bar.thumb().is_some(),
                "a panel holding more than it shows draws a scrollbar \
                 (opened: {selected}, {width}x{height})"
            );
            let grip = bar.grip_area();
            assert!(grip.x >= 260 && grip.x + grip.width <= width as i32);
            assert!(grip.y >= 100 && grip.y + grip.height <= height as i32);
            for (action, area, _) in &layout.buttons {
                assert!(
                    !areas_overlap(grip, *area),
                    "{action:?} is reachable through the scrollbar's grip \
                     (opened: {selected}, {width}x{height})"
                );
            }
            for row in &layout.lines {
                assert!(
                    !areas_overlap(grip, row.area),
                    "the row {:?} is reachable through the scrollbar's grip",
                    row.text
                );
            }
        }
    }
    let fits = wishlist_layout(&fixture(), 260, 1100, 760, 100, &font);
    assert_eq!(
        fits.scrollbar.thumb(),
        None,
        "a list the panel already shows whole draws no scrollbar"
    );
}

/// The thumb stands where the panel is scrolled to, and carrying it to the end
/// of its track reaches exactly the furthest the panel scrolls, for the list
/// and for an opened entry whose lines wrap into more rows than there are.
#[test]
fn the_wishlist_thumb_spans_the_scroll_the_panel_actually_has() {
    let font = test_font();
    for selected in [false, true] {
        let mut panel = long_list();
        if selected {
            panel.selected = Some(panel.entries[0].id.clone());
        }
        let furthest = wishlist_layout(&panel, 260, 640, 480, 100, &font).max_scroll;
        assert!(
            furthest > 0,
            "the panel must scroll for this to prove anything"
        );
        for scroll in [0, furthest / 2, furthest, furthest + 5] {
            panel.scroll = scroll;
            let bar = wishlist_layout(&panel, 260, 640, 480, 100, &font).scrollbar;
            let (start, span) = bar.thumb().expect("the panel overflows");
            if scroll == 0 {
                assert_eq!(start, 0, "an unscrolled panel's thumb heads its track");
            }
            if scroll >= furthest {
                assert_eq!(
                    start + span,
                    bar.track_height,
                    "a panel scrolled to its end ends its track (opened: {selected})"
                );
            }
            assert_eq!(
                bar.offset_at(f64::from(bar.track_height)),
                i64::try_from(furthest).unwrap(),
                "the thumb carried to its track's end reaches the panel's end"
            );
        }
    }
}

#[test]
fn the_wishlist_scrollbar_is_drawn_in_the_frame() {
    let font = test_font();
    let panel = long_list();
    let (width, height) = (1100_u32, 760_u32);
    let bar = wishlist_layout(&panel, 0, width, height, 20, &font).scrollbar;
    let (start, span) = bar.thumb().expect("the list overflows");
    let mut pixels = vec![0_u8; width as usize * height as usize * 4];
    let mut canvas = Canvas::over(&mut pixels, width as i32, height as i32, 1.0);
    fill(&mut canvas, window_background_color());
    render_wishlist(
        &mut canvas,
        (width, height),
        &font,
        0,
        20,
        &panel,
        WishlistChrome::default(),
    );
    let (x, y) = (
        bar.x + scrollbar_width() / 2,
        bar.track_top + start + span / 2,
    );
    let offset = (y as usize * width as usize + x as usize) * 4;
    let thumb = themed(|palette| palette.window.scrollbar_thumb);
    // The canvas holds blue, green, red, alpha.
    assert_eq!(
        &pixels[offset..offset + 3],
        &[thumb.2, thumb.1, thumb.0],
        "the thumb's colour stands at the middle of its thumb"
    );
}

#[test]
fn wishlist_shows_a_chat_asking_for_an_entry_and_the_plan_of_the_chat_carrying_it() {
    let font = test_font();
    let temporary = tempfile::tempdir().unwrap();
    let store = crate::harness_wishlist::WishlistStore::open(temporary.path()).unwrap();
    let entry = store
        .add(
            crate::harness_wishlist::Contributor::chat(&"a".repeat(32)),
            "Inspect fixture setup",
            "Setup failed silently.",
            "Report each setup step.",
            "The failing step is named.",
        )
        .unwrap();
    let mut panel = WishlistPanel {
        entries: vec![entry.clone()],
        requests: vec![WishlistRequestView {
            token: 0,
            available: true,
            entry: entry.id.clone(),
            chat: "e".repeat(32),
            title: "Fixture talk".to_owned(),
            key: "f".repeat(32),
            plan: "Build the outcome table.".to_owned(),
        }],
        ..WishlistPanel::default()
    };
    let layout = wishlist_layout(&panel, 260, 1100, 760, 100, &font);
    assert_eq!(listed(&layout)[0].chips, ["a chat asks to implement it"]);

    panel.selected = Some(entry.id.clone());
    let lines = wishlist_detail_lines(&entry, &panel.requests);
    let asking = lines
        .iter()
        .position(|line| line.request == Some(0))
        .expect("a line opens the asking chat");
    assert!(lines[asking].text.contains("Fixture talk"));
    assert_eq!(lines[asking + 1].text, "Build the outcome table.");
    for (width, height) in [(640, 480), (1100, 760), (1920, 1080)] {
        let layout = wishlist_layout(&panel, 260, width, height, 100, &font);
        let actions = layout
            .buttons
            .iter()
            .map(|(action, _, _)| *action)
            .collect::<Vec<_>>();
        for wanted in [
            WishlistAction::AcceptRequest(0),
            WishlistAction::DeclineRequest(0),
            WishlistAction::OpenRequestingChat(0),
            WishlistAction::Create,
            WishlistAction::Delete,
        ] {
            assert!(actions.contains(&wanted), "{wanted:?} at {width}x{height}");
        }
        assert!(!actions.contains(&WishlistAction::Release));
        for (index, (action, area, _)) in layout.buttons.iter().enumerate() {
            assert!(area.x >= 260 && area.x + area.width <= width as i32);
            for (other_action, other, _) in layout.buttons.iter().skip(index + 1) {
                assert!(
                    controls_may_overlap(*action, *other_action)
                        || area.x + area.width <= other.x
                        || other.x + other.width <= area.x
                        || area.y + area.height <= other.y
                        || other.y + other.height <= area.y,
                    "{action:?} and {other_action:?} overlap at {width}x{height}"
                );
            }
        }
    }

    let base = "c".repeat(40);
    let carried = store
        .adopt(
            &entry.id,
            &crate::harness_wishlist::AdoptingChat {
                identity: &"e".repeat(32),
                chat_number: 4,
                agent: crate::PickerChoice::ALL[0].agent(),
                base_oid: &base,
                base_branch: "agent/example-mainbranch",
            },
            "Build the outcome table.",
            7,
        )
        .unwrap();
    panel.entries = vec![carried.clone()];
    panel.requests.clear();
    let lines = wishlist_detail_lines(&carried, &panel.requests);
    let heading = lines
        .iter()
        .position(|line| line.text == "What that chat will build")
        .expect("the accepted plan is shown");
    assert_eq!(lines[heading + 1].text, "Build the outcome table.");
    let layout = wishlist_layout(&panel, 260, 1100, 760, 100, &font);
    let labels = layout
        .buttons
        .iter()
        .map(|(action, _, label)| (*action, label.as_str()))
        .collect::<Vec<_>>();
    assert!(
        labels.contains(&(WishlistAction::Release, "Release")),
        "{labels:?}"
    );
    assert!(
        labels.contains(&(WishlistAction::Create, "Open its chat")),
        "{labels:?}"
    );
    assert!(!labels
        .iter()
        .any(|(action, _)| matches!(action, WishlistAction::AcceptRequest(_))));
    panel.selected = None;
    let layout = wishlist_layout(&panel, 260, 1100, 760, 100, &font);
    assert_eq!(listed(&layout)[0].chips, ["taken on by a chat"]);
}

#[test]
fn scrolling_covers_every_byte_of_a_paragraph_taller_than_the_viewport() {
    let font = test_font();
    let mut panel = fixture();
    panel.entries[0].problem = "a long paragraph with multibyte café words ".repeat(80);
    panel.selected = Some(panel.entries[0].id.clone());
    let initial = wishlist_layout(&panel, 230, 640, 480, 48, &font);
    let source = initial
        .detail
        .iter()
        .position(|line| line.text == panel.entries[0].problem)
        .unwrap();
    let mut covered = std::collections::BTreeSet::new();
    for offset in 0..=initial.max_scroll {
        panel.scroll = offset;
        let layout = wishlist_layout(&panel, 230, 640, 480, 48, &font);
        for row in &layout.lines {
            if let Some((index, range)) = &row.source {
                if *index == source {
                    covered.extend(range.clone());
                }
            }
        }
    }
    assert_eq!(covered.len(), panel.entries[0].problem.len());
    assert!(initial.total > initial.detail.len());
    assert!(initial.scrollbar.thumb().is_some());
}

#[test]
fn wishlist_scrolling_reuses_wrapping_and_matches_a_fresh_layout_at_every_position() {
    let font = test_font();
    let mut panel = fixture();
    panel.entries[0].problem = "A paragraph containing café, λ and 日本語. ".repeat(40);
    panel.selected = Some(panel.entries[0].id.clone());
    let mut fresh = fixture();
    fresh.entries.clone_from(&panel.entries);
    fresh.selected.clone_from(&panel.selected);
    let initial = wishlist_layout(&panel, 230, 640, 480, 48, &font);
    for scroll in 0..=initial.max_scroll {
        panel.scroll = scroll;
        panel.selection = Some(LineSelection::begin(TextPosition { line: 3, byte: 0 }));
        let reused = wishlist_layout(&panel, 230, 640, 480, 48, &font);
        assert!(Arc::ptr_eq(&initial.detail, &reused.detail));
        fresh.scroll = scroll;
        fresh.invalidate_detail();
        let rebuilt = wishlist_layout(&fresh, 230, 640, 480, 48, &font);
        assert_eq!(reused.lines, rebuilt.lines);
        assert_eq!(reused.buttons, rebuilt.buttons);
        assert_eq!(reused.total, rebuilt.total);
        assert_eq!(reused.max_scroll, rebuilt.max_scroll);
    }
    // A taller viewport only changes how many retained rows it can show.
    let taller = wishlist_layout(&panel, 230, 640, 760, 48, &font);
    assert!(Arc::ptr_eq(&initial.detail, &taller.detail));
    let wider = wishlist_layout(&panel, 230, 1100, 760, 48, &font);
    assert!(!Arc::ptr_eq(&initial.detail, &wider.detail));
    assert!(wider.total < initial.total);
}

#[test]
fn wishlist_detail_refreshes_snapshot_requests_language_and_selected_entry() {
    let font = test_font();
    let mut panel = fixture();
    panel.selected = Some(panel.entries[0].id.clone());
    let layout = |panel: &WishlistPanel| wishlist_layout(panel, 230, 640, 480, 48, &font);
    let initial = layout(&panel);
    panel.entries[0].problem = "The refreshed problem".to_owned();
    panel
        .coordinators
        .insert(panel.entries[0].endorsements[0].chat.clone());
    panel.sort();
    let refreshed = layout(&panel);
    assert!(!Arc::ptr_eq(&initial.detail, &refreshed.detail));
    assert!(refreshed
        .detail
        .iter()
        .any(|line| line.text == "The refreshed problem"));
    assert_eq!(
        panel
            .detail_cache
            .borrow()
            .as_ref()
            .unwrap()
            .coordinator_support,
        1
    );
    panel.observe_requests(vec![WishlistRequestView {
        token: 1,
        available: true,
        entry: panel.selected.clone().unwrap(),
        chat: "b".repeat(32),
        title: "An implementation request".to_owned(),
        key: "request".to_owned(),
        plan: "The requested plan".to_owned(),
    }]);
    let requested = layout(&panel);
    assert!(requested
        .detail
        .iter()
        .any(|line| line.text == "The requested plan"));
    let mut preferences = seeddesk_locale::presentation::preferences();
    preferences.language = seeddesk_locale::Language::German;
    let translated =
        seeddesk_locale::presentation::with_preferences(&preferences, || layout(&panel));
    assert!(!Arc::ptr_eq(&requested.detail, &translated.detail));
    assert_ne!(requested.detail, translated.detail);
    let original_appearance = seeddesk_ui::appearance::current();
    let original_face = layout(&panel);
    let mut serif = original_appearance.clone();
    serif.preferences.interface_font = seeddesk_ui::appearance::InterfaceFont::Serif;
    seeddesk_ui::appearance::adopt(serif);
    let changed_face = layout(&panel);
    seeddesk_ui::appearance::adopt(original_appearance);
    assert!(!Arc::ptr_eq(&original_face.detail, &changed_face.detail));
    panel.selected = Some(panel.entries[1].id.clone());
    let other = layout(&panel);
    assert_eq!(other.detail[0].text, panel.entries[1].title);
    panel.selected = None;
    layout(&panel);
    assert!(panel.detail_cache.borrow().is_none());
}

fn scrolling_fixture(scale: usize) -> WishlistPanel {
    let mut panel = fixture();
    let answer = panel.entries[0].endorsements[0].clone();
    panel.entries[0].endorsements = (0..32 * scale)
        .map(|index| Judgement {
            chat: format!("{index:032x}"),
            reason: "Synthetic wishlist feedback with multibyte café words. ".repeat(12),
            ..answer.clone()
        })
        .collect();
    panel.selected = Some(panel.entries[0].id.clone());
    panel
}

#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_wishlist_scroll() {
    use crate::performance::support;
    let font = test_font();
    let mut panel = scrolling_fixture(support::scale());
    let initial = wishlist_layout(&panel, 260, 1100, 760, 100, &font);
    support::measure(
        || {
            panel.scroll = (panel.scroll + 3) % (initial.max_scroll + 1);
            let layout = wishlist_layout(&panel, 260, 1100, 760, 100, &font);
            assert!(Arc::ptr_eq(&initial.detail, &layout.detail));
            assert!(!layout.lines.is_empty());
            std::hint::black_box(layout.lines.len() as u64)
        },
        1,
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_wishlist_open() {
    use crate::performance::support;
    let font = test_font();
    let panel = scrolling_fixture(support::scale());
    support::measure(
        || {
            panel.invalidate_detail();
            let layout = wishlist_layout(&panel, 260, 1100, 760, 100, &font);
            assert!(layout.total > layout.capacity);
            std::hint::black_box(layout.total as u64)
        },
        1,
    );
}

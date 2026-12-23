use super::*;
use crate::chat_search::{ChatSearchEvent, ChatSearchSnippet, StripBin, CHAT_SEARCH_STRIP_BINS};

const WINDOW: (u32, u32) = (1_400, 900);
const SIDEBAR: i32 = 300;
const TOP: i32 = 60;

fn snippet(ordinal: usize, text: &str) -> ChatSearchSnippet {
    ChatSearchSnippet {
        ordinal,
        byte: 0,
        speaker: Speaker::User,
        model: None,
        at_unix_ms: 1_790_748_000_000,
        text: text.to_owned(),
        marks: vec![Range { start: 0, end: 4 }],
        matches: 1,
    }
}

fn hit(number: u8, quotes: usize, matches: usize, latest: u64) -> ChatSearchHit {
    let mut strip = vec![StripBin::default(); CHAT_SEARCH_STRIP_BINS];
    strip[0] = StripBin {
        matches: 1,
        first: Some(0),
    };
    strip[CHAT_SEARCH_STRIP_BINS - 1] = StripBin {
        matches: 2,
        first: Some(90),
    };
    ChatSearchHit {
        identity: format!("{number:032x}"),
        messages: 100,
        matches,
        matched_messages: quotes,
        latest_unix_ms: latest,
        strip,
        snippets: (0..quotes)
            .map(|quote| snippet(quote * 10, "term in a message"))
            .collect(),
        hours: vec![(497_430, u32::try_from(matches).unwrap())],
    }
}

fn panel_listing(hits: Vec<ChatSearchHit>) -> ChatSearchPanel {
    let mut panel = ChatSearchPanel::new("term", ChatSearchScope::Every, ChatSearchOrder::Newest);
    panel.listed = (0..hits.len())
        .map(|hit| ListedChat {
            hit,
            title: format!("Chat {hit}"),
            archived: hit % 2 == 1,
            voice: "Codex".to_owned(),
            worktree: None,
            titled: None,
        })
        .collect();
    panel.hits = hits;
    panel.answered_query = "term".to_owned();
    panel
}

fn center(area: Area) -> (f64, f64) {
    (
        f64::from(area.x + area.width / 2),
        f64::from(area.y + area.height / 2),
    )
}

#[test]
fn civil_days_round_trip_across_every_boundary() {
    assert_eq!(day_number(1970, 1, 1), 0);
    assert_eq!(civil_from_days(0), (1970, 1, 1));
    assert_eq!(day_number(2026, 9, 30), 20_726);
    for day in day_number(2023, 12, 25)..day_number(2028, 3, 5) {
        let (year, month, date) = civil_from_days(day);
        assert_eq!(day_number(year, month, date), day);
    }
    assert_eq!(civil_from_days(day_number(2028, 2, 29)), (2028, 2, 29));
}

#[test]
fn a_period_is_named_by_its_dates() {
    let day = day_number(2026, 9, 30);
    let one = ChatSearchPeriod {
        first_day: day,
        days: 1,
    };
    assert_eq!(one.label(), "30.09.26");
    assert!(one.contains(day) && !one.contains(day + 1));
    let week = ChatSearchPeriod {
        first_day: day,
        days: 7,
    };
    assert_eq!(week.label(), "30.09.–06.10.26");
}

#[test]
fn the_timeline_runs_to_today_over_at_least_a_month() {
    let today = day_number(2026, 10, 3);
    let mut days = HashMap::new();
    days.insert(
        today - 2,
        TimelineDay {
            working: 3,
            archived: 1,
            chats: 2,
        },
    );
    let timeline = timeline_of(&days, Some(today));
    assert_eq!(
        timeline.days.len(),
        usize::try_from(TIMELINE_LEAST_DAYS).unwrap()
    );
    assert_eq!(timeline.first_day, today - (TIMELINE_LEAST_DAYS - 1));
    assert_eq!(
        timeline.days[usize::try_from(today - 2 - timeline.first_day).unwrap()].matches(),
        4
    );

    days.insert(
        today - 100,
        TimelineDay {
            working: 1,
            archived: 0,
            chats: 1,
        },
    );
    let timeline = timeline_of(&days, Some(today));
    assert_eq!(
        (timeline.first_day, timeline.days.len()),
        (today - 100, 101)
    );
    assert!(timeline_of(&HashMap::new(), Some(today)).days.is_empty());
}

#[test]
fn the_summary_says_what_was_found_and_how_far_the_search_came() {
    let mut panel = panel_listing(vec![hit(1, 2, 5, 9), hit(2, 1, 1, 8)]);
    panel.searched = 40;
    panel.total = 100;
    assert_eq!(
        chat_search_summary(&panel),
        (
            "6 matches in 2 chats · 1 archived chat".to_owned(),
            "Searching 40 of 100 chats…".to_owned()
        )
    );
    panel.finished = true;
    panel.searched = 100;
    panel.unreadable = 1;
    panel.left_out = 3;
    assert_eq!(
        chat_search_summary(&panel).1,
        "Searched 100 chats · 1 chat could not be fully read · 3 chats left out to stay within memory"
    );
    panel.listed.clear();
    assert_eq!(
        chat_search_summary(&panel).0,
        "No readable chat history says “term”"
    );
    panel.unreadable = 0;
    assert_eq!(chat_search_summary(&panel).0, "No chat says “term”");
}

#[test]
fn every_part_of_the_panel_answers_where_it_is_drawn() {
    let mut panel = panel_listing(vec![hit(1, 3, 5, 9), hit(2, 1, 1, 8)]);
    let today = day_number(2026, 10, 3);
    let mut days = HashMap::new();
    days.insert(
        today,
        TimelineDay {
            working: 2,
            archived: 0,
            chats: 1,
        },
    );
    panel.timeline = timeline_of(&days, Some(today));
    let layout = chat_search_layout(&panel, SIDEBAR, WINDOW.0, WINDOW.1, TOP);

    assert_eq!(
        layout.action_at(center(layout.field)),
        Some(ChatSearchAction::Field)
    );
    for scope in ChatSearchScope::ALL {
        let area = layout.area_of(ChatSearchAction::Scope(scope)).unwrap();
        assert_eq!(
            layout.action_at(center(area)),
            Some(ChatSearchAction::Scope(scope))
        );
    }
    let order = layout.area_of(ChatSearchAction::Order).unwrap();
    assert_eq!(
        layout.action_at(center(order)),
        Some(ChatSearchAction::Order)
    );
    let (period, bar, _) = *layout.bars.last().unwrap();
    assert!(period.contains(today), "the last bar stands for today");
    assert_eq!(
        layout.action_at(center(bar)),
        Some(ChatSearchAction::Period(period))
    );

    let first = &layout.cards[0];
    assert_eq!(first.quotes.len(), 3);
    for (index, quote) in first.quotes.iter().enumerate() {
        assert_eq!(
            layout.action_at(center(*quote)),
            Some(ChatSearchAction::Snippet(0, index))
        );
    }
    assert_eq!(
        first.bins.iter().map(|(bin, _)| *bin).collect::<Vec<_>>(),
        [0, CHAT_SEARCH_STRIP_BINS - 1],
        "only the stretches holding matches take a press"
    );
    for (bin, area) in &first.bins {
        assert_eq!(
            layout.action_at(center(*area)),
            Some(ChatSearchAction::Strip(0, *bin))
        );
    }
    let heading = (
        f64::from(first.area.x + first.area.width / 2),
        f64::from(first.area.y + metric(14)),
    );
    assert_eq!(layout.action_at(heading), Some(ChatSearchAction::Chat(0)));
    assert_eq!(
        layout.cards[1].area.y,
        first.area.y + first.area.height + card_gap(),
        "the cards follow each other down the list"
    );
}

/// A card scrolled partly above the list is cut there: what it would draw
/// above the list's top takes no press, so the timeline above stays the one
/// answering there.
#[test]
fn a_card_scrolled_above_the_list_takes_no_press_there() {
    let hits = (1..=12).map(|number| hit(number, 3, 3, 0)).collect();
    let mut panel = panel_listing(hits);
    panel.scroll = card_height(3) / 2;
    let layout = chat_search_layout(&panel, SIDEBAR, WINDOW.0, WINDOW.1, TOP);
    let first = &layout.cards[0];
    assert!(
        first.area.y < layout.list.y,
        "the first card is cut by the list's top"
    );
    let above = (f64::from(first.area.x + 20), f64::from(layout.list.y - 2));
    assert_ne!(layout.action_at(above), Some(ChatSearchAction::Chat(0)));
    assert!(layout.max_scroll > 0);
    assert_eq!(
        layout.scrollbar.total,
        i64::from(chat_search_content_height(&panel))
    );
}

#[test]
fn the_highlight_walks_every_quote_across_cards() {
    let mut panel = panel_listing(vec![hit(1, 2, 2, 9), hit(2, 1, 1, 8)]);
    let mut walked = vec![panel.step_highlight(0)];
    for _ in 0..4 {
        walked.push(panel.step_highlight(1));
    }
    assert_eq!(
        walked,
        [
            Some((0, 0)),
            Some((0, 1)),
            Some((1, 0)),
            Some((1, 0)),
            Some((1, 0))
        ]
    );
    assert_eq!(panel.step_highlight(-5), Some((0, 0)));
    assert_eq!(panel_listing(Vec::new()).step_highlight(1), None);
}

/// Reports of a search the reader typed past are dropped, and the results of
/// the older search stay until the newer one reports its first chats.
#[test]
fn reports_of_an_older_search_are_dropped() {
    let mut panel = ChatSearchPanel::new("", ChatSearchScope::Every, ChatSearchOrder::Newest);
    panel.generation = 1;
    panel.asked_query = "first".to_owned();
    assert!(panel.adopt(ChatSearchEvent::Found {
        generation: 1,
        searched: 1,
        total: 2,
        hits: vec![hit(1, 1, 1, 0)],
    }));
    assert_eq!(panel.answered_query, "first");

    panel.generation = 2;
    panel.asked_query = "second".to_owned();
    assert!(!panel.adopt(ChatSearchEvent::Found {
        generation: 1,
        searched: 2,
        total: 2,
        hits: vec![hit(2, 1, 1, 0)],
    }));
    assert!(!panel.adopt(ChatSearchEvent::Finished {
        generation: 1,
        total: 2,
        unreadable: 0,
        left_out: 0,
    }));
    assert_eq!(
        (panel.hits.len(), panel.answered_query.as_str()),
        (1, "first"),
        "the older results stand until the newer search reports"
    );
    assert!(panel.adopt(ChatSearchEvent::Found {
        generation: 2,
        searched: 1,
        total: 2,
        hits: vec![hit(3, 1, 1, 0)],
    }));
    assert_eq!(
        (
            panel
                .hits
                .iter()
                .map(|hit| hit.identity.clone())
                .collect::<Vec<_>>(),
            panel.answered_query.as_str()
        ),
        (vec![format!("{:032x}", 3)], "second")
    );
    assert!(panel.adopt(ChatSearchEvent::Finished {
        generation: 2,
        total: 2,
        unreadable: 0,
        left_out: 0,
    }));
    assert!(panel.finished);
}

#[test]
fn search_query_and_filters_wrap_inside_the_effective_column() {
    let original = seeddesk_ui::appearance::current();
    for size in seeddesk_ui::appearance::TextSize::CHECKED {
        let mut snapshot = original.clone();
        snapshot.preferences.text_size = size;
        seeddesk_ui::appearance::adopt(snapshot);
        let mut panel = panel_listing(vec![]);
        panel.period = Some(ChatSearchPeriod {
            first_day: 0,
            days: 1,
        });
        for width in [640, 800, 1100, 1400] {
            for preference in [168, 230, 280, 500, 560] {
                let sidebar = crate::clamped_sidebar_width(preference, width);
                let layout = chat_search_layout(&panel, sidebar, width, 900, TOP);
                let areas: Vec<_> = std::iter::once(layout.field)
                    .chain(layout.controls.iter().map(|(_, area, _)| *area))
                    .collect();
                for (index, area) in areas.iter().enumerate() {
                    assert!(
                        area.x >= sidebar && area.x + area.width <= width as i32,
                        "{size:?} {width} {preference}: {area:?}"
                    );
                    for other in areas.iter().skip(index + 1) {
                        assert!(
                            area.x + area.width <= other.x
                                || other.x + other.width <= area.x
                                || area.y + area.height <= other.y
                                || other.y + other.height <= area.y
                        );
                    }
                }
                for action in std::iter::once(ChatSearchAction::Field)
                    .chain(ChatSearchScope::ALL.map(ChatSearchAction::Scope))
                    .chain(std::iter::once(ChatSearchAction::Order))
                {
                    let area = layout.area_of(action).unwrap();
                    for point in [
                        center(area),
                        (f64::from(area.x) + 0.5, f64::from(area.y) + 0.5),
                        (
                            f64::from(area.x + area.width) - 0.5,
                            f64::from(area.y + area.height) - 0.5,
                        ),
                    ] {
                        assert_eq!(
                            layout.action_at(point),
                            Some(action),
                            "{size:?} {width} {preference}: {action:?} at {point:?}"
                        );
                    }
                }
                assert!(
                    layout.summary_baseline
                        > layout
                            .controls
                            .iter()
                            .filter(|(action, _, _)| *action != ChatSearchAction::AllDays)
                            .map(|(_, area, _)| area.y + area.height)
                            .max()
                            .unwrap()
                );
            }
        }
    }
    seeddesk_ui::appearance::adopt(original);
}

#[test]
fn search_field_and_filter_rectangles_depend_only_on_window_geometry() {
    let original = seeddesk_ui::appearance::current();
    for size in seeddesk_ui::appearance::TextSize::CHECKED {
        let mut appearance = original.clone();
        appearance.preferences.text_size = size;
        seeddesk_ui::appearance::adopt(appearance);
        for width in [640, 1280] {
            let sidebar = crate::clamped_sidebar_width(500, width);
            let geometry = |panel: &ChatSearchPanel| {
                let layout = chat_search_layout(panel, sidebar, width, 480, TOP);
                (
                    layout.field,
                    layout
                        .controls
                        .into_iter()
                        .filter(|(action, _, _)| *action != ChatSearchAction::AllDays)
                        .map(|(action, area, _)| (action, area))
                        .collect::<Vec<_>>(),
                    layout.summary_baseline,
                    layout.timeline,
                    layout.list,
                )
            };
            let mut panel = panel_listing(vec![]);
            let expected = geometry(&panel);
            panel.period = Some(ChatSearchPeriod {
                first_day: 0,
                days: 7,
            });
            assert_eq!(geometry(&panel), expected);
            for scope in ChatSearchScope::ALL {
                panel.scope = scope;
                for order in [ChatSearchOrder::Newest, ChatSearchOrder::MostMatches] {
                    panel.order = order;
                    for populated in [false, true] {
                        let mut results = panel_listing(if populated {
                            vec![hit(1, 2, 3, 9)]
                        } else {
                            vec![]
                        });
                        panel.hits = std::mem::take(&mut results.hits);
                        panel.listed = std::mem::take(&mut results.listed);
                        for finished in [false, true] {
                            panel.searched = 70;
                            panel.total = 100;
                            panel.finished = finished;
                            panel.unreadable = 4;
                            panel.stopped = Some("The reader stopped answering".into());
                            assert_eq!(geometry(&panel), expected,
                                "{size:?} {width} {scope:?} {order:?} populated={populated} finished={finished}");
                        }
                    }
                }
            }
        }
    }
    seeddesk_ui::appearance::adopt(original);
}

#[test]
fn a_query_names_a_worktree_id_by_any_part_of_it() {
    const ID: &str = "chat-40702-fedcba98765432100123456789abcdef";
    let named = |query: &str| {
        worktree_id_match(ID, query).map(|found| (found.closeness, ID[found.mark].to_owned()))
    };
    for whole in [
        ID,
        "40702",
        "chat-40702",
        "fedcba98765432100123456789abcdef",
    ] {
        assert_eq!(
            named(whole),
            Some((WorktreeIdCloseness::Whole, whole.to_owned()))
        );
    }
    for beginning in ["407", "fedcba987", "chat-4"] {
        assert_eq!(
            named(beginning),
            Some((WorktreeIdCloseness::Beginning, beginning.to_owned()))
        );
    }
    for inside in ["702-fe", "6789abcd", "t-40702", "cdef"] {
        assert_eq!(
            named(inside),
            Some((WorktreeIdCloseness::Inside, inside.to_owned()))
        );
    }
    assert_eq!(
        named(" FEDCBA987\n"),
        Some((WorktreeIdCloseness::Beginning, "fedcba987".to_owned()))
    );
    for other in ["", " ", "-", "h", "chat", "chat-", "fedcc", "ü"] {
        assert_eq!(named(other), None, "{other:?}");
    }
    assert!(worktree_id_match("fedcba98765432100123456789abcdef", "89ab").is_some());
}

#[test]
fn a_worktree_id_stands_above_its_cards_quotes() {
    let mut alone = hit(2, 0, 0, 0);
    alone.messages = 0;
    alone.strip.clear();
    let mut panel = panel_listing(vec![hit(1, 2, 2, 9), alone]);
    for entry in &mut panel.listed {
        entry.worktree = worktree_id_match(&format!("chat-7-{:032x}", entry.hit + 1), "7");
    }
    let layout = chat_search_layout(&panel, SIDEBAR, WINDOW.0, WINDOW.1, TOP);
    assert_eq!(
        layout
            .cards
            .iter()
            .map(|card| card.quotes.len())
            .collect::<Vec<_>>(),
        [3, 1]
    );
    let (entry, hit) = panel.result(0).unwrap();
    assert!(entry.worktree_row(0).is_some() && entry.worktree_row(1).is_none());
    assert!(entry.quote_row(hit, 0).is_none());
    assert_eq!(entry.quote_row(hit, 1), hit.snippets.first());
    let mut walked = vec![panel.step_highlight(0)];
    for _ in 0..4 {
        walked.push(panel.step_highlight(1));
    }
    assert_eq!(
        walked,
        [
            Some((0, 0)),
            Some((0, 1)),
            Some((0, 2)),
            Some((1, 0)),
            Some((1, 0))
        ]
    );
}

#[test]
fn a_title_is_matched_in_either_case_and_marked_in_its_own_bytes() {
    let marked =
        |title: &str, query: &str| title_match(title, query).map(|mark| title[mark].to_owned());
    assert_eq!(
        marked("Über die MENÜLEISTE", "menü").as_deref(),
        Some("MENÜ")
    );
    assert_eq!(marked("Menu bar", " BAR").as_deref(), Some(" bar"));
    for nothing in ["", " ", "bar ", "clock"] {
        assert_eq!(marked("Menu bar", nothing), None);
    }
}

/// A title on a matched title's mark is no pair the theme declares.
#[test]
fn a_marked_title_reads_in_every_shipped_theme_with_high_contrast_off_and_on() {
    use seeddesk_ui::appearance::{self, theme, Ink, Snapshot};
    let original = appearance::current();
    for shipped in theme::SHIPPED {
        for high_contrast in [false, true] {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.theme = theme::ThemeName::new(shipped.name).unwrap();
            snapshot.preferences.high_contrast = high_contrast;
            appearance::adopt(snapshot);
            let current = mutator_theme();
            let title = current
                .color(current.palette().search.title)
                .presented(Ink::Text);
            let mark = current
                .color(current.palette().transcript.find_match)
                .presented(Ink::Fill);
            let ratio =
                appearance::contrast_ratio([title.0, title.1, title.2], [mark.0, mark.1, mark.2]);
            assert!(
                ratio >= 4.5,
                "{} high contrast {high_contrast}: {ratio:.2}:1",
                shipped.name
            );
        }
    }
    appearance::adopt(original);
}

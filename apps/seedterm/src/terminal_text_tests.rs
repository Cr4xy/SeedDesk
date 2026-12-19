use super::*;
use crate::app::App;
use crate::layout;
use crate::test_support::test_window;

#[track_caller]
fn doc_for(columns: usize, rows: usize, input: &str) -> (App, Document) {
    let mut app = App::for_test();
    app.tabs[0].screen = Screen::new(columns, rows);
    if !input.is_empty() {
        app.tabs[0].screen.feed(input.as_bytes());
    }
    let mut doc = Document::default();
    doc.enable(true);
    doc.reconcile(1, &app.tabs[0].screen);
    (app, doc)
}

fn query(doc: &Document, app: &App, kind: TextQueryKind) -> Result<TextAnswer, TextError> {
    let screen = &app.tabs[0].screen;
    doc.answer(
        &TextQuery {
            revision: doc.state(screen, None).unwrap().revision,
            kind,
        },
        screen,
        &layout::compute(app),
        app.scale,
    )
}
fn full(doc: &Document, app: &App) -> String {
    let TextAnswer::Text(text) =
        query(doc, app, TextQueryKind::Range { start: 0, end: -1 }).unwrap()
    else {
        panic!("text answer")
    };
    text
}
fn replay(mut text: String, updates: Vec<TextUpdate>) -> String {
    for update in updates {
        for change in update.changes {
            let (offset, content, insert) = match change {
                TextChange::Insert { offset, text } => (offset, text, true),
                TextChange::Delete { offset, text } => (offset, text, false),
            };
            let start = text
                .char_indices()
                .nth(offset as usize)
                .map_or(text.len(), |(byte, _)| byte);
            if insert {
                text.insert_str(start, &content);
            } else {
                let end = text
                    .char_indices()
                    .nth(offset as usize + content.chars().count())
                    .map_or(text.len(), |(byte, _)| byte);
                assert_eq!(&text[start..end], content);
                text.replace_range(start..end, "");
            }
        }
    }
    text
}

#[test]
fn scalar_queries_caret_and_selection_map_wide_and_combining_cells() {
    let (app, doc) = doc_for(8, 2, "Aé🌍e\u{301}");
    assert_eq!(
        query(&doc, &app, TextQueryKind::Range { start: 0, end: 5 }),
        Ok(TextAnswer::Text("Aé🌍e\u{301}".into()))
    );
    assert_eq!(
        query(&doc, &app, TextQueryKind::Character { offset: 2 }),
        Ok(TextAnswer::Character('🌍'))
    );
    assert_eq!(doc.spot(3), Some(Spot { line: 0, column: 4 }));
    assert_eq!(
        doc.spot(4),
        None,
        "a cell selection cannot split a combining cluster"
    );
    let selection = Selection {
        anchor: Spot { line: 0, column: 1 },
        head: Spot { line: 0, column: 5 },
        grain: crate::app::Grain::Character,
    };
    let state = doc.state(&app.tabs[0].screen, Some(selection)).unwrap();
    assert_eq!(state.caret, Some(5));
    assert_eq!(
        state.selection,
        Some(CharacterSelection {
            anchor: 1,
            cursor: 5
        })
    );
    assert!(!state.editable);
    assert!(matches!(
        query(&doc, &app, TextQueryKind::CharacterExtents { offset: 2 }),
        Ok(TextAnswer::Rectangle(Some(_)))
    ));
}

#[test]
fn wrapped_rows_are_one_logical_text_and_queries_are_never_diagnostic_prefixes() {
    let (mut app, mut doc) = doc_for(3, 2, "abcdef");
    assert_eq!(full(&doc, &app), "abcdef");
    app.tabs[0].screen = Screen::new(80, 2);
    app.tabs[0].screen.feed("x".repeat(6000).as_bytes());
    doc.reconcile(1, &app.tabs[0].screen);
    assert_eq!(full(&doc, &app).chars().filter(|c| *c == 'x').count(), 6000);
}

#[test]
fn indexed_text_boundaries_match_the_shared_scalar_query_contract() {
    for (columns, input) in [
        (9, "one é.\r\nnext word!"),
        (
            4,
            "élan 文🙂e\u{301} word.\r\n\r\n!!!\r\n  \r\nNext? final!",
        ),
        (7, "  one\r\n\r\n...\r\n\t\r\nword   \r\nLast."),
    ] {
        let (app, doc) = doc_for(columns, 3, input);
        let text = full(&doc, &app);
        for legacy in [false, true] {
            for granularity in 0..=if legacy { 6 } else { 4 } {
                for offset in 0..=doc.characters as i32 {
                    let query = TextQuery {
                        revision: doc.revision,
                        kind: TextQueryKind::StringAtOffset {
                            offset,
                            granularity,
                            legacy,
                        },
                    };
                    assert_eq!(
                        doc.answer(&query, &app.tabs[0].screen, &layout::compute(&app), 1),
                        query.answer(doc.revision, &text),
                        "{query:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn prompt_word_queries_materialize_only_the_addressed_row_with_full_history() {
    let mut app = App::for_test();
    app.tabs[0].screen = Screen::new(32, 3);
    for _ in 0..crate::screen::SCROLLBACK_LIMIT + 20 {
        app.tabs[0].screen.feed(b"history\r\n");
    }
    app.tabs[0].screen.feed(b"prompt word");
    assert_eq!(
        app.tabs[0].screen.maximum_view(),
        crate::screen::SCROLLBACK_LIMIT
    );
    let mut doc = Document::default();
    doc.enable(true);
    doc.reconcile(1, &app.tabs[0].screen);
    let start = doc.rows.last().unwrap().start + "prompt ".len();
    doc.range_rows.set(0);
    let answer = query(
        &doc,
        &app,
        TextQueryKind::StringAtOffset {
            offset: start as i32,
            granularity: 1,
            legacy: false,
        },
    )
    .unwrap();
    let TextAnswer::Span {
        text,
        start: actual,
        ..
    } = answer
    else {
        panic!("a word span");
    };
    assert_eq!(actual, start as i32);
    assert!(text.starts_with("word"));
    assert_eq!(
        doc.range_rows.get(),
        2,
        "one context row and one result row; no history traversal"
    );
}

#[test]
fn narrowing_preserves_retained_text_with_truthful_caret_selection_and_geometry() {
    let (mut app, mut doc) = doc_for(8, 2, "Aé🌍e\u{301}xyz");
    let before = full(&doc, &app);
    let revision = doc.revision;
    assert!(before.starts_with("Aé🌍e\u{301}xyz\n"));
    app.tabs[0].screen.resize(4, 2);
    doc.reconcile(1, &app.tabs[0].screen);
    assert_eq!(full(&doc, &app), before);
    assert_eq!(doc.revision, revision, "only geometry changed");
    assert_eq!(doc.spot(5), None, "hidden native selection endpoint");
    assert_eq!(
        query(&doc, &app, TextQueryKind::CharacterExtents { offset: 5 }),
        Ok(TextAnswer::Rectangle(None))
    );
    let selection = Selection {
        anchor: Spot { line: 0, column: 1 },
        head: Spot { line: 0, column: 4 },
        grain: crate::app::Grain::Character,
    };
    let state = doc.state(&app.tabs[0].screen, Some(selection)).unwrap();
    assert_eq!(state.caret, Some(2), "the cursor's wide-cell head");
    assert_eq!(
        state.selection,
        Some(CharacterSelection {
            anchor: 1,
            cursor: 3
        })
    );
    app.tabs[0].screen.resize(8, 2);
    doc.reconcile(1, &app.tabs[0].screen);
    assert_eq!(full(&doc, &app), before);
    assert_eq!(doc.spot(5), Some(Spot { line: 0, column: 5 }));
    assert!(matches!(
        query(&doc, &app, TextQueryKind::CharacterExtents { offset: 5 }),
        Ok(TextAnswer::Rectangle(Some(_)))
    ));
    assert!(doc.drain().is_empty());
}

#[test]
fn row_edits_and_history_eviction_replay_without_copying_unchanged_history() {
    let mut app = App::for_test();
    app.tabs[0].screen = Screen::new(8, 2);
    for _ in 0..crate::screen::SCROLLBACK_LIMIT + 4 {
        app.tabs[0].screen.feed(b"old\r\n");
    }
    let mut doc = Document::default();
    doc.enable(true);
    doc.reconcile(1, &app.tabs[0].screen);
    let before = full(&doc, &app);
    app.tabs[0].screen.feed(b"new\r\n");
    doc.reconcile(1, &app.tabs[0].screen);
    let updates = doc.drain();
    let changed: usize = updates
        .iter()
        .flat_map(|u| &u.changes)
        .map(|c| match c {
            TextChange::Insert { text, .. } | TextChange::Delete { text, .. } => text.len(),
        })
        .sum();
    assert!(
        changed < 100,
        "the unchanged ten thousand history rows were copied: {changed}"
    );
    assert_eq!(replay(before, updates), full(&doc, &app));
    assert_eq!(
        query(&doc, &app, TextQueryKind::CharacterExtents { offset: 0 }),
        Ok(TextAnswer::Rectangle(None))
    );
}

#[test]
fn disabled_readers_keep_no_edit_journal_and_old_revisions_never_read_new_text() {
    let mut app = App::for_test();
    app.tabs[0].screen = Screen::new(5, 2);
    let mut doc = Document::default();
    doc.reconcile(1, &app.tabs[0].screen);
    assert!(doc.rows.is_empty());
    doc.enable(true);
    doc.reconcile(1, &app.tabs[0].screen);
    let revision = doc.revision;
    app.tabs[0].screen.feed(b"new");
    doc.reconcile(1, &app.tabs[0].screen);
    assert_eq!(
        doc.answer(
            &TextQuery {
                revision,
                kind: TextQueryKind::Range { start: 0, end: -1 }
            },
            &app.tabs[0].screen,
            &layout::compute(&app),
            1
        ),
        Err(TextError::Stale)
    );
    assert!(!doc.drain().is_empty());
    doc.enable(false);
    assert!(doc.rows.is_empty());
    assert!(doc.drain().is_empty());
    doc.enable(true);
    doc.reconcile(2, &app.tabs[0].screen);
    assert_ne!(doc.revision, revision);
    assert!(doc.drain().is_empty());
}

#[test]
fn equal_row_revision_counters_do_not_hide_scroll_region_replacements() {
    let (mut app, mut doc) = doc_for(3, 3, "aaa\r\nbbb\r\nccc");
    let before = full(&doc, &app);
    // All three separately written rows have equal local revision counters.
    // A partial-region scroll moves their payloads without history identity.
    app.tabs[0].screen.feed(b"\x1b[1;2r\x1b[1S");
    doc.reconcile(1, &app.tabs[0].screen);
    assert_ne!(before, full(&doc, &app));
    assert_eq!(replay(before, doc.drain()), full(&doc, &app));
}

#[test]
fn alternate_buffer_queries_exclude_primary_history_and_replay_each_switch() {
    let (mut app, mut doc) = doc_for(8, 2, "private\r\nprimary\r\n");
    let primary = full(&doc, &app);
    assert!(primary.contains("private"));
    app.tabs[0].screen.feed(b"\x1b[?1049h\x1b[Halt");
    doc.reconcile(1, &app.tabs[0].screen);
    let alternate = full(&doc, &app);
    assert!(!alternate.contains("private"));
    assert!(alternate.starts_with("alt"));
    assert_eq!(replay(primary.clone(), doc.drain()), alternate);
    app.tabs[0].screen.feed(b"\x1b[?1049l");
    doc.reconcile(1, &app.tabs[0].screen);
    assert_eq!(full(&doc, &app), primary);
    assert_eq!(replay(alternate, doc.drain()), primary);
}

#[test]
fn window_callbacks_keep_selection_native_and_refuse_shell_cursor_edits() {
    use crate::Application;
    use seeddesk_app_window::accessibility::{Action, Target};
    use seeddesk_ui::accessibility::Region;
    let mut window = test_window();
    let id = window.window();
    window.with(|terminal, desk| {
        terminal.accessibility_enabled(true);
        terminal.panes[0].app.tabs[0]
            .screen
            .feed("A🌍e\u{301}".as_bytes());
        terminal.panes[0].app.tabs[0].capture_input();
        let target = Target {
            window: 0, // The bridge reconfirms this before the owner callback.
            control_id: Some(CONTROL.into()),
            role: "terminal".into(),
            label: "terminal".into(),
            region: Region { spans: Vec::new() },
            sources: Vec::new(),
        };
        assert_eq!(
            terminal.accessibility_action(desk, id, &target, &Action::Selection(1, 4)),
            Some(true)
        );
        assert_eq!(
            terminal.panes[0].app.selected_text().as_deref(),
            Some("🌍e\u{301}")
        );
        assert_eq!(
            terminal.accessibility_action(desk, id, &target, &Action::Selection(1, 3)),
            Some(false)
        );
        for action in [
            Action::Caret(0),
            Action::Replace("x".into()),
            Action::Insert(0, "x".into()),
            Action::Delete(0, 1),
        ] {
            assert_eq!(
                terminal.accessibility_action(desk, id, &target, &action),
                Some(false)
            );
        }
        let app = &mut terminal.panes[0].app;
        app.refresh_reader();
        let query = TextQuery {
            revision: app.reader.revision,
            kind: TextQueryKind::Range { start: 0, end: 4 },
        };
        assert_eq!(
            terminal.accessibility_text(desk, id, CONTROL, &query),
            Ok(TextAnswer::Text("A🌍e\u{301}".into()))
        );
        assert!(terminal.panes[0].app.tabs[0].captured_input().is_empty());
        terminal.panes[0].app.open_detached_tab();
        assert_eq!(
            terminal.accessibility_text(desk, id, CONTROL, &query),
            Err(TextError::Stale)
        );
        terminal.accessibility_enabled(false);
        assert_eq!(
            terminal.accessibility_text(desk, id, CONTROL, &query),
            Err(TextError::Unavailable)
        );
    });
}

#[test]
fn range_extents_cover_exactly_the_characters_each_extent_covers() {
    // Wide, combining and wrapped cells, a line break, history above the view
    // and a cropped tail: every range's rectangle is the union of its
    // characters' rectangles, and nothing when any of them has none.
    let mut app = App::for_test();
    app.tabs[0].screen = Screen::new(6, 4);
    app.tabs[0]
        .screen
        .feed("old\r\nAé🌍e\u{301}\u{302}xyz\r\nab\r\nlonger".as_bytes());
    app.tabs[0].screen.resize(5, 4);
    let mut doc = Document::default();
    doc.enable(true);
    doc.reconcile(1, &app.tabs[0].screen);
    let count = full(&doc, &app).chars().count();
    let rectangle = |offset: usize| match query(
        &doc,
        &app,
        TextQueryKind::CharacterExtents {
            offset: offset as i32,
        },
    ) {
        Ok(TextAnswer::Rectangle(rect)) => rect,
        other => panic!("a rectangle answer, not {other:?}"),
    };
    let mut some = 0;
    for start in 0..count {
        for end in start + 1..=count {
            let expected = (start..end)
                .map(rectangle)
                .try_fold(None, |extent: Option<TextRectangle>, rect| {
                    rect.map(|rect| Some(extent.map_or(rect, |old| union(old, rect))))
                })
                .flatten();
            some += usize::from(expected.is_some());
            assert_eq!(
                query(
                    &doc,
                    &app,
                    TextQueryKind::RangeExtents {
                        start: start as i32,
                        end: end as i32
                    }
                ),
                Ok(TextAnswer::Rectangle(expected)),
                "range {start}..{end}"
            );
        }
    }
    assert!(
        some > 10,
        "the ranges exercised include ones with a rectangle"
    );
}

//! Real window/protocol regressions for the custom document and shared fields.
use super::*;
use crate::document::{Cursor, Document, LineEnding};
use seeddesk_app_window::shell::test::{TestWindow, CTRL};
use seeddesk_app_window::shell::Keysym;
use seeddesk_ui::composition::{Context, Transaction, Update};

#[track_caller]
fn window(source: &str) -> (TestWindow<Notepad>, crate::app::ScratchStore) {
    let (mut app, scratch) = App::scratch("international-composition");
    app.tabs[0].document.replace_all(source, LineEnding::Lf);
    (crate::test_support::open_window(app), scratch)
}
fn text(window: &TestWindow<Notepad>) -> &str {
    window.app().app.tabs[0].document.text()
}
fn commit(window: &mut TestWindow<Notepad>, value: &str) {
    let serial = window.text_input_serial();
    window.text_input_commit(value).text_input_done(serial);
}
fn preedit_at(window: &mut TestWindow<Notepad>, value: &str, begin: i32, end: i32) {
    let serial = window.text_input_serial();
    window
        .text_input_preedit(value, begin, end)
        .text_input_done(serial);
}
fn preedit(window: &mut TestWindow<Notepad>, value: &str) {
    preedit_at(window, value, 0, value.len() as i32);
}
#[track_caller]
fn shape_reference_line(
    layout: &view::Layout,
    text: &str,
) -> std::sync::Arc<seeddesk_ui::text_layout::LineLayout> {
    let paragraph = layout.editor_font.0.layout_paragraph(
        std::sync::Arc::from(text),
        seeddesk_ui::text_layout::Direction::Auto,
    );
    layout
        .editor_font
        .0
        .layout_paragraph_line(&paragraph, 0..text.len(), layout.editor_size as f32, None)
        .unwrap()
}
fn finish_paint(window: &mut TestWindow<Notepad>) {
    let _ = window.frame();
    window.with(|notepad, desk| {
        notepad.fonts.finish_paint();
        desk.redraw(notepad.window);
    });
}
fn finish_unwrapped_paint(window: &mut TestWindow<Notepad>) {
    window.with(|notepad, _| {
        if notepad.app.wrap {
            notepad.app.toggle_wrap();
        }
    });
    window.turn();
    finish_paint(window);
}

/// The shell asks the window where its text stands on every turn. The question
/// itself changes nothing that is shown, so a window nothing happens to is
/// drawn once and not again.
#[test]
fn an_idle_focused_window_asks_for_no_further_frames() {
    let (mut window, _scratch) = window("some text");
    window.focus(true);
    // Whatever opening and the keyboard's arrival still had to draw.
    for _ in 0..3 {
        window.turn();
    }
    assert!(window.text_input_context().is_some());
    let drawn = window.painted();
    for _ in 0..3 {
        window.turn();
        assert!(!window.app().app.redraw);
    }
    assert_eq!(window.painted(), drawn);
}

#[test]
fn losing_and_regaining_the_keyboard_keeps_the_view_scrolled_away_from_the_caret() {
    let source = (0..400)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    let (mut window, _scratch) = window(&source);
    window.with(|notepad, _| {
        notepad.app.tabs[0]
            .document
            .set_cursors(vec![Cursor::at(0)]);
        notepad.app.ensure_caret_visible();
    });
    window.turn();
    let (width, height) = (f64::from(INITIAL_WIDTH), f64::from(INITIAL_HEIGHT));
    window.move_to(width / 2.0, height / 2.0).wheel(10, false);
    let scrolled = window.app().app.scroll_row.offset();
    assert!(scrolled > 0, "the wheel scrolls the caret out of view");

    // A compositor tells a window it lost or gained the keyboard with a
    // configure that keeps its size.
    window.focus(false).reconfigure();
    assert_eq!(window.app().app.scroll_row.offset(), scrolled);
    window.focus(true).reconfigure();
    assert_eq!(window.app().app.scroll_row.offset(), scrolled);
}

#[test]
fn repeated_vertical_arrows_visit_lines_then_reach_the_source_endpoints() {
    for wrap in [false, true] {
        let source = "abcdef\nx\nabcdef";
        let (mut window, _scratch) = window(source);
        window.with(|notepad, _| {
            notepad.app.wrap = wrap;
            notepad.app.tabs[0]
                .document
                .set_cursors(vec![Cursor::at(3)]);
        });
        window.turn();
        for (keysym, raw_code, positions) in [
            (Keysym::Down, 108, [8, 12, 15, 15]),
            (Keysym::Up, 103, [8, 6, 0, 0]),
            (Keysym::Down, 108, [7, 9, 15, 15]),
        ] {
            let event = shell::KeyEvent {
                time: 1,
                raw_code,
                keysym,
                utf8: None,
            };
            for (index, caret) in positions.into_iter().enumerate() {
                window.seat_key(&event, Default::default(), 0, true, index > 0);
                assert_eq!(
                    window.app().app.tabs[0].document.caret(),
                    caret,
                    "wrap={wrap}, key={keysym:?}, step={index}"
                );
                assert!(window.app().app.tabs[0].document.selection().is_none());
            }
            window.seat_key(&event, Default::default(), 0, false, false);
        }
        assert_eq!(text(&window), source);
        assert!(!window.app().app.tabs[0].document.can_undo());
    }
}

#[test]
fn vertical_arrows_cross_each_wrapped_row_before_reaching_source_endpoints() {
    let source = format!("{}tailtailtail", "abcdefghij ".repeat(25));
    let (mut window, _scratch) = window(&source);
    window.resize(440, 320);
    window.with(|notepad, _| {
        notepad.app.wrap = true;
        notepad.app.tabs[0]
            .document
            .set_cursors(vec![Cursor::at(3)]);
    });
    window.turn();
    let rows = window.app().app.tabs[0].row_count();
    assert!(rows > 2);
    assert_eq!(window.app().app.tabs[0].document.line_count(), 1);
    for row in 1..rows {
        window.key(Keysym::Down);
        let tab = &window.app().app.tabs[0];
        assert_eq!(tab.row_of(tab.document.caret()), row);
    }
    assert!(window.app().app.tabs[0].document.caret() < source.len());
    window.key(Keysym::Down);
    assert_eq!(window.app().app.tabs[0].document.caret(), source.len());
    for row in (0..rows - 1).rev() {
        window.key(Keysym::Up);
        let tab = &window.app().app.tabs[0];
        assert_eq!(tab.row_of(tab.document.caret()), row);
    }
    assert!(window.app().app.tabs[0].document.caret() > 0);
    window.key(Keysym::Up);
    assert_eq!(window.app().app.tabs[0].document.caret(), 0);
    assert_eq!(text(&window), source);
}

#[test]
fn shift_vertical_arrows_select_to_source_endpoints_with_unicode_and_empty_lines() {
    use seeddesk_app_window::shell::test::SHIFT;
    for source in ["a\u{301}👩‍💻", "a\u{301}👩‍💻\nאבג", "a\u{301}👩‍💻\n", ""]
    {
        let (mut window, _scratch) = window(source);
        let top = "a\u{301}".len().min(source.len());
        let bottom = source.rfind('\n').map_or(top, |at| at + 1);
        window.with(|notepad, _| {
            notepad.app.tabs[0]
                .document
                .set_cursors(vec![Cursor::at(top)]);
        });
        window.turn();
        window.chord(SHIFT, Keysym::Up);
        assert_eq!(window.app().app.tabs[0].document.caret(), 0);
        assert_eq!(window.app().app.tabs[0].document.cursors()[0].anchor, top);
        assert_eq!(
            window.app().app.tabs[0]
                .document
                .selected_text()
                .unwrap_or(""),
            &source[..top]
        );
        window.with(|notepad, _| {
            notepad.app.tabs[0]
                .document
                .set_cursors(vec![Cursor::at(bottom)]);
        });
        window.turn();
        window.chord(SHIFT, Keysym::Down);
        assert_eq!(window.app().app.tabs[0].document.caret(), source.len());
        assert_eq!(
            window.app().app.tabs[0].document.cursors()[0].anchor,
            bottom
        );
        assert_eq!(
            window.app().app.tabs[0]
                .document
                .selected_text()
                .unwrap_or(""),
            &source[bottom..]
        );
        assert_eq!(text(&window), source);
        assert!(!window.app().app.tabs[0].document.can_undo());
    }
}

#[test]
fn cjk_preedit_is_painted_but_never_copied_saved_recovered_or_added_to_undo() {
    let (mut window, _scratch) = window("kept");
    window.key(Keysym::End);
    let original = window.frame();
    preedit(&mut window, "候補");
    assert_eq!(text(&window), "kept");
    assert_ne!(window.frame().pixels, original.pixels);
    window.with(|app,_| {
        let tab=&app.app.tabs[0];
        assert_eq!(tab.document.file_text(),"kept");
        assert!(!tab.document.can_undo());
        assert_eq!(tab.document.selected_text(),None);
        assert_eq!(app.app.document_preedit().unwrap().text,"候補");
        assert!(app.app.flush(true));
        assert_eq!(app.app.store.read_content(&app.app.tabs[0].record.id).unwrap().as_deref(),Some("kept"));
        let printed=printing::document(&app.app).unwrap();
        assert!(matches!(&printed.content[0],seeddesk_app_documents::printing::Content::Text(value) if value=="kept"));
    });
    window.text_input_leave();
    assert!(window.app().app.document_preedit().is_none());
    assert_eq!(text(&window), "kept");
}
#[test]
fn one_ime_commit_is_one_undo_step_separate_from_ordinary_typing() {
    let (mut window, _scratch) = window("");
    window.type_text("x");
    preedit(&mut window, "にほん");
    commit(&mut window, "日本e\u{301}");
    assert_eq!(text(&window), "x日本e\u{301}");
    assert!(window.app().app.document_preedit().is_none());
    window.chord(CTRL, Keysym::z);
    assert_eq!(text(&window), "x");
    window.chord(CTRL, Keysym::z);
    assert_eq!(text(&window), "");
    window.chord(seeddesk_app_window::shell::test::CTRL_SHIFT, Keysym::z);
    assert_eq!(text(&window), "x");
}
#[test]
fn focus_changes_withdraw_composition_and_reject_late_commit() {
    let (mut window, _scratch) = window("base");
    preedit(&mut window, "候補");
    let old = window.text_input_context().unwrap().clone();
    window.focus(false).focus(true);
    assert!(window.app().app.document_preedit().is_none());
    assert!(!window.app_mut().app.composition_transaction(&Transaction {
        target: old.target,
        serial: 1,
        update: Update {
            commit: Some("late".into()),
            ..Update::default()
        }
    }));
    assert_eq!(text(&window), "base");
}

#[test]
fn large_selection_commits_without_surrounding_and_retains_undo() {
    let source = "界".repeat(2000);
    let (mut window, _scratch) = window(&source);
    window.chord(CTRL, Keysym::a);
    assert!(window.text_input_context().unwrap().surrounding.is_none());
    commit(&mut window, "選択");
    assert_eq!(text(&window), "選択");
    window.chord(CTRL, Keysym::z);
    assert_eq!(text(&window), source);
}
#[test]
fn custom_document_commit_preserves_multiple_carets_and_exact_bytes() {
    let (mut window, _scratch) = window("a\nb");
    window.app_mut().app.tabs[0]
        .document
        .set_cursors(vec![Cursor::at(1), Cursor::at(3)]);
    window.turn();
    commit(&mut window, "e\u{301}界");
    assert_eq!(text(&window), "ae\u{301}界\nbe\u{301}界");
    assert_eq!(window.app().app.tabs[0].document.cursor_count(), 2);
    window.chord(CTRL, Keysym::z);
    assert_eq!(text(&window), "a\nb");
}
#[test]
fn a_stale_selection_or_invalid_byte_delete_cannot_partially_apply() {
    let (mut window, _scratch) = window("aéz");
    window.app_mut().app.tabs[0].document.place_caret(3, false);
    window.turn();
    let context = window.text_input_context().unwrap().clone();
    let serial = window.text_input_serial();
    window
        .text_input_delete(1, 0)
        .text_input_commit("lost")
        .text_input_done(serial);
    assert_eq!(text(&window), "aéz");
    window.app_mut().app.tabs[0].document.place_caret(0, false);
    window.app_mut().app.tabs[0].document.place_caret(3, false);
    assert!(!window.app_mut().app.composition_transaction(&Transaction {
        target: context.target,
        serial: 1,
        update: Update {
            commit: Some("late".into()),
            ..Update::default()
        }
    }));
    assert_eq!(text(&window), "aéz");
}
#[test]
fn shared_find_and_name_fields_receive_composition_once() {
    let (mut window, _scratch) = window("日本 日本");
    window.chord(CTRL, Keysym::f);
    preedit(&mut window, "にほん");
    assert_eq!(window.app().app.find.query(), "");
    commit(&mut window, "日本");
    assert_eq!(window.app().app.find.query(), "日本");
    assert_eq!(text(&window), "日本 日本");
    window.key(Keysym::Escape);
    window.with(|notepad, _| notepad.app.run_command(crate::app::Command::Rename));
    window.turn();
    assert!(window.text_input_context().is_some());
    window.chord(CTRL, Keysym::a);
    preedit(&mut window, "なまえ");
    commit(&mut window, "名前");
    let Some(crate::dialog::Modal::Name(prompt)) = &window.app().app.modal else {
        panic!("name prompt");
    };
    assert_eq!(prompt.field.text(), "名前");
    assert_eq!(text(&window), "日本 日本");
}
#[test]
fn bidi_row_geometry_has_disjoint_marks_and_grapheme_carets_with_exact_copy() {
    let source = "aאבגb e\u{301} 👩\u{200d}💻";
    let (mut window, _scratch) = window(source);
    let row = crate::editor::row_text(&window.app().app, &window.app().layout, 0).unwrap();
    assert!(row.rectangles(0..3, 20).len() > 1);
    let boundaries = seeddesk_ui::text_layout::grapheme_boundaries(source);
    for stop in &row.line.carets {
        assert!(boundaries.contains(&stop.caret.byte));
    }
    window.app_mut().app.tabs[0].document.select_range(0..3);
    assert_eq!(
        window.app().app.tabs[0].document.selected_text(),
        Some("aא")
    );
    window.app_mut().app.tabs[0]
        .document
        .place_caret(source.len(), false);
    window.key(Keysym::BackSpace);
    assert_eq!(text(&window), "aאבגb e\u{301} ");
}
#[test]
fn wrapped_cjk_and_joined_graphemes_keep_source_spans_and_fit_the_painted_width() {
    let source = "界界界界e\u{301} 👩\u{200d}💻 ".repeat(10);
    let (mut window, _scratch) = window(&source);
    window.resize(440, 320);
    window.app_mut().app.wrap = true;
    window.turn();
    let notepad = window.app();
    let tab = &notepad.app.tabs[0];
    let mut copied = String::new();
    let boundaries = seeddesk_ui::text_layout::grapheme_boundaries(&source);
    for index in 0..tab.row_count() {
        let row = tab.row(index);
        let span = tab.row_bytes(row);
        assert!(boundaries.contains(&span.start) && boundaries.contains(&span.end));
        copied.push_str(&tab.document.line(row.line)[span]);
        let shaped = crate::editor::row_text(&notepad.app, &notepad.layout, index).unwrap();
        assert!(
            shaped.line.width + row.indent as f32 * notepad.layout.advance as f32
                <= notepad.layout.text.width as f32 + 1.0
        );
    }
    assert_eq!(copied, source);
}
#[test]
fn delete_only_composition_keeps_selection_and_extra_carets_in_one_history_step() {
    let mut document = Document::new("a選択z\nother", LineEnding::Lf);
    document.set_cursors(vec![Cursor::selecting(1, 7), Cursor::at(14)]);
    let context = Context {
        target: seeddesk_ui::composition::Target {
            identity: 1,
            revision: 0,
        },
        purpose: seeddesk_ui::composition::Purpose::Normal,
        sensitive: false,
        cursor_rectangle: Default::default(),
        surrounding: Some(
            seeddesk_ui::composition::Window::new(document.text(), 7, 1)
                .unwrap()
                .surrounding,
        ),
    };
    document
        .apply_composition(
            &context,
            &Transaction {
                target: context.target,
                serial: 1,
                update: Update {
                    delete_before: 1,
                    delete_after: 1,
                    ..Update::default()
                },
            },
        )
        .unwrap();
    assert_eq!(document.text(), "選択\nother");
    assert_eq!(document.selected_text(), Some("選択"));
    assert_eq!(document.cursor_count(), 2);
    assert!(document.undo());
    assert_eq!(document.text(), "a選択z\nother");
    assert!(!document.undo());
}

#[test]
fn candidate_rectangle_and_glyphs_use_arabic_selection_replacement_context() {
    let (mut window, _scratch) = window("سلم abc");
    window.app_mut().app.tabs[0].document.select_range(2..4);
    window.turn().set_scale(2);
    preedit_at(&mut window, "لا", 2, 4);
    let notepad = window.app();
    let display = "سلام abc";
    assert_eq!(&*notepad.app.composition_overlay().unwrap().source, display);
    let expected = shape_reference_line(&notepad.layout, display);
    let actual = notepad.app.composition_row(&notepad.layout, 0).unwrap();
    assert_eq!(
        actual.line.glyphs, expected.glyphs,
        "Arabic joining and visual order use the complete display paragraph"
    );
    let x = expected
        .caret_x(seeddesk_ui::text_layout::Caret {
            byte: 4,
            affinity: Default::default(),
        })
        .unwrap()
        .round() as i32;
    let rectangle = window.text_input_context().unwrap().cursor_rectangle;
    assert_eq!(rectangle.x, (actual.x + x) / 2);
    assert_eq!(rectangle.y, actual.y / 2);
    assert_eq!(text(&window), "سلم abc");
    assert_eq!(notepad.app.tabs[0].document.selected_text(), Some("ل"));
    assert!(!notepad.app.tabs[0].document.can_undo());
}

#[test]
fn ordered_commit_precedes_returned_keys_in_custom_document_and_find_field() {
    let (mut window, _scratch) = window("");
    let serial = window.text_input_serial();
    window
        .text_input_commit("界")
        .text_input_done_in_dispatch(serial)
        .key(Keysym::x);
    assert_eq!(text(&window), "界x");
    window.chord(CTRL, Keysym::f);
    let serial = window.text_input_serial();
    window
        .text_input_commit("日本")
        .text_input_done_in_dispatch(serial)
        .key(Keysym::x);
    assert_eq!(window.app().app.find.query(), "日本x");
    assert_eq!(text(&window), "界x");
}
#[test]
fn tabs_are_atomic_and_idle_paints_reuse_retained_paragraph_rows() {
    let source = "a\t界e\u{301} 👩\u{200d}💻";
    let (mut window, _scratch) = window(source);
    window.app_mut().app.tabs[0].document.place_caret(1, false);
    window.turn();
    window.key(Keysym::Right);
    assert_eq!(
        window.app().app.tabs[0].document.caret(),
        2,
        "a tab is one arrow step"
    );
    let notepad = window.app();
    let row = crate::editor::row_text(&notepad.app, &notepad.layout, 0).unwrap();
    let builds = notepad.app.tabs[0].editor_cache.borrow().builds;
    window.turn();
    let again = crate::editor::row_text(&window.app().app, &window.app().layout, 0).unwrap();
    assert!(std::sync::Arc::ptr_eq(&row.line, &again.line));
    assert_eq!(
        window.app().app.tabs[0].editor_cache.borrow().builds,
        builds
    );
    window.app_mut().app.tabs[0].document.select_all();
    assert_eq!(
        window.app().app.tabs[0].document.selected_text(),
        Some(source)
    );
}
#[test]
fn styled_markdown_retains_paragraph_bidi_geometry_and_graphemes() {
    let mut fonts = Fonts::load().unwrap();
    let page = markdown::lay_out(
        "a **אבג** b [界e\u{301}](https://example.test) 👩\u{200d}💻",
        &mut fonts,
        1200,
        18,
        1,
    );
    let boundaries =
        seeddesk_ui::text_layout::grapheme_boundaries(page.text.trim_end_matches('\n'));
    for piece in &page.pieces {
        let Some(at) = piece.at else {
            continue;
        };
        let line = piece.layout.as_ref().unwrap();
        for stop in &line.carets {
            let byte = at + stop.caret.byte - piece.layout_origin;
            assert!(boundaries.contains(&byte));
        }
        for cluster in &line.clusters {
            if cluster.width < 1.0 {
                continue;
            }
            let x = piece.x + (cluster.x + cluster.width / 2.0).floor() as i32;
            assert_eq!(
                page.character_at(x, piece.baseline - 1),
                Some(at + cluster.source.start - piece.layout_origin)
            );
        }
    }
    assert!(page.pieces.iter().any(|p| p.bold && p.text == "אבג"));
    assert_eq!(page.text, "a אבג b 界e\u{301} 👩\u{200d}💻\n");
}

#[test]
fn multiline_preedit_moves_suffix_and_uses_row_context_without_source_persistence() {
    let source = "prefix אבג suffix\nnext";
    let (mut window, _scratch) = window(source);
    let from = source.find("אבג").unwrap();
    let to = from + "אבג".len();
    window.app_mut().app.tabs[0].document.select_range(from..to);
    window.turn();
    let value = "سلا\n界👩\u{200d}💻";
    preedit_at(&mut window, value, value.len() as i32, value.len() as i32);
    let app = &window.app().app;
    let layout = &window.app().layout;
    assert_eq!(
        &*app.composition_overlay().unwrap().source,
        "prefix سلا\n界👩\u{200d}💻 suffix"
    );
    assert_eq!(app.composition_row_count(app.tabs[0].row_count()), 3);
    assert_eq!(
        app.composition_source_row(2),
        Some(1),
        "the following committed line moves below the transient line"
    );
    let row = app.composition_row(layout, 1).unwrap();
    let expected = shape_reference_line(layout, "界👩\u{200d}💻 suffix");
    assert_eq!(row.line.glyphs, expected.glyphs);
    let cursor = expected
        .caret_x(seeddesk_ui::text_layout::Caret {
            byte: "界👩\u{200d}💻".len(),
            affinity: Default::default(),
        })
        .unwrap()
        .round() as i32;
    assert_eq!(
        window.text_input_context().unwrap().cursor_rectangle.x,
        row.x + cursor
    );
    assert_eq!(
        window.text_input_context().unwrap().cursor_rectangle.y,
        row.y
    );
    assert_eq!(text(&window), source);
    window.with(|notepad, _| {
        assert!(notepad.app.flush(true));
        let tab = &notepad.app.tabs[0];
        assert_eq!(
            notepad
                .app
                .store
                .read_content(&tab.record.id)
                .unwrap()
                .as_deref(),
            Some(source)
        );
        assert!(!tab.document.can_undo());
    });
    commit(&mut window, "日本");
    assert_eq!(text(&window), "prefix 日本 suffix\nnext");
    window.chord(CTRL, Keysym::z);
    assert_eq!(text(&window), source);
}
#[test]
fn geometry_changes_retain_preedit_edit_epoch_and_source_snapshot() {
    let (mut window, _scratch) = window("before אבג after");
    preedit(&mut window, "候補界".repeat(20).as_str());
    let target = window.text_input_context().unwrap().target;
    let source = window
        .app()
        .app
        .composition_overlay()
        .unwrap()
        .source
        .clone();
    window.resize(620, 400).set_scale(2);
    window.with(|notepad, _| notepad.app.toggle_wrap());
    window.turn();
    assert_eq!(window.text_input_context().unwrap().target, target);
    assert!(std::sync::Arc::ptr_eq(
        &source,
        &window.app().app.composition_overlay().unwrap().source
    ));
    assert!(window.app().app.document_preedit().is_some());
    assert_eq!(text(&window), "before אבג after");
    commit(&mut window, "界");
    assert_eq!(text(&window), "界before אבג after");
}
#[test]
fn hidden_preedit_cursor_never_draws_the_ordinary_primary_caret() {
    let (mut window, _scratch) = window("aaaaaaaaaa");
    window.chord(CTRL, Keysym::a);
    let old = crate::editor::caret_point(&window.app().app, &window.app().layout, 10);
    preedit_at(&mut window, "界", -1, -1);
    let frame = window.frame();
    let layout = &window.app().layout;
    for y in old.1 + 2..old.1 + layout.line_height / 2 {
        assert_ne!(
            frame.pixel(old.0, y),
            Some(seeddesk_app_widgets::theme::role_caret())
        );
    }
    assert_eq!(text(&window), "aaaaaaaaaa");
}

#[test]
fn real_window_retains_large_row_paint_indices_and_geometry_after_completion() {
    let source = "abc אבג a\u{301} 界 ".repeat(1800);
    let (mut window, _scratch) = window(&source);
    finish_unwrapped_paint(&mut window);
    let before = window.frame();
    let row = crate::editor::row_text(&window.app().app, &window.app().layout, 0).unwrap();
    let counts = window.app().fonts.paint_work_counts();
    assert!(counts.0 > 0 && counts.1 > 0);
    window.with(|notepad, desk| desk.redraw(notepad.window));
    assert_eq!(window.frame().pixels, before.pixels);
    assert_eq!(window.app().fonts.paint_work_counts(), counts);
    let again = crate::editor::row_text(&window.app().app, &window.app().layout, 0).unwrap();
    assert!(std::sync::Arc::ptr_eq(&row.line, &again.line));
    assert_eq!(text(&window), source);
}

#[test]
fn typing_on_another_line_keeps_a_large_row_drawn_while_its_index_is_prepared() {
    let long = "The morning train left the station a few minutes late, so the \
                passengers read their newspapers, watched the fields roll past the \
                window and waited for the next stop, where a small market sold fresh \
                bread, apples and hot coffee to every traveller on the platform.";
    let source = format!("first line\n{long}\n\nlast line");
    let (mut window, _scratch) = window(&source);
    window.with(|notepad, _| {
        notepad.app.tabs[0]
            .document
            .set_cursors(vec![Cursor::at(source.len())]);
        if notepad.app.wrap {
            notepad.app.toggle_wrap();
        }
    });
    window.turn();
    finish_paint(&mut window);
    window.turn();
    let row = |picture: &seeddesk_app_window::shell::test::Picture, layout: &view::Layout| {
        let top = layout.text.y + layout.line_height;
        (top..top + layout.line_height)
            .flat_map(|y| (layout.text.x..layout.text.right()).map(move |x| picture.pixel(x, y)))
            .collect::<Vec<_>>()
    };
    let before = row(&window.frame(), &window.app().layout);
    let line = crate::editor::row_text(&window.app().app, &window.app().layout, 1).unwrap();
    assert!(
        line.line.glyphs.len() > 128,
        "the row is prepared off the paint thread"
    );
    window.type_text("x");
    window.turn();
    assert!(
        window.app().fonts.paint_pending(),
        "the edit lays the large row out anew"
    );
    assert_eq!(
        row(&window.frame(), &window.app().layout),
        before,
        "the large row stays drawn on the frame after a keystroke elsewhere"
    );
    assert_eq!(text(&window), format!("{source}x"));
}

#[test]
fn viewport_allocation_failure_settles_reports_once_and_retries_after_resize() {
    for stage in [
        crate::paint_layout::Stage::Bounds,
        crate::paint_layout::Stage::Query,
    ] {
        let source = "abc אבג 界 ".repeat(500);
        let (mut window, _scratch) = window(&source);
        window.with(|notepad, _| {
            if notepad.app.wrap {
                notepad.app.toggle_wrap();
            }
        });
        window.turn();
        let _ = window.frame();
        window.with(|notepad, _| {
            notepad.fonts.deny_paint_allocation(stage);
            notepad.fonts.finish_paint();
        });
        window.turn();
        assert!(
            !window.app().fonts.paint_pending(),
            "a failed request must settle"
        );
        assert!(window.app().app.status_words().is_trouble());
        assert!(window.app().app.status_words().text.contains("memory"));
        window.with(|notepad, _| notepad.app.report("acknowledged"));
        window.turn();
        assert_eq!(
            window.app().app.status_words().text,
            "acknowledged",
            "failure is reported once"
        );
        window.resize(800, 500);
        let _ = window.frame();
        window.with(|notepad, desk| {
            notepad.fonts.finish_paint();
            desk.redraw(notepad.window);
        });
        let _ = window.frame();
        assert!(!window.app().fonts.paint_pending());
        assert_eq!(text(&window), source);
    }
}

#[test]
fn contextual_preedit_preserves_other_selection_marks_and_multicaret_commit() {
    let (mut window, _scratch) = window("ab אבג cd");
    window.with(|notepad, _| {
        notepad.app.tabs[0]
            .document
            .set_cursors(vec![Cursor::at(1), Cursor::selecting(3, 9)])
    });
    window.turn();
    preedit(&mut window, "界");
    let frame = window.frame();
    let notepad = window.app();
    let row = notepad.app.composition_row(&notepad.layout, 0).unwrap();
    let bands = row.rectangles(6..12, notepad.layout.line_height);
    assert!(!bands.is_empty());
    assert!(
        bands.iter().any(|band| (band.x..band.right())
            .any(|x| frame.pixel(x, band.y + band.height - 1)
                == Some(seeddesk_app_widgets::theme::field_selection()))),
        "the other selection follows the contextual RTL suffix"
    );
    assert_eq!(text(&window), "ab אבג cd");
    commit(&mut window, "X");
    assert_eq!(text(&window), "aXb X cd");
    window.chord(CTRL, Keysym::z);
    assert_eq!(text(&window), "ab אבג cd");
}

#[test]
fn multiple_visible_oversized_rows_keep_original_geometry_and_idle_paint_results() {
    let source = format!("{}\n{}", "a".repeat(24_000), "b".repeat(24_000));
    let (mut window, _scratch) = window(&source);
    finish_unwrapped_paint(&mut window);
    let _ = window.frame();
    let first = crate::editor::row_text(&window.app().app, &window.app().layout, 0).unwrap();
    let second = crate::editor::row_text(&window.app().app, &window.app().layout, 1).unwrap();
    let cache_builds = window.app().app.tabs[0].editor_cache.borrow().builds;
    let paint_work = window.app().fonts.paint_work_counts();
    window.with(|notepad, desk| desk.redraw(notepad.window));
    let _ = window.frame();
    assert_eq!(
        window.app().app.tabs[0].editor_cache.borrow().builds,
        cache_builds
    );
    assert_eq!(window.app().fonts.paint_work_counts(), paint_work);
    assert!(std::sync::Arc::ptr_eq(
        &first.line,
        &crate::editor::row_text(&window.app().app, &window.app().layout, 0)
            .unwrap()
            .line
    ));
    assert!(std::sync::Arc::ptr_eq(
        &second.line,
        &crate::editor::row_text(&window.app().app, &window.app().layout, 1)
            .unwrap()
            .line
    ));
    let weak_first = std::sync::Arc::downgrade(&first.line);
    let weak_second = std::sync::Arc::downgrade(&second.line);
    drop(first);
    drop(second);
    window.type_text("x");
    let _ = window.frame();
    window.with(|notepad, _| notepad.fonts.finish_paint());
    assert!(
        weak_first.upgrade().is_none() && weak_second.upgrade().is_none(),
        "old source epoch releases active oversized rows and worker metadata"
    );
}

#[test]
fn rtl_and_mixed_selection_collapse_uses_shared_visual_edge_and_affinity() {
    use seeddesk_ui::text_layout::{Affinity, Caret};
    for (source, selected) in [
        ("אבג", 0..6),
        ("abc אבג def", 4..10),
        ("abc אבג def", 0..8),
        ("e\u{301} אבג 👩‍💻", 4..10),
    ] {
        for right in [false, true] {
            let (mut window, _scratch) = window(source);
            window.with(|notepad, _| notepad.app.tabs[0].document.select_range(selected.clone()));
            window.turn();
            let row = crate::editor::row_text(&window.app().app, &window.app().layout, 0).unwrap();
            let expected = row.line.selection_edge(selected.clone(), right).unwrap();
            let x = row.x + row.line.caret_x(expected).unwrap().round() as i32;
            assert_eq!(
                window.app().app.tabs[0].document.selected_text(),
                Some(&source[selected.clone()])
            );
            window.key(if right { Keysym::Right } else { Keysym::Left });
            assert_eq!(
                window.app().app.tabs[0].document.caret(),
                expected.byte,
                "source={source} selected={selected:?} right={right}"
            );
            assert!(window.app().app.tabs[0].document.selection().is_none());
            assert!(window
                .app()
                .app
                .editor_affinities
                .contains(&(expected.byte, expected.affinity)));
            assert_eq!(
                crate::editor::caret_point(&window.app().app, &window.app().layout, expected.byte),
                (x, row.y)
            );
            assert_eq!(text(&window), source);
            if source == "אבג" {
                assert_eq!(
                    expected,
                    if right {
                        Caret {
                            byte: 0,
                            affinity: Affinity::Leading,
                        }
                    } else {
                        Caret {
                            byte: 6,
                            affinity: Affinity::Trailing,
                        }
                    }
                );
            }
        }
    }
}

#[test]
fn selection_collapse_uses_endpoint_rows_and_soft_wrap_trailing_affinity() {
    use seeddesk_ui::text_layout::Affinity;
    let source = "אבג\nabc אבג\nnext";
    for (selected, right, endpoint) in [(0..17, false, 0), (0..17, true, 1), (0..7, true, 1)] {
        let (mut window, _scratch) = window(source);
        window.with(|notepad, _| notepad.app.tabs[0].document.select_range(selected.clone()));
        window.turn();
        let row =
            crate::editor::row_text(&window.app().app, &window.app().layout, endpoint).unwrap();
        let base = window.app().app.tabs[0].document.line_start(endpoint);
        let expected = row.line.selection_edge(
            selected.start.saturating_sub(base)
                ..selected
                    .end
                    .saturating_sub(base)
                    .min(if endpoint == 0 { 6 } else { 10 }),
            right,
        );
        let (byte, affinity) = expected.map_or((selected.end, Affinity::Leading), |caret| {
            (base + caret.byte, caret.affinity)
        });
        window.key(if right { Keysym::Right } else { Keysym::Left });
        assert_eq!(window.app().app.tabs[0].document.caret(), byte);
        assert!(window
            .app()
            .app
            .editor_affinities
            .contains(&(byte, affinity)));
        assert_eq!(
            crate::editor::caret_point(&window.app().app, &window.app().layout, byte).1,
            row.y
        );
        assert_eq!(text(&window), source);
    }
    for source in ["abc ".repeat(80), "אבג ".repeat(80)] {
        let (mut window, _scratch) = window(&source);
        window.resize(440, 320);
        window.with(|notepad, _| {
            if !notepad.app.wrap {
                notepad.app.toggle_wrap();
            }
        });
        window.turn();
        let span = window.app().app.tabs[0].row_bytes(window.app().app.tabs[0].row(0));
        let row = crate::editor::row_text(&window.app().app, &window.app().layout, 0).unwrap();
        let right = source.starts_with("abc");
        let expected = row.line.selection_edge(span.clone(), right).unwrap();
        assert_eq!(expected.byte, span.end);
        assert_eq!(expected.affinity, Affinity::Trailing);
        window.with(|notepad, _| notepad.app.tabs[0].document.select_range(span.clone()));
        window.turn();
        window.key(if right { Keysym::Right } else { Keysym::Left });
        assert_eq!(window.app().app.tabs[0].document.caret(), expected.byte);
        assert_eq!(
            crate::editor::caret_point(&window.app().app, &window.app().layout, expected.byte).1,
            row.y,
            "a trailing soft-wrap edge stays on its selected row"
        );
        assert_eq!(text(&window), source);
    }
}

#[test]
fn registered_spelling_panel_routes_scope_suggestions_refusal_and_cancel() {
    use crate::app::Command;
    use crate::spelling::{ReviewState, SuggestionState};
    use crate::spelling_panel::Answer;
    let (mut window, _scratch) = window("teh cat");
    window.with(|app, desk| {
        app.app.tabs[0].document.select_range(0..3);
        assert!(app.app.command_available(Command::CheckSpellingSelection));
        let id = app.window;
        assert!(Application::command(
            app,
            desk,
            id,
            Command::CheckSpellingSelection as u32
        ));
        app.app.finish_spelling_for_test();
        app.remeasure();
        desk.redraw(id);
    });
    assert!(
        matches!(window.app().app.spelling_state(),ReviewState::Issue(issue) if issue.word()=="teh" && issue.range()==(0..3))
    );
    assert!(window.app().layout.spelling.is_some());
    let frame = window.frame();
    seeddesk_app_media::frame_png::keep(&frame.pixels, frame.width, frame.height, 1);
    window.type_text("bad replacement");
    assert_eq!(
        window.app().app.spelling_panel.replacement.text(),
        "bad replacement"
    );
    let suggestions = {
        let placed = window.app().layout.spelling.as_ref().unwrap();
        let index = placed
            .answers
            .iter()
            .position(|answer| *answer == Answer::Suggest)
            .unwrap();
        placed.device.buttons[index]
    };
    window.click_in(suggestions);
    window.with(|app, desk| {
        app.app.finish_spelling_for_test();
        app.remeasure();
        desk.redraw(app.window);
    });
    assert!(matches!(
        window.app().app.spelling_suggestions(),
        SuggestionState::Ready(_)
    ));
    assert_eq!(
        window.app().app.spelling_panel.replacement.text(),
        "bad replacement",
        "ready suggestions preserve typed input"
    );
    window.key(Keysym::Return);
    assert!(matches!(
        window.app().app.spelling_state(),
        ReviewState::Issue(_)
    ));
    assert_eq!(
        window.app().app.spelling_panel.replacement.text(),
        "bad replacement",
        "refused correction preserves typed input"
    );
    assert_eq!(text(&window), "teh cat");
    window.key(Keysym::Escape);
    assert!(matches!(
        window.app().app.spelling_state(),
        ReviewState::Closed
    ));
    assert!(window.app().layout.spelling.is_none());
    assert_eq!(text(&window), "teh cat");
}

#[test]
fn registered_drop_acknowledges_only_a_copy_that_the_exact_text_target_adopts() {
    let (mut window, _scratch) = window("before");
    let x = f64::from(window.app().layout.text.x + 2);
    let y = f64::from(window.app().layout.text.y + 2);
    let original = text(&window).to_owned();
    let payload = |bytes: Vec<u8>| vec![("text/plain;charset=utf-8".into(), bytes)];
    assert!(matches!(
        window.drop_at(x, y, payload(b"x".to_vec()), DndAction::Copy),
        DropTaking::Read(_)
    ));
    assert_eq!(window.drop_adopted(), Some(true));
    assert!(text(&window).contains('x'));
    window.chord(CTRL, Keysym::z);
    assert_eq!(
        text(&window),
        original,
        "the adopted drop is its own Undo step"
    );
    window.drop_at(x, y, payload(vec![0xff]), DndAction::Copy);
    assert_eq!(window.drop_adopted(), Some(false));
    assert_eq!(text(&window), original);
    assert!(matches!(
        window.drop_at(x, y, payload(b"moved".to_vec()), DndAction::Move),
        DropTaking::Refused
    ));
    assert_eq!(text(&window), original);
}

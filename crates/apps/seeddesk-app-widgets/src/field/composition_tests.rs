use super::*;
use crate::test_harness::{CountingFixed, FieldHost, MONO_10};
use seeddesk_ui::composition::*;
fn send(field: &mut Field, update: Update) -> Result<bool, Invalid> {
    let context = field
        .composition_context(CursorRectangle::default())
        .unwrap();
    field.apply_composition(
        &context,
        &Transaction {
            target: context.target,
            serial: 1,
            update,
        },
    )
}
fn preedit(text: &str) -> Update {
    Update {
        preedit: Some(Preedit {
            text: text.into(),
            cursor_begin: 0,
            cursor_end: text.len() as i32,
        }),
        ..Update::default()
    }
}
#[test]
fn preedit_commit_cancel_replace_and_undo_preserve_committed_bytes() {
    let mut field = Field::new("before選択after");
    field.place_caret(6, false);
    field.place_caret(12, true);
    let selected = field.selected().to_owned();
    let token = field.token();
    send(&mut field, preedit("候補")).unwrap();
    assert_eq!(field.text(), "before選択after");
    assert_eq!(field.selected(), selected);
    assert_eq!(field.token(), token);
    assert_eq!(field.display(), "before候補after");
    assert_eq!(field.copy_selection().as_deref(), Some("選択"));
    send(&mut field, Update::default()).unwrap();
    assert!(field.preedit().is_none());
    assert_eq!(field.selected(), selected);
    send(&mut field, preedit("候補")).unwrap();
    send(
        &mut field,
        Update {
            commit: Some("e\u{301}".into()),
            ..Update::default()
        },
    )
    .unwrap();
    assert_eq!(field.text(), "beforee\u{301}after");
    assert!(field.preedit().is_none());
    assert!(field.undo());
    assert_eq!(field.text(), "before選択after");
    assert_eq!(field.selected(), selected);
    assert!(!field.undo(), "all preedit updates add no history");
    assert!(field.redo());
    assert_eq!(field.text(), "beforee\u{301}after");
}
#[test]
fn edits_focus_sensitive_reveal_and_malformed_batches_cannot_receive_late_input() {
    let mut field = Field::new("aé界");
    let context = field
        .composition_context(CursorRectangle::default())
        .unwrap();
    let old = Transaction {
        target: context.target,
        serial: 4,
        update: Update {
            delete_before: 1,
            commit: Some("bad".into()),
            ..Update::default()
        },
    };
    assert!(field.apply_composition(&context, &old).is_err());
    assert_eq!(field.text(), "aé界");
    send(&mut field, preedit("候補")).unwrap();
    field.set("external");
    assert!(field.preedit().is_none());
    assert!(field.apply_composition(&context, &old).is_err());
    assert_eq!(field.text(), "external");
    send(&mut field, preedit("draft")).unwrap();
    field.set_window_focused(false);
    assert!(field.preedit().is_none());
    let mut secret = Field::secret();
    secret.insert("secret");
    secret.set_secret(false);
    assert!(secret
        .composition_context(CursorRectangle::default())
        .is_none());
}
#[test]
fn cancellation_handle_withdraws_an_inactive_fields_preedit() {
    let mut field = Field::new("saved");
    send(&mut field, preedit("draft")).unwrap();
    let handle = field.composition_cancellation().unwrap();
    handle.cancel();
    assert!(field.preedit().is_none());
    assert_eq!(field.display(), "saved");
}
#[test]
fn empty_commit_deletes_selection_and_policy_refusal_is_atomic() {
    let mut field = Field::new("abc").with_limit(3);
    field.select_all();
    assert!(send(
        &mut field,
        Update {
            commit: Some("longer".into()),
            ..Update::default()
        }
    )
    .is_err());
    assert_eq!(field.text(), "abc");
    assert_eq!(field.selected(), "abc");
    send(
        &mut field,
        Update {
            commit: Some(String::new()),
            ..Update::default()
        },
    )
    .unwrap();
    assert_eq!(field.text(), "");
    assert!(field.undo());
    assert_eq!(field.selected(), "abc");
}

#[test]
fn large_selection_enables_without_surrounding_and_commit_still_replaces_it() {
    let mut field = Field::new("界".repeat(2000));
    field.select_all();
    let context = field
        .composition_context(CursorRectangle::default())
        .unwrap();
    assert!(context.surrounding.is_none());
    send(&mut field, preedit("候補")).unwrap();
    assert_eq!(field.text().len(), 6000);
    send(
        &mut field,
        Update {
            commit: Some("選択".into()),
            ..Update::default()
        },
    )
    .unwrap();
    assert_eq!(field.text(), "選択");
    assert!(field.undo());
    assert_eq!(field.selected().len(), 6000);
}

#[test]
fn ordinary_editing_and_hidden_passwords_keep_extended_graphemes_whole() {
    let mut field = Field::new("ae\u{301}👩\u{200d}💻");
    field.edit(seeddesk_ui::TextFieldEdit::Delete {
        direction: seeddesk_ui::TextDirection::Backward,
        word: false,
    });
    assert_eq!(field.text(), "ae\u{301}");
    field.edit(seeddesk_ui::TextFieldEdit::Delete {
        direction: seeddesk_ui::TextDirection::Backward,
        word: false,
    });
    assert_eq!(field.text(), "a");
    let mut secret = Field::secret();
    secret.insert("e\u{301}👩\u{200d}💻");
    assert_eq!(secret.display().chars().count(), 2);
    assert_eq!(secret.source_offset(crate::text::BULLET.len_utf8()), 3);
    assert_eq!(secret.display_offset(3), crate::text::BULLET.len_utf8());
}
#[test]
fn transient_multiline_layout_reflows_and_scroll_geometry_follows_preedit() {
    use crate::field_input::View;
    use crate::geom::Rect;
    let mut field = Field::default().with_multiline();
    field.set("saved\nline");
    let area = Rect::new(10, 20, 42, 26);
    let rows = crate::text_box::Layout::new(&View {
        field: &field,
        text: &MONO_10,
        area,
        size: 10.0,
    })
    .rows
    .len();
    send(&mut field, preedit("long candidate")).unwrap();
    let view = View {
        field: &field,
        text: &MONO_10,
        area,
        size: 10.0,
    };
    let layout = crate::text_box::Layout::new(&view);
    assert!(layout.rows.len() > rows);
    assert_eq!(field.text(), "saved\nline");
    let rectangle = layout.cursor_rectangle(&view);
    assert!(rectangle.height > 0);
    crate::text_box::scroll(&view, -100.0);
    assert_ne!(view.cursor_rectangle().y, rectangle.y);
    field.cancel_composition();
    assert_eq!(
        crate::text_box::Layout::new(&View {
            field: &field,
            text: &MONO_10,
            area,
            size: 10.0
        })
        .rows
        .len(),
        rows
    );
}

#[test]
fn buffer_pixel_host_registers_scaled_logical_rectangles_without_changing_source() {
    use crate::field_input::Input;
    use crate::geom::Rect;
    let mut host = FieldHost::new(Field::new("é界"), MONO_10, Rect::new(20, 40, 200, 40), 20.0);
    let mut input = Input::new(crate::field_input::Clipboard::default());
    input.focus(&mut host, true);
    input.set_surface_scale(2);
    input.set_surface_offset(3, 4);
    input.poll(&mut host, Instant::now());
    let context = input.composition_context().unwrap();
    assert_eq!(
        context.cursor_rectangle,
        CursorRectangle {
            x: 23,
            y: 25,
            width: 1,
            height: 17
        }
    );
    assert_eq!(context.surrounding.as_ref().unwrap().text, "é界");
}

#[test]
fn large_multiline_preedit_reuses_display_rows_across_redraw_hit_and_geometry() {
    use crate::field_input::{Inks, View};
    use crate::geom::Rect;
    let text = crate::text::Text::new().unwrap();
    let mut field = Field::default().with_multiline();
    field.set("saved line\n".repeat(10_000));
    field.set_window_focused(false);
    let source = field.text().as_ptr();
    send(&mut field, preedit("候補")).unwrap();
    let display = field.layout_text().as_ptr();
    assert!(matches!(field.layout_text(), std::borrow::Cow::Borrowed(_)));
    let area = Rect::new(0, 0, 240, 80);
    let view = View {
        field: &field,
        text: &text,
        area,
        size: 14.0,
    };
    let rows = crate::text_box::Layout::new(&view).rows;
    let mut pixels = vec![0; 240 * 80 * 4];
    let mut canvas = crate::canvas::Canvas::new(&mut pixels, 240, 80, 1);
    let inks = Inks {
        text: crate::text::Ink::solid(0xffffffff),
        selection: crate::text::Ink::solid(0xff335577),
        caret: crate::text::Ink::solid(0xffffffff),
    };
    let now = Instant::now();
    for _ in 0..16 {
        let view = View {
            field: &field,
            text: &text,
            area,
            size: 14.0,
        };
        crate::text_box::paint(&mut canvas, &text, &view, true, inks, now);
        assert_eq!(field.text().as_ptr(), source);
        assert_eq!(field.layout_text().as_ptr(), display);
        assert!(std::sync::Arc::ptr_eq(
            &rows,
            &crate::text_box::Layout::new(&view).rows
        ));
        let rectangle = view.cursor_rectangle();
        assert!(rectangle.height > 0);
        assert!(view.index_at_point(10.0, 10.0) <= field.text().len());
    }
    send(&mut field, preedit("候補")).unwrap();
    assert_eq!(
        field.layout_text().as_ptr(),
        display,
        "unchanged engine update keeps its display view"
    );
    field.cancel_composition();
    assert_eq!(field.layout_text().as_ptr(), source);
}
#[test]
fn local_multiline_navigation_cancels_preedit_before_reading_source_rows() {
    use crate::field_input::{Host, Input};
    use crate::geom::Rect;
    let mut field = Field::default().with_multiline();
    field.set("ab\ncd");
    let mut host = FieldHost::new(field, MONO_10, Rect::new(0, 0, 40, 30), 10.0);
    let mut input = Input::new(crate::field_input::Clipboard::default());
    input.focus(&mut host, true);
    input.poll(&mut host, Instant::now());
    send(&mut host.field, preedit(&"界".repeat(40))).unwrap();
    let view = host.text_field().unwrap();
    assert!(
        crate::text_box::navigation(&view, 0xff52, seeddesk_ui::TextFieldModifiers::default())
            .is_none()
    );
    assert!(input.key(
        &mut host,
        0xff52,
        None,
        seeddesk_ui::TextFieldModifiers::default()
    ));
    assert!(host.field.preedit().is_none());
    assert_eq!(host.field.text(), "ab\ncd");
    assert!(host.field.caret() <= host.field.text().len());
}

#[test]
fn narrow_multiline_rows_keep_combining_emoji_and_flags_on_grapheme_boundaries() {
    use crate::field_input::View;
    use crate::geom::Rect;
    let mut field = Field::default().with_multiline();
    field.set("e\u{301}👩\u{200d}💻🇩🇪".repeat(8));
    let boundaries = seeddesk_ui::text_layout::grapheme_boundaries(field.text());
    let rows = crate::text_box::Layout::new(&View {
        field: &field,
        text: &MONO_10,
        area: Rect::new(0, 0, 15, 40),
        size: 10.0,
    })
    .rows;
    assert!(rows
        .iter()
        .all(|row| boundaries.contains(&row.start) && boundaries.contains(&row.end)));
}

#[test]
fn changed_preedit_replaces_only_its_range_in_one_retained_large_source_view() {
    let mut field = Field::default().with_multiline();
    field.set("saved line\n".repeat(10_000));
    field.place_caret(55_000, false);
    field.place_caret(55_005, true);
    let selected = field.selected().to_owned();
    let source = field.text().as_ptr();
    send(&mut field, preedit("n")).unwrap();
    let display = field.layout_text().as_ptr();
    let capacity = field.composition.as_ref().unwrap().shown.capacity();
    let copies = field.display_source_copies;
    assert_eq!(copies, 1);
    for text in ["ni", "你", "候補", "another candidate", "界"] {
        send(&mut field, preedit(text)).unwrap();
        assert_eq!(field.text().as_ptr(), source);
        assert_eq!(field.layout_text().as_ptr(), display);
        assert_eq!(
            field.composition.as_ref().unwrap().shown.capacity(),
            capacity
        );
        assert_eq!(
            field.display_source_copies, copies,
            "changing preedit copies no committed source again"
        );
        let shown = field.layout_text();
        assert_eq!(&shown[..55_000], &field.text()[..55_000]);
        assert_eq!(&shown[55_000..55_000 + text.len()], text);
        assert_eq!(&shown[55_000 + text.len()..], &field.text()[55_005..]);
        assert_eq!(field.selected(), selected);
    }
    field.cancel_composition();
    assert_eq!(field.layout_text().as_ptr(), source);
    assert_eq!(field.selected(), selected);
}

#[test]
fn changed_candidates_rewrap_only_affected_paragraphs_in_ten_thousand_lines() {
    use crate::field_input::View;
    use crate::geom::Rect;
    let metrics = CountingFixed::new(10);
    let mut field = Field::default().with_multiline();
    field.set("saved line\n".repeat(10_000));
    field.place_caret(55_000, false);
    field.place_caret(55_005, true);
    send(&mut field, preedit("n")).unwrap();
    let layout = |field: &Field| {
        crate::text_box::Layout::new(&View {
            field,
            text: &metrics,
            area: Rect::new(0, 0, 240, 80),
            size: 14.0,
        })
    };
    let before = layout(&field);
    let first = before.rows[0].clone();
    for candidate in ["ni", "你", "候\n補", "a\nb\nc", "界", ""] {
        let work = field.text_box.as_ref().unwrap().layout_work();
        let calls = metrics.calls.get();
        send(&mut field, preedit(candidate)).unwrap();
        let after = layout(&field);
        let now = field.text_box.as_ref().unwrap().layout_work();
        assert!(
            now.0 - work.0 < 64,
            "only affected source paragraphs are examined"
        );
        assert!(
            now.1 - work.1 <= 3,
            "candidate line breaks affect at most three paragraphs"
        );
        assert!(
            metrics.calls.get() - calls < 100,
            "unaffected paragraphs are never measured again"
        );
        assert_eq!(after.rows[0], first);
        assert_eq!(after.rows.last().unwrap().end, field.layout_text().len());
        assert_eq!(field.text().len(), 110_000);
    }
    // Engine updates can coalesce before a redraw, and cancellation still only
    // rewraps the affected paragraphs when restoring the committed selection.
    let work = field.text_box.as_ref().unwrap().layout_work();
    send(&mut field, preedit("longer\ncandidate")).unwrap();
    send(&mut field, preedit("end")).unwrap();
    layout(&field);
    let now = field.text_box.as_ref().unwrap().layout_work();
    assert!(now.0 - work.0 < 64);
    let work = now;
    let rows = layout(&field).rows;
    send(
        &mut field,
        Update {
            preedit: Some(Preedit {
                text: "end".into(),
                cursor_begin: 1,
                cursor_end: 1,
            }),
            ..Update::default()
        },
    )
    .unwrap();
    assert!(std::sync::Arc::ptr_eq(&rows, &layout(&field).rows));
    assert_eq!(field.text_box.as_ref().unwrap().layout_work(), work);
    field.cancel_composition();
    layout(&field);
    let now = field.text_box.as_ref().unwrap().layout_work();
    assert!(now.0 - work.0 < 64);
}

#[test]
fn incremental_preedit_wrap_matches_fresh_layout_across_newline_edits() {
    use crate::field_input::View;
    use crate::geom::Rect;
    let source = "aé first\nmiddle line\nlast\n";
    for (start, end) in [(0, 0), (10, 12), (4, 23), (source.len(), source.len())] {
        let mut field = Field::default().with_multiline();
        field.set(source);
        field.place_caret(start, false);
        field.place_caret(end, true);
        let layout = |field: &Field| {
            crate::text_box::Layout::new(&View {
                field,
                text: &MONO_10,
                area: Rect::new(0, 0, 55, 60),
                size: 10.0,
            })
            .rows
        };
        layout(&field);
        for candidate in ["候補", "n\nnext", "\n", "", "e\u{301}"] {
            send(&mut field, preedit(candidate)).unwrap();
            let mut fresh = Field::default().with_multiline();
            fresh.set(source);
            fresh.place_caret(start, false);
            fresh.place_caret(end, true);
            send(&mut fresh, preedit(candidate)).unwrap();
            assert_eq!(layout(&field), layout(&fresh));
        }
        field.cancel_composition();
        let mut fresh = Field::default().with_multiline();
        fresh.set(source);
        assert_eq!(layout(&field), layout(&fresh));
    }
}

#[test]
fn standalone_field_applies_completed_transaction_before_local_key_cancellation() {
    use crate::field_input::Input;
    use crate::geom::Rect;
    let mut host = FieldHost::new(Field::new("saved"), MONO_10, Rect::new(0, 0, 200, 20), 10.0);
    let mut input = Input::new(crate::field_input::Clipboard::default());
    input.focus(&mut host, true);
    input.poll(&mut host, Instant::now());
    let target = input.composition_context().unwrap().target;
    assert!(input.receive_composition(Transaction {
        target,
        serial: 1,
        update: Update {
            commit: Some("界".into()),
            ..Update::default()
        }
    }));
    assert!(input.key(
        &mut host,
        b'x' as u32,
        Some("x"),
        seeddesk_ui::TextFieldModifiers::default()
    ));
    assert_eq!(host.field.text(), "saved界x");
    assert_eq!(
        host.changed, 2,
        "each committed edit reaches Host exactly once"
    );
    let target = input.composition_context().unwrap().target;
    input.receive_composition(Transaction {
        target,
        serial: 2,
        update: Update {
            commit: Some("é".into()),
            ..Update::default()
        },
    });
    assert!(!input.key(
        &mut host,
        0xff0d,
        None,
        seeddesk_ui::TextFieldModifiers::default()
    ));
    assert_eq!(host.field.text(), "saved界xé");
    assert_eq!(host.changed, 3);
}

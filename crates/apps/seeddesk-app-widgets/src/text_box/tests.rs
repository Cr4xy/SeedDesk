use super::*;
use crate::test_harness::{CountingText, FieldHost, MOD_CTRL, MOD_PLAIN, MOD_SHIFT, MONO_8_16};
use crate::{
    field::Field,
    field_input::{Host, Input},
    text::Ink,
};
fn field(text: &str) -> Field {
    let mut field = Field::default().with_multiline();
    field.set(text);
    field.place_caret(0, false);
    field
}
fn window(text: &str) -> FieldHost {
    FieldHost::new(field(text), MONO_8_16, Rect::new(10, 10, 98, 48), 14.0)
}
#[test]
fn wrapping_preserves_unicode_spaces_empty_paragraphs_and_a_final_break() {
    let mut host = window("one two three\n\nä🙂bc\n");
    host.area.width = 66; // 52 pixels of words, six fixed-width characters.
    let layout = Layout::new(&host.text_field().unwrap());
    let lines: Vec<_> = layout
        .rows
        .iter()
        .map(|r| &host.field.text()[r.clone()])
        .collect();
    assert_eq!(lines, ["one ", "two ", "three", "", "ä🙂bc", ""]);
    for r in layout.rows.iter() {
        assert!(host.field.text().is_char_boundary(r.start));
        assert!(host.field.text().is_char_boundary(r.end));
    }
    let narrow = FieldHost {
        area: Rect::new(0, 0, 1, 1),
        ..window("🙂ä")
    };
    assert_eq!(
        Layout::new(&narrow.text_field().unwrap()).rows.as_ref(),
        &[0..4, 4..6]
    );
}
#[test]
fn pointer_selection_spans_lines_and_copies_the_actual_breaks() {
    let mut host = window("äbc\n🙂ef\nlast");
    let mut input = Input::new(Default::default());
    input.focus(&mut host, true);
    let now = Instant::now();
    assert!(input.press_at(&mut host, 18.0, 12.0, false, now));
    assert!(input.motion_at(&mut host, 26.0, 28.0));
    assert_eq!(host.field.selected(), "bc\n🙂e");
    assert_eq!(host.field.copy_selection().as_deref(), Some("bc\n🙂e"));
    input.release(&mut host);
    assert!(!input.motion_at(&mut host, 50.0, 30.0));
}
#[test]
fn vertical_keys_keep_the_column_across_a_short_line_and_extend_selection() {
    let mut host = window("abcd\nx\nä🙂bc");
    host.field.place_caret(3, false);
    let mut input = Input::new(Default::default());
    assert!(input.key(&mut host, 0xff54, None, MOD_PLAIN));
    assert_eq!(host.field.caret(), 6);
    assert!(input.key(&mut host, 0xff54, None, MOD_SHIFT));
    assert_eq!(host.field.caret(), 14);
    assert_eq!(host.field.selected(), "\nä🙂b");
    assert!(input.key(&mut host, 0xff50, None, MOD_PLAIN));
    assert_eq!(host.field.caret(), 7);
    assert!(input.key(&mut host, 0xff57, None, MOD_PLAIN));
    assert_eq!(host.field.caret(), host.field.text().len());
    input.key(&mut host, 0xff50, None, MOD_CTRL);
    assert_eq!(host.field.caret(), 0);
    assert!(input.key(&mut host, 0xff56, None, MOD_PLAIN));
    assert_eq!(host.field.caret(), 7);
}
#[test]
fn edits_use_shared_history_and_the_character_limit_including_breaks() {
    let mut host = window("ä🙂");
    host.field = host.field.with_limit(5);
    let mut input = Input::new(Default::default());
    input.focus(&mut host, true);
    input.key(&mut host, 0xff0d, None, MOD_PLAIN);
    input.key(&mut host, 0, Some("bcdef"), MOD_PLAIN);
    assert_eq!(host.field.text(), "ä🙂\nbc");
    assert_eq!(host.changed, 2);
    input.key(&mut host, 0x7a, None, MOD_CTRL);
    assert_eq!(host.field.text(), "ä🙂\n");
    input.key(&mut host, 0x7a, None, MOD_CTRL);
    assert_eq!(host.field.text(), "ä🙂");
    input.key(&mut host, 0x79, None, MOD_CTRL);
    assert_eq!(host.field.text(), "ä🙂\n");
}
#[test]
fn scrolling_stays_away_from_the_caret_until_an_edit_and_reflows_after_resize() {
    let mut host = window("first\nsecond\nthird\nfourth\nfifth\nsixth");
    let mut input = Input::new(Default::default());
    assert!(input.scroll(&mut host, 20.0, 20.0, 1000.0));
    assert_eq!(Layout::new(&host.text_field().unwrap()).offset, 48);
    assert_eq!(Layout::new(&host.text_field().unwrap()).offset, 48);
    assert!(!input.scroll(&mut host, 0.0, 0.0, -1000.0));
    input.key(&mut host, 0xff50, None, MOD_PLAIN);
    assert_eq!(Layout::new(&host.text_field().unwrap()).offset, 0);
    host.field.place_caret(host.field.text().len(), false);
    assert_eq!(Layout::new(&host.text_field().unwrap()).offset, 48);
    host.area.height = 160;
    assert_eq!(Layout::new(&host.text_field().unwrap()).offset, 0);
}
#[test]
fn thumb_drag_and_focus_loss_release_the_same_shared_scrollbar() {
    let mut host = window("a\nb\nc\nd\ne\nf\ng\nh\ni\nj");
    let mut input = Input::new(Default::default());
    input.focus(&mut host, true);
    let bar = Layout::new(&host.text_field().unwrap()).scrollbar;
    let x = f64::from(bar.thumb.x + 1);
    let y = f64::from(bar.thumb.y + 1);
    input.press_at(&mut host, x, y, false, Instant::now());
    input.poll(&mut host, Instant::now());
    assert!(input.motion_at(&mut host, x, 1000.0));
    assert_eq!(Layout::new(&host.text_field().unwrap()).offset, 112);
    input.focus(&mut host, false);
    assert!(!input.motion_at(&mut host, x, y));
}
#[test]
fn secret_fields_never_reveal_text_through_multiline_painting() {
    assert!(!Field::secret().with_multiline().is_multiline());
    assert!(!Field::secret().with_wrapping().is_multiline());
    let mut field = field("private");
    field.set_secret(true);
    assert!(!field.is_multiline());
    assert_eq!(field.inventory_value(), None);
}
#[test]
fn painting_clips_selected_wrapped_lines_and_reports_shared_sources() {
    let text = Text::new().unwrap();
    let mut field = field("first line\nsecond line\nthird line");
    field.select_all();
    let area = Rect::new(10, 10, 90, 40);
    let view = View {
        field: &field,
        text: &text,
        area,
        size: 14.0,
    };
    let mut bytes = vec![0u8; 120 * 70 * 4];
    let mut canvas = Canvas::new(&mut bytes, 120, 70, 1);
    canvas.clear(0xff112233);
    paint(
        &mut canvas,
        &text,
        &view,
        true,
        Inks {
            text: Ink::solid(0xffffffff),
            selection: Ink::solid(0xff334455),
            caret: Ink::solid(0xffffffff),
        },
        Instant::now(),
    );
    for y in 0..70 {
        for x in 0..120 {
            if !area.holds(f64::from(x), f64::from(y)) {
                assert_eq!(canvas.pixel(x, y), 0xff112233);
            }
        }
    }
    let mut nodes = Hierarchy::new();
    inspect(&view, &mut nodes, 20.0, 20.0);
    let answer = nodes.finish(20.0, 20.0).expect("the text box answers");
    let json = serde_json::to_string(&answer).unwrap();
    assert!(json.contains("text_box.rs"));
    assert!(json.contains("Multi-line text"));
}

#[test]
fn end_at_a_soft_wrap_stays_on_that_row_and_home_returns_to_its_start() {
    let mut host = window("abcdefghijklmno");
    host.area.width = 66;
    let mut input = Input::new(Default::default());
    input.focus(&mut host, true);
    let plain = TextFieldModifiers::default();
    input.key(&mut host, 0xff57, None, plain);
    assert_eq!(host.field.caret(), 6);
    input.key(&mut host, 0xff57, None, plain);
    assert_eq!(host.field.caret(), 6);
    input.key(&mut host, 0xff50, None, plain);
    assert_eq!(host.field.caret(), 0);
}

fn candidate(field: &mut Field, text: &str, cursor: i32) {
    use seeddesk_ui::composition::*;
    let context = field
        .composition_context(CursorRectangle::default())
        .unwrap();
    field
        .apply_composition(
            &context,
            &Transaction {
                target: context.target,
                serial: 1,
                update: Update {
                    preedit: Some(Preedit {
                        text: text.into(),
                        cursor_begin: cursor,
                        cursor_end: cursor,
                    }),
                    ..Update::default()
                },
            },
        )
        .unwrap();
}

#[test]
fn native_wrapped_rows_keep_embedding_context_for_hits_carets_and_paint() {
    let text = Text::new().unwrap();
    let source = "prefix \u{202b}abc אבג def 123 דהו ghi 456 זחט jkl\u{202c}";
    let field = field(source);
    let area = Rect::new(19, 17, 112, 350);
    let view = View {
        field: &field,
        text: &text,
        area,
        size: 18.0,
    };
    let layout = Layout::new(&view);
    let analysis =
        text.layout_paragraph(Arc::from(source), seeddesk_ui::text_layout::Direction::Auto);
    let mut differs = false;
    for (row, range) in layout.rows.iter().enumerate() {
        let geometry = layout.row_geometry(&view, row);
        let line = geometry.line.as_ref().unwrap();
        let expected = text
            .layout_paragraph_line(&analysis, range.clone(), view.size, None)
            .unwrap();
        assert_eq!(line.as_ref(), expected.as_ref());
        assert_eq!(line.source_len, source.len());
        assert!(line
            .carets
            .iter()
            .all(|stop| range.start <= stop.caret.byte && stop.caret.byte <= range.end));
        differs |= line.clusters.iter().map(|c| c.level).collect::<Vec<_>>()
            != text
                .layout_line(&source[range.clone()], view.size)
                .clusters
                .iter()
                .map(|c| c.level)
                .collect::<Vec<_>>();
        for x in 0..line.width.ceil() as i32 {
            let y = f64::from(layout.content.y + row as i32 * layout.line_height + 1);
            let got = layout.caret_at(&view, f64::from(layout.content.x + x), y);
            assert_eq!(got, expected.hit_test(x as f32));
        }
        for stop in &line.carets {
            assert_eq!(geometry.caret_x(&view, stop.caret), stop.x.round() as i32);
        }
    }
    assert!(
        differs,
        "fixture includes embedding context that substring Auto loses"
    );
    let mut actual = vec![0; 180 * 400 * 4];
    let mut expected = actual.clone();
    let inks = Inks {
        text: Ink::solid(0xffffffff),
        selection: Ink::solid(0xff123456),
        caret: Ink::solid(0xffffffff),
    };
    paint(
        &mut Canvas::new(&mut actual, 180, 400, 1),
        &text,
        &view,
        false,
        inks,
        Instant::now(),
    );
    let mut canvas = Canvas::new(&mut expected, 180, 400, 1);
    canvas.clipped(layout.content, |canvas| {
        for (row, range) in layout.rows.iter().enumerate() {
            let line = text
                .layout_paragraph_line(&analysis, range.clone(), view.size, None)
                .unwrap();
            let row_area = Rect::new(
                layout.content.x,
                layout.content.y + row as i32 * layout.line_height,
                layout.content.width,
                layout.line_height,
            );
            text.draw_layout(
                canvas,
                (
                    f64::from(layout.content.x),
                    f64::from(text.centred_baseline(row_area, view.size)),
                ),
                &line,
                view.size,
                inks.text,
            );
        }
    });
    assert_eq!(
        actual, expected,
        "native TextBox uses the shared layout painter"
    );
}

#[test]
fn native_candidate_reflow_reuses_unchanged_paragraph_and_row_arcs() {
    let text = Text::new().unwrap();
    let mut field = field("first paragraph\ntail אבג text\nlast paragraph");
    field.place_caret(2, false);
    let area = Rect::new(23, 31, 240, 180);
    let lay = |field: &Field| {
        Layout::new(&View {
            field,
            text: &text,
            area,
            size: 16.0,
        })
    };
    let first = lay(&field);
    let tail_row = first.rows.iter().position(|r| r.start == 16).unwrap();
    let tail = first.row_geometry(
        &View {
            field: &field,
            text: &text,
            area,
            size: 16.0,
        },
        tail_row,
    );
    let before = field.text_box.as_ref().unwrap().layout_work();
    for value in ["n", "ni", "候\n補", "候補"] {
        candidate(&mut field, value, value.len() as i32);
        let layout = lay(&field);
        let start = field.layout_text().find("tail").unwrap();
        let row = layout.rows.iter().position(|r| r.start == start).unwrap();
        let view = View {
            field: &field,
            text: &text,
            area,
            size: 16.0,
        };
        let after = layout.row_geometry(&view, row);
        assert!(Arc::ptr_eq(&tail.analysis, &after.analysis));
        assert!(Arc::ptr_eq(
            tail.line.as_ref().unwrap(),
            after.line.as_ref().unwrap()
        ));
        let cursor = layout.cursor_rectangle(&view);
        let caret_row = caret_row(&view, &layout.rows);
        let geometry = layout.row_geometry(&view, caret_row);
        assert_eq!(
            cursor.x,
            layout.content.x
                + geometry
                    .line
                    .as_ref()
                    .unwrap()
                    .caret_x(Caret {
                        byte: field.layout_caret() - geometry.base,
                        affinity: field.affinity()
                    })
                    .unwrap()
                    .round() as i32
        );
        assert_eq!(
            cursor.y,
            layout.content.y + caret_row as i32 * layout.line_height - layout.offset
        );
    }
    let work = field.text_box.as_ref().unwrap().layout_work();
    assert!(
        work.0 - before.0 < 100,
        "only candidate paragraphs are analyzed"
    );
    let view = View {
        field: &field,
        text: &text,
        area,
        size: 16.0,
    };
    let layout = lay(&field);
    let row = caret_row(&view, &layout.rows);
    let old = layout.row_geometry(&view, row).line.unwrap();
    candidate(&mut field, "候補", 0);
    let view = View {
        field: &field,
        text: &text,
        area,
        size: 16.0,
    };
    let next = lay(&field);
    assert!(Arc::ptr_eq(&layout.rows, &next.rows));
    assert!(Arc::ptr_eq(
        &old,
        &next.row_geometry(&view, row).line.unwrap()
    ));
    assert_eq!(field.text_box.as_ref().unwrap().layout_work(), work);
    assert_eq!(
        field.text(),
        "first paragraph\ntail אבג text\nlast paragraph"
    );
}

#[test]
fn native_multiline_navigation_uses_row_visual_stops_and_affinity() {
    let text = Text::new().unwrap();
    let mut field = field("prefix \u{2067}אבג abc דהו def\u{2069} trailing\nnext אבג row");
    let area = Rect::new(23, 31, 130, 180);
    let view = View {
        field: &field,
        text: &text,
        area,
        size: 18.0,
    };
    let layout = Layout::new(&view);
    let row = 1;
    let geometry = layout.row_geometry(&view, row);
    let line = geometry.line.unwrap();
    let stop = line.carets[line.carets.len() / 2].caret;
    field.place_visual_caret(stop, false);
    field
        .text_box
        .as_ref()
        .unwrap()
        .row_hint
        .set(Some((stop.byte, row)));
    let view = View {
        field: &field,
        text: &text,
        area,
        size: 18.0,
    };
    let got = navigation(&view, 0xff53, TextFieldModifiers::default()).unwrap();
    assert_eq!(got, line.visual_move(stop, true));
    let start = navigation(&view, 0xff50, TextFieldModifiers::default()).unwrap();
    assert_eq!(start, line.hit_test(0.0));
    let end = navigation(&view, 0xff57, TextFieldModifiers::default()).unwrap();
    assert_eq!(end, line.hit_test(line.width));
}

#[test]
fn native_bidi_selection_keeps_disjoint_rectangles_in_shifted_paragraph_bytes() {
    let text = Text::new().unwrap();
    let field = field("earlier\nabc אבג def");
    let view = View {
        field: &field,
        text: &text,
        area: Rect::new(37, 29, 240, 90),
        size: 20.0,
    };
    let layout = Layout::new(&view);
    let geometry = layout.row_geometry(&view, 1);
    let selection = geometry.base..geometry.base + "abc א".len();
    let rectangles = geometry.selection(&view, selection.clone());
    assert_eq!(
        rectangles.len(),
        2,
        "a logical selection crosses nonadjacent bidi extents"
    );
    assert_eq!(
        rectangles,
        geometry
            .line
            .as_ref()
            .unwrap()
            .selection_rectangles(0.."abc א".len())
    );
    assert!(rectangles[0].x + rectangles[0].width < rectangles[1].x);
}

#[test]
fn native_repeated_paint_hit_and_cursor_use_cached_geometry_with_bounded_retention() {
    let text = Text::new().unwrap();
    let metrics = CountingText::new(&text);
    let field = field(&"abc אבג text\n".repeat(150));
    let view = View {
        field: &field,
        text: &metrics,
        area: Rect::new(19, 21, 240, 80),
        size: 16.0,
    };
    let mut bytes = vec![0; 300 * 110 * 4];
    let inks = Inks {
        text: Ink::solid(0xffffffff),
        selection: Ink::solid(0xff123456),
        caret: Ink::solid(0xffffffff),
    };
    paint(
        &mut Canvas::new(&mut bytes, 300, 110, 1),
        &text,
        &view,
        true,
        inks,
        Instant::now(),
    );
    let calls = metrics.calls.get();
    let work = field.text_box.as_ref().unwrap().layout_work();
    for _ in 0..10 {
        let layout = Layout::new(&view);
        layout.caret_at(&view, 25.0, 24.0);
        layout.cursor_rectangle(&view);
        paint(
            &mut Canvas::new(&mut bytes, 300, 110, 1),
            &text,
            &view,
            true,
            inks,
            Instant::now(),
        );
    }
    assert_eq!(
        metrics.calls.get(),
        calls,
        "unchanged viewport never shapes another row"
    );
    assert_eq!(field.text_box.as_ref().unwrap().layout_work(), work);
    let layout = Layout::new(&view);
    for row in 0..layout.rows.len() {
        layout.row_geometry(&view, row);
    }
    let cache = field.text_box.as_ref().unwrap().cache.borrow();
    let cache = cache.as_ref().unwrap();
    assert!(cache.shaped.len() <= MAX_SHAPED_ROWS);
    assert!(cache.shaped_bytes <= MAX_SHAPED_BYTES);
}

#[test]
fn oversized_active_native_row_is_retained_across_paint_hit_and_cursor() {
    let text = Text::new().unwrap();
    let metrics = CountingText::new(&text);
    let field = field(&"a".repeat(20_000));
    let view = View {
        field: &field,
        text: &metrics,
        area: Rect::new(19, 21, 1_000_000, 80),
        size: 16.0,
    };
    let layout = Layout::new(&view);
    assert_eq!(layout.rows.len(), 1);
    let first = layout.row_geometry(&view, 0).line.unwrap();
    {
        let cache = field.text_box.as_ref().unwrap().cache.borrow();
        let cache = cache.as_ref().unwrap();
        assert!(
            cache.active[0].bytes > MAX_SHAPED_BYTES,
            "actual row exceeds the historical cache limit"
        );
        assert!(cache.shaped.is_empty());
    }
    let calls = metrics.calls.get();
    let mut bytes = vec![0; 140 * 110 * 4];
    let inks = Inks {
        text: Ink::solid(0xffffffff),
        selection: Ink::solid(0xff123456),
        caret: Ink::solid(0xffffffff),
    };
    for _ in 0..3 {
        let layout = Layout::new(&view);
        layout.caret_at(&view, 25.0, 24.0);
        layout.cursor_rectangle(&view);
        assert!(Arc::ptr_eq(
            &first,
            &layout.row_geometry(&view, 0).line.unwrap()
        ));
        paint(
            &mut Canvas::new(&mut bytes, 140, 110, 1),
            &text,
            &view,
            true,
            inks,
            Instant::now(),
        );
    }
    assert_eq!(
        metrics.calls.get(),
        calls,
        "oversized active row never repeats full shaping"
    );
}

#[test]
fn field_source_normalizes_crlf_and_retains_unicode_hard_separators() {
    let field = field("one\r\ntwo\u{2028}three\u{2029}four\n");
    assert_eq!(field.text(), "one\ntwo\u{2028}three\u{2029}four\n");
    let text = Text::new().unwrap();
    let view = View {
        field: &field,
        text: &text,
        area: Rect::new(0, 0, 500, 160),
        size: 16.0,
    };
    let layout = Layout::new(&view);
    let rows = layout
        .rows
        .iter()
        .map(|r| &field.text()[r.clone()])
        .collect::<Vec<_>>();
    assert_eq!(rows, ["one", "two", "three", "four", ""]);
    for row in 0..layout.rows.len() {
        assert!(layout.row_geometry(&view, row).line.is_some());
    }
}

#[test]
fn native_selection_arrows_collapse_at_selected_visual_edges() {
    let text = Text::new().unwrap();
    let mut field = field("earlier\nabc אבג def");
    let start = 8 + "abc ".len();
    let end = start + "אב".len();
    field.place_caret(start, false);
    field.place_caret(end, true);
    let view = View {
        field: &field,
        text: &text,
        area: Rect::new(27, 33, 320, 120),
        size: 18.0,
    };
    let layout = Layout::new(&view);
    let line = layout.row_geometry(&view, 1).line.unwrap();
    for (key, right) in [(0xff51, false), (0xff53, true)] {
        let expected = line.selection_edge(start - 8..end - 8, right).unwrap();
        let got = navigation(&view, key, TextFieldModifiers::default()).unwrap();
        assert_eq!(
            got,
            Caret {
                byte: expected.byte + 8,
                ..expected
            }
        );
    }
    assert_eq!(
        navigation(&view, 0xff51, TextFieldModifiers::default())
            .unwrap()
            .byte,
        end,
        "RTL selection's left edge is its logical end"
    );
}

#[test]
fn selection_of_a_hard_separator_collapses_to_its_actual_source_edges() {
    let mut host = window("first\nsecond");
    let mut input = Input::new(Default::default());
    input.focus(&mut host, true);
    for (key, expected) in [(0xff51, 5), (0xff53, 6)] {
        host.field.place_caret(5, false);
        host.field.place_caret(6, true);
        input.key(&mut host, key, None, TextFieldModifiers::default());
        assert_eq!(host.field.caret(), expected);
        assert!(!host.field.has_selection());
    }
}

#[test]
fn transient_crlf_is_one_break_and_line_separator_keeps_isolate_context() {
    let text = Text::new().unwrap();
    let mut field = field("start tail");
    field.place_caret(6, false);
    let value = "\u{2067}אבג\u{2028}abc\u{2069}\r\nend";
    candidate(&mut field, value, value.len() as i32);
    let view = View {
        field: &field,
        text: &text,
        area: Rect::new(19, 21, 300, 180),
        size: 16.0,
    };
    let layout = Layout::new(&view);
    assert_eq!(
        layout.rows.len(),
        3,
        "CRLF produces one break without an extra empty row"
    );
    let first = layout.row_geometry(&view, 0);
    let second = layout.row_geometry(&view, 1);
    let third = layout.row_geometry(&view, 2);
    assert!(
        Arc::ptr_eq(&first.analysis, &second.analysis),
        "U2028 stays within retained bidi paragraph"
    );
    assert!(
        !Arc::ptr_eq(&second.analysis, &third.analysis),
        "CRLF starts another paragraph"
    );
    let line = second.line.as_ref().unwrap();
    assert_eq!(
        line.as_ref(),
        text.layout_paragraph_line(&second.analysis, second.range.clone(), view.size, None)
            .unwrap()
            .as_ref()
    );
    assert_eq!(field.text(), "start tail");
}

#[test]
fn rtl_selection_across_a_separator_extends_only_into_blank_row_space() {
    let text = Text::new().unwrap();
    let mut field = field("אבג דהו\nsecond");
    let start = "אבג ".len();
    field.place_caret(start, false);
    field.place_caret("אבג דהו\n".len(), true);
    let view = View {
        field: &field,
        text: &text,
        area: Rect::new(23, 31, 240, 100),
        size: 20.0,
    };
    let layout = Layout::new(&view);
    let geometry = layout.row_geometry(&view, 0);
    let line = geometry.line.as_ref().unwrap();
    let unselected = line.selection_rectangles(0.."אבג".len());
    let selected = line.selection_rectangles(start.."אבג דהו".len());
    assert!(!unselected.is_empty() && !selected.is_empty());
    let mut bytes = vec![0; 300 * 150 * 4];
    paint(
        &mut Canvas::new(&mut bytes, 300, 150, 1),
        &text,
        &view,
        true,
        Inks {
            text: Ink {
                colour: 0xffffffff,
                alpha: 0.0,
            },
            selection: Ink::solid(0xff123456),
            caret: Ink {
                colour: 0xffffffff,
                alpha: 0.0,
            },
        },
        Instant::now(),
    );
    let pixel = |x: i32| {
        let at = ((layout.content.y + 1) * 300 + x) as usize * 4;
        u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap())
    };
    for rect in unselected {
        let x = layout.content.x + (rect.x + rect.width / 2.0).round() as i32;
        assert_eq!(
            pixel(x),
            0,
            "newline selection leaves unselected RTL clusters alone"
        );
    }
    for rect in selected {
        let x = layout.content.x + (rect.x + rect.width / 2.0).round() as i32;
        assert_eq!(pixel(x), 0xff123456);
    }
    assert_eq!(
        pixel(layout.content.x + line.width.ceil() as i32 + 3),
        0xff123456
    );
}

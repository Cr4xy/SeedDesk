use super::super::support::wrap_offsets;
use super::super::*;
use crate::tests_prelude::*;

/// Tall drafts scroll while preserving wheel position, clamp on shrink so the field is never blank,
/// and keep the caret line visible.
#[test]
fn a_draft_too_tall_for_the_message_field_scrolls_and_keeps_its_caret_on_screen() {
    let ten = [1; 10];
    assert_eq!(message_field_first_line(0, &ten, 4), 0);
    assert_eq!(message_field_first_line(6, &ten, 4), 6);
    assert_eq!(message_field_first_line(99, &ten, 4), 6);
    // A draft that fits shows all of it, whatever a longer one left behind.
    assert_eq!(message_field_first_line(6, &[1; 3], 4), 0);
    assert_eq!(message_field_first_line(6, &[], 1), 0);
    // The caret pulls the field to itself only from outside the rows it
    // shows; inside them nothing moves under the writer.
    assert_eq!(message_field_revealing_line(3, &ten, 4, 3), 3);
    assert_eq!(message_field_revealing_line(3, &ten, 4, 6), 3);
    assert_eq!(message_field_revealing_line(3, &ten, 4, 7), 4);
    assert_eq!(message_field_revealing_line(3, &ten, 4, 2), 2);
    assert_eq!(message_field_revealing_line(99, &ten, 4, 0), 0);
    for caret in 0..10 {
        let first = message_field_revealing_line(4, &ten, 4, caret);
        assert!(
            (first..first + 4).contains(&caret),
            "the caret must stand on one of the rows the field shows"
        );
        assert!(first <= 6, "and never below the end of the draft");
    }
}

#[test]
fn revealing_the_end_of_a_large_paste_inspects_each_line_at_most_twice() {
    let lines = 64 * 1024;
    let mut inspected = 0;
    let first = message_field_revealing_line_from(0, lines - 1, 4, |_| {
        inspected += 1;
        1
    });

    assert_eq!(first, lines - 4);
    assert!(
        inspected <= lines * 2,
        "revealing the caret inspected {inspected} rows for {lines} lines"
    );
}

#[test]
fn wrapping_a_large_draft_measures_each_distinct_character_once() {
    let font = test_font();
    let text = "alpha beta ".repeat(48 * 1024);
    assert!(
        text.len() >= 500 * 1024,
        "the fixture models the reported paste"
    );
    let distinct = text
        .chars()
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let advance = DraftLayoutAdvance::new(&font, &[]);

    let lines = wrap_offsets(&text, 320.0, |character| advance.width(character));

    assert!(lines.len() > 1_000, "the fixture must exercise many wraps");
    assert_eq!(advance.measured_characters(), distinct);
}

#[test]
fn a_draft_carrying_a_picture_scrolls_by_the_rows_the_picture_takes() {
    let mixed = [1, 1, PICTURE_ROWS, 1];
    assert_eq!(message_field_rows(&mixed), INPUT_MAX_ROWS);
    assert_eq!(message_field_first_line(99, &mixed, 4), 2);
    assert_eq!(message_field_first_line(1, &mixed, 4), 1);
    // Reaching the picture's line pulls the field far enough down for
    // every row of the picture to be on screen, not just its first.
    assert_eq!(message_field_revealing_line(0, &mixed, 4, 2), 1);
    assert_eq!(message_field_revealing_line(0, &mixed, 4, 3), 2);
    assert_eq!(message_field_revealing_line(0, &mixed, 4, 1), 0);
    assert_eq!(rows_above(&mixed, 1, 3), 1 + PICTURE_ROWS);
    for row in 0..PICTURE_ROWS {
        assert_eq!(line_at_row(&mixed, 2, row), 2);
    }
    assert_eq!(line_at_row(&mixed, 2, PICTURE_ROWS), 3);
    assert_eq!(line_at_row(&mixed, 0, 0), 0);
    assert_eq!(line_at_row(&mixed, 0, 99), 3, "past the draft is its end");
}

/// A press lands on the character it is drawn on, whichever row of the
/// field that is, and a drag leaving the field keeps sweeping along the
/// edge it left by.
#[test]
fn a_press_in_the_message_field_lands_on_the_row_it_was_drawn_on() {
    let ten = |_: char| 10.0;
    let text = "one\ntwo\nsix\nten";
    let lines = vec![0..3, 4..7, 8..11, 12..15];
    let byte = |x: f32, y: i32, first: usize| {
        message_field_byte(text, &lines, &[1; 4], first, 2, x, y, ten)
    };
    assert_eq!(byte(0.0, 0, 0), 0);
    assert_eq!(byte(14.0, 0, 0), 1);
    assert_eq!(byte(99.0, 0, 0), 3, "past the end of a line is its end");
    assert_eq!(byte(14.0, input_line_height(), 0), 5);
    assert_eq!(byte(14.0, 0, 2), 9);
    assert_eq!(byte(14.0, input_line_height(), 2), 13);
    // Above and below the field are its first and last visible rows.
    assert_eq!(byte(14.0, -400, 2), 9);
    assert_eq!(byte(14.0, 400, 2), 13);
    // A row scrolled past the end of a shrinking draft is its last line.
    assert_eq!(byte(0.0, input_line_height(), 3), 12);
    let empty = wrap_offsets("", 100.0, ten);
    assert_eq!(message_field_byte("", &empty, &[1], 0, 1, 40.0, 0, ten), 0);
}

/// The rows a dragged field stands at: what the draft asks for, never fewer
/// than the person dragged it to, and never more than the window has room
/// for, past which the draft scrolls inside it.
#[test]
fn a_dragged_message_field_keeps_its_floor_and_grows_past_it_with_the_draft() {
    let height = 900;
    let room = message_field_room(
        crate::DEFAULT_SIDEBAR_WIDTH,
        crate::INITIAL_WIDTH,
        height,
        false,
    );
    assert!(
        room > 8,
        "a tall window has room for a field much larger than the draft"
    );
    assert_eq!(
        message_field_rows_for_height(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            &[1],
            1,
            height,
            false
        ),
        1
    );
    assert_eq!(
        message_field_rows_for_height(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            &[1; 3],
            1,
            height,
            false
        ),
        3
    );
    assert_eq!(
        message_field_rows_for_height(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            &[1; 10],
            1,
            height,
            false
        ),
        INPUT_MAX_ROWS
    );
    assert_eq!(
        message_field_rows_for_height(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            &[],
            8,
            height,
            false
        ),
        8
    );
    assert_eq!(
        message_field_rows_for_height(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            &[1; 3],
            8,
            height,
            false
        ),
        8
    );
    assert_eq!(
        message_field_rows_for_height(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            &[1; 30],
            8,
            height,
            false
        ),
        8
    );
    assert_eq!(
        message_field_rows_for_height(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            &[1; 3],
            2,
            height,
            false
        ),
        3
    );
    assert_eq!(
        message_field_rows_for_height(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            &[1],
            i32::MAX,
            height,
            false
        ),
        room
    );
    assert_eq!(
        message_field_rows_for_height(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            &[1],
            i32::MAX,
            height,
            true
        ),
        message_field_room(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            height,
            true
        )
    );
    assert!(
        message_field_room(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            height,
            true
        ) < room
    );
}

#[test]
fn the_message_field_room_is_the_last_row_that_leaves_the_transcript_its_row() {
    let reserved = content_top() + seeddesk_ui::appearance::metric(40) + 8;
    for mixed in [false, true] {
        let bottom = |height: i32, rows: i32| {
            if mixed {
                handover_row_top(height, rows)
            } else {
                message_field_top(height, rows)
            }
        };
        for height in 0..=1600 {
            let room = message_field_room(
                crate::DEFAULT_SIDEBAR_WIDTH,
                crate::INITIAL_WIDTH,
                height,
                mixed,
            );
            assert!(room >= 1, "every window shows one row of field");
            if room > 1 {
                assert!(
                    bottom(height, room) - TRANSCRIPT_BOTTOM_GAP >= reserved,
                    "{room} rows at {height} pixels (mixed: {mixed}) take the transcript's row"
                );
            }
            assert!(
                bottom(height, room + 1) - TRANSCRIPT_BOTTOM_GAP < reserved,
                "{} rows at {height} pixels (mixed: {mixed}) would still leave the row",
                room + 1
            );
        }
    }
}

/// A drag holds the edge by the grip it took, asks for the rows whose top
/// stands nearest the pointer, and keeps nothing it never showed.
#[test]
fn a_drag_on_the_field_edge_asks_for_the_rows_nearest_the_pointer() {
    let height = 900;
    let grab = 3.0;
    let at = |rows: i32| f64::from(message_field_top(height, rows)) + grab;
    for rows in 1..=8 {
        assert_eq!(
            dragged_message_field_rows(
                crate::DEFAULT_SIDEBAR_WIDTH,
                crate::INITIAL_WIDTH,
                grab,
                at(rows),
                height,
                false
            ),
            Some(rows),
            "a pointer on the edge of {rows} rows asks for {rows} rows"
        );
        let slack = f64::from(input_line_height()) / 2.0 - 1.0;
        assert_eq!(
            dragged_message_field_rows(
                crate::DEFAULT_SIDEBAR_WIDTH,
                crate::INITIAL_WIDTH,
                grab,
                at(rows) - slack,
                height,
                false
            ),
            Some(rows)
        );
        assert_eq!(
            dragged_message_field_rows(
                crate::DEFAULT_SIDEBAR_WIDTH,
                crate::INITIAL_WIDTH,
                grab,
                at(rows) + slack,
                height,
                false
            ),
            Some(rows)
        );
    }
    assert_eq!(
        dragged_message_field_rows(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            grab,
            -10_000.0,
            height,
            false
        ),
        Some(message_field_room(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            height,
            false
        )),
        "a pointer carried above the window asks for all the room there is"
    );
    assert_eq!(
        dragged_message_field_rows(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            grab,
            f64::from(height) + 500.0,
            height,
            false
        ),
        Some(1),
        "a pointer carried below the window asks for one row"
    );
    assert_eq!(
        dragged_message_field_rows(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            grab,
            f64::NAN,
            height,
            false
        ),
        None
    );
    assert_eq!(
        dragged_message_field_rows(
            crate::DEFAULT_SIDEBAR_WIDTH,
            crate::INITIAL_WIDTH,
            grab,
            f64::INFINITY,
            height,
            false
        ),
        None
    );
    // An edge carried above what the draft asks for keeps those rows; one
    // pushed down onto the draft stops there and keeps no floor at all.
    assert_eq!(kept_message_field_rows(6, 3), 6);
    assert_eq!(kept_message_field_rows(3, 3), 1);
    assert_eq!(kept_message_field_rows(2, 4), 1);
}

/// The edge drag band spans the darker strip above the field across the content column and slightly
/// into the field, staying clear of the first text row, conversation above, and mixed-chat model
/// buttons.
#[test]
fn the_field_edge_band_is_the_strip_above_the_field_and_clear_of_its_neighbours() {
    let (sidebar, width, height, content_top) = (300, 1280, 800, 60);
    for rows in [1, 4, 9] {
        for mixed in [false, true] {
            let field = message_field_area(sidebar, width, height, rows);
            let band = message_field_edge_band(sidebar, width, height, rows, mixed);
            for x in [sidebar + 8, field.x + field.width / 2, width - 1] {
                let x = f64::from(x);
                assert!(band.contains(x, f64::from(field.y)));
                assert!(band.contains(x, f64::from(field.y - 1)));
                assert!(
                    band.contains(x, f64::from(band.y)),
                    "the strip reaches from one side of the content column to the other"
                );
            }
            assert_eq!((band.x, band.width), (sidebar, width - sidebar));
            assert!(
                band.y + band.height <= message_field_text_top(height, rows),
                "the band leaves the first row of text to the field"
            );
            assert!(
                transcript_band(height, content_top, mixed, rows).1 <= band.y,
                "the band leaves the conversation to its presses"
            );
            if mixed {
                let every = crate::handover_models(
                    &std::collections::BTreeSet::from(crate::Backend::ALL),
                    crate::SecurityOffer::default(),
                    None,
                );
                let buttons = handover_layout(sidebar, width, height, rows, &every);
                let lowest = buttons
                    .iter()
                    .map(|(_, area)| area.y + area.height)
                    .max()
                    .unwrap();
                assert_eq!(
                    lowest, band.y,
                    "the band is the whole gap under a mixed chat's model buttons"
                );
            } else {
                assert_eq!(
                    band.y,
                    field.y - INPUT_BAND_MARGIN,
                    "the band starts where the darker band above the field is drawn"
                );
            }
        }
    }
}

#[test]
fn large_composer_layout_advances_in_slices_and_keeps_exact_wrapping() {
    let font = test_font();
    let text = "alpha βeta gamma\n".repeat(96 * 1024);
    let mut chat = Chat::new(crate::ChatAgent::chosen(crate::AgentModel::CodexSol));
    chat.input = seeddesk_ui::text_edit::Editor::with_text(text.clone());
    let width = 980;
    let sidebar = crate::DEFAULT_SIDEBAR_WIDTH;
    let first_end = {
        let first = chat.message_field_layout(&font, sidebar, width);
        assert!(first.loading);
        first.lines.last().unwrap().end
    };
    assert!(
        first_end < text.len(),
        "a UI lookup must not wrap the entire paste"
    );
    for _ in 0..10 {
        assert_eq!(
            chat.message_field_layout(&font, sidebar, width)
                .lines
                .last()
                .unwrap()
                .end,
            first_end,
            "painting and hit testing share the same pass"
        );
    }
    while chat.message_field_layout(&font, sidebar, width).loading {
        let before = chat.draft_geometry.borrow().work_position();
        assert!(chat.continue_draft_loading(&font));
        let after = chat.draft_geometry.borrow().work_position();
        assert!(
            after.0 >= before.0 && after.0 - before.0 <= 4 * 4096,
            "source scan permit"
        );
        assert!(
            after.1 >= before.1 && after.1 - before.1 <= 4096,
            "snapshot copy permit"
        );
        assert!(
            after.2 >= before.2 && after.2 - before.2 <= 4096,
            "settled row publication permit"
        );
        if after == before {
            assert!(
                chat.draft_geometry.borrow().worker_pending(),
                "only the background owner may await completion"
            );
        }
        assert_eq!(
            chat.input.text(),
            text,
            "pending work cannot rewrite the source"
        );
    }
    let geometry = chat.message_field_layout(&font, sidebar, width);
    assert!(!geometry.failed);
    assert_eq!(
        geometry.lines,
        message_field_lines(&font, &text, &[], sidebar, width)
    );
    assert_eq!(geometry.rows, vec![1; geometry.lines.len()]);
    assert_eq!(chat.input.text(), text);
    assert_eq!(chat.input.caret(), text.len());
}

#[test]
fn composer_geometry_tracks_edits_widths_and_picture_rows() {
    let font = test_font();
    let mut chat = crate::Chat::new(crate::ChatAgent::chosen(crate::AgentModel::CodexSol));
    chat.input = seeddesk_ui::text_edit::Editor::with_text("first second third\nlast".into());
    let sidebar = crate::DEFAULT_SIDEBAR_WIDTH;
    let wide = chat.message_field_layout(&font, sidebar, 980).lines.clone();
    chat.invalidate_draft_layout();
    chat.input.select_all();
    chat.input
        .try_insert_str("other second third\nlast")
        .unwrap();
    let edited = chat.message_field_layout(&font, sidebar, 980).lines.clone();
    assert_eq!(
        edited,
        message_field_lines(&font, chat.input.text(), &[], sidebar, 980)
    );
    let narrow = chat
        .message_field_layout(&font, sidebar, sidebar + 120)
        .lines
        .clone();
    assert!(narrow.len() > wide.len());
    assert_eq!(
        narrow,
        message_field_lines(&font, chat.input.text(), &[], sidebar, sidebar + 120)
    );
    let mark = char::from_u32(crate::PICTURE_MARK_FIRST).unwrap();
    chat.input = seeddesk_ui::text_edit::Editor::with_text(format!("before {mark} after"));
    chat.pictures
        .push(crate::tests_prelude::picture(mark, "/picture.png", 150, 64));
    let geometry = chat.message_field_layout(&font, sidebar, 980);
    assert_eq!(
        geometry.rows,
        draft_line_rows(chat.input.text(), &geometry.lines, &chat.pictures)
    );
}

#[test]
fn composer_extreme_single_rows_are_addressed_between_work_permits() {
    let font = test_font();
    let sidebar = crate::DEFAULT_SIDEBAR_WIDTH;
    let width = 980;
    for text in [
        " ".repeat(5_000_000),
        format!("a{}", "\u{301}".repeat(1_000_000)),
    ] {
        let mut chat = crate::Chat::new(crate::ChatAgent::chosen(crate::AgentModel::CodexSol));
        chat.input = seeddesk_ui::text_edit::Editor::with_text(text.clone());
        let _ = chat.message_field_layout(&font, sidebar, width);
        while chat.draft_geometry.borrow().geometry.loading {
            // One permit is explicit work, never a deadline or poll count.
            let before = chat.draft_geometry.borrow().work_position();
            chat.draft_geometry
                .borrow_mut()
                .advance_permitted(&font, &text, &[], 4096)
                .unwrap();
            let after = chat.draft_geometry.borrow().work_position();
            assert!(
                after.0 - before.0 <= 4 * 4096
                    && after.1 - before.1 <= 4096
                    && after.2 - before.2 <= 4096
            );
            let geometry = chat.message_field_layout(&font, sidebar, width);
            let line = &geometry.lines[0];
            let measured = line.end;
            assert!(geometry.column(measured).is_finite());
            assert_eq!(
                geometry.caret_line(seeddesk_ui::text_layout::Caret {
                    byte: measured,
                    affinity: seeddesk_ui::text_layout::Affinity::Trailing,
                }),
                0
            );
            let at = geometry.byte_at_x(line, geometry.width(line, measured));
            let expected = if geometry.complex_pending {
                0
            } else {
                measured
            };
            assert_eq!(at, expected);
            assert!(seeddesk_ui::text_layout::is_grapheme_boundary(&text, at));
            drop(geometry);
            // A caret input is answered while the next slice remains pending.
            chat.input.place_caret(at, false);
            assert_eq!(chat.input.caret(), at);
        }
        let geometry = chat.message_field_layout(&font, sidebar, width);
        assert_eq!(
            geometry.lines,
            message_field_lines(&font, &text, &[], sidebar, width)
        );
        assert_eq!(geometry.lines.len(), 1);
        assert_eq!(geometry.lines[0], 0..text.len());
        assert!(
            geometry.glyphs.len() <= 2,
            "equal advances use arithmetic positions"
        );
        if text.starts_with(' ') {
            let space = font.metrics(' ', input_text_size()).advance_width;
            assert_eq!(geometry.byte_at_x(&geometry.lines[0], space * 10.0), 10);
            assert!(geometry.zero_ink.is_empty());
        } else {
            assert_eq!(
                geometry.byte_at_x(
                    &geometry.lines[0],
                    font.metrics('a', input_text_size()).advance_width
                ),
                text.len()
            );
            assert_eq!(geometry.zero_ink.len(), 1);
            // Layout never rasterizes an offscreen cluster.
            assert!(geometry.zero_ink[0].coverage.borrow().pixels.is_empty());
            assert!(!geometry.zero_ink[0]
                .prepare(&font, input_text_size(), 1.0, 4096)
                .unwrap());
            assert!(!geometry.zero_ink[0].coverage.borrow().pixels.is_empty());
        }
        assert_eq!(chat.input.text(), text);
    }
}

#[test]
fn composer_edit_keeps_completed_rows_before_the_edited_row() {
    let font = test_font();
    let mut chat = crate::Chat::new(crate::ChatAgent::chosen(crate::AgentModel::CodexSol));
    chat.input = seeddesk_ui::text_edit::Editor::with_text("kept row\nedited row\nlast row".into());
    let sidebar = crate::DEFAULT_SIDEBAR_WIDTH;
    let old = chat.message_field_layout(&font, sidebar, 980).lines.clone();
    chat.input.place_caret(12, false);
    let _before = chat.begin_draft_mutation().unwrap();
    chat.input.try_insert_str(" changed ").unwrap();
    chat.draft_geometry.borrow_mut().replace_invalidation(12);
    let geometry = chat.message_field_layout(&font, sidebar, 980);
    assert_eq!(geometry.lines[0], old[0]);
    assert_eq!(
        geometry.lines,
        message_field_lines(&font, chat.input.text(), &[], sidebar, 980)
    );
}

#[test]
fn composer_edit_after_a_huge_whitespace_prefix_keeps_measured_rows_and_rebuilds_only_the_title() {
    let font = test_font();
    let cache = crate::CachedTextLayout::default();
    let prefix = " ".repeat(5_000_000);
    let mut text = format!("{prefix}\nold title");
    let _ = cache.layout(&font, &text, 800, input_text_size());
    while cache.cache.borrow().geometry.loading {
        cache
            .cache
            .borrow_mut()
            .advance_permitted(&font, &text, &[], 4096)
            .unwrap();
    }
    let first = cache.cache.borrow().geometry.lines[0].clone();
    text.replace_range(prefix.len() + 1.., "new title");
    cache.invalidate_from(prefix.len() + 1);
    let geometry = cache.layout(&font, &text, 800, input_text_size());
    assert_eq!(geometry.lines[0], first);
    assert!(
        !geometry.loading,
        "only the edited row consumes this work permit"
    );
    assert_eq!(geometry.title, "new title");
}

#[test]
fn draft_previews_fit_one_two_and_three_rows_without_changing_the_attachment() {
    let previous = seeddesk_ui::appearance::current();
    for size in seeddesk_ui::appearance::TextSize::CHECKED {
        let mut snapshot = previous.clone();
        snapshot.preferences.text_size = size;
        seeddesk_ui::appearance::adopt(snapshot);
        for (width, height) in [(66, 66), (30, 66), (180, 30)] {
            for video in [false, true] {
                let mut item = picture('\u{86}', "/untouched-attachment", width, height);
                item.video = video;
                for rows in 1..=PICTURE_ROWS {
                    let (drawn_width, drawn_height) = draft_picture_display_size(&item, rows);
                    assert!(drawn_height + PICTURE_INSET * 2 <= rows * input_line_height());
                    assert!(drawn_width <= width && drawn_height <= height);
                    assert!(
                        (drawn_width as f64 / drawn_height as f64 - width as f64 / height as f64)
                            .abs()
                            <= 0.12
                    );
                    assert_eq!((item.width, item.height), (width, height));
                    assert_eq!(item.path, PathBuf::from("/untouched-attachment"));
                }
            }
        }
    }
    seeddesk_ui::appearance::adopt(previous);
}

#[test]
fn a_short_mixed_composer_paints_its_picture_text_selection_and_caret() {
    let previous = seeddesk_ui::appearance::current();
    let font = test_font();
    for size in seeddesk_ui::appearance::TextSize::CHECKED {
        let mut snapshot = previous.clone();
        snapshot.preferences.text_size = size;
        seeddesk_ui::appearance::adopt(snapshot);
        let mut chat = chat();
        chat.agent = ChatAgent::Mixed;
        let mut item = picture('\u{86}', "/untouched-attachment", 66, 66);
        let mut rgb = vec![0; 66 * 66 * 3];
        for y in 0..66 {
            for x in 0..66 {
                let color = if x == 0 {
                    [0, 255, 0]
                } else if x == 65 {
                    [0, 0, 255]
                } else if y == 0 {
                    [255, 255, 0]
                } else if y == 65 {
                    [255, 0, 255]
                } else {
                    [255, 40, 20]
                };
                rgb[(y * 66 + x) * 3..(y * 66 + x) * 3 + 3].copy_from_slice(&color);
            }
        }
        item.image = Thumbnail::new(66, 66, rgb);
        chat.pictures.push(item);
        chat.input = Editor::with_text("\u{86} beside".to_owned());
        let geometry = chat.message_field_layout_with_height(&font, 280, 640, 480);
        assert!(geometry
            .rows
            .iter()
            .all(|rows| *rows <= geometry.picture_rows));
        let rows = message_field_rows_for_height(280, 640, &geometry.rows, 0, 480, true);
        assert!(geometry.rows[geometry.caret_line(chat.input.caret_position())] <= rows);
        let picture_size = draft_picture_display_size(&chat.pictures[0], geometry.picture_rows);
        let picture_line_rows = geometry.rows[0];
        let measured = format!(
            "size={size:?} field={rows} picture={picture_size:?} rows={:?} lines={:?} glyphs={:?}",
            geometry.rows, geometry.lines, geometry.glyphs
        );
        drop(geometry);
        let paint = |chat: &Chat, caret| {
            let mut pixels = vec![0; 640 * 480 * 4];
            let mut canvas = Canvas::over(&mut pixels, 640, 480, 1.0);
            render_draft(
                &mut canvas,
                280,
                640,
                480,
                &font,
                chat,
                0,
                "",
                true,
                caret,
                true,
                &[],
                false,
            );
            pixels
        };
        let without = paint(&chat, false);
        let with = paint(&chat, true);
        assert_ne!(without, with, "the caret is painted on the fitted line");
        let y = picture_top(
            message_field_text_top(480, rows),
            picture_line_rows,
            picture_size.1,
        ) + picture_size.1 / 2;
        let x = 280 + INPUT_TEXT_LEFT + PICTURE_GAP + picture_size.0 / 2;
        let pixel = ((y * 640 + x) * 4) as usize;
        assert!(
            with[pixel..pixel + 3].iter().any(|channel| *channel > 200),
            "the picture is painted: {measured}, sampled ({x}, {y}) = {:?}",
            &with[pixel..pixel + 3]
        );
        chat.input.place_caret(0, false);
        chat.input.place_caret(chat.input.text().len(), true);
        assert_ne!(paint(&chat, false), without, "the selection is painted");
        let grown = chat.message_field_layout_with_height(&font, 280, 640, 1000);
        assert_eq!(
            draft_picture_display_size(&chat.pictures[0], grown.picture_rows),
            if size == seeddesk_ui::appearance::TextSize::SMALLEST {
                (48, 48)
            } else {
                (66, 66)
            }
        );
    }
    seeddesk_ui::appearance::adopt(previous);
}

#[test]
fn a_height_only_resize_keeps_text_only_composer_geometry() {
    let font = test_font();
    let mut chat = chat();
    chat.input = Editor::with_text("unchanged words".to_owned());
    let before = chat
        .message_field_layout_with_height(&font, 280, 640, 480)
        .lines
        .as_ptr();
    let after = chat
        .message_field_layout_with_height(&font, 280, 640, 1000)
        .lines
        .as_ptr();
    assert_eq!(before, after);
}

#[test]
fn rich_badges_reflow_to_one_row_after_smaller_text_without_changing_the_draft() {
    let previous = seeddesk_ui::appearance::current();
    let font = test_font();
    for kind in 0..3 {
        let mut snapshot = previous.clone();
        snapshot.preferences.text_size = seeddesk_ui::appearance::TextSize::LARGEST;
        seeddesk_ui::appearance::adopt(snapshot.clone());
        let mut item = picture(
            '\u{86}',
            "/unchanged-badge",
            120,
            crate::widget_badge_height(),
        );
        match kind {
            0 => item.widget = Some(pointed_widget("Badge label")),
            1 => {
                item.chat = Some(crate::DraftChatLink {
                    identity: "a".repeat(32),
                    title: "Badge label".into(),
                })
            }
            _ => {
                item.wishlist = Some(crate::DraftWishlistReference {
                    id: "b".repeat(32),
                    title: "Badge label".into(),
                    context: "Unchanged full context".into(),
                })
            }
        }
        let stored = (item.width, item.height);
        let mut chat = chat();
        chat.pictures.push(item);
        chat.input = Editor::with_text("\u{86} beside".into());
        chat.input.move_to_end(false);
        let before = chat.input.text().to_owned();
        snapshot.preferences.text_size = seeddesk_ui::appearance::TextSize::SMALLEST;
        seeddesk_ui::appearance::adopt(snapshot);
        assert!(
            stored.1 > crate::widget_badge_height(),
            "the fixture reproduces a stale captured box"
        );
        let geometry = chat.message_field_layout_with_rows(&font, 280, 640, 1);
        assert_eq!(
            geometry.rows,
            vec![1],
            "the formerly two-row badge stays reachable"
        );
        let across = geometry.column("\u{86}".len());
        assert_eq!(
            geometry.byte_at_x(&geometry.lines[0], across as f32),
            "\u{86}".len()
        );
        let shown = draft_picture_display_size(&chat.pictures[0], geometry.picture_rows);
        assert_eq!(shown.1, crate::widget_badge_height());
        drop(geometry);
        let draw = |canvas: &mut Canvas<'_>, caret| {
            render_draft_limited(
                canvas,
                280,
                640,
                480,
                &font,
                &chat,
                1,
                "",
                true,
                caret,
                false,
                &[],
                true,
                Some(1),
            );
        };
        let mut without = vec![0; 640 * 480 * 4];
        let mut with = without.clone();
        draw(&mut Canvas::over(&mut without, 640, 480, 1.0), false);
        draw(&mut Canvas::over(&mut with, 640, 480, 1.0), true);
        assert_ne!(without, with, "the capped badge line paints its caret");
        let mut plan = crate::FramePlan::default();
        draw(&mut Canvas::planning(640, 480, 1.0, &mut plan), false);
        let x = 280 + INPUT_TEXT_LEFT + PICTURE_GAP;
        let y = picture_top(message_field_text_top(480, 1), 1, shown.1);
        assert!(
            plan.bounds()
                .any(|bounds| bounds == crate::DeviceRect::new(x, y, x + shown.0, y + shown.1)),
            "the badge itself is painted"
        );
        chat.input.place_caret(0, false);
        chat.input.move_right(false);
        assert_eq!(
            chat.input.caret(),
            "\u{86}".len(),
            "one keyboard movement crosses the complete mark"
        );
        assert_eq!(chat.input.text(), before);
        let mut restored = previous.clone();
        restored.preferences.text_size = seeddesk_ui::appearance::TextSize::LARGEST;
        seeddesk_ui::appearance::adopt(restored);
        let geometry = chat.message_field_layout_with_rows(&font, 280, 640, 3);
        assert_eq!(
            draft_picture_display_size(&chat.pictures[0], geometry.picture_rows),
            stored
        );
        assert_eq!((chat.pictures[0].width, chat.pictures[0].height), stored);
        assert_eq!(chat.input.text(), before);
    }
    seeddesk_ui::appearance::adopt(previous);
}

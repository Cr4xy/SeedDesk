use super::*;
use crate::text_layout::{Caret, CaretStop, Cluster};

/// A monospace line: every ASCII character ten units wide, eight above the
/// baseline and two below.
fn layout(text: &str) -> Arc<LineLayout> {
    let clusters = (0..text.len())
        .map(|i| Cluster {
            source: i..i + 1,
            x: i as f32 * 10.0,
            width: 10.0,
            level: 0,
        })
        .collect();
    let carets = (0..=text.len())
        .map(|i| CaretStop {
            caret: Caret {
                byte: i,
                ..Caret::default()
            },
            x: i as f32 * 10.0,
        })
        .collect();
    Arc::new(LineLayout {
        glyphs: Vec::new(),
        clusters,
        carets,
        width: text.len() as f32 * 10.0,
        ascent: 8.0,
        descent: 2.0,
        source_len: text.len(),
    })
}

fn line(text: &str, left: f32, baseline: f32) -> ShownLine {
    ShownLine {
        layout: layout(text),
        text: text.into(),
        whole: None,
        left,
        baseline,
        scale: 1.0,
        clip: Area::new(0, 0, 1000, 1000),
        control: false,
        group: 0,
    }
}

fn shown(lines: impl IntoIterator<Item = ShownLine>) -> ShownText {
    let mut shown = ShownText::default();
    for line in lines {
        shown.record(line);
    }
    shown.finish();
    shown
}

#[test]
fn a_drag_across_a_label_copies_the_characters_it_crossed() {
    let shown = shown([line("Commit abc123", 10.0, 20.0)]);
    let mut selection = TextSelection::default();
    let now = crate::clock::behaviour();
    assert!(selection.press(&shown, (80.0, 15.0), false, now, 3.0));
    assert!(selection.drag(&shown, (140.0, 15.0), 3.0));
    assert_eq!(selection.release(&shown), Released::Chose { clicks: 1 });
    assert_eq!(selection.text(&shown).as_deref(), Some("abc123"));
}

#[test]
fn a_click_without_a_drag_selects_nothing_and_is_handed_on() {
    let shown = shown([line("Status", 0.0, 20.0)]);
    let mut selection = TextSelection::default();
    assert!(selection.press(&shown, (15.0, 15.0), false, crate::clock::behaviour(), 3.0));
    assert!(!selection.drag(&shown, (16.0, 16.0), 3.0));
    assert_eq!(selection.release(&shown), Released::Click);
    assert_eq!(selection.text(&shown), None);
}

#[test]
fn double_and_triple_clicks_select_a_word_and_then_the_line() {
    let shown = shown([line("gate passed today", 0.0, 20.0)]);
    let mut selection = TextSelection::default();
    let now = crate::clock::behaviour();
    selection.press(&shown, (75.0, 15.0), false, now, 3.0);
    selection.release(&shown);
    selection.press(
        &shown,
        (76.0, 15.0),
        false,
        now + Duration::from_millis(100),
        3.0,
    );
    assert_eq!(selection.release(&shown), Released::Chose { clicks: 2 });
    assert_eq!(selection.text(&shown).as_deref(), Some("passed"));
    selection.press(
        &shown,
        (76.0, 15.0),
        false,
        now + Duration::from_millis(200),
        3.0,
    );
    assert_eq!(selection.release(&shown), Released::Chose { clicks: 3 });
    assert_eq!(selection.text(&shown).as_deref(), Some("gate passed today"));
}

#[test]
fn slow_presses_do_not_count_as_a_double_click() {
    let shown = shown([line("gate passed", 0.0, 20.0)]);
    let mut selection = TextSelection::default();
    let now = crate::clock::behaviour();
    selection.press(&shown, (75.0, 15.0), false, now, 3.0);
    selection.release(&shown);
    selection.press(
        &shown,
        (75.0, 15.0),
        false,
        now + MULTI_CLICK_INTERVAL * 2,
        3.0,
    );
    assert_eq!(selection.release(&shown), Released::Click);
}

#[test]
fn a_word_drag_extends_by_whole_words_in_both_directions() {
    let shown = shown([line("one two three four", 0.0, 20.0)]);
    let mut selection = TextSelection::default();
    let now = crate::clock::behaviour();
    selection.press(&shown, (85.0, 15.0), false, now, 3.0);
    selection.release(&shown);
    selection.press(
        &shown,
        (85.0, 15.0),
        false,
        now + Duration::from_millis(50),
        3.0,
    );
    selection.drag(&shown, (155.0, 15.0), 3.0);
    assert_eq!(selection.text(&shown).as_deref(), Some("three four"));
    selection.drag(&shown, (45.0, 15.0), 3.0);
    assert_eq!(selection.text(&shown).as_deref(), Some("two three"));
}

#[test]
fn several_labels_copy_in_reading_order_with_tabs_on_a_row_and_breaks_between_rows() {
    let shown = shown([
        line("value", 100.0, 20.0),
        line("Second", 0.0, 40.0),
        line("Name:", 0.0, 21.0),
    ]);
    let mut selection = TextSelection::default();
    selection.press(&shown, (1.0, 15.0), false, crate::clock::behaviour(), 3.0);
    selection.drag(&shown, (60.0, 36.0), 3.0);
    assert_eq!(
        selection.text(&shown).as_deref(),
        Some("Name:\tvalue\nSecond")
    );
}

#[test]
fn dragging_upward_selects_backward_from_where_the_press_was() {
    let shown = shown([line("first", 0.0, 20.0), line("second", 0.0, 40.0)]);
    let mut selection = TextSelection::default();
    selection.press(&shown, (30.0, 35.0), false, crate::clock::behaviour(), 3.0);
    selection.drag(&shown, (20.0, 15.0), 3.0);
    assert_eq!(selection.text(&shown).as_deref(), Some("rst\nsec"));
}

#[test]
fn a_drag_past_the_end_of_text_reaches_the_end_of_the_row_above() {
    let shown = shown([line("first", 0.0, 20.0), line("second", 0.0, 80.0)]);
    let mut selection = TextSelection::default();
    selection.press(&shown, (0.0, 15.0), false, crate::clock::behaviour(), 3.0);
    selection.drag(&shown, (500.0, 50.0), 3.0);
    assert_eq!(selection.text(&shown).as_deref(), Some("first"));
}

#[test]
fn control_lines_belong_to_their_control_unless_the_override_is_held() {
    let mut button = line("Delete", 0.0, 20.0);
    button.control = true;
    let shown = shown([button, line("Shown", 0.0, 40.0)]);
    let mut selection = TextSelection::default();
    assert!(!TextSelection::takes_press(&shown, 5.0, 15.0, false));
    assert!(!selection.press(&shown, (5.0, 15.0), false, crate::clock::behaviour(), 3.0));
    assert!(selection.press(&shown, (5.0, 15.0), true, crate::clock::behaviour(), 3.0));
    selection.drag(&shown, (59.0, 15.0), 3.0);
    assert_eq!(selection.text(&shown).as_deref(), Some("Delete"));
}

#[test]
fn a_plain_selection_passes_over_controls_between_labels() {
    let mut button = line("Retry", 0.0, 40.0);
    button.control = true;
    let shown = shown([line("before", 0.0, 20.0), button, line("after", 0.0, 60.0)]);
    let mut selection = TextSelection::default();
    selection.press(&shown, (0.0, 15.0), false, crate::clock::behaviour(), 3.0);
    selection.drag(&shown, (49.0, 55.0), 3.0);
    assert_eq!(selection.text(&shown).as_deref(), Some("before\nafter"));
}

#[test]
fn a_shortened_line_copies_its_whole_value() {
    let mut path = line("/home/…/file", 0.0, 20.0);
    path.whole = Some("/home/person/projects/file".into());
    let shown = shown([path]);
    let mut selection = TextSelection::default();
    selection.press(&shown, (1.0, 15.0), false, crate::clock::behaviour(), 3.0);
    selection.drag(&shown, (30.0, 15.0), 3.0);
    assert_eq!(
        selection.text(&shown).as_deref(),
        Some("/home/person/projects/file")
    );
}

#[test]
fn a_selection_survives_repaints_of_the_same_text_and_is_forgotten_when_it_changes() {
    let before = shown([line("12 tests", 0.0, 20.0)]);
    let mut selection = TextSelection::default();
    selection.press(&before, (0.0, 15.0), false, crate::clock::behaviour(), 3.0);
    selection.drag(&before, (19.0, 15.0), 3.0);
    selection.release(&before);
    let again = shown([line("12 tests", 0.0, 20.0)]);
    assert!(!selection.forget_vanished(&again));
    assert_eq!(selection.text(&again).as_deref(), Some("12"));
    let changed = shown([line("13 tests", 0.0, 20.0)]);
    assert!(selection.forget_vanished(&changed));
    assert_eq!(selection.text(&changed), None);
}

#[test]
fn a_press_away_from_text_clears_the_selection() {
    let shown = shown([line("words", 0.0, 20.0)]);
    let mut selection = TextSelection::default();
    selection.press(&shown, (0.0, 15.0), false, crate::clock::behaviour(), 3.0);
    selection.drag(&shown, (30.0, 15.0), 3.0);
    selection.release(&shown);
    assert!(!selection.press(
        &shown,
        (300.0, 300.0),
        false,
        crate::clock::behaviour(),
        3.0
    ));
    assert_eq!(selection.text(&shown), None);
}

#[test]
fn a_partial_repaint_replaces_only_the_lines_it_covered() {
    let earlier = shown([line("clock 10:00", 0.0, 20.0), line("title", 0.0, 60.0)]);
    let drawn = shown([line("clock 10:01", 0.0, 20.0)]);
    let now = earlier.repainted(Area::new(0, 0, 200, 30), drawn);
    let texts: Vec<&str> = now.lines().iter().map(|line| &*line.text).collect();
    assert_eq!(texts, ["clock 10:01", "title"]);
}

#[test]
fn clipped_lines_are_only_selectable_where_they_can_be_seen() {
    let mut hidden = line("scrolled away", 0.0, 20.0);
    hidden.clip = Area::new(0, 100, 500, 100);
    let mut half = line("half visible", 0.0, 120.0);
    half.clip = Area::new(0, 0, 40, 500);
    let shown = shown([hidden, half]);
    assert_eq!(shown.lines().len(), 1);
    assert!(shown.line_at(30.0, 115.0).is_some());
    assert!(shown.line_at(60.0, 115.0).is_none());
}

#[test]
fn the_highlight_covers_the_selected_characters_in_buffer_pixels() {
    let mut scaled = line("abcdef", 20.0, 40.0);
    scaled.scale = 2.0;
    let shown = shown([scaled]);
    let mut selection = TextSelection::default();
    selection.press(&shown, (41.0, 30.0), false, crate::clock::behaviour(), 3.0);
    selection.drag(&shown, (80.0, 30.0), 3.0);
    let highlights = selection.highlights(&shown);
    assert_eq!(highlights.len(), 1);
    assert_eq!(highlights[0].1, 1..3);
    assert_eq!(
        shown.lines()[0].rectangles(1..3),
        [Area::new(40, 24, 40, 20)]
    );
    assert_eq!(selection.area(&shown), Area::new(20, 24, 120, 20));
}

#[test]
fn touching_pieces_of_one_sentence_run_on_and_a_space_wide_gap_is_a_space() {
    let shown = shown([
        line("plain ", 0.0, 20.0),
        line("word", 60.0, 20.0),
        line("end", 104.0, 20.0),
    ]);
    let mut selection = TextSelection::default();
    selection.press(&shown, (0.0, 15.0), false, crate::clock::behaviour(), 3.0);
    selection.drag(&shown, (133.0, 15.0), 3.0);
    assert_eq!(selection.text(&shown).as_deref(), Some("plain word end"));
}

#[test]
fn a_cover_drawn_over_text_takes_presses_there_and_text_drawn_on_it_does_not_lose_them() {
    let mut record = ShownText::default();
    record.record(line("a row running under the scrollbar", 0.0, 20.0));
    record.cover(Area::new(200, 0, 20, 100));
    record.cover(Area::new(0, 30, 150, 40));
    record.record(line("Open", 10.0, 50.0));
    record.finish();
    assert!(
        record.line_at(50.0, 15.0).is_some(),
        "the row where nothing covers it"
    );
    assert!(
        record.line_at(205.0, 15.0).is_none(),
        "the scrollbar over the row"
    );
    assert!(record.line_at(15.0, 45.0).is_some(), "the menu's own item");
    assert!(
        record.line_at(100.0, 45.0).is_none(),
        "the menu where it has no text"
    );
    let mut selection = TextSelection::default();
    assert!(!selection.press(&record, (205.0, 15.0), true, crate::clock::behaviour(), 3.0));
}

#[test]
fn a_partial_repaint_keeps_covers_outside_it_above_the_lines_they_covered() {
    let mut earlier = ShownText::default();
    earlier.record(line("a row under the scrollbar", 0.0, 20.0));
    earlier.cover(Area::new(200, 0, 20, 100));
    earlier.record(line("title", 0.0, 160.0));
    earlier.finish();
    let mut drawn = ShownText::default();
    drawn.record(line("tilte", 0.0, 160.0));
    drawn.finish();
    let now = earlier.repainted(Area::new(0, 150, 300, 20), drawn);
    assert!(now.line_at(205.0, 15.0).is_none());
    assert!(now.line_at(10.0, 15.0).is_some());
    assert!(now.line_at(10.0, 155.0).is_some());
}

fn control_line(text: &str, left: f32, baseline: f32, group: u64) -> ShownLine {
    ShownLine {
        control: true,
        group,
        ..line(text, left, baseline)
    }
}

fn clipped(text: &str, left: f32, baseline: f32, clip: Area) -> ShownLine {
    ShownLine {
        clip,
        ..line(text, left, baseline)
    }
}

fn choose(shown: &ShownText, from: (f32, f32), to: (f32, f32)) -> TextSelection {
    let mut selection = TextSelection::default();
    assert!(selection.press(shown, from, false, crate::clock::behaviour(), 3.0));
    selection.drag(shown, to, 3.0);
    assert!(matches!(selection.release(shown), Released::Chose { .. }));
    selection
}

#[test]
fn the_text_of_a_control_is_all_of_its_lines_wherever_on_it_the_point_is() {
    let mut record = ShownText::default();
    record.control_area(Area::new(0, 0, 200, 50), 7);
    record.record(control_line("Wi-Fi", 10.0, 20.0, 7));
    record.record(control_line("Connected", 10.0, 40.0, 7));
    record.record(line("A label", 0.0, 80.0));
    record.record(control_line("OK", 0.0, 120.0, 0));
    record.finish();
    assert_eq!(
        record.control_text_at(150.0, 45.0).as_deref(),
        Some("Wi-Fi\nConnected"),
        "the control's padding, away from its text"
    );
    assert_eq!(
        record.control_text_at(12.0, 15.0).as_deref(),
        Some("Wi-Fi\nConnected")
    );
    assert_eq!(
        record.control_text_at(5.0, 115.0).as_deref(),
        Some("OK"),
        "a control line without a group"
    );
    assert_eq!(record.control_text_at(5.0, 75.0), None, "plain text");
    assert_eq!(record.control_text_at(300.0, 300.0), None);
}

#[test]
fn a_control_area_recorded_over_its_lines_still_answers_their_text() {
    let mut record = ShownText::default();
    let mut label = line("Shortened…", 10.0, 20.0);
    label.whole = Some("Shortened value in full".into());
    label.group = 3;
    record.record(label);
    record.control_area(Area::new(0, 0, 200, 30), 3);
    record.finish();
    assert_eq!(
        record.control_text_at(12.0, 15.0).as_deref(),
        Some("Shortened value in full")
    );
}

#[test]
fn a_control_under_a_cover_has_no_text_to_copy() {
    let mut record = ShownText::default();
    record.control_area(Area::new(0, 0, 200, 30), 1);
    record.record(control_line("Behind", 10.0, 20.0, 1));
    record.cover(Area::new(0, 0, 100, 30));
    record.finish();
    assert_eq!(record.control_text_at(50.0, 15.0), None);
    assert_eq!(
        record.control_text_at(150.0, 15.0).as_deref(),
        Some("Behind")
    );
}

#[test]
fn a_selection_follows_its_lines_when_the_list_holding_them_scrolls() {
    let list = Area::new(0, 30, 300, 100);
    let rows = |offset: f32| {
        shown(
            ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot"]
                .iter()
                .enumerate()
                .map(|(i, text)| clipped(text, 0.0, 40.0 + 20.0 * i as f32 - offset, list))
                .chain([line("Title", 0.0, 20.0)]),
        )
    };
    let before = rows(0.0);
    let mut selection = choose(&before, (0.0, 55.0), (500.0, 75.0));
    assert_eq!(selection.text(&before).as_deref(), Some("bravo\ncharlie"));
    let after = rows(20.0);
    assert!(!selection.follow(&before, &after));
    assert_eq!(selection.text(&after).as_deref(), Some("bravo\ncharlie"));
    let highlighted: Vec<&str> = selection
        .ranges(&after)
        .into_iter()
        .map(|(i, _)| &*after.lines()[i].text)
        .collect();
    assert_eq!(highlighted, ["bravo", "charlie"]);
}

#[test]
fn a_selection_scrolled_out_of_sight_still_copies_and_comes_back_highlighted() {
    let list = Area::new(0, 30, 300, 60);
    let rows = |offset: f32| {
        shown(
            (0..10)
                .map(|i| format!("row {i}"))
                .enumerate()
                .map(|(i, text)| clipped(&text, 0.0, 40.0 + 20.0 * i as f32 - offset, list)),
        )
    };
    let top = rows(0.0);
    let mut selection = choose(&top, (0.0, 35.0), (500.0, 35.0));
    assert_eq!(selection.text(&top).as_deref(), Some("row 0"));
    let mut shown = top;
    for offset in [20.0, 40.0, 60.0, 80.0] {
        let next = rows(offset);
        assert!(!selection.follow(&shown, &next), "scrolled by {offset}");
        shown = next;
    }
    assert!(selection.ranges(&shown).is_empty(), "nothing of it is seen");
    assert_eq!(selection.text(&shown).as_deref(), Some("row 0"));
    for offset in [40.0, 0.0] {
        let next = rows(offset);
        assert!(
            !selection.follow(&shown, &next),
            "scrolled back to {offset}"
        );
        shown = next;
    }
    assert_eq!(selection.highlights(&shown).len(), 1);
}

#[test]
fn a_finished_selection_whose_text_changed_in_place_is_forgotten() {
    let before = shown([line("cpu 12%", 0.0, 20.0), line("Memory", 0.0, 40.0)]);
    let mut selection = choose(&before, (0.0, 15.0), (500.0, 15.0));
    let after = shown([line("cpu 13%", 0.0, 20.0), line("Memory", 0.0, 40.0)]);
    assert!(selection.follow(&before, &after));
    assert_eq!(selection.text(&after), None);
}

#[test]
fn the_rows_of_one_wrapped_paragraph_copy_as_the_paragraph_ran() {
    let paragraph: Arc<str> = "one two three".into();
    let row = |range: Range<usize>, baseline: f32| {
        let mut row = line(&paragraph[range.clone()], 0.0, baseline);
        let mut layout = (*row.layout).clone();
        for stop in &mut layout.carets {
            stop.caret.byte += range.start;
        }
        for cluster in &mut layout.clusters {
            cluster.source = cluster.source.start + range.start..cluster.source.end + range.start;
        }
        row.layout = Arc::new(layout);
        row.text = Arc::clone(&paragraph);
        row
    };
    let record = shown([row(0..7, 20.0), row(8..13, 40.0)]);
    let selection = choose(&record, (0.0, 15.0), (500.0, 35.0));
    assert_eq!(selection.text(&record).as_deref(), Some("one two three"));
}

#[test]
fn rows_a_painter_wrapped_into_strings_of_their_own_join_where_it_says_so() {
    let mut record = shown([
        line("a sentence that", 0.0, 20.0),
        line("wraps", 0.0, 40.0),
        line("Next item", 0.0, 60.0),
    ]);
    record
        .soft_wraps(|row, next| (row == "a sentence that" && next == "wraps").then(|| " ".into()));
    let selection = choose(&record, (0.0, 15.0), (500.0, 55.0));
    assert_eq!(
        selection.text(&record).as_deref(),
        Some("a sentence that wraps\nNext item")
    );
}

#[test]
fn a_record_stacked_over_another_is_reached_first_and_read_in_order() {
    let mut below = ShownText::default();
    below.record(line("desktop file name", 0.0, 20.0));
    below.finish();
    let mut window = ShownText::default();
    window.cover(Area::new(0, 0, 50, 30));
    let mut bar = ShownText::default();
    bar.record(line("bar", 0.0, 60.0));
    bar.finish();
    below.extend_over(window);
    below.extend_over(bar);
    assert!(below.line_at(10.0, 15.0).is_none(), "under the window");
    assert!(below.line_at(100.0, 15.0).is_some());
    assert!(below.line_at(5.0, 55.0).is_some());
    let texts: Vec<&str> = below.lines().iter().map(|line| &*line.text).collect();
    assert_eq!(texts, ["desktop file name", "bar"]);
}

#[test]
fn a_partial_repaint_redrawing_a_cover_keeps_what_was_drawn_on_it_above_it() {
    let mut earlier = ShownText::default();
    earlier.record(line("a label under the list", 0.0, 20.0));
    earlier.cover(Area::new(0, 0, 300, 100));
    earlier.record(line("first row", 0.0, 20.0));
    earlier.record(line("second row", 0.0, 60.0));
    earlier.finish();
    let mut drawn = ShownText::default();
    drawn.record(line("a label under the list", 0.0, 20.0));
    drawn.cover(Area::new(0, 0, 300, 100));
    drawn.record(line("first row", 0.0, 20.0));
    drawn.record(line("second row", 0.0, 60.0));
    drawn.finish();
    let now = earlier.repainted(Area::new(0, 50, 300, 20), drawn);
    let first = now.line_at(5.0, 15.0).map(|i| &*now.lines()[i].text);
    assert_eq!(first, Some("first row"));
    assert!(now.line_at(5.0, 55.0).is_some());
    assert_eq!(now.lines().len(), 3, "nothing is kept twice");
}

#[test]
fn putting_lines_in_reading_order_keeps_when_each_was_drawn() {
    let mut record = ShownText::default();
    record.record(line("under the sheet", 0.0, 60.0));
    record.cover(Area::new(0, 0, 300, 100));
    record.record(line("on the sheet", 0.0, 20.0));
    record.finish();
    assert!(
        record.line_at(5.0, 15.0).is_some(),
        "what was drawn on the sheet is reached"
    );
    assert!(
        record.line_at(5.0, 55.0).is_none(),
        "what the sheet was drawn over is not"
    );
}

#[test]
fn a_selection_passes_over_text_a_sheet_hides_whole() {
    let mut record = ShownText::default();
    record.record(line("first row of the page", 0.0, 20.0));
    record.record(line("hidden row", 200.0, 40.0));
    record.cover(Area::new(190, 30, 200, 20));
    record.record(line("second row", 0.0, 40.0));
    record.finish();
    let mut selection = TextSelection::default();
    selection.press(&record, (1.0, 15.0), false, crate::clock::behaviour(), 3.0);
    selection.drag(&record, (99.0, 35.0), 3.0);
    assert_eq!(
        selection.text(&record).as_deref(),
        Some("first row of the page\nsecond row")
    );
}

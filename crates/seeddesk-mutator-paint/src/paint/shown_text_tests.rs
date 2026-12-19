use super::super::{
    draw_text, draw_text_clipped, fill_rect, fit_text_prefix, Canvas, Color, FramePlan,
};
use super::*;
use crate::test_support::test_font;

const INK: Color = Color(0, 0, 0);

fn record(
    scale: f32,
    highlights: Vec<(u64, Range<usize>)>,
    paint: impl FnOnce(&mut Canvas<'_>),
) -> (Recorded, FramePlan) {
    let mut plan = FramePlan::default();
    let ((), recorded) = recording(highlights, || {
        let mut canvas = Canvas::planning(400, 200, scale, &mut plan);
        paint(&mut canvas);
    });
    (recorded, plan)
}

fn lines(recorded: &Recorded) -> Vec<&ShownLine> {
    recorded.lines().collect()
}

#[test]
fn every_line_drawn_is_recorded_once_in_buffer_pixels() {
    let font = test_font();
    let (recorded, _) = record(2.0, Vec::new(), |canvas| {
        draw_text(canvas, &font, 10, 30, "Commit abc123", 14.0, INK);
        // The same text drawn again in the same place is one line.
        draw_text(canvas, &font, 10, 30, "Commit abc123", 14.0, INK);
        draw_text(canvas, &font, 10, 60, "Status", 14.0, INK);
    });
    let lines = lines(&recorded);
    assert_eq!(lines.len(), 2);
    assert_eq!(&*lines[0].text, "Commit abc123");
    assert_eq!((lines[0].left, lines[0].baseline), (20.0, 60.0));
    assert_eq!(lines[0].scale, 2.0);
    assert_eq!(&*lines[1].text, "Status");
}

#[test]
fn nothing_is_recorded_outside_a_recording_walk() {
    let font = test_font();
    let mut plan = FramePlan::default();
    let mut canvas = Canvas::planning(400, 200, 1.0, &mut plan);
    draw_text(&mut canvas, &font, 10, 30, "Commit", 14.0, INK);
    let ((), recorded) = recording(Vec::new(), || {});
    assert!(recorded.drawn.is_empty());
}

#[test]
fn a_shortened_value_is_recorded_with_its_whole_text() {
    let font = test_font();
    let whole = "/home/person/projects/seeddesk/a/very/long/path/to/notes.txt";
    let (recorded, _) = record(1.0, Vec::new(), |canvas| {
        let shown = fit_text_prefix(&font, whole, 80, 14.0);
        assert_ne!(shown, whole, "the value does not fit");
        draw_text(canvas, &font, 10, 30, &shown, 14.0, INK);
        draw_text(canvas, &font, 10, 60, "short", 14.0, INK);
    });
    let lines = lines(&recorded);
    assert_eq!(lines[0].whole.as_deref(), Some(whole));
    assert_eq!(lines[1].whole, None, "a line that fits is its own value");
}

#[test]
fn an_opaque_box_covers_and_a_thin_rule_does_not() {
    let font = test_font();
    let (recorded, _) = record(1.0, Vec::new(), |canvas| {
        draw_text(canvas, &font, 10, 30, "under a menu", 14.0, INK);
        fill_rect(canvas, 5, 31, 100, 1, INK);
        fill_rect(canvas, 5, 10, 100, 40, Color(255, 255, 255));
    });
    let covers: Vec<_> = recorded
        .drawn
        .iter()
        .filter_map(|drawn| match drawn {
            Drawn::Cover(area) => Some(*area),
            Drawn::Line(_) => None,
        })
        .collect();
    assert_eq!(covers, vec![Area::new(5, 10, 100, 40)]);
}

#[test]
fn a_line_is_clipped_to_the_rows_it_may_be_seen_in() {
    let font = test_font();
    let (recorded, _) = record(1.0, Vec::new(), |canvas| {
        draw_text_clipped(canvas, &font, 10, 30, "half hidden", 14.0, INK, 25, 100);
        draw_text_clipped(canvas, &font, 10, 30, "all hidden", 14.0, INK, 100, 120);
    });
    let lines = lines(&recorded);
    assert_eq!(lines.len(), 1, "a line nobody can see is not recorded");
    assert_eq!(lines[0].clip.y, 25);
    assert_eq!(lines[0].bounds().y, 25);
}

#[test]
fn a_highlighted_line_lays_its_band_behind_its_glyphs_in_the_plan() {
    let font = test_font();
    let (recorded, plain) = record(1.0, Vec::new(), |canvas| {
        draw_text(canvas, &font, 10, 30, "Commit abc123", 14.0, INK);
    });
    let key = lines(&recorded)[0].key();
    let (_, highlighted) = record(1.0, vec![(key, 7..13)], |canvas| {
        draw_text(canvas, &font, 10, 30, "Commit abc123", 14.0, INK);
    });
    assert_eq!(
        highlighted.len(),
        plain.len() + 1,
        "the band is one more drawing call"
    );
    assert!(
        highlighted
            .damage_since(&plain)
            .is_some_and(|d| !d.is_empty()),
        "the band repaints where it lies"
    );
}

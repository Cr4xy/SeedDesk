//! Long inline lines: visible-glyph painting, background preparation and
//! custody. The worker is stepped on the test's own thread; nothing waits.

use super::*;
use crate::test_harness::{FieldHost, MOD_SHIFT};
use crate::{canvas::Canvas, text::Text};

const WIDTH: usize = 360;
const HEIGHT: usize = 100;
const AREA: Rect = Rect::new(23, 31, 300, 40);
const SIZE: f32 = 20.0;

fn view<'a>(field: &'a Field, text: &'a Text) -> View<'a> {
    View {
        field,
        text,
        area: AREA,
        size: SIZE,
    }
}

fn paint(field: &Field, text: &Text, scale: i32, focused: bool) -> Vec<u8> {
    let mut pixels = vec![0; WIDTH * HEIGHT * 4 * (scale * scale) as usize];
    let view = view(field, text);
    paint_line(
        &mut Canvas::new(
            &mut pixels,
            WIDTH as i32 * scale,
            HEIGHT as i32 * scale,
            scale,
        ),
        text,
        field,
        view.area,
        view.size,
        focused,
        0xffffffff,
        0xff123456,
        0xffabcdef,
    );
    pixels
}

fn painted_glyphs(paint: impl FnOnce()) -> usize {
    let before = PAINTED_GLYPHS.get();
    paint();
    PAINTED_GLYPHS.get() - before
}

struct Held;
impl Held {
    fn new() -> Self {
        background::hold(true);
        Self
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        while background::step() {}
        background::hold(false);
    }
}

fn pending_slot(field: &Field) -> std::sync::Weak<background::Slot> {
    let cache = field.inline.borrow();
    let pending = cache
        .as_ref()
        .and_then(|state| state.pending.as_ref())
        .expect("a request is pending");
    let Preparation::Pending(ticket) = &pending.preparation else {
        panic!("a request is pending");
    };
    ticket.answer_box()
}

fn adopted_text(field: &Field) -> Option<String> {
    field
        .inline
        .borrow()
        .as_ref()?
        .adopted
        .as_ref()
        .map(|adopted| adopted.line.shown.to_string())
}

#[test]
fn a_long_line_paints_only_its_visible_glyphs_and_exactly_the_same_pixels() {
    let text = Text::new().unwrap();
    // Plain, right-to-left and mixed lines with combining marks and glyphs
    // whose ink overhangs their advance.
    let lines = [
        "q".repeat(20_000),
        "שלום עולם ".repeat(1_500),
        "fj ƒ a\u{301}b\u{308} אבג 123 👩‍💻 ".repeat(800),
    ];
    for line in &lines {
        let mut field = Field::new(line.as_str());
        let glyphs = RetainedLine::new(&view(&field, &text))
            .geometry
            .unwrap()
            .glyphs
            .len();
        assert!(glyphs > 4_000);
        for caret in [0, line.len() / 3, line.len() / 2, line.len()] {
            let caret = seeddesk_ui::text_layout::floor_grapheme_boundary(line, caret);
            field.place_caret(caret, false);
            for scale in [1, 2] {
                let mut painted = Vec::new();
                let visited = painted_glyphs(|| painted = paint(&field, &text, scale, false));
                assert!(
                    visited < 120,
                    "{visited} of {glyphs} glyphs were visited for a 300 pixel field"
                );
                let drawing = RetainedDrawing::new(&view(&field, &text), false, Instant::now());
                let geometry = drawing.line.geometry.as_ref().unwrap();
                assert!(drawing.line.index.is_some(), "a long line is indexed");
                let mut expected = vec![0; painted.len()];
                let area = view(&field, &text).area;
                let mut canvas = Canvas::new(
                    &mut expected,
                    WIDTH as i32 * scale,
                    HEIGHT as i32 * scale,
                    scale,
                );
                canvas.clipped(area, |canvas| {
                    text.draw_layout(
                        canvas,
                        (
                            f64::from(drawing.x),
                            f64::from(text.centred_baseline(area, 20.0)),
                        ),
                        geometry,
                        20.0,
                        Ink::solid(0xffffffff),
                    );
                });
                assert!(painted.iter().any(|b| *b != 0), "something is visible");
                assert!(
                    painted == expected,
                    "visible-glyph painting matches the whole line clipped, caret at {caret}, scale {scale}"
                );
            }
        }
    }
}

#[test]
fn caret_selection_and_preedit_marks_stay_exact_on_an_indexed_line() {
    let text = Text::new().unwrap();
    let line = "abc אבג def ".repeat(600);
    let mut field = Field::new(line.as_str());
    field.place_caret(3_000, false);
    field.place_caret(3_040, true);
    let view = view(&field, &text);
    let drawing = RetainedDrawing::new(&view, true, Instant::now());
    let geometry = drawing.line.geometry.clone().unwrap();
    assert!(drawing.line.index.is_some());
    let (start, end) = field.layout_selection();
    let expected: Vec<_> = geometry
        .selection_rectangles(start..end)
        .into_iter()
        .map(|r| {
            Rect::new(
                drawing.x + r.x.round() as i32,
                view.area.y + 3,
                r.width.round().max(1.0) as i32,
                view.area.height - 6,
            )
        })
        .collect();
    assert!(!expected.is_empty());
    assert_eq!(drawing.selections, expected);
    let caret = geometry
        .caret_x(Caret {
            byte: field.layout_caret(),
            affinity: field.affinity(),
        })
        .unwrap()
        .round() as i32;
    let placed = Placed::of(&view);
    assert_eq!(view.area.x - placed.scroll, drawing.x);
    assert_eq!(placed.caret, caret);
    assert_eq!(
        view.cursor_rectangle().x,
        drawing.x + caret,
        "the input method is told where the caret is painted"
    );
}

#[test]
fn a_pending_line_is_shown_at_once_and_only_its_exact_state_is_adopted() {
    let _held = Held::new();
    let text = Text::new().unwrap();
    let first = "a".repeat(6_000);
    let mut field = Field::new(first.as_str());
    let (shaped, _) = background::counts();
    let excerpts = EXCERPT_BYTES.get();

    // Shown at once from an excerpt around the caret; the whole line is only
    // ever shaped by the worker.
    let shown = paint(&field, &text, 1, false);
    assert!(
        shown.iter().any(|b| *b != 0),
        "a pending line is never blank"
    );
    assert_eq!(background::held(), 1);
    assert!(adopted_text(&field).is_none());
    assert!(EXCERPT_BYTES.get() - excerpts <= 2 * EXCERPT + 8);
    assert!(background::step());
    let painted = paint(&field, &text, 1, false);
    assert_eq!(adopted_text(&field).as_deref(), Some(first.as_str()));
    assert_eq!(background::counts().0, shaped + 1);

    // While an edit is laid out the exact drawing before it stays painted,
    // and a further edit replaces the request rather than queueing another.
    field.insert("b");
    assert_eq!(paint(&field, &text, 1, false), painted);
    let superseded = pending_slot(&field);
    let superseded_source = background::held_sources();
    field.insert("c");
    paint(&field, &text, 1, false);
    assert_eq!(background::held(), 1, "obsolete requests do not accumulate");
    assert!(
        superseded.upgrade().is_none(),
        "the superseded request is gone"
    );
    assert!(superseded_source.iter().all(|s| s.upgrade().is_none()));
    assert!(background::step());
    paint(&field, &text, 1, false);
    assert_eq!(adopted_text(&field), Some(field.text().to_owned()));

    // An answer for a state the field has since left is never adopted.
    let before = adopted_text(&field);
    field.insert("d");
    paint(&field, &text, 1, false);
    field.insert("e");
    assert!(background::step(), "the answer for ...d arrives late");
    assert!(paint(&field, &text, 1, false).iter().any(|b| *b != 0));
    assert_eq!(adopted_text(&field), before, "the ...d line is discarded");
    assert!(background::step());
    paint(&field, &text, 1, false);
    assert_eq!(adopted_text(&field), Some(field.text().to_owned()));
    assert!(field.text().ends_with("bcde"));

    // Replacing the whole text, with nothing laid out left to show, shows a
    // provisional excerpt of the new text rather than nothing.
    field.set("z".repeat(7_000));
    assert!(paint(&field, &text, 1, false).iter().any(|b| *b != 0));
    assert_eq!(background::held(), 1);
    assert_eq!(
        field.inline_shapes.get(),
        0,
        "no long line was shaped whole on the window's thread"
    );
}

fn one(line: &str) -> FieldHost<Text> {
    FieldHost::with_text(Field::new(line), AREA, SIZE)
}

fn left(input: &mut Input, host: &mut FieldHost<Text>) -> bool {
    input.key(host, 0xff51, None, TextFieldModifiers::default())
}

#[test]
fn input_on_a_pending_line_waits_in_order_and_replays_on_the_exact_line() {
    let _held = Held::new();
    // A left-to-right paragraph whose middle is overridden right to left, the
    // override's start over a kilobyte before the caret: only the whole
    // line's analysis knows the caret's plain letters run right to left.
    let line = format!("abc \u{202e}{}\u{202c} tail", "word ".repeat(1_400));
    let start = line.find("word").unwrap() + 5 * 700;
    let mut host = one(&line);
    host.field.place_caret(start, false);
    let mut input = Input::new(Clipboard::default());
    input.focus(&mut host, true);
    paint(&host.field, &host.metrics, 1, true);
    assert_eq!(background::held(), 1);
    let request = pending_slot(&host.field);

    assert!(left(&mut input, &mut host));
    assert!(left(&mut input, &mut host));
    assert!(input.key(&mut host, 0x78, Some("x"), TextFieldModifiers::default()));
    assert!(input.key(&mut host, 0xff53, None, TextFieldModifiers::default()));
    input.poll(&mut host, Instant::now());
    assert_eq!(host.field.text(), line);
    assert_eq!(host.field.caret(), start);
    assert!(request.upgrade().is_some(), "waiting input cancels nothing");

    // The exact line arrives: Left moves on through the override, to later
    // letters, then the letter goes in, and the move back waits again for
    // the line the letter changed.
    assert!(background::step());
    input.poll(&mut host, Instant::now());
    let typed = format!("{}x{}", &line[..start + 2], &line[start + 2..]);
    assert_eq!(host.field.text(), typed);
    assert_eq!(host.field.caret(), start + 3);
    assert_eq!(background::held(), 1);
    assert!(background::step());
    input.poll(&mut host, Instant::now());
    assert_eq!(
        host.field.caret(),
        start + 2,
        "Right moves back to earlier letters"
    );

    host.field.insert("y");
    paint(&host.field, &host.metrics, 1, true);
    let area = view(&host.field, &host.metrics).area;
    let (x, y) = (f64::from(area.x + 101), f64::from(area.y + 5));
    let caret = host.field.caret();
    assert!(input.press_at(&mut host, x, y, false, Instant::now()));
    assert!(input.release(&mut host));
    assert_eq!(host.field.caret(), caret);
    assert!(background::step());
    let expected = host.text_field().unwrap().try_caret_at(x).unwrap();
    input.poll(&mut host, Instant::now());
    assert_eq!(host.field.caret(), expected.byte);
    assert!(!host.field.dragging());
    assert_eq!(
        host.field.inline_shapes.get(),
        0,
        "no key, press or paint shaped the whole line on the window's thread"
    );
}

#[test]
fn a_window_key_waits_too_and_held_input_is_handed_back_never_lost() {
    let _held = Held::new();
    let line = format!("abc \u{202e}{}\u{202c}", "word ".repeat(1_400));
    let start = seeddesk_ui::text_layout::floor_grapheme_boundary(&line, line.len() / 2);
    let mut host = one(&line);
    host.field.place_caret(start, false);
    let mut input = Input::new(Clipboard::default());
    input.focus(&mut host, true);
    paint(&host.field, &host.metrics, 1, true);
    assert!(left(&mut input, &mut host));

    // Enter is the window's, yet it waits its turn too: nothing is laid out
    // here to hurry the move ahead of it.
    assert!(input.key(&mut host, 0xff0d, None, TextFieldModifiers::default()));
    assert!(input.take_unclaimed().is_none());
    assert_eq!(host.field.caret(), start);
    assert!(background::step());
    input.poll(&mut host, Instant::now());
    assert_eq!(host.field.caret(), start + 1);
    assert!(matches!(
        input.take_unclaimed(),
        Some(Unclaimed::Key { keysym: 0xff0d, .. })
    ));
    assert_eq!(host.field.inline_shapes.get(), 0);

    // Letters held behind a move for a field the host then leaves come
    // back to the host, never dropped.
    host.field.insert("z");
    paint(&host.field, &host.metrics, 1, true);
    assert!(left(&mut input, &mut host));
    assert!(input.key(&mut host, 0x71, Some("q"), TextFieldModifiers::default()));
    host.field = Field::new("other");
    input.poll(&mut host, Instant::now());
    assert!(!input.holding());
    assert!(matches!(
        input.take_unclaimed(),
        Some(Unclaimed::Key { keysym: 0xff51, .. })
    ));
    match input.take_unclaimed() {
        Some(Unclaimed::Key {
            typed: Some(typed), ..
        }) => assert_eq!(typed.text(), "q"),
        _ => panic!("the typed letter comes back"),
    }
    assert_eq!(host.field.text(), "other");
}

fn candidate(field: &mut Field, cursor: i32) {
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
                        text: "候補".into(),
                        cursor_begin: cursor,
                        cursor_end: cursor,
                    }),
                    ..Update::default()
                },
            },
        )
        .unwrap();
}

fn marks(field: &Field, text: &Text) -> (Vec<Rect>, Vec<Rect>, i32) {
    let drawing = RetainedDrawing::new(&view(field, text), true, Instant::now());
    (drawing.selections, drawing.underlines, drawing.x)
}

#[test]
fn a_whole_selection_and_a_preedit_are_marked_exactly_and_kept_while_pending() {
    let _held = Held::new();
    let text = Text::new().unwrap();
    let line = "abc אבג def ".repeat(600);
    let mut field = Field::new(line.as_str());
    field.place_caret(0, false);
    field.place_caret(line.len(), true);
    paint(&field, &text, 1, true);
    assert!(background::step());
    let (selections, _, x) = marks(&field, &text);
    let selection_view = view(&field, &text);
    let geometry = RetainedLine::new(&selection_view).geometry.unwrap();
    let expected: Vec<_> = geometry
        .selection_rectangles(0..line.len())
        .into_iter()
        .map(|r| {
            Rect::new(
                x + r.x.round() as i32,
                selection_view.area.y + 3,
                r.width.round().max(1.0) as i32,
                selection_view.area.height - 6,
            )
        })
        .collect();
    assert!(!expected.is_empty());
    assert_eq!(
        selections, expected,
        "the whole selection, far past any view"
    );

    // A preedit is a new state; meanwhile the exact marks before it stay.
    let middle = seeddesk_ui::text_layout::floor_grapheme_boundary(&line, line.len() / 2);
    field.place_caret(middle, false);
    let (_, _, settled) = marks(&field, &text);
    candidate(&mut field, 0);
    let (kept_selections, kept_underlines, kept_x) = marks(&field, &text);
    assert_eq!(background::held(), 1);
    assert!(kept_selections.is_empty() && kept_underlines.is_empty());
    assert_eq!(kept_x, settled);
    assert!(background::step());
    let (_, underlines, x) = marks(&field, &text);
    let view = view(&field, &text);
    let line = RetainedLine::new(&view);
    let preedit = field.preedit_range().unwrap();
    let range = line.mapping.display(preedit.start, &line.shown)
        ..line.mapping.display(preedit.end, &line.shown);
    let expected: Vec<_> = line
        .geometry
        .unwrap()
        .selection_rectangles(range)
        .into_iter()
        .map(|r| {
            Rect::new(
                x + r.x.round() as i32,
                view.area.bottom() - 5,
                (r.width.round().max(1.0) as i32).max(2),
                2,
            )
        })
        .collect();
    assert!(!expected.is_empty());
    assert_eq!(underlines, expected);
    assert_eq!(field.inline_shapes.get(), 0);
}

#[test]
fn masking_revealing_and_closing_end_custody_of_pending_lines() {
    let _held = Held::new();
    let text = Text::new().unwrap();
    let mut field = Field::secret();
    field.insert(&"s".repeat(5_000));
    paint(&field, &text, 1, false);
    let masked = pending_slot(&field);
    let sources = background::held_sources();
    assert_eq!(sources.len(), 1);
    assert!(sources[0].upgrade().is_some_and(|s| s.starts_with('•')));

    // Revealing drops the masked request. The long revealed line is laid out
    // in the background like any other, and masking it again ends that
    // request and its copy of the source at once.
    field.set_secret(false);
    assert_eq!(background::held(), 0);
    assert!(masked.upgrade().is_none());
    assert!(sources[0].upgrade().is_none());
    paint(&field, &text, 1, false);
    let revealed = pending_slot(&field);
    let revealed_source = background::held_sources();
    assert!(revealed_source[0]
        .upgrade()
        .is_some_and(|s| s.starts_with('s')));
    field.set_secret(true);
    assert_eq!(background::held(), 0);
    assert!(revealed.upgrade().is_none());
    assert!(revealed_source[0].upgrade().is_none());
    assert_eq!(field.inline_shapes.get(), 0);

    // A short revealed line is laid out where it is shown and kept nowhere.
    let mut short = Field::secret();
    short.insert("short secret");
    short.set_secret(false);
    paint(&short, &text, 1, false);
    assert_eq!(background::held(), 0);
    assert!(short.inline.borrow().is_none());

    // Masked and closing: queued and answered requests alike go.
    paint(&field, &text, 1, false);
    let queued = pending_slot(&field);
    let source = background::held_sources();
    assert!(background::step());
    assert!(queued.upgrade().is_some(), "the answer waits for its field");
    field.insert("t");
    paint(&field, &text, 1, false);
    assert!(queued.upgrade().is_none(), "an unadopted answer is dropped");
    let waiting = pending_slot(&field);
    drop(field);
    assert_eq!(background::held(), 0);
    assert!(waiting.upgrade().is_none());
    assert!(source.iter().all(|s| s.upgrade().is_none()));
}

#[test]
fn repaints_reuse_the_placement_until_caret_selection_or_width_move() {
    let text = Text::new().unwrap();
    let mut field = Field::new("w".repeat(8_000));
    field.place_caret(4_000, false);
    paint(&field, &text, 1, true);
    let placements = PLACEMENTS.get();
    for _ in 0..3 {
        paint(&field, &text, 1, true);
        view(&field, &text).cursor_rectangle();
    }
    assert!(
        PLACEMENTS.get() <= placements + 1,
        "a blink or a turn of the loop measures nothing again"
    );
    let settled = PLACEMENTS.get();
    paint(&field, &text, 1, true);
    assert_eq!(PLACEMENTS.get(), settled);
    field.place_caret(4_001, false);
    paint(&field, &text, 1, true);
    assert_eq!(
        PLACEMENTS.get(),
        settled + 1,
        "a moved caret is placed anew"
    );
}

#[test]
fn holding_reports_the_wait_and_a_failed_layout_never_strands_input() {
    let _held = Held::new();
    let line = "abc ".repeat(2_000);
    let start = 4_000;
    let mut host = one(&line);
    host.field.place_caret(start, false);
    let mut input = Input::new(Clipboard::default());
    input.focus(&mut host, true);
    paint(&host.field, &host.metrics, 1, true);
    assert!(!input.holding(), "typing alone never waits");
    assert!(left(&mut input, &mut host));
    assert!(input.holding());

    // Failure consumes the impossible move, reports it once, and never
    // turns it into a window command or a synchronous whole-line shape.
    background::fail_next();
    assert!(background::step());
    input.poll(&mut host, Instant::now());
    assert!(!input.holding());
    assert_eq!(host.field.caret(), start);
    assert_eq!(host.field.inline_shapes.get(), 0);
    assert_eq!(host.failures, 1);
    assert!(input.take_unclaimed().is_none());
    assert_eq!(
        host.text_field().unwrap().layout_status(),
        LayoutStatus::Failed
    );
    input.poll(&mut host, Instant::now());
    assert_eq!(host.failures, 1);
    assert_eq!(
        background::held(),
        0,
        "a failed revision is not retried on poll"
    );
    assert!(input.key(&mut host, 0x78, Some("x"), TextFieldModifiers::default()));
    assert_eq!(
        host.field.text(),
        format!("{}x{}", &line[..start], &line[start..])
    );
    assert_eq!(background::held(), 1, "an edit prepares its new revision");
    assert!(background::step());
    input.poll(&mut host, Instant::now());
    assert!(host.text_field().unwrap().layout_ready());
    assert_eq!(host.field.inline_shapes.get(), 0);
}

#[test]
fn host_handback_precedes_later_typing_without_completing_the_line() {
    let _held = Held::new();
    let line = "word ".repeat(1400);
    let mut host = one(&line);
    host.field.place_caret(2000, false);
    let mut input = Input::new(Clipboard::default());
    input.focus(&mut host, true);
    assert!(left(&mut input, &mut host));
    assert!(input.key(&mut host, 0xff0d, None, TextFieldModifiers::default()));
    assert!(input.key(&mut host, 0x78, Some("x"), TextFieldModifiers::default()));
    assert!(background::step());
    input.poll(&mut host, Instant::now());
    assert_eq!(
        host.field.text(),
        line,
        "the host's Enter precedes later typing"
    );
    let event = input.take_unclaimed().expect("the field declines Enter");
    assert!(matches!(event, Unclaimed::Key { keysym: 0xff0d, .. }));
    input.route_unclaimed(|input| {
        assert!(!input.key(&mut host, 0xff0d, None, TextFieldModifiers::default()))
    });
    input.poll(&mut host, Instant::now());
    assert_eq!(
        host.field.text(),
        format!("{}x{}", &line[..1999], &line[1999..])
    );
    assert_eq!(host.field.inline_shapes.get(), 0);
}

#[test]
fn failed_preparation_keeps_the_last_exact_paint_and_never_certifies_an_excerpt() {
    let _held = Held::new();
    let text = Text::new().unwrap();
    let mut field = Field::new("word ".repeat(1400));
    paint(&field, &text, 1, false);
    assert!(background::step());
    let exact = paint(&field, &text, 1, false);
    field.insert("x");
    assert_eq!(paint(&field, &text, 1, false), exact);
    background::fail_next();
    assert!(background::step());
    assert_eq!(paint(&field, &text, 1, false), exact);
    for _ in 0..3 {
        let view = view(&field, &text);
        assert_eq!(view.layout_status(), LayoutStatus::Failed);
        assert!(!view.layout_ready());
        assert!(view.try_caret_at(50.0).is_none());
        assert!(view.try_span(0, 3).is_none());
    }
    assert_eq!(background::held(), 0);
    assert_eq!(field.inline_shapes.get(), 0);

    // The worker could not be started, with no exact drawing available yet.
    // A display-only excerpt remains available, but is never hit-testable.
    let unprepared = Field::new("new ".repeat(1600));
    background::fail_submission();
    assert!(paint(&unprepared, &text, 1, false)
        .iter()
        .any(|byte| *byte != 0));
    assert_eq!(
        view(&unprepared, &text).layout_status(),
        LayoutStatus::Failed
    );
    assert!(view(&unprepared, &text)
        .try_caret_at_point(50.0, 40.0)
        .is_none());
    assert_eq!(background::held(), 0);
    assert_eq!(unprepared.inline_shapes.get(), 0);
}

#[test]
fn failed_geometry_does_not_lose_non_shell_typing_or_turn_into_a_host_key() {
    let _held = Held::new();
    let line = "word ".repeat(1400);
    let mut host = one(&line);
    host.field.place_caret(2000, false);
    let mut input = Input::new(Clipboard::default());
    input.focus(&mut host, true);
    assert!(left(&mut input, &mut host));
    assert!(input.key(&mut host, 0x78, Some("x"), TextFieldModifiers::default()));
    assert!(input.key(&mut host, 0xff0d, None, TextFieldModifiers::default()));
    background::fail_next();
    assert!(background::step());
    input.poll(&mut host, Instant::now());
    assert_eq!(
        host.field.text(),
        format!("{}x{}", &line[..2000], &line[2000..])
    );
    assert!(matches!(
        input.take_unclaimed(),
        Some(Unclaimed::Key { keysym: 0xff0d, .. })
    ));
    assert!(
        input.take_unclaimed().is_none(),
        "the failed Left is consumed, not returned as a host key"
    );
    assert_eq!(host.failures, 1);
    assert_eq!(host.field.inline_shapes.get(), 0);
}

struct MissingGlyph;
impl crate::text::Fallback for MissingGlyph {
    fn glyph(&self, _: char, _: f32) -> Option<crate::text::Glyph> {
        None
    }
}

#[test]
fn an_unavailable_shaper_keeps_exact_paint_and_only_draws_a_bounded_first_excerpt() {
    let _held = Held::new();
    let text = Text::new().unwrap();
    let field = Field::new("abc אבג é ".repeat(900));
    paint(&field, &text, 1, false);
    assert!(background::step());
    let exact = paint(&field, &text, 1, false);

    // This is the native provider's production scalar-fallback path. Its
    // opaque fallback cannot be detached for a background worker.
    let text = text.with_fallback(MissingGlyph);
    assert!(text.line_shaper(20.0).is_none());
    assert_eq!(paint(&field, &text, 1, false), exact);
    assert_eq!(view(&field, &text).layout_status(), LayoutStatus::Failed);
    assert_eq!(field.inline_shapes.get(), 0);

    // Without an old exact placement, even a failed provider shows content
    // from a short excerpt; that drawing is never certified for input.
    let unprepared = Field::new("fj abc אבג é ".repeat(900));
    let excerpts = EXCERPT_BYTES.get();
    assert!(paint(&unprepared, &text, 1, false)
        .iter()
        .any(|byte| *byte != 0));
    assert!(EXCERPT_BYTES.get() - excerpts <= 2 * EXCERPT + 8);
    let drawing = RetainedDrawing::new(&view(&unprepared, &text), false, Instant::now());
    let range = drawing.line.excerpt.as_ref().unwrap();
    assert!(range.start > 0);
    let geometry = drawing.line.geometry.as_ref().unwrap();
    assert_eq!(geometry.source_len, unprepared.text().len());
    assert!(geometry
        .glyphs
        .iter()
        .all(|glyph| glyph.source.start >= range.start && glyph.source.end <= range.end));
    for _ in 0..3 {
        let view = view(&unprepared, &text);
        assert_eq!(view.layout_status(), LayoutStatus::Failed);
        assert!(!view.layout_ready());
        assert!(view.try_caret_at(50.0).is_none());
        assert!(view.try_caret_at_point(50.0, 40.0).is_none());
        assert!(view.try_span(0, 3).is_none());
    }
    assert_eq!(background::held(), 0);
    assert_eq!(unprepared.inline_shapes.get(), 0);

    // The explicitly synchronous compatibility query retains its contract.
    assert!(view(&unprepared, &text).caret_at(50.0).byte <= unprepared.text().len());
    assert_eq!(unprepared.inline_shapes.get(), 1);
    assert!(view(&unprepared, &text).layout_ready());
}

#[test]
fn a_scalar_only_provider_bounds_display_metrics_and_does_not_retry_a_failed_revision() {
    #[derive(Default)]
    struct Scalar {
        longest: std::cell::Cell<usize>,
        requests: std::cell::Cell<usize>,
    }
    impl Metrics for Scalar {
        fn measure(&self, text: &str, _: f32) -> i32 {
            self.longest.set(self.longest.get().max(text.len()));
            text.chars().count() as i32 * 10
        }
        fn line_shaper(&self, _: f32) -> Option<crate::text::LineShaper> {
            self.requests.set(self.requests.get() + 1);
            None
        }
    }
    let _held = Held::new();
    let text = Scalar::default();
    let mut field = Field::new("abc\né界 ".repeat(1000));
    field.place_caret(4500, false);
    field.place_caret(4600, true);
    let view = View {
        field: &field,
        text: &text,
        area: Rect::new(23, 31, 300, 40),
        size: 20.0,
    };
    for _ in 0..3 {
        let drawing = RetainedDrawing::new(&view, true, Instant::now());
        assert!(drawing.line.geometry.is_none());
        assert!(!drawing.selections.is_empty());
        assert!(drawing.line.excerpt.as_ref().unwrap().start > 0);
        assert_eq!(view.layout_status(), LayoutStatus::Failed);
        assert!(view.try_caret_at(50.0).is_none());
        assert!(view.try_span(0, 3).is_none());
    }
    assert_eq!(text.requests.get(), 1, "no repeated failed preparation");
    assert!(text.longest.get() > 0);
    assert!(text.longest.get() <= 2 * EXCERPT + 8);
    assert_eq!(field.inline_shapes.get(), 0);
    assert_eq!(background::held(), 0);
    // Scalar providers still support the old infallible full-line query.
    assert!(view.caret_at(50.0).byte <= field.text().len());
    assert!(text.longest.get() > background::BACKGROUND_BYTES);
}

#[derive(Clone, Default)]
struct WorkerGlyph {
    calls: Arc<std::sync::atomic::AtomicUsize>,
}
impl crate::text::Fallback for WorkerGlyph {
    fn glyph(&self, ch: char, size: f32) -> Option<crate::text::Glyph> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if ch != '\u{10ffff}' {
            return None;
        }
        let width = (size * 4.0).ceil() as i32;
        let height = size.ceil() as i32;
        Some(crate::text::Glyph {
            mask: vec![255; (width * height) as usize],
            width,
            height,
            left: -width / 2,
            top: -height,
            advance: size * 0.75 + 0.25,
            color: None,
        })
    }
    fn snapshot(&self) -> Option<Arc<dyn crate::text::Fallback + Sync>> {
        Some(Arc::new(self.clone()))
    }
}

#[test]
fn a_fallback_snapshot_matches_native_geometry_and_keeps_its_exact_overhang_visible() {
    let _held = Held::new();
    let fallback = WorkerGlyph::default();
    let calls = fallback.calls.clone();
    let text = Text::new().unwrap().with_fallback(fallback);
    let source = "fj \u{10ffff} אבג e\u{301} ".repeat(800);
    for scale in [1, 2, 3] {
        text.set_scale(scale);
        let before = calls.load(std::sync::atomic::Ordering::Relaxed);
        let shaper = text.line_shaper(20.13).unwrap();
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::Relaxed),
            before,
            "capturing inputs does not rasterize anything"
        );
        let expected = text.layout_uncached_line(&source, 20.13);
        let actual = shaper.shape(&source);
        assert_eq!(&actual, &*expected, "scale {scale}");
        let legacy = actual
            .glyphs
            .iter()
            .find(|g| g.face.0 >> 32 == u32::MAX as u64)
            .expect("the custom glyph is in the prepared line");
        let metrics = shaper.glyph_metrics(legacy.face, legacy.glyph).unwrap();
        assert!(metrics.left < 0 && metrics.width > 4 * metrics.advance as i32);
    }

    text.set_scale(1);
    let field = Field::new(source);
    paint(&field, &text, 1, false);
    assert_eq!(view(&field, &text).layout_status(), LayoutStatus::Pending);
    assert!(background::step());
    let actual = paint(&field, &text, 1, false);
    assert!(view(&field, &text).layout_ready());
    assert_eq!(field.inline_shapes.get(), 0);
    let drawing = RetainedDrawing::new(&view(&field, &text), false, Instant::now());
    let mut expected = vec![0; actual.len()];
    let area = view(&field, &text).area;
    let mut canvas = Canvas::new(&mut expected, WIDTH as i32, HEIGHT as i32, 1);
    canvas.clipped(area, |canvas| {
        text.draw_layout(
            canvas,
            (
                f64::from(drawing.x),
                f64::from(text.centred_baseline(area, 20.0)),
            ),
            drawing.line.geometry.as_ref().unwrap(),
            20.0,
            Ink::solid(0xffffffff),
        );
    });
    assert_eq!(
        actual, expected,
        "indexed fallback ink matches the full exact paint"
    );
}

#[test]
fn content_snapshots_keep_native_quantization_before_fractional_and_large_zoom() {
    use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot};
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            appearance::adopt(Snapshot::default());
        }
    }
    let _restore = Restore;
    let text = Text::new().unwrap().with_fallback(WorkerGlyph::default());
    let source = "fj \u{10ffff} abc אבג e\u{301}";
    let key = text.content_layout_key();
    let native = text.content_layout_line(source, 17.137);
    let native_width = text.content_width(source, 17.137);
    let mut preferences = Snapshot::default();
    preferences.preferences.interface_font = InterfaceFont::Serif;
    appearance::adopt(preferences);
    text.set_scale(3);
    assert_eq!(
        text.content_layout_key(),
        key,
        "screen scale does not alter picture text"
    );
    assert_eq!(
        &text.content_line_shaper(17.137).unwrap().shape(source),
        &*native
    );
    for zoom in [0.013, 0.5, 1.0, 1.333333333, 37.5, 1200.0] {
        let snapshot = text
            .content_line_shaper(17.137)
            .unwrap()
            .scaled(zoom)
            .unwrap();
        let (line, measured_width) = snapshot.shape_with_width(source);
        assert_eq!(
            measured_width,
            (f64::from(native_width) * zoom).round() as i32,
            "native ceil then destination round, zoom {zoom}"
        );
        assert_eq!(line.width, (f64::from(native.width) * zoom) as f32);
        assert_eq!(line.glyphs.len(), native.glyphs.len());
        for (glyph, original) in line.glyphs.iter().zip(&native.glyphs) {
            assert_eq!(glyph.face, original.face);
            assert_eq!(glyph.glyph, original.glyph);
            assert_eq!(glyph.source, original.source);
            assert_eq!(glyph.x, (f64::from(original.x) * zoom) as f32);
            let bounds = snapshot.glyph_metrics(glyph.face, glyph.glyph).unwrap();
            let unscaled = text
                .content_line_shaper(17.137)
                .unwrap()
                .glyph_metrics(original.face, original.glyph)
                .unwrap();
            assert!(f64::from(bounds.left) <= f64::from(unscaled.left) * zoom);
            assert!(
                f64::from(bounds.left) + f64::from(bounds.width)
                    >= (f64::from(unscaled.left) + f64::from(unscaled.width)) * zoom
            );
        }
        for (stop, original) in line.carets.iter().zip(&native.carets) {
            assert_eq!(stop.caret, original.caret);
            assert_eq!(stop.x, (f64::from(original.x) * zoom) as f32);
        }
    }
    for zoom in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(text
            .content_line_shaper(17.137)
            .unwrap()
            .scaled(zoom)
            .is_none());
    }
    assert_ne!(
        Text::new().unwrap().content_layout_key(),
        Text::monospace().unwrap().content_layout_key(),
        "content face changes the key"
    );
    let replaced = text.with_fallback(WorkerGlyph::default());
    assert_ne!(
        replaced.content_layout_key(),
        key,
        "fallback replacement changes the key"
    );
}

#[test]
fn width_queries_start_preparation_without_a_final_area_and_retain_only_exact_width() {
    let _held = Held::new();
    let text = Text::new().unwrap();
    let mut field = Field::new("word ".repeat(1400));
    let mut viewport = view(&field, &text);
    viewport.area.width = 10;
    assert!(viewport.try_width().is_none());
    assert!(viewport.retained_width().is_none());
    assert_eq!(viewport.layout_status(), LayoutStatus::Pending);
    assert_eq!(background::held(), 1);
    assert!(background::step());
    let width = viewport.try_width().unwrap();
    viewport.area.width = width + 20;
    assert_eq!(
        viewport.try_width(),
        Some(width),
        "area does not invalidate preparation"
    );
    assert_eq!(background::held(), 0);
    field.insert("x");
    assert!(view(&field, &text).try_width().is_none());
    assert_eq!(view(&field, &text).retained_width(), Some(width));
    background::fail_next();
    assert!(background::step());
    assert_eq!(view(&field, &text).layout_status(), LayoutStatus::Failed);
    assert!(view(&field, &text).try_width().is_none());
    assert_eq!(view(&field, &text).retained_width(), Some(width));
    field.insert("y");
    assert!(view(&field, &text).try_width().is_none());
    assert!(background::step());
    assert!(view(&field, &text).try_width().unwrap() > width);
    assert_eq!(field.inline_shapes.get(), 0);
}

#[test]
fn scaled_width_receipts_follow_the_provider_key_without_measuring_source_on_the_loop() {
    struct Picture<'a> {
        text: &'a Text,
        zoom: std::cell::Cell<f64>,
    }
    impl Metrics for Picture<'_> {
        fn measure(&self, _: &str, _: f32) -> i32 {
            panic!("a nonwaiting width query must use its prepared receipt")
        }
        fn line_shaper(&self, size: f32) -> Option<crate::text::LineShaper> {
            self.text.content_line_shaper(size)?.scaled(self.zoom.get())
        }
        fn layout_key(&self) -> u64 {
            self.text.content_layout_key() ^ self.zoom.get().to_bits()
        }
    }
    let _held = Held::new();
    let text = Text::new().unwrap().with_fallback(WorkerGlyph::default());
    let source = "fj \u{10ffff} אבג ".repeat(900);
    let native_width = text.content_width(&source, 17.137);
    let field = Field::new(source);
    let metrics = Picture {
        text: &text,
        zoom: std::cell::Cell::new(1.333333333),
    };
    let view = View {
        field: &field,
        text: &metrics,
        area: Rect::new(0, 0, 300, 40),
        size: 17.137,
    };
    assert!(view.try_width().is_none());
    assert!(background::step());
    let first = (f64::from(native_width) * metrics.zoom.get()).round() as i32;
    assert_eq!(view.try_width(), Some(first));
    metrics.zoom.set(37.5);
    assert!(view.try_width().is_none());
    assert_eq!(
        view.retained_width(),
        Some(first),
        "old width is display-only"
    );
    assert!(!view.layout_ready());
    assert!(view.try_caret_at(30.0).is_none());
    assert!(background::step());
    assert_eq!(
        view.try_width(),
        Some((f64::from(native_width) * 37.5).round() as i32)
    );
    assert!(view.layout_ready());
    assert_eq!(field.inline_shapes.get(), 0);
}

struct Switching {
    fields: [Field; 3],
    active: Option<usize>,
    press_focus: Option<usize>,
    text: Text,
}
impl Switching {
    fn new() -> Self {
        Self {
            fields: [
                Field::new("before"),
                Field::new("word ".repeat(1400)),
                Field::new("after"),
            ],
            active: Some(0),
            press_focus: None,
            text: Text::new().unwrap(),
        }
    }
}
impl Host for Switching {
    fn text_field(&self) -> Option<View<'_>> {
        Some(view(&self.fields[self.active?], &self.text))
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        Some(&mut self.fields[self.active?])
    }
    fn focus_text_field_at(&mut self, _: f64, _: f64) -> bool {
        if let Some(field) = self.press_focus.take() {
            self.active = Some(field);
            true
        } else {
            false
        }
    }
}

#[test]
fn a_key_held_before_adoption_is_returned_when_its_host_switches_before_poll() {
    let _held = Held::new();
    // Include returning to the remembered field/None: adopt's equality
    // return must not leave an unremembered held owner behind.
    for remembered in [false, true] {
        for destination in [None, Some(0), Some(2)] {
            let mut host = Switching::new();
            let mut input = Input::new(Clipboard::default());
            if remembered {
                input.poll(&mut host, Instant::now());
            }
            host.active = Some(1);
            let owner = host.fields[1].token().0;
            let modifiers = MOD_SHIFT;
            assert!(input.key(&mut host, 0xff51, None, modifiers));
            assert!(input.key(&mut host, 0x78, Some("x"), TextFieldModifiers::default()));
            assert!(input.holds(owner));
            host.active = destination;
            assert!(input.poll(&mut host, Instant::now()));
            assert!(!input.holds(owner));
            assert!(!input.holding());
            match input
                .take_unclaimed()
                .expect("the original move is returned")
            {
                Unclaimed::Key {
                    keysym,
                    typed,
                    modifiers: returned,
                } => {
                    assert_eq!(keysym, 0xff51);
                    assert!(typed.is_none());
                    assert!(returned.shift);
                    input.route_unclaimed(|input| {
                        assert!(!input.key(&mut host, keysym, None, returned))
                    });
                }
                _ => panic!("the move stayed a key"),
            }
            match input
                .take_unclaimed()
                .expect("later accepted typing follows it")
            {
                Unclaimed::Key { keysym, typed, .. } => {
                    assert_eq!(keysym, 0x78);
                    assert_eq!(typed.as_ref().map(Typed::text), Some("x"));
                }
                _ => panic!("the letter stayed a key"),
            }
            assert!(input.take_unclaimed().is_none());
            assert_eq!(host.fields[1].text(), "word ".repeat(1400));
            assert_eq!(host.fields[0].text(), "before");
            assert_eq!(host.fields[2].text(), "after");
            assert_eq!(host.fields[1].inline_shapes.get(), 0);
        }
    }
}

#[test]
fn a_press_that_focuses_a_pending_field_is_returned_after_an_early_switch() {
    let _held = Held::new();
    for remembered in [false, true] {
        for destination in [None, Some(0), Some(2)] {
            let mut host = Switching::new();
            let mut input = Input::new(Clipboard::default());
            if remembered {
                input.poll(&mut host, Instant::now());
            }
            host.press_focus = Some(1);
            let now = Instant::now();
            assert!(input.press_at(&mut host, 50.0, 40.0, true, now));
            let owner = host.fields[1].token().0;
            assert!(input.holds(owner));
            assert!(input.release(&mut host));
            host.active = destination;
            assert!(input.poll(&mut host, now));
            assert!(!input.holds(owner));
            assert!(!input.holding());
            match input
                .take_unclaimed()
                .expect("the original press is returned")
            {
                Unclaimed::Press {
                    x,
                    y,
                    shift,
                    now: original,
                } => {
                    assert_eq!((x, y, shift, original), (50.0, 40.0, true, now));
                }
                _ => panic!("the press stayed a press"),
            }
            assert!(matches!(input.take_unclaimed(), Some(Unclaimed::Release)));
            assert!(input.take_unclaimed().is_none());
            assert!(!host.fields[1].dragging());
            assert_eq!(host.fields[1].inline_shapes.get(), 0);
        }
    }
}

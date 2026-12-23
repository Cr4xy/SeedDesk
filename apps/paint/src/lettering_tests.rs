//! Words typed onto the picture: their lines, the frame they are carried by, how they are drawn,
//! and that none of them is ever lost.
use super::lettering::{letter, Block, OnPicture};
use super::tests::app;
use super::*;
use crate::image::{refusal, Storage};
use crate::test_support::{at, open_window, AppearanceGuard, BLUE, RED};
use crate::Paint;
use seeddesk_app_widgets::field_input::Metrics;
use seeddesk_app_window::shell::test::{TestWindow, CTRL, SHIFT};
use seeddesk_app_window::shell::{Application, Keysym, Modifiers};
use std::cell::Cell;

#[derive(Clone)]
struct LetteringFallback;
impl seeddesk_app_drawing::text::Fallback for LetteringFallback {
    fn glyph(&self, character: char, _: f32) -> Option<seeddesk_app_drawing::text::Glyph> {
        (character == '\u{10ffff}').then(|| seeddesk_app_drawing::text::Glyph {
            mask: vec![255; 35],
            width: 5,
            height: 7,
            left: 1,
            top: -7,
            advance: 7.25,
            color: None,
        })
    }
    fn snapshot(&self) -> Option<Arc<dyn seeddesk_app_drawing::text::Fallback + Sync>> {
        Some(Arc::new(self.clone()))
    }
}

#[test]
fn lettering_metrics_follow_native_painted_pixels_carets_and_selection_at_every_zoom() {
    use seeddesk_ui::text_layout::Caret;
    let faces = [
        (Text::new().unwrap(), "HHH"),
        (Text::monospace().unwrap(), "HHH"),
        (
            Text::new().unwrap().with_fallback(LetteringFallback),
            "HH\u{10ffff}H",
        ),
    ];
    for (text, source) in faces {
        let text = Rc::new(text);
        let size = 24.0;
        let native = text.content_layout_line(source, size);
        let mut picture = Image::new(300, 90, image::WHITE).unwrap();
        // Half way up the capitals of letters this tall is nine pixels above their line.
        let block = Block::of(&text, source, (20, 51), 24, false);
        let settings = Settings {
            colour: BLUE,
            text_size: 24,
            ..Settings::default()
        };
        letter(&mut picture, &text, &block, source, settings, image::WHITE).unwrap();
        let mut expected_ink = std::collections::BTreeSet::new();
        for glyph in &native.glyphs {
            let mask = text.glyph_mask(glyph, size, None, 1).unwrap();
            for (index, coverage) in mask.mask.iter().enumerate() {
                if *coverage > 0 {
                    let x = 20
                        + glyph.x.round() as i32
                        + mask.left
                        + (index % mask.width as usize) as i32;
                    let y = 60
                        + glyph.y.round() as i32
                        + mask.top
                        + (index / mask.width as usize) as i32;
                    expected_ink.insert((x, y));
                }
            }
        }
        let painted: std::collections::BTreeSet<_> = (0..picture.height())
            .flat_map(|y| (0..picture.width()).map(move |x| (x, y)))
            .filter(|(x, y)| picture.pixel(*x, *y) != image::WHITE)
            .collect();
        assert!(!painted.is_empty());
        assert_eq!(
            painted, expected_ink,
            "native masks round into the real picture"
        );
        for zoom in [0.625, 1.25, 4.0] {
            let metrics = OnPicture {
                text: text.clone(),
                zoom: Cell::new(zoom),
            };
            let mut field = Field::new(source);
            field.select_all();
            let view = View {
                field: &field,
                text: &metrics,
                area: Rect::new(35, 10, metrics.measure(source, size) + 16, 100),
                size,
            };
            assert_eq!(view.try_width(), Some(metrics.measure(source, size)));
            for glyph in &native.glyphs {
                let span = view.try_span(glyph.source.start, glyph.source.end).unwrap();
                let at = |byte| {
                    native
                        .caret_x(Caret {
                            byte,
                            ..Caret::default()
                        })
                        .unwrap()
                };
                assert_eq!(
                    span,
                    (
                        35 + (f64::from(at(glyph.source.start)) * zoom).round() as i32,
                        35 + (f64::from(at(glyph.source.end)) * zoom).round() as i32,
                    )
                );
                // The actual raster rounds the native pen before zooming.
                // Selection/caret geometry rounds after zooming; the
                // difference stays within half a picture pixel plus one
                // window pixel, including at fractional and enlarged zoom.
                let mask = text.glyph_mask(glyph, size, None, 1).unwrap();
                let painted_left = 35.0 + f64::from(glyph.x.round() as i32 + mask.left) * zoom;
                let bound = 0.5 * zoom + 1.0;
                let geometric_left = 35.0 + f64::from(glyph.x) * zoom;
                assert!(
                    (painted_left - f64::from(mask.left) * zoom - geometric_left).abs() <= bound
                );
                let projected_right = painted_left + f64::from(mask.width) * zoom;
                let overhang =
                    f64::from((mask.left + mask.width) as f32 - glyph.advance).max(0.0) * zoom;
                assert!(painted_left >= f64::from(span.0) - bound);
                assert!(projected_right <= f64::from(span.1) + overhang + bound);
            }
            let end = native
                .caret_x(Caret {
                    byte: source.len(),
                    ..Caret::default()
                })
                .unwrap();
            assert_eq!(
                view.cursor_rectangle().x,
                35 + (f64::from(end) * zoom).round() as i32
            );
        }
    }
}

#[test]
fn lettering_metrics_identity_follows_content_face_fallback_and_zoom_only() {
    use seeddesk_ui::appearance::InterfaceFont;
    let appearance = AppearanceGuard::new();
    let mut metrics = OnPicture {
        text: Rc::new(Text::new().unwrap()),
        zoom: Cell::new(1.25),
    };
    let original = metrics.layout_key();
    assert_eq!(
        metrics.line_height(24.0),
        (f64::from(metrics.text.content_line_height(24.0)) * 1.25).round() as i32
    );
    metrics.text.set_scale(3);
    assert_eq!(metrics.layout_key(), original);
    appearance.adopt_with(|s| s.preferences.interface_font = InterfaceFont::Serif);
    assert_eq!(metrics.layout_key(), original);
    metrics.zoom.set(4.0);
    assert_ne!(metrics.layout_key(), original);
    metrics.zoom.set(1.25);
    metrics.text = Rc::new(Text::monospace().unwrap());
    assert_ne!(metrics.layout_key(), original);
    let mono = metrics.layout_key();
    metrics.text = Rc::new(Text::monospace().unwrap().with_fallback(LetteringFallback));
    assert_ne!(metrics.layout_key(), mono);
}

/// A window with the text tool in hand and these words typed from a picture pixel on.
fn typing(from: (i32, i32), lines: &[&str]) -> TestWindow<Paint> {
    let mut window = open_window();
    window.with(|paint, _| paint.app.choose_tool(Tool::Text));
    let (x, y) = at(&window.app, from.0, from.1);
    window.click(x, y);
    type_lines(&mut window, lines);
    window
}

fn type_lines(window: &mut TestWindow<Paint>, lines: &[&str]) {
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            window.chord(SHIFT, Keysym::Return);
        }
        window.type_text(line);
    }
}

fn words(window: &TestWindow<Paint>) -> &str {
    window
        .app
        .lettering
        .as_ref()
        .expect("words are being typed")
        .field
        .text()
}

/// The smallest box round every pixel that is not `ground`.
fn inked(image: &Image, ground: u32) -> Rect {
    let blank = Image::new(image.width(), image.height(), ground).unwrap();
    image.changed_in(&blank, image.bounds())
}

fn control_and_shift() -> Modifiers {
    Modifiers {
        ctrl: true,
        ..SHIFT
    }
}

/// A point on the left side of the frame round the words.
fn on_the_frame(window: &TestWindow<Paint>) -> (f64, f64) {
    let frame = window.app.words_frame().expect("a frame");
    (f64::from(frame.x), frame.middle().1)
}

#[test]
fn shift_enter_goes_on_to_another_line_and_enter_puts_all_of_them_down_as_one_step() {
    for keys in [
        (Modifiers::default(), Keysym::Return),
        (CTRL, Keysym::Return),
    ] {
        let mut window = typing((100, 100), &["one", "", "three"]);
        assert_eq!(words(&window), "one\n\nthree");
        let advance = window.app.text.content_line_height(24.0);
        let ink = inked(&window.app.image, image::WHITE);
        assert!(
            ink.height > advance * 2 && ink.height < advance * 3,
            "{ink:?}"
        );
        // The empty line between them is empty.
        let between = Rect::new(0, 100 + advance * 3 / 4, 800, advance / 2);
        assert!(
            inked(&window.app.image, image::WHITE).intersect(between) == between.intersect(ink)
        );
        let blank = Image::new(800, 600, image::WHITE).unwrap();
        assert!(
            !window.app.image.differs_in(&blank, between),
            "the line left empty"
        );
        let lettered = window.app.image.clone();
        window.chord(keys.0, keys.1);
        assert!(window.app.lettering.is_none());
        assert!(window.app.image == lettered);
        assert!(window.app.status.text().contains("three"));
        window.chord(CTRL, Keysym::z);
        assert!(window.app.image == blank, "one step takes all of them back");
        assert!(!window.app.can_undo());
        window.chord(CTRL, Keysym::y);
        assert!(window.app.image == lettered);
    }
}

#[test]
fn every_row_is_hit_and_marked_where_it_is_shown_however_far_down_and_at_every_zoom() {
    let lines: Vec<String> = (0..30).map(|row| format!("row {row}")).collect();
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    for zoom in [0.37, 1.0, 1.73] {
        let mut window = open_window();
        window.with(|paint, desk| {
            paint.app.choose_tool(Tool::Text);
            paint.app.settings.text_size = 16;
            paint.app.show_at(zoom);
            desk.redraw(paint.window);
        });
        let canvas = window.app.layout().canvas;
        let shown = window.app.placement().picture().intersect(canvas);
        let (x, y) = window
            .app
            .placement()
            .pixel(shown.middle().0, f64::from(shown.y) + 12.0);
        let from = at(&window.app, x, y);
        window.click(from.0, from.1);
        type_lines(&mut window, &lines);
        let text = words(&window).to_owned();
        let advance = f64::from(window.app.text.content_line_height(16.0));
        let starts: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(index, _)| index + 1))
            .collect();
        let mut hit = 0;
        for (row, start) in (0..).zip(&starts) {
            let middle = window
                .app
                .placement()
                .window_point(f64::from(x), f64::from(row).mul_add(advance, f64::from(y)));
            if middle.1 < f64::from(canvas.y) + 4.0 || middle.1 > f64::from(canvas.bottom()) - 20.0
            {
                continue;
            }
            hit += 1;
            window.click(middle.0 + 1.0, middle.1);
            // A second click soon after the first would choose a word.
            window.advance(std::time::Duration::from_secs(2));
            let lettering = window.app.lettering.as_ref().unwrap();
            assert_eq!(lettering.field.caret(), *start, "row {row} at {zoom}");
            let now = window.app.now();
            let marks = window.app.lettering_marks(now).unwrap();
            let caret = window
                .app
                .lettering_marks(lettering.field.caret_shown_at().unwrap_or(now))
                .unwrap()
                .caret
                .expect("a caret");
            assert!(
                f64::from(caret.y) < middle.1 && middle.1 < f64::from(caret.bottom()),
                "row {row} at {zoom}: {caret:?} round {middle:?}"
            );
            assert!(caret.intersect(marks.frame) == caret);
        }
        assert!(hit >= 10, "{hit} rows were in sight at {zoom}");
    }
}

#[test]
fn up_down_and_the_ends_of_lines_move_the_caret_and_nothing_behind_the_words() {
    let mut window = typing((100, 100), &["first", "second"]);
    window.with(|paint, _| paint.app.selection = Some(Rect::new(10, 10, 20, 20)));
    let shown = window.app.placement().window_point(0.0, 0.0);
    let caret = |window: &TestWindow<Paint>| window.app.lettering.as_ref().unwrap().field.caret();
    window.key(Keysym::Home);
    assert_eq!(caret(&window), 6);
    window.key(Keysym::Up);
    assert_eq!(caret(&window), 0);
    window.key(Keysym::Up);
    assert_eq!(caret(&window), 0, "there is no line above the first");
    window.key(Keysym::End);
    assert_eq!(caret(&window), 5);
    window.key(Keysym::Down);
    assert!((8..=11).contains(&caret(&window)), "{}", caret(&window));
    window.key(Keysym::Down);
    window.type_text("!");
    assert!(words(&window).starts_with("first\nse"));
    assert!(words(&window).ends_with("nd"));
    assert_eq!(window.app.selection, Some(Rect::new(10, 10, 20, 20)));
    assert_eq!(window.app.placement().window_point(0.0, 0.0), shown);
}

#[test]
fn what_is_chosen_is_marked_line_by_line_and_the_break_between_them_with_it() {
    let mut window = typing((100, 100), &["wide words", "", "i"]);
    window.chord(CTRL, Keysym::a);
    let now = window.app.now();
    let marks = window.app.lettering_marks(now).unwrap();
    let rows: std::collections::BTreeSet<i32> = marks.selection.iter().map(|r| r.y).collect();
    assert_eq!(rows.len(), 3, "{:?}", marks.selection);
    assert!(marks
        .selection
        .iter()
        .all(|one| one.intersect(marks.frame) == *one));
    window.type_text("x");
    assert_eq!(words(&window), "x");
    assert!(window
        .app
        .lettering_marks(now)
        .unwrap()
        .selection
        .is_empty());
}

#[test]
fn pasted_lines_stay_lines_and_nothing_of_them_is_drawn_as_a_box() {
    let mut window = typing((100, 100), &[""]);
    window.put_text_on_clipboard("a\r\nb\tc\u{2028}d\u{7}");
    window.chord(CTRL, Keysym::v);
    window.settle_transfers();
    assert_eq!(words(&window), "a\nb c\nd");
}

#[test]
fn the_frame_carries_the_words_about_and_typing_goes_on() {
    let mut window = typing((200, 200), &["carry", "me"]);
    let before = inked(&window.app.image, image::WHITE);
    let (x, y) = on_the_frame(&window);
    window.move_to(x, y);
    assert_eq!(window.app.hover, Some(Target::WordsFrame));
    assert_eq!(window.cursor(), CursorShape::Grab);
    window.press(BTN_LEFT);
    assert_eq!(window.cursor(), CursorShape::Grabbing);
    let zoom = window.app.placement().zoom();
    for step in 1..=5 {
        window.move_to(
            x + f64::from(step * 10) * zoom,
            y - f64::from(step * 6) * zoom,
        );
    }
    let after = inked(&window.app.image, image::WHITE);
    assert_eq!(after, before.offset(50, -30), "they follow the pointer");
    window.release(BTN_LEFT);
    assert_eq!(words(&window), "carry\nme");
    window.type_text("!");
    assert_eq!(words(&window), "carry\nme!", "and still have the keys");
    window.key(Keysym::Return);
    let blank = Image::new(800, 600, image::WHITE).unwrap();
    assert!(window.app.image.differs_in(&blank, blank.bounds()));
    window.chord(CTRL, Keysym::z);
    assert!(
        window.app.image == blank,
        "nothing is left where they came from"
    );
    assert!(
        !window.app.can_undo(),
        "carrying them is no step of its own"
    );
}

#[test]
fn control_and_the_arrows_move_the_words_a_pixel_or_ten_at_a_time() {
    let mut window = typing((200, 200), &["nudge"]);
    let before = inked(&window.app.image, image::WHITE);
    window.chord(CTRL, Keysym::Left);
    window.chord(CTRL, Keysym::Up);
    assert_eq!(
        inked(&window.app.image, image::WHITE),
        before.offset(-1, -1)
    );
    window.chord(control_and_shift(), Keysym::Right);
    window.chord(control_and_shift(), Keysym::Down);
    assert_eq!(inked(&window.app.image, image::WHITE), before.offset(9, 9));
    assert_eq!(words(&window), "nudge");
    let field = &window.app.lettering.as_ref().unwrap().field;
    assert_eq!((field.caret(), field.has_selection()), (5, false));
}

#[test]
fn words_pushed_off_the_picture_can_always_be_taken_hold_of_again() {
    let mut window = typing((200, 200), &["away"]);
    let bounds = window.app.image.bounds();
    for key in [Keysym::Left, Keysym::Up, Keysym::Right, Keysym::Down] {
        for _ in 0..200 {
            window.chord(control_and_shift(), key);
        }
        let frame = window.app.words_frame().unwrap();
        let canvas = window.app.layout().canvas;
        assert!(!frame.intersect(canvas).is_empty(), "{key:?}: {frame:?}");
        let area = window.app.words_area().unwrap();
        let shown = window.app.placement().window_rect(bounds);
        assert!(!area.intersect(shown).is_empty(), "{key:?}: {area:?}");
    }
}

#[test]
fn bold_letters_are_heavier_where_they_stood_and_both_switches_restyle_what_is_typed() {
    let mut window = typing((200, 200), &["HIH"]);
    let dark = |image: &Image| {
        image
            .argb()
            .iter()
            .filter(|pixel| **pixel != image::WHITE)
            .count()
    };
    let plain = window.app.image.clone();
    let (bold, backed) = {
        let layout = window.app.layout();
        (layout.bold, layout.backed)
    };
    window.click_in(bold);
    assert!(window.app.settings.bold && window.app.lettering.is_some());
    let heavy = window.app.image.clone();
    assert!(dark(&heavy) > dark(&plain) * 11 / 10);
    let (thin, thick) = (inked(&plain, image::WHITE), inked(&heavy, image::WHITE));
    assert_eq!(
        (thin.x, thin.y, thin.height),
        (thick.x, thick.y, thick.height)
    );
    assert!((1..=4).contains(&(thick.width - thin.width)));

    window.with(|paint, _| paint.app.secondary = RED);
    window.click_in(backed);
    let on_a_box = window.app.image.clone();
    let plate = inked(&on_a_box, image::WHITE);
    assert_eq!(plate.intersect(thick), thick);
    assert!(plate.width > thick.width && plate.height > thick.height);
    assert_eq!(
        on_a_box.pixel(plate.x, plate.y),
        image::WHITE,
        "its corners are round"
    );
    let side = (plate.x + 2, plate.y + plate.height / 2);
    assert_eq!(on_a_box.pixel(side.0, side.1), RED);
    assert!(
        on_a_box.argb().contains(&0xff00_0000),
        "with the words on it"
    );
    let frame = window.app.words_frame().unwrap();
    let shown = window.app.placement().window_rect(plate);
    assert_eq!(frame.intersect(shown), shown, "and the frame goes round it");

    window.click_in(backed);
    window.click_in(bold);
    assert!(window.app.image == plain);
}

#[test]
fn the_box_takes_the_other_colour_and_shows_the_picture_through_evenly() {
    let mut app = app();
    app.choose_tool(Tool::Text);
    app.settings.colour = BLUE;
    app.secondary = RED;
    app.settings.backed = true;
    app.begin_lettering((100, 100), true);
    app.lettering.as_mut().unwrap().field.insert("MMM");
    app.redraw_lettering();
    let colours = |app: &App| {
        app.image
            .argb()
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<u32>>()
    };
    let solid = colours(&app);
    assert!(solid.contains(&RED) && solid.contains(&BLUE));
    let plate = inked(&app.image, image::WHITE);
    assert_eq!(
        app.image.pixel(plate.x + 2, plate.y + plate.height / 2),
        BLUE,
        "the right button letters in the second colour, on the first"
    );
    app.activate(Target::Opacity(50));
    let faint = colours(&app);
    // Letters half seen through show the white of the picture and nothing of their box.
    assert!(
        faint.contains(&image::blend(image::WHITE, RED, 127.0 / 255.0)),
        "{faint:x?}"
    );
    assert!(faint.contains(&image::blend(image::WHITE, BLUE, 127.0 / 255.0)));
}

#[test]
fn the_brackets_step_the_letters_size_and_are_letters_themselves_while_words_are_typed() {
    let mut window = open_window();
    window.with(|paint, _| {
        paint.app.choose_tool(Tool::Text);
        paint.app.settings.size = 4;
    });
    window.type_text("]");
    assert_eq!(window.app.settings.text_size, 32);
    window.type_text("[").type_text("[");
    assert_eq!(window.app.settings.text_size, 16);
    for _ in 0..9 {
        window.type_text("[");
    }
    assert_eq!(window.app.settings.text_size, TEXT_SIZES[0]);
    assert_eq!(window.app.settings.size, 4, "the brush is as it was");
    let (x, y) = at(&window.app, 100, 100);
    window.click(x, y).type_text("[ok]");
    assert_eq!(words(&window), "[ok]");
    let small = inked(&window.app.image, image::WHITE);
    let larger = window
        .app
        .window_commands()
        .get(WindowCommand::Larger.id())
        .map(|command| command.name.clone());
    assert_eq!(larger.as_deref(), Some("Larger letters"));
    window
        .with(|paint, desk| assert!(paint.command(desk, paint.window, WindowCommand::Larger.id())));
    let large = inked(&window.app.image, image::WHITE);
    assert!(large.width > small.width && large.height > small.height);
    assert_eq!(words(&window), "[ok]");
}

#[test]
fn words_there_is_no_memory_to_put_down_stay_typed_until_there_is() {
    let mut window = typing((100, 100), &["keep", "these"]);
    let typed = window.app.image.clone();
    let refused = |window: &mut TestWindow<Paint>, act: &dyn Fn(&mut App)| {
        refusal::refuse(Storage::Mask, 0);
        window.with(|paint, _| act(&mut paint.app));
        assert!(!refusal::pending());
        assert_eq!(words(window), "keep\nthese");
        assert!(window.app.status.is_trouble());
    };
    refused(&mut window, &|app| app.finish_lettering());
    refused(&mut window, &|app| app.choose_tool(Tool::Brush));
    assert_eq!(window.app.tool, Tool::Text, "another tool waits for them");
    refused(&mut window, &|app| app.begin_lettering((300, 300), false));
    refused(&mut window, &|app| app.run(Command::SelectAll));
    assert!(window.app.selection.is_none(), "so does anything else");
    refused(&mut window, &|app| app.open_path(Path::new("/nowhere.png")));
    assert!(!window.app.opening());
    refused(&mut window, &|app| app.request_close());
    assert!(window.app.effects.is_empty() && !window.app.standing());
    assert!(!window.app.can_undo());
    window.key(Keysym::Return);
    assert!(window.app.lettering.is_none());
    assert!(window.app.image == typed);
    assert!(window.app.can_undo());
}

#[test]
fn a_recovered_draft_has_its_lines_its_weight_and_its_box() {
    let mut original = app();
    original.choose_tool(Tool::Text);
    original.settings.bold = true;
    original.settings.backed = true;
    original.settings.text_size = 32;
    original.secondary = RED;
    original.begin_lettering((60, 80), false);
    original
        .lettering
        .as_mut()
        .unwrap()
        .field
        .insert("two\nlines");
    original.redraw_lettering();
    original.move_words((90, 120));
    let mut recovered = app();
    recovered.recover(&document::Recovery {
        name: "draft".into(),
        path: None,
        bytes: original.recovery_copy().encode().unwrap(),
    });
    let words = recovered.lettering.as_ref().unwrap();
    assert_eq!((words.field.text(), words.at), ("two\nlines", (90, 120)));
    assert!(recovered.settings == original.settings);
    assert!(recovered.image == original.image);
}

#[test]
fn the_wheel_over_the_words_turns_the_picture_larger_as_it_does_beside_them() {
    let mut window = typing((300, 200), &["zoom", "me"]);
    let (x, y) = window.app.words_area().unwrap().middle();
    window.move_to(x, y);
    let before = window.app.placement().zoom();
    window.wheel(-1, false);
    assert!(window.app.placement().zoom() > before);
    assert_eq!(words(&window), "zoom\nme");
}

#[test]
fn the_frame_is_named_as_something_to_drag() {
    let window = typing((200, 200), &["named"]);
    let (x, y) = on_the_frame(&window);
    let answer = crate::inspect::payload(&window.app, &window.text, x, y).expect("an answer");
    let last = answer.nodes.last().expect("a node");
    assert_eq!(last.label, "Frame round the words, which drags them about");
    assert!(last.interactive);
}

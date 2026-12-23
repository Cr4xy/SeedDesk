//! Numbered circles: what a press stamps, where a drag points them, and how they are counted.
use super::tests::{app, click, press_at, release_at};
use super::*;
use crate::image::{refusal, Storage};
use crate::test_support::{at, named, open_window, BLUE, RED};
use crate::view;
use crate::Paint;
use seeddesk_app_window::shell::test::{TestWindow, CTRL, NONE, SHIFT};
use seeddesk_app_window::shell::Keysym;

const BLACK: u32 = 0xff00_0000;
const YELLOW: u32 = 0xffff_ff00;

fn stamping(colour: u32) -> TestWindow<Paint> {
    let mut window = open_window();
    window.with(|paint, desk| {
        paint.app.choose_tool(Tool::Callout);
        paint.app.settings.colour = colour;
        desk.redraw(paint.window);
    });
    window
}

fn go(window: &mut TestWindow<Paint>, x: i32, y: i32) {
    let (x, y) = at(&window.app, x, y);
    window.move_to(x, y);
}

fn stamp(window: &mut TestWindow<Paint>, x: i32, y: i32) {
    go(window, x, y);
    window.press(BTN_LEFT).release(BTN_LEFT);
}

/// How many pixels of `colour` stand within `reach` of a pixel.
fn within(image: &Image, (x, y): (i32, i32), reach: i32, colour: u32) -> usize {
    (y - reach..=y + reach)
        .flat_map(|y| (x - reach..=x + reach).map(move |x| (x, y)))
        .filter(|(x, y)| image.pixel(*x, *y) == colour)
        .count()
}

#[test]
fn each_click_stamps_the_next_number_and_undo_and_redo_count_along() {
    let mut window = stamping(BLUE);
    let mut pictures = vec![window.app.image.clone()];
    for (number, x) in [(1, 100), (2, 200), (3, 300)] {
        assert_eq!(window.app.next_callout, number);
        stamp(&mut window, x, 100);
        assert!(window.app.status.text().contains(&number.to_string()));
        pictures.push(window.app.image.clone());
    }
    // The three numbers are three pictures.
    let cropped = |image: &Image, x: i32| image.cropped(Rect::new(x - 20, 80, 40, 40)).unwrap();
    let last = &pictures[3];
    assert!(cropped(last, 100) != cropped(last, 200));
    assert!(cropped(last, 200) != cropped(last, 300));
    window.chord(CTRL, Keysym::z);
    assert_eq!(window.app.next_callout, 3);
    assert!(window.app.image == pictures[2]);
    stamp(&mut window, 400, 300);
    assert!(
        cropped(&window.app.image.clone(), 200) == cropped(last, 200)
            && window
                .app
                .image
                .cropped(Rect::new(380, 280, 40, 40))
                .unwrap()
                == cropped(last, 300),
        "the one put back is numbered 3 again"
    );
    assert_eq!(window.app.next_callout, 4);
    for picture in pictures[..3].iter().rev() {
        window.chord(CTRL, Keysym::z);
        assert!(window.app.image == *picture);
    }
    assert_eq!(window.app.next_callout, 1);
    for number in [2, 3, 4] {
        window.chord(CTRL, Keysym::y);
        assert_eq!(window.app.next_callout, number);
    }
}

#[test]
fn only_steps_that_count_take_the_count_with_them() {
    let mut app = app();
    app.choose_tool(Tool::Callout);
    click(&mut app, 100, 100);
    click(&mut app, 200, 100);
    app.choose_tool(Tool::Brush);
    click(&mut app, 300, 300);
    app.activate(Target::RestartCallouts);
    assert_eq!(app.next_callout, 1);
    app.run(Command::Undo);
    assert_eq!(app.next_callout, 1, "a brush stroke counts nothing");
    app.run(Command::Undo);
    assert_eq!(app.next_callout, 2);
    app.run(Command::Redo);
    assert_eq!(app.next_callout, 3, "and after the second comes a third");
}

#[test]
fn another_picture_counts_from_one_and_going_back_to_this_one_goes_on_where_it_was() {
    let mut app = app();
    app.choose_tool(Tool::Callout);
    click(&mut app, 100, 100);
    click(&mut app, 200, 100);
    let step = app.new_picture();
    app.carry_out(step);
    assert_eq!(app.next_callout, 1);
    app.run(Command::Undo);
    assert_eq!(app.next_callout, 3);
    app.run(Command::Redo);
    assert_eq!(app.next_callout, 1);

    let scratch = seeddesk_app_storage::test_support::Directory::new("paint-callouts");
    let path = scratch.path.join("another.png");
    let picture = Image::new(40, 30, RED).unwrap();
    seeddesk_atomic_file::write(&path, formats::encode(&picture).unwrap()).unwrap();
    app.next_callout = 7;
    app.document.set_unsaved(false, Instant::now());
    app.open_path(&path);
    app.tick(0);
    assert!(app.image == picture);
    assert_eq!(app.next_callout, 1);
}

#[test]
fn the_number_is_in_whichever_of_black_and_white_reads_and_a_line_parts_it_from_its_ground() {
    for (colour, ink) in [
        (YELLOW, BLACK),
        (image::WHITE, BLACK),
        (BLUE, image::WHITE),
        (0xff00_2000, image::WHITE),
    ] {
        let mut window = stamping(colour);
        window.with(|paint, _| paint.app.settings.callout_size = 44);
        stamp(&mut window, 200, 200);
        let picture = &window.app.image;
        assert!(within(picture, (200, 200), 10, ink) > 20, "{colour:x}");
        assert_eq!(picture.pixel(200 - 17, 200), colour, "{colour:x}");
        // White on white still shows where it ends.
        let rim: Vec<u32> = (176..=180).map(|x| picture.pixel(x, 200)).collect();
        assert!(
            rim.iter()
                .any(|pixel| *pixel != colour && *pixel != image::WHITE),
            "{colour:x}: {rim:x?}"
        );
        assert_eq!(picture.pixel(200 - 25, 200), image::WHITE);
    }
}

#[test]
fn dragging_past_the_circle_points_an_arrow_and_coming_back_takes_it_in() {
    let mut window = stamping(BLUE);
    go(&mut window, 300, 300);
    window.press(BTN_LEFT);
    let alone = window.app.image.clone();
    go(&mut window, 310, 300);
    assert!(window.app.image == alone, "still inside the circle");
    go(&mut window, 420, 300);
    let pointing = window.app.image.clone();
    assert_eq!(pointing.pixel(360, 300), BLUE, "its line");
    assert_eq!(pointing.pixel(418, 300), BLUE, "and its tip");
    assert_eq!(pointing.pixel(426, 300), image::WHITE);
    go(&mut window, 300, 180);
    let up = window.app.image.clone();
    assert_eq!(up.pixel(360, 300), image::WHITE, "the last one is gone");
    assert_eq!(up.pixel(300, 240), BLUE);
    go(&mut window, 304, 302);
    assert!(window.app.image == alone);
    go(&mut window, 420, 300);
    window.release(BTN_LEFT);
    assert!(window.app.image == pointing);
    assert_eq!(window.app.next_callout, 2);
    window.chord(CTRL, Keysym::z);
    assert!(window
        .app
        .image
        .argb()
        .iter()
        .all(|pixel| *pixel == image::WHITE));
}

#[test]
fn shift_holds_the_arrow_to_every_fifteen_degrees() {
    let mut window = stamping(BLUE);
    let pointed = |window: &TestWindow<Paint>| match &window.app.drag {
        Some(Drag::Callout { mark, .. }) => mark.to.expect("it points"),
        _ => panic!("nothing is being stamped"),
    };
    go(&mut window, 300, 300);
    window.press(BTN_LEFT);
    go(&mut window, 450, 304);
    assert_eq!(pointed(&window), (450, 304));
    window.hold(SHIFT);
    assert_eq!(pointed(&window), (450, 300), "at once, without a motion");
    go(&mut window, 400, 395);
    let (x, y) = pointed(&window);
    assert_eq!(x - 300, y - 300);
    window.hold(NONE);
    assert_eq!(pointed(&window), (400, 395));
}

#[test]
fn a_numbers_ink_stays_inside_its_circle_however_long_it_is() {
    let text = Text::new().unwrap();
    for size in CALLOUT_SIZES {
        for number in [1, 10, 88, 188, 4000] {
            let mut image = Image::new(100, 100, 0xff80_8080).unwrap();
            let mark = Callout {
                at: (50, 50),
                to: None,
                number,
            };
            let settings = Settings {
                colour: YELLOW,
                callout_size: size,
                ..Settings::default()
            };
            mark.draw(&mut image, &text, settings).unwrap();
            let reach = f64::from(size) / 2.0;
            let (mut left, mut right) = (100, 0);
            let mut inked = 0;
            for y in 0..100 {
                for x in 0..100 {
                    let away = f64::from(x - 50).hypot(f64::from(y - 50));
                    let pixel = image.pixel(x, y);
                    // Dark inside the rim is the number's.
                    if away < reach - 1.5 && pixel & 0xff00 < 0x8000 {
                        assert!(away < reach - 2.0, "{number} at {size} reaches {x},{y}");
                        inked += 1;
                        (left, right) = (left.min(x), right.max(x));
                    }
                }
            }
            assert!(inked > 5, "{number} at {size}");
            assert!(
                ((left + right) - 100).abs() <= 2,
                "{number} at {size} is off its middle"
            );
        }
    }
}

#[test]
fn the_circle_it_would_stamp_follows_the_pointer_until_it_is_pressed() {
    let mut window = stamping(RED);
    for size in CALLOUT_SIZES {
        window.with(|paint, _| paint.app.settings.callout_size = size);
        go(&mut window, 200 + size, 200);
        let (x, y) = window.app.pointer.unwrap();
        let mark = view::mark_bounds(&window.app);
        let across = f64::from(size) * window.app.placement().zoom();
        assert!(mark.holds(x, y));
        assert!(
            (f64::from(mark.width) - across - 6.0).abs() <= 3.0,
            "{mark:?} {across}"
        );
    }
    window.press(BTN_LEFT);
    assert!(
        view::mark_bounds(&window.app).is_empty(),
        "then the circle itself is there"
    );
    window.release(BTN_LEFT);
    assert!(!view::mark_bounds(&window.app).is_empty());
}

#[test]
fn the_controls_beside_the_tools_choose_the_size_and_count_from_one_again() {
    let mut window = open_window();
    window.type_text("n");
    assert_eq!(window.app.tool, Tool::Callout);
    let layout = window.app.layout();
    let sizes: Vec<i32> = layout.callout_sizes.iter().map(|(size, _)| *size).collect();
    assert_eq!(sizes, CALLOUT_SIZES);
    window.click_in(layout.callout_sizes[3].1);
    assert_eq!(window.app.settings.callout_size, 60);
    window.type_text("[");
    assert_eq!(window.app.settings.callout_size, 44);
    stamp(&mut window, 100, 100);
    stamp(&mut window, 200, 100);
    let says = |window: &TestWindow<Paint>, words: &str| {
        window.shown_lines().iter().any(|(line, _)| line == words)
    };
    assert!(says(&window, "#3"));
    window.click_in(layout.restart);
    assert!(says(&window, "#1"));
    assert!(window.app.status.text().contains('1'));
    stamp(&mut window, 300, 100);
    assert_eq!(window.app.next_callout, 2);
}

#[test]
fn a_colour_that_lays_nothing_stamps_and_counts_nothing_and_a_faint_one_is_even() {
    let mut app = app();
    app.choose_tool(Tool::Callout);
    app.settings.colour = image::TRANSPARENT;
    click(&mut app, 100, 100);
    assert_eq!((app.next_callout, app.can_undo()), (1, false));
    app.settings.colour = BLUE;
    app.settings.opacity = 50;
    let (x, y) = at(&app, 100, 100);
    press_at(&mut app, (x, y));
    let (x, y) = at(&app, 200, 100);
    app.pointer_moved(x, y);
    release_at(&mut app, (x, y));
    let half = image::blend(image::WHITE, BLUE, 127.0 / 255.0);
    assert_eq!(app.image.pixel(88, 100), half);
    assert_eq!(
        app.image.pixel(150, 100),
        half,
        "its line is as faint as its circle"
    );
    let joint: std::collections::BTreeSet<u32> =
        (108..=125).map(|x| app.image.pixel(x, 100)).collect();
    assert_eq!(joint.len(), 1, "and no darker where they meet: {joint:x?}");
}

#[test]
fn a_callout_is_undone_from_its_own_box_alone_and_one_refused_its_memory_is_not_counted() {
    let mut app = app();
    app.choose_tool(Tool::Callout);
    refusal::refuse(Storage::Mask, 2);
    click(&mut app, 100, 100);
    assert!(app.status.is_trouble());
    assert_eq!((app.next_callout, app.can_undo()), (1, false));
    assert!(app.image.argb().iter().all(|pixel| *pixel == image::WHITE));
    // One over the corner is cut off there.
    click(&mut app, 2, 2);
    assert_eq!(app.next_callout, 2);
    assert!(app.history.bytes() < 64 * 64 * 4, "{}", app.history.bytes());
    app.run(Command::Undo);
    assert!(app.image.argb().iter().all(|pixel| *pixel == image::WHITE));
    app.key(&named(Key::Escape));
}

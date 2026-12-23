//! Edits that must leave selections, masks and history exactly as the person
//! would expect them.
use super::tests::{app, click, key, press_at, pull_handle, release_at};
use super::*;
use crate::test_support::{at, hold_work, named, plain_floating, BLUE, RED};

/// A white picture with a blue corner piece, chosen by its exact shape.
fn chosen_corner() -> App {
    let mut app = app();
    app.image = Image::new(200, 150, image::WHITE).unwrap();
    for (x, y) in [(2, 2), (2, 3), (2, 4), (3, 4), (4, 4)] {
        app.image.set(x, y, BLUE);
    }
    app.run(Command::ZoomActual);
    app.choose_tool(Tool::Select);
    app.settings.selecting = Selecting::Shape;
    click(&mut app, 2, 3);
    assert_eq!(app.selection, Some(Rect::new(2, 2, 3, 3)));
    assert!(app.chosen_shape().is_some());
    app
}

fn share(app: &App, x: i32, y: i32) -> u8 {
    app.chosen_shape().expect("the exact shape").share(x, y)
}

#[test]
fn a_nudged_selection_stops_at_the_edge_with_its_size_and_shape() {
    let mut app = chosen_corner();
    app.key(&named(Key::Right));
    assert_eq!(app.selection, Some(Rect::new(3, 2, 3, 3)));
    assert_eq!((share(&app, 3, 3), share(&app, 5, 2)), (255, 0));
    for _ in 0..8 {
        app.key(&named(Key::Left));
        app.key(&named(Key::Up));
    }
    assert_eq!(app.selection, Some(Rect::new(0, 0, 3, 3)));
    assert_eq!((share(&app, 0, 1), share(&app, 2, 0)), (255, 0));
    app.shape = None;
    app.selection = Some(Rect::new(190, 100, 10, 50));
    let mut far = named(Key::Down);
    far.modifiers.shift = true;
    for _ in 0..8 {
        app.key(&far);
        app.key(&named(Key::Right));
    }
    assert_eq!(app.selection, Some(Rect::new(190, 100, 10, 50)));
}

#[test]
fn a_nudge_keeps_the_resampling_of_a_piece_just_let_go() {
    let mut app = app();
    app.document.opened(Path::new("kept.png"));
    let piece = Image::new(2, 2, RED).unwrap();
    app.floating = Some(plain_floating(piece.clone(), 3, 4));
    app.tool = Tool::Select;
    let held = hold_work(&mut app.image_work);
    app.scale_floating(&piece, Rect::new(3, 4, 2, 2), Rect::new(3, 4, 7, 5), true);
    app.key(&named(Key::Right));
    app.key(&named(Key::Down));
    let (job, send) = held.borrow_mut().remove(0);
    assert!(!job.cancel.load(std::sync::atomic::Ordering::Relaxed));
    send.send(work_image(job)).unwrap();
    app.tick(0);
    let floating = app.floating.as_ref().unwrap();
    assert_eq!(floating.bounds(), Rect::new(4, 5, 7, 5));
    // However far it is pushed, its place stays one a picture can have.
    app.floating.as_mut().unwrap().x = i32::MAX - 7;
    app.key(&named(Key::Right));
    assert_eq!(app.floating.as_ref().unwrap().x, i32::MAX - 7);
}

#[test]
fn up_and_down_move_nothing_behind_the_picker_or_words_being_typed() {
    for lettering in [false, true] {
        let mut app = app();
        if lettering {
            app.choose_tool(Tool::Text);
            click(&mut app, 100, 100);
        } else {
            app.open_picker(Choosing::First);
        }
        app.selection = Some(Rect::new(10, 10, 20, 20));
        app.key(&named(Key::Down));
        assert_eq!(app.selection, Some(Rect::new(10, 10, 20, 20)));
        app.selection = None;
        let shown = app.placement().window_point(0.0, 0.0);
        app.key(&named(Key::Up));
        assert_eq!(app.placement().window_point(0.0, 0.0), shown);
    }
}

#[test]
fn pulling_the_canvas_puts_words_down_first_and_never_brings_the_old_size_back() {
    let mut app = app();
    app.image = Image::new(200, 150, image::WHITE).unwrap();
    app.run(Command::ZoomActual);
    app.settings.colour = BLUE;
    app.choose_tool(Tool::Text);
    click(&mut app, 20, 60);
    app.lettering.as_mut().unwrap().field.insert("Hi");
    pull_handle(&mut app, Handle::BottomRight, (40.0, 30.0));
    assert!(app.lettering.is_none());
    assert_eq!((app.image.width(), app.image.height()), (240, 180));
    let blue = |app: &App| app.image.argb().contains(&BLUE);
    assert!(blue(&app), "the words are on the larger canvas");
    app.choose_tool(Tool::Brush);
    assert_eq!((app.image.width(), app.image.height()), (240, 180));
    app.run(Command::Undo);
    assert_eq!((app.image.width(), app.image.height()), (200, 150));
    assert!(blue(&app), "the resize and the words are two steps");
}

#[test]
fn a_canvas_pulled_about_carries_the_exact_shape_chosen() {
    let mut app = chosen_corner();
    app.recanvas_to(Rect::new(-20, -10, 220, 160));
    assert_eq!(app.selection, Some(Rect::new(22, 12, 3, 3)));
    assert_eq!((share(&app, 22, 13), share(&app, 24, 12)), (255, 0));
    // Cutting into it keeps what is left of it, and clears only that.
    app.recanvas_to(Rect::new(0, 14, 220, 146));
    assert_eq!(app.selection, Some(Rect::new(22, 0, 3, 1)));
    app.secondary = RED;
    app.run(Command::Delete);
    assert_eq!(app.image.pixel(23, 0), RED);
    assert_eq!(app.image.pixel(22, 1), image::WHITE);
    app.recanvas_to(Rect::new(100, 0, 100, 100));
    assert!(app.selection.is_none() && app.shape.is_none());
}

#[test]
fn enter_after_putting_a_paste_down_never_crops_and_the_crop_keys_do() {
    let mut app = app();
    app.floating = Some(plain_floating(Image::new(40, 30, RED).unwrap(), 5, 5));
    app.tool = Tool::Select;
    app.key(&named(Key::Enter));
    assert!(app.floating.is_none() && app.selection.is_some());
    app.key(&named(Key::Enter));
    assert_eq!((app.image.width(), app.image.height()), (800, 600));
    let mut crop = key('x', true);
    crop.modifiers.shift = true;
    app.key(&crop);
    assert_eq!((app.image.width(), app.image.height()), (40, 30));
}

#[test]
fn a_press_that_draws_nothing_leaves_no_step_and_no_unsaved_work() {
    let mut app = app();
    let untouched = |app: &App| !app.can_undo() && !app.document.unsaved();
    for tool in [Tool::Rectangle, Tool::Ellipse, Tool::Line, Tool::Star] {
        app.choose_tool(tool);
        let point = at(&app, 50, 50);
        app.pointer_pressed(point.0, point.1, false);
        app.pointer_released(point.0, point.1, 1);
        assert!(untouched(&app), "{tool:?}");
    }
    app.settings.colour = image::TRANSPARENT;
    for tool in [Tool::Brush, Tool::Spray, Tool::Rectangle, Tool::Glow] {
        app.choose_tool(tool);
        let (from, to) = (at(&app, 50, 50), at(&app, 90, 80));
        press_at(&mut app, from);
        release_at(&mut app, to);
        assert!(untouched(&app), "{tool:?} in no colour at all");
    }
    app.choose_tool(Tool::Polygon);
    for (x, y) in [(10, 10), (60, 10), (30, 50)] {
        click(&mut app, x, y);
    }
    app.key(&named(Key::Enter));
    assert!(app.polygon.is_none() && untouched(&app));
    app.settings.colour = image::WHITE;
    app.choose_tool(Tool::Brush);
    click(&mut app, 50, 50);
    assert!(untouched(&app), "white on white");
    app.settings.colour = BLUE;
    app.choose_tool(Tool::Rectangle);
    let (from, to) = (at(&app, 50, 50), at(&app, 90, 80));
    press_at(&mut app, from);
    release_at(&mut app, to);
    assert!(app.can_undo() && app.document.unsaved());
}

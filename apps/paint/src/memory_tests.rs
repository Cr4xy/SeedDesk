//! Refused picture operations leave picture, selection, floating piece, history, and revision
//! unchanged (or keep an interrupted stroke as one undo step) and report why.
//! Each test refuses one chosen allocation on a small picture rather than inducing real memory
//! pressure.
use super::tests::app;
use super::*;
use crate::image::{refusal, Storage};
use crate::test_support::{at, finish_scripted_save, moved, named, plain_floating, BLUE, GIB, RED};

fn press(app: &mut App, x: i32, y: i32) {
    let (x, y) = at(app, x, y);
    app.pointer_moved(x, y);
    app.pointer_pressed(x, y, false);
}

fn release(app: &mut App, x: i32, y: i32) {
    let (x, y) = at(app, x, y);
    app.pointer_moved(x, y);
    app.pointer_released(x, y, 0);
}

fn says_short_of_memory(app: &App) -> bool {
    app.status.is_trouble() && app.status.text().contains("not enough memory")
}

#[derive(Debug, PartialEq)]
struct State {
    image: Image,
    selection: Option<Rect>,
    floating: Option<(Image, i32, i32)>,
    revision: u64,
    undo: bool,
}

fn state(app: &App) -> State {
    State {
        image: app.image.clone(),
        selection: app.selection,
        floating: app
            .floating
            .as_ref()
            .map(|floating| (floating.image.clone(), floating.x, floating.y)),
        revision: app.document.revision(),
        undo: app.can_undo(),
    }
}

#[test]
fn a_first_mark_refused_its_memory_draws_nothing_and_begins_no_stroke() {
    for storage in [Storage::Mask, Storage::Pixels] {
        let mut app = app();
        app.choose_tool(Tool::Brush);
        let before = state(&app);
        refusal::refuse(storage, 0);
        press(&mut app, 100, 100);
        assert!(
            !refusal::pending(),
            "the stroke never asked for {storage:?}"
        );
        assert!(app.drag.is_none(), "{storage:?}");
        assert_eq!(state(&app), before, "{storage:?}");
        assert!(says_short_of_memory(&app), "{}", app.status.text());
        moved(&mut app, 140, 100);
        release(&mut app, 140, 100);
        assert_eq!(state(&app), before, "{storage:?}");
        press(&mut app, 100, 100);
        moved(&mut app, 140, 100);
        release(&mut app, 140, 100);
        assert_ne!(app.image, before.image, "{storage:?}");
    }
}

#[test]
fn a_stroke_refused_its_memory_part_way_keeps_what_it_drew_as_one_step() {
    for storage in [Storage::Mask, Storage::Pixels] {
        let mut app = app();
        app.choose_tool(Tool::Brush);
        let before = app.image.clone();
        press(&mut app, 100, 100);
        moved(&mut app, 120, 104);
        moved(&mut app, 130, 100);
        // Held as a recovery copy would hold it, so the next step needs
        // pixels of its own.
        let drawn = app.image.clone();
        assert_ne!(drawn, before);
        refusal::refuse(storage, 0);
        moved(&mut app, 150, 110);
        assert!(!refusal::pending(), "the step never asked for {storage:?}");
        assert!(app.drag.is_none(), "{storage:?}");
        assert_eq!(app.image, drawn, "{storage:?}");
        assert!(says_short_of_memory(&app), "{}", app.status.text());
        moved(&mut app, 170, 100);
        release(&mut app, 170, 100);
        assert_eq!(app.image, drawn, "{storage:?}");
        app.undo_step();
        assert_eq!(app.image, before, "one undo takes the whole stroke back");
    }
}

#[test]
fn a_flip_refused_its_memory_leaves_everything_as_it_was() {
    let mut app = app();
    app.image
        .fill(Rect::new(10, 10, 20, 8), RED, image::Paint::Replace)
        .unwrap();
    let before = state(&app);
    refusal::refuse(Storage::Pixels, 0);
    app.flip(Flip::Across);
    assert!(!refusal::pending());
    assert_eq!(state(&app), before);
    assert!(says_short_of_memory(&app), "{}", app.status.text());
    app.selection = Some(Rect::new(8, 8, 30, 14));
    let before = state(&app);
    refusal::refuse(Storage::Pixels, 0);
    app.flip(Flip::Down);
    assert!(!refusal::pending());
    assert_eq!(state(&app), before);
    assert!(says_short_of_memory(&app), "{}", app.status.text());
    app.flip(Flip::Down);
    assert!(app.floating.is_some());
    let before = state(&app);
    refusal::refuse(Storage::Pixels, 0);
    app.flip(Flip::Across);
    assert!(!refusal::pending());
    assert_eq!(state(&app), before);
    assert!(says_short_of_memory(&app), "{}", app.status.text());
}

#[test]
fn clearing_or_cutting_refused_its_memory_leaves_the_picture_and_its_history() {
    let mut app = app();
    app.image
        .fill(Rect::new(10, 10, 20, 8), RED, image::Paint::Replace)
        .unwrap();
    app.selection = Some(Rect::new(8, 8, 30, 14));
    let before = state(&app);
    refusal::refuse(Storage::Pixels, 0);
    app.clear_selection();
    assert!(!refusal::pending());
    assert_eq!(state(&app), before);
    assert!(says_short_of_memory(&app), "{}", app.status.text());

    app.copy(true);
    let id = app.copy_id;
    refusal::refuse(Storage::Pixels, 0);
    app.clipboard_offered(id, true);
    assert!(!refusal::pending());
    assert_eq!(state(&app), before);
    assert!(says_short_of_memory(&app), "{}", app.status.text());
}

#[test]
fn a_piece_refused_the_memory_to_land_goes_on_floating() {
    let mut app = app();
    app.floating = Some(plain_floating(Image::new(6, 4, BLUE).unwrap(), 20, 20));
    let before = state(&app);
    refusal::refuse(Storage::Pixels, 0);
    assert!(app.settle_floating().is_err());
    assert!(!refusal::pending());
    assert_eq!(state(&app), before);
    assert!(says_short_of_memory(&app), "{}", app.status.text());
    assert!(app.settle_floating().is_ok());
    assert!(app.floating.is_none());
    assert_eq!(app.image.pixel(20, 20), BLUE);
}

/// Carries a red square 20px down-right leaving a blue hole, and returns a cloned image held like a
/// recovery copy
/// so putting the square down requires allocating a new picture buffer.
fn carried_square(app: &mut App) -> Image {
    app.secondary = BLUE;
    app.image
        .fill(Rect::new(100, 100, 40, 40), RED, image::Paint::Replace)
        .unwrap();
    app.choose_tool(Tool::Select);
    app.selection = Some(Rect::new(100, 100, 40, 40));
    press(app, 110, 110);
    moved(app, 130, 130);
    release(app, 130, 130);
    let floating = app.floating.as_ref().expect("the square was lifted");
    assert_eq!((floating.x, floating.y), (120, 120));
    assert_eq!(app.image.pixel(105, 105), BLUE);
    app.image.clone()
}

/// Free memory too small for a copy of the 800 by 600 picture, but plenty
/// for a few pixels.
const TOO_LITTLE: u64 = 256 << 10;

#[test]
fn a_paste_while_the_carried_piece_cannot_be_put_down_changes_nothing() {
    use seeddesk_app_media::picture::memory::with_free;
    let pasted = formats::encode(&Image::new(4, 4, RED).unwrap()).unwrap();
    let refused = |app: &mut App| {
        let before = state(app);
        with_free(Some(TOO_LITTLE), || app.pasted_image(&pasted));
        assert_eq!(state(app), before);
        assert!(app.status.is_trouble(), "{}", app.status.text());
        assert!(
            app.status.text().contains("needs about") && app.status.text().contains("is free"),
            "{}",
            app.status.text()
        );
    };
    let mut app = app();
    let _held = carried_square(&mut app);
    refused(&mut app);
    // Undo still takes back the whole move, not a step with a hole in it.
    app.undo_step();
    assert!(app.floating.is_none());
    assert_eq!(app.image.pixel(105, 105), RED);
    assert_eq!(app.image.pixel(150, 150), image::WHITE);

    let mut app = super::tests::app();
    let _held = carried_square(&mut app);
    refused(&mut app);
    with_free(Some(GIB), || app.pasted_image(&pasted));
    assert_eq!(app.image.pixel(125, 125), RED);
    assert_eq!(app.image.pixel(105, 105), BLUE);
    let floating = app.floating.as_ref().expect("the paste floats");
    assert_eq!(floating.lifted, None);
    assert_eq!((floating.image.width(), floating.image.height()), (4, 4));
    assert!(!app.status.is_trouble(), "{}", app.status.text());
}

#[test]
fn enter_while_the_carried_piece_cannot_be_put_down_keeps_it_and_says_why() {
    use seeddesk_app_media::picture::memory::with_free;
    let enter = named(Key::Enter);
    let mut app = app();
    let _held = carried_square(&mut app);
    let before = state(&app);
    with_free(Some(TOO_LITTLE), || app.key(&enter));
    assert_eq!(state(&app), before);
    assert!(app.status.is_trouble(), "{}", app.status.text());
    assert!(
        app.status.text().contains("needs about"),
        "{}",
        app.status.text()
    );
    with_free(Some(GIB), || app.key(&enter));
    assert!(app.floating.is_none());
    assert_eq!(app.image.pixel(125, 125), RED);
    assert_eq!(app.status.text(), "Put the selection down");
}

#[test]
fn a_save_while_the_carried_piece_cannot_be_put_down_fails_and_writes_no_hole() {
    use seeddesk_app_media::picture::memory::with_free;
    use seeddesk_app_storage::test_support::Directory;
    let scratch = Directory::new("paint-unlanded-save");
    let path = scratch.path.join("kept.png");
    let mut app = app();
    let script = app.save_script.take().unwrap();
    app.document.opened(&path);
    let _held = carried_square(&mut app);
    let before = state(&app);
    with_free(Some(TOO_LITTLE), || app.run(Command::Save));
    finish_scripted_save(&script, &mut app, &path);
    assert!(!path.exists());
    assert!(app.document.unsaved());
    assert_eq!(state(&app), before);
    assert!(app.status.is_trouble(), "{}", app.status.text());
    assert!(
        app.status.text().contains("needs about"),
        "{}",
        app.status.text()
    );
    with_free(Some(GIB), || app.run(Command::Save));
    script.take_resolution().unwrap().finish(Ok(path.clone()));
    app.tick(0);
    with_free(Some(GIB), || script.take_write().unwrap().finish());
    app.tick(0);
    let saved = formats::read(&path).unwrap();
    assert_eq!(saved.pixel(125, 125), RED);
    assert_eq!(saved.pixel(105, 105), BLUE);
    assert!(!app.document.unsaved());
}

#[test]
fn an_export_while_the_carried_piece_cannot_be_put_down_fails_and_the_window_can_close() {
    use seeddesk_app_documents::commands::DOCUMENT_COMMAND_START;
    use seeddesk_app_media::picture::memory::with_free;
    let mut app = app();
    let held = app.jpeg_export.withhold_for_test();
    let _picture = carried_square(&mut app);
    let before = state(&app);
    with_free(Some(TOO_LITTLE), || {
        app.export_jpeg("carried.jpg".into(), 85);
    });
    assert!(held.borrow().is_empty());
    assert_eq!(state(&app), before);
    assert!(!app.jpeg_export.busy());
    let failure = app.jpeg_export.failures().next().unwrap().clone();
    assert_eq!(failure.path, PathBuf::from("carried.jpg"));
    assert!(
        failure.reason.to_string().contains("needs about"),
        "{}",
        failure.reason
    );
    assert_eq!(
        app.jpeg_export.state,
        crate::exports::State::Failed(failure.path.clone(), failure.reason.clone())
    );
    app.tick(0);
    assert!(app.status.is_trouble(), "{}", app.status.text());
    assert!(
        app.status.text().contains("carried.jpg"),
        "{}",
        app.status.text()
    );
    app.request_close();
    assert!(!app.close_after_export);
    assert!(app.jpeg_export.acknowledge_failure(failure.id));
    app.request_close();
    assert!(!app.close_after_export);
    assert!(app.run_window_command(DOCUMENT_COMMAND_START));
    assert!(app.effects.contains(&Effect::Exit));
}

/// A GIF of a few dozen bytes stating a 65535 by 65535 screen.
fn huge_gif() -> Vec<u8> {
    let mut file = b"GIF89a\xff\xff\xff\xff\x80\x00\x00\xff\x00\x00\x00\x00\xff".to_vec();
    file.extend(b"\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x00\x3b");
    file
}

#[test]
fn a_picture_needing_more_memory_than_is_free_is_refused_and_paint_stays_usable() {
    use seeddesk_app_media::picture::memory::{largest_attempt, with_free};
    let mut app = app();
    app.choose_tool(Tool::Brush);
    let before = state(&app);
    with_free(Some(GIB), || {
        app.pasted_image(&huge_gif());
        assert!(largest_attempt() < 1 << 20, "{}", largest_attempt());
    });
    assert_eq!(state(&app), before);
    assert!(app.status.is_trouble(), "{}", app.status.text());
    assert!(
        app.status.text().contains(
            "This 65535 × 65535 picture needs about 34 GB of memory, but only 1.1 GB is \
             free. Close other programs and try again."
        ),
        "{}",
        app.status.text()
    );
    press(&mut app, 100, 100);
    moved(&mut app, 140, 100);
    release(&mut app, 140, 100);
    assert_ne!(app.image, before.image);
}

#[test]
fn a_new_picture_needing_more_memory_than_is_free_says_how_much_in_both_languages() {
    use seeddesk_app_media::picture::memory::with_free;
    use seeddesk_app_services::regional::Language;
    let refused = with_free(Some(5 * GIB), || {
        Image::new(40_000, 40_000, crate::image::WHITE).unwrap_err()
    });
    let crate::messages::Notice::Owned(message) = &refused else {
        panic!("{refused:?}");
    };
    assert_eq!(
        message.render(Language::English).unwrap(),
        "This 40000 × 40000 picture needs about 6.4 GB of memory, but only 5.4 GB is free. \
         Close other programs and try again."
    );
    assert!(message
        .render(Language::German)
        .unwrap()
        .starts_with("Dieses Bild mit 40000 × 40000 Pixeln braucht etwa"));
}

#[test]
fn a_print_that_cannot_be_prepared_says_why_and_opens_nothing() {
    use seeddesk_app_media::picture::memory::with_free;
    let mut app = app();
    app.floating = Some(plain_floating(Image::new(4, 4, BLUE).unwrap(), 1, 1));
    let before = state(&app);
    refusal::refuse(Storage::Pixels, 0);
    app.run(Command::Print);
    assert!(!refusal::pending());
    assert!(!app.print.active());
    assert_eq!(state(&app), before);
    assert!(app.status.is_trouble(), "{}", app.status.text());
    assert!(
        app.status
            .text()
            .starts_with("The picture could not be printed: There is not enough memory"),
        "{}",
        app.status.text()
    );

    let mut app = super::tests::app();
    app.image = with_free(Some(GIB), || Image::new(2_000, 2_000, RED)).unwrap();
    with_free(Some(1 << 20), || app.run(Command::Print));
    assert!(!app.print.active());
    assert!(
        app.status.text().starts_with(
            "The picture could not be printed: This 2000 × 2000 picture needs about 16 MB \
             of memory, but only 1.0 MB is free."
        ),
        "{}",
        app.status.text()
    );
    assert!(with_free(Some(GIB), || crate::printing::document(&app)).is_ok());
}

#[test]
fn fills_and_shapes_needing_more_memory_than_is_free_change_nothing_and_say_so() {
    use seeddesk_app_media::picture::memory::with_free;
    // Large enough that every buffer the size of the picture is asked about.
    let image = with_free(Some(GIB), || Image::new(2_000, 2_000, RED)).unwrap();
    let says_how_much = |trouble: &crate::messages::Notice| {
        let text = trouble.render();
        assert!(
            text.starts_with("This 2000 × 2000 picture needs about")
                && text.ends_with("Close other programs and try again."),
            "{text}"
        );
    };
    with_free(Some(1 << 20), || {
        // A fill's map of how much of each pixel it takes.
        let refused = image.flood_area_until(0, 0, 0, || false);
        says_how_much(&refused.expect_err("the fill is refused"));
        // A shape's distances from its sides, measured before anything is
        // drawn: the picture, still sharing its pixels, is as it was.
        let mut drawn = image.clone();
        let corners = [
            (0.0, 0.0),
            (2_000.0, 0.0),
            (2_000.0, 2_000.0),
            (0.0, 2_000.0),
        ];
        let refused = drawn.fading_polygon(&corners, (0.0, 0.0), BLUE, image::Paint::Over);
        says_how_much(&refused.expect_err("the shape is refused"));
        assert_eq!(drawn, image);
    });
    with_free(Some(GIB), || {
        assert!(image.flood_area_until(0, 0, 0, || false).unwrap().is_some());
        let mut drawn = image.clone();
        let corners = [
            (0.0, 0.0),
            (2_000.0, 0.0),
            (2_000.0, 2_000.0),
            (0.0, 2_000.0),
        ];
        drawn
            .fading_polygon(&corners, (0.0, 0.0), BLUE, image::Paint::Over)
            .unwrap();
        assert_ne!(drawn, image);
    });
}

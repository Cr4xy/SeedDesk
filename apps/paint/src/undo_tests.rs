//! What Undo keeps of an edit, and that going back and forth through any run of edits shows
//! exactly the pictures that run went through.
use super::tests::app;
use super::*;
use crate::image::{refusal, Storage};
use crate::test_support::{at, moved, named, BLUE, GIB, RED};
use seeddesk_app_media::picture::memory::with_free;

fn stroke(app: &mut App, through: &[(i32, i32)]) {
    let (x, y) = at(app, through[0].0, through[0].1);
    app.pointer_moved(x, y);
    app.pointer_pressed(x, y, false);
    for (x, y) in &through[1..] {
        moved(app, *x, *y);
    }
    let last = through[through.len() - 1];
    let (x, y) = at(app, last.0, last.1);
    app.pointer_released(x, y, 0);
}

/// Every step back to the first picture and forward again has to show `pictures` in turn.
#[track_caller]
fn walks_through(app: &mut App, pictures: &[Image]) {
    assert_eq!(app.image, pictures[pictures.len() - 1]);
    for picture in pictures.iter().rev().skip(1) {
        app.run(Command::Undo);
        assert!(
            app.image == *picture,
            "{} steps are left",
            app.history.undo_steps()
        );
    }
    for picture in &pictures[1..] {
        app.run(Command::Redo);
        assert!(
            app.image == *picture,
            "{} steps on",
            app.history.undo_steps()
        );
    }
}

#[test]
fn forty_strokes_on_a_4k_picture_are_all_kept_and_undone_to_the_exact_picture() {
    with_free(Some(GIB), || {
        let mut app = app();
        app.image = Image::new(3840, 2160, image::WHITE).unwrap();
        app.fit_picture();
        app.choose_tool(Tool::Brush);
        app.settings.size = 16;
        let original = app.image.clone();
        for step in 0..MAX_HISTORY_STEPS as i32 {
            app.settings.colour = PALETTE[10 + step as usize % 20];
            let (x, y) = (200 + step % 8 * 430, 200 + step / 8 * 400);
            stroke(&mut app, &[(x, y), (x + 90, y + 60), (x + 200, y + 30)]);
        }
        assert_eq!(app.history.undo_steps(), MAX_HISTORY_STEPS);
        assert!(app.history.bytes() <= MAX_HISTORY_BYTES);
        assert!(
            app.history.bytes() < original.bytes() * 2,
            "{} bytes for what used to take forty pictures",
            app.history.bytes()
        );
        let drawn = app.image.clone();
        while app.can_undo() {
            app.run(Command::Undo);
        }
        assert!(app.image == original);
        assert_eq!(app.history.redo_steps(), MAX_HISTORY_STEPS);
        while app.can_redo() {
            app.run(Command::Redo);
        }
        assert!(app.image == drawn);
    });
}

#[test]
fn a_run_of_every_kind_of_edit_is_walked_back_and_forth_exactly() {
    let mut app = app();
    app.image = Image::new(400, 300, image::WHITE).unwrap();
    app.fit_picture();
    let mut pictures = vec![app.image.clone()];
    type Edit = fn(&mut App);
    let edits: [(&str, Edit); 16] = [
        ("stroke", |app| {
            app.choose_tool(Tool::Brush);
            app.settings.colour = RED;
            app.settings.size = 8;
            stroke(app, &[(30, 30), (90, 60), (140, 30)]);
        }),
        ("spray", |app| {
            app.choose_tool(Tool::Spray);
            stroke(app, &[(200, 40), (260, 70)]);
        }),
        ("box", |app| {
            app.choose_tool(Tool::Rectangle);
            app.settings.colour = BLUE;
            stroke(app, &[(50, 100), (80, 120), (160, 180), (130, 170)]);
        }),
        ("fill", |app| {
            app.choose_tool(Tool::Fill);
            app.settings.colour = 0xff00_a000;
            stroke(app, &[(100, 140)]);
        }),
        ("eraser", |app| {
            app.choose_tool(Tool::Eraser);
            stroke(app, &[(60, 110), (120, 160)]);
        }),
        ("gradient", |app| {
            app.choose_tool(Tool::Gradient);
            stroke(app, &[(300, 200), (380, 280)]);
        }),
        ("polygon", |app| {
            app.choose_tool(Tool::Polygon);
            app.settings.colour = RED;
            for corner in [(200, 200), (260, 210), (230, 260)] {
                stroke(app, &[corner]);
            }
            app.key(&named(Key::Enter));
        }),
        ("words", |app| {
            app.choose_tool(Tool::Text);
            stroke(app, &[(20, 250)]);
            app.lettering.as_mut().unwrap().field.insert("Words");
            app.finish_lettering();
        }),
        ("pixelate", |app| {
            app.selection = Some(Rect::new(40, 90, 90, 60));
            app.run(Command::Pixelate);
        }),
        ("clear", |app| {
            app.selection = Some(Rect::new(10, 10, 60, 40));
            app.run(Command::Delete);
        }),
        ("turn", |app| app.run(Command::RotateClockwise)),
        ("move", |app| {
            app.choose_tool(Tool::Select);
            app.selection = Some(Rect::new(100, 50, 70, 50));
            stroke(app, &[(120, 70), (160, 190), (180, 260)]);
            app.key(&named(Key::Enter));
        }),
        ("paste", |app| {
            let piece = Image::new(40, 30, BLUE).unwrap();
            app.pasted_image(&formats::encode(&piece).unwrap());
            app.key(&named(Key::Enter));
        }),
        ("flip", |app| {
            app.run(Command::Deselect);
            app.run(Command::FlipAcross);
        }),
        ("crop", |app| {
            app.selection = Some(Rect::new(20, 20, 200, 300));
            app.run(Command::Crop);
        }),
        ("stroke on the cropped picture", |app| {
            app.choose_tool(Tool::Brush);
            stroke(app, &[(30, 30), (150, 200)]);
        }),
    ];
    for (name, edit) in edits {
        edit(&mut app);
        assert!(app.floating.is_none(), "{name}");
        assert!(app.image != pictures[pictures.len() - 1], "{name}");
        pictures.push(app.image.clone());
        assert_eq!(app.history.undo_steps(), pictures.len() - 1, "{name}");
    }
    for _ in 0..2 {
        walks_through(&mut app, &pictures);
    }
    // Going half way back and drawing again ends what could be done again, and the steps before
    // still lead to the pictures they came from.
    for _ in 0..8 {
        app.run(Command::Undo);
    }
    pictures.truncate(pictures.len() - 8);
    app.choose_tool(Tool::Brush);
    stroke(&mut app, &[(350, 20), (380, 90)]);
    pictures.push(app.image.clone());
    assert!(!app.can_redo());
    walks_through(&mut app, &pictures);
}

#[test]
fn a_moved_piece_is_undone_hole_and_landing_together_whatever_was_drawn_before_it() {
    let mut app = app();
    app.choose_tool(Tool::Brush);
    app.settings.colour = RED;
    stroke(&mut app, &[(100, 100), (200, 140)]);
    let drawn = app.image.clone();
    app.choose_tool(Tool::Select);
    app.selection = Some(Rect::new(90, 90, 60, 40));
    stroke(&mut app, &[(100, 100), (400, 400)]);
    assert!(app.floating.is_some());
    assert!(app.history.newest().unwrap().image.is_patch());
    app.settle_floating().unwrap();
    let landed = app.image.clone();
    assert_eq!(app.history.undo_steps(), 2);
    assert!(app.history.newest().unwrap().image.is_patch());
    app.run(Command::Undo);
    assert!(app.image == drawn, "the hole and the landing are both gone");
    app.run(Command::Redo);
    assert!(app.image == landed);
    app.run(Command::Undo);
    app.run(Command::Undo);
    assert!(app.image == Image::new(DEFAULT_WIDTH, DEFAULT_HEIGHT, image::WHITE).unwrap());
}

#[test]
fn undo_in_the_middle_of_a_stroke_takes_back_that_stroke_alone() {
    for tool in [Tool::Brush, Tool::Rectangle] {
        let mut app = app();
        app.choose_tool(Tool::Brush);
        stroke(&mut app, &[(50, 50), (90, 70)]);
        let before = app.image.clone();
        app.choose_tool(tool);
        let (x, y) = at(&app, 300, 300);
        app.pointer_moved(x, y);
        app.pointer_pressed(x, y, false);
        moved(&mut app, 380, 350);
        assert!(app.image != before);
        app.run(Command::Undo);
        assert!(app.drag.is_none());
        assert!(app.image == before, "{tool:?}");
        // Nothing is left held that the pointer could go on with.
        moved(&mut app, 420, 380);
        app.pointer_released(0.0, 0.0, 0);
        assert!(app.image == before, "{tool:?}");
        app.run(Command::Undo);
        assert!(!app.can_undo());
        app.run(Command::Redo);
        assert!(app.image == before, "{tool:?}");
    }
}

#[test]
fn a_step_refused_its_patch_or_its_undo_keeps_every_pixel() {
    let mut app = app();
    app.choose_tool(Tool::Brush);
    let blank = app.image.clone();
    refusal::refuse(Storage::Patch, 0);
    stroke(&mut app, &[(100, 100), (160, 120)]);
    assert!(!refusal::pending());
    assert!(!app.history.newest().unwrap().image.is_patch());
    let first = app.image.clone();
    stroke(&mut app, &[(300, 300), (360, 320)]);
    assert!(app.history.newest().unwrap().image.is_patch());
    let second = app.image.clone();

    // `second` holds the picture's pixels, as a copy being saved would, so undoing needs its own.
    refusal::refuse(Storage::Pixels, 0);
    app.run(Command::Undo);
    assert!(!refusal::pending());
    assert!(app.status.is_trouble(), "{}", app.status.text());
    assert!(app.image == second);
    assert_eq!((app.history.undo_steps(), app.can_redo()), (2, false));
    app.run(Command::Undo);
    assert!(app.image == first);
    app.run(Command::Undo);
    assert!(app.image == blank);
    app.run(Command::Redo);
    app.run(Command::Redo);
    assert!(app.image == second);
}

//! The export panel: what it asks, what it exports, and that it changes nothing.
use super::super::tests::app;
use super::super::{Choosing, Drag, Target};
use super::*;
use crate::geom::Rect;
use crate::test_support::{
    chose_file, hold_work, named, open_window, plain_floating, AppearanceGuard, BLUE, RED,
};
use seeddesk_app_services::file_question::stand_in;
use seeddesk_app_storage::test_support::Directory;
use seeddesk_app_widgets::keys::Key;
use seeddesk_app_window::shell::test::{TestWindow, CTRL_SHIFT};
use seeddesk_app_window::shell::Keysym;

fn opened(app: &mut App) -> &ExportDraft {
    app.run(Command::ExportJpeg);
    app.dialog.as_ref().unwrap().export.as_ref().unwrap()
}

/// Answer the panel and File Explorer, and have the copy written to `path`.
fn export_to(app: &mut App, path: &std::path::Path) -> Image {
    let chosen = path.to_path_buf();
    let _explorer = stand_in::answering(move |_| Some(chose_file(&chosen)));
    app.key(&named(Key::Enter));
    app.tick(0);
    app.tick(0);
    assert!(app.jpeg_export.wrote(path), "{}", app.status.text());
    formats::read(path).unwrap()
}

#[track_caller]
fn assert_near(one: u32, other: u32) {
    for shift in [0, 8, 16] {
        let channel = |colour: u32| (colour >> shift & 0xff) as i32;
        assert!(
            (channel(one) - channel(other)).abs() <= 3,
            "{one:#x} is not {other:#x}"
        );
    }
}

#[test]
fn the_background_is_asked_for_only_where_the_picture_lets_it_through() {
    let mut app = app();
    assert!(!opened(&mut app).see_through);
    let stops = app.dialog.take().unwrap().stops();
    assert!(!stops.iter().any(|stop| matches!(stop, Target::Matte(_))));

    app.image.set(3, 3, 0xfeff_ffff);
    assert!(opened(&mut app).see_through);
    let dialog = app.dialog.take().unwrap();
    let stops = dialog.stops();
    assert!(stops.contains(&Target::Matte(Matte::Secondary)));
    let places = app.layout().dialog(&dialog, &app.text);
    assert_eq!(places.mattes.len(), 2);

    // A see-through pixel a floating piece covers shows nothing of a background.
    app.floating = Some(plain_floating(Image::new(8, 8, RED).unwrap(), 0, 0));
    assert!(!opened(&mut app).see_through);
}

#[test]
fn a_transparent_picture_is_written_over_the_background_chosen() {
    let directory = Directory::new("paint-export-matte");
    let mut app = app();
    app.image = Image::new(16, 16, image::TRANSPARENT).unwrap();
    for (index, (matte, secondary, shown)) in [
        (Matte::White, BLUE, image::WHITE),
        (Matte::Secondary, BLUE, BLUE),
        (Matte::Secondary, image::TRANSPARENT, image::WHITE),
    ]
    .into_iter()
    .enumerate()
    {
        app.secondary = secondary;
        assert_eq!(opened(&mut app).matte, Matte::White, "white to begin with");
        app.activate(Target::Matte(matte));
        let written = export_to(&mut app, &directory.join(format!("{index}.jpg")));
        assert_near(written.pixel(8, 8), shown);
    }
}

#[test]
fn a_piece_floating_and_words_being_typed_are_exported_and_stay_as_they_are() {
    let directory = Directory::new("paint-export-nothing-landed");
    let mut app = app();
    app.floating = Some(plain_floating(Image::new(64, 64, RED).unwrap(), 32, 32));
    let state = |app: &App| {
        (
            app.image.clone(),
            app.floating.clone(),
            app.selection,
            app.document.revision(),
            app.can_undo(),
        )
    };
    let before = state(&app);
    opened(&mut app);
    app.key(&named(Key::Escape));
    assert!(app.dialog.is_none());
    assert_eq!(state(&app), before, "giving it up changes nothing");
    opened(&mut app);
    let written = export_to(&mut app, &directory.join("floating.jpg"));
    assert_near(written.pixel(64, 64), RED);
    assert_near(written.pixel(8, 8), image::WHITE);
    assert_eq!(state(&app), before, "and so does finishing it");

    app.floating = None;
    app.settings.colour = BLUE;
    app.choose_tool(crate::tool::Tool::Text);
    let (x, y) = crate::test_support::at(&app, 200, 200);
    app.pointer_pressed(x, y, false);
    app.pointer_released(x, y, 0);
    {
        use seeddesk_app_widgets::field_input::Host;
        let text = std::rc::Rc::clone(&app.text);
        let mut host = crate::app::FieldHost {
            app: &mut app,
            text: &text,
        };
        assert!(host.insert_field_text("Kept"));
        host.text_field_changed();
    }
    let lettered = app.image.clone();
    opened(&mut app);
    let written = export_to(&mut app, &directory.join("words.jpg"));
    let blue = |image: &Image| {
        image
            .argb()
            .iter()
            .filter(|pixel| **pixel & 0xff > 0xc0 && **pixel >> 16 & 0xff < 0x60)
            .count()
    };
    assert!(blue(&written) > 20, "the words are in the copy");
    assert_eq!(app.lettering.as_ref().unwrap().field.text(), "Kept");
    assert_eq!(app.image, lettered);
    assert!(!app.can_undo());
}

#[test]
fn an_outline_is_exported_without_the_side_still_reaching_for_the_pointer() {
    let mut app = app();
    app.settings.colour = RED;
    app.choose_tool(crate::tool::Tool::Polygon);
    for at in [(100, 100), (200, 100)] {
        let (x, y) = crate::test_support::at(&app, at.0, at.1);
        app.pointer_pressed(x, y, false);
        app.pointer_released(x, y, 0);
    }
    crate::test_support::moved(&mut app, 200, 300);
    assert_eq!(app.image.pixel(200, 200), RED, "drawn towards the pointer");
    let image = opened(&mut app).shown.image.clone();
    assert_eq!(image.pixel(150, 100), RED);
    assert_eq!(image.pixel(200, 200), image::WHITE);
    assert_eq!(app.polygon.as_ref().unwrap().corners.len(), 2);
}

#[test]
fn the_size_shown_is_the_files_and_only_the_latest_way_asked_for_is_worked_out() {
    let directory = Directory::new("paint-export-estimate");
    let mut app = app();
    app.image = crate::test_support::shaded_picture(256, 256);
    let held = hold_work(&mut app.estimate_work);
    let size = |app: &App| {
        app.dialog
            .as_ref()
            .unwrap()
            .export
            .clone()
            .unwrap()
            .estimate
    };
    opened(&mut app);
    assert_eq!(size(&app), Estimate::Working(None));
    for quality in [65, 95, 30] {
        app.activate(Target::Quality(quality));
    }
    assert_eq!(held.borrow().len(), 1, "one at a time");
    let answer = |app: &mut App| {
        let (job, reply) = held.borrow_mut().remove(0);
        let quality = job.encoding.quality;
        reply.send(work_estimate(job)).unwrap();
        app.tick(0);
        quality
    };
    assert_eq!(answer(&mut app), 85);
    assert_eq!(
        size(&app),
        Estimate::Working(None),
        "that is not what stands now"
    );
    assert_eq!(answer(&mut app), 30, "those between are never worked out");
    let Estimate::Known(small) = size(&app) else {
        panic!("the size is known");
    };
    app.activate(Target::Quality(95));
    assert_eq!(size(&app), Estimate::Working(Some(small)));
    assert!(app
        .dialog
        .as_ref()
        .unwrap()
        .export
        .as_ref()
        .unwrap()
        .size_words()
        .contains("again"));
    answer(&mut app);
    let Estimate::Known(large) = size(&app) else {
        panic!("the size is known");
    };
    assert!(large > small);
    let path = directory.join("picture.jpg");
    export_to(&mut app, &path);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), large);

    // What nobody waits for any more is let go of.
    opened(&mut app);
    app.activate(Target::Quality(65));
    app.key(&named(Key::Escape));
    let (job, reply) = held.borrow_mut().remove(0);
    reply.send(work_estimate(job)).unwrap();
    app.tick(0);
    assert!(held.borrow().is_empty() && !app.estimate_work.busy());
}

#[test]
fn the_panel_is_worked_by_the_keyboard_alone() {
    let mut window = open_window();
    let before = window.app.image.clone();
    window.app_mut().app.image.set(1, 1, image::TRANSPARENT);
    window.chord(CTRL_SHIFT, Keysym::E);
    let dialog =
        |window: &TestWindow<crate::Paint>| window.app.dialog.clone().expect("the export panel");
    assert_eq!(dialog(&window).panel, Panel::Export);
    assert_eq!(dialog(&window).fields[0].text(), "85");
    // Typing replaces the quality; what is past the end is the end.
    window.type_text("400");
    assert_eq!(dialog(&window).quality(), Some(100));
    window.press_key(Key::Down);
    assert_eq!(dialog(&window).quality(), Some(99));
    let mut seen = Vec::new();
    for _ in dialog(&window).stops() {
        seen.push(dialog(&window).focused().unwrap());
        window.press_key(Key::Tab);
    }
    assert_eq!(seen, dialog(&window).stops());
    assert_eq!(dialog(&window).focus, 0, "and round again");
    window.press_key(Key::Tab).type_text(" ");
    assert_eq!(dialog(&window).quality(), Some(65));
    for _ in 0..4 {
        window.press_key(Key::Tab);
    }
    assert_eq!(
        dialog(&window).focused(),
        Some(Target::Matte(Matte::Secondary))
    );
    window.type_text(" ");
    assert_eq!(dialog(&window).export.unwrap().matte, Matte::Secondary);
    // Digits that say no number are put back by Escape, which then gives the panel up.
    window.app_mut().app.dialog.as_mut().unwrap().focus = 0;
    window.press_key(Key::End).press_key(Key::Backspace);
    window.press_key(Key::Escape);
    assert_eq!(dialog(&window).quality(), Some(65));
    window.press_key(Key::Escape);
    assert!(window.app.dialog.is_none());
    window.app_mut().app.image.set(1, 1, before.pixel(1, 1));
    assert_eq!(window.app.image, before);
}

#[test]
fn every_control_of_the_panel_fits_the_smallest_window_and_takes_its_own_press() {
    use seeddesk_ui::appearance::TextSize;
    let appearance = AppearanceGuard::new();
    for size in TextSize::CHECKED {
        appearance.adopt_with(|s| s.preferences.text_size = size);
        for see_through in [false, true] {
            let mut app = app();
            app.resized(560, 420, 1);
            if see_through {
                app.image.set(0, 0, image::TRANSPARENT);
            }
            opened(&mut app);
            let dialog = app.dialog.clone().unwrap();
            let places = app.layout().dialog(&dialog, &app.text);
            let mut areas: Vec<(Rect, Target)> = vec![(places.fields[0].2, Target::Field(0))];
            areas.extend(places.presets.iter().map(|(target, area)| (*area, *target)));
            let mattes = places.mattes.iter();
            areas.extend(mattes.map(|(matte, area)| (*area, Target::Matte(*matte))));
            areas.push((places.frame.buttons[0], Target::Cancel));
            areas.push((places.frame.buttons[1], Target::Confirm));
            let order: Vec<_> = areas.iter().map(|(_, target)| *target).collect();
            assert_eq!(order, dialog.stops(), "Tab goes the way they stand");
            for (index, (area, target)) in areas.iter().enumerate() {
                assert!(!area.is_empty());
                assert_eq!(area.intersect(app.layout().window), *area);
                assert!(area.intersect(places.size).is_empty());
                assert!(areas[index + 1..]
                    .iter()
                    .all(|(other, _)| area.intersect(*other).is_empty()));
                let (x, y) = area.middle();
                assert_eq!(places.target_at(x, y), Some(*target));
            }
            let room = |label: &str| {
                app.text
                    .measure(label, seeddesk_app_widgets::theme::text_size())
            };
            assert!(places.fields[0].1.width >= room("Quality"));
            if see_through {
                assert!(places.matte.width >= room("Background"));
            }
            assert_eq!(
                places.size.intersect(places.frame.content),
                places.size,
                "the file's size is on the panel"
            );
        }
    }
}

#[test]
fn a_screen_reader_hears_the_panels_choices_and_the_size_it_comes_to() {
    let mut window = open_window();
    window.app_mut().app.image.set(1, 1, image::TRANSPARENT);
    window.app_mut().app.run(Command::ExportJpeg);
    let nodes = crate::inspect::inventory(&window.app, &window.text, 1024).nodes;
    let find = |label: &str| {
        nodes
            .iter()
            .find(|node| node.label == label)
            .unwrap_or_else(|| panic!("{label} is not described"))
    };
    find("Export JPEG");
    assert!(nodes
        .iter()
        .any(|node| node.label.starts_with("Quality: 85")));
    assert_eq!(find("85%").interaction.checked, Some(true));
    assert_eq!(find("65%").interaction.checked, Some(false));
    assert_eq!(find("Background: White").interaction.checked, Some(true));
    let second = find("Background: Second colour");
    assert_eq!(second.interaction.checked, Some(false));
    assert!(second.interaction.supports_press);
    let size = nodes
        .iter()
        .find(|node| node.label.starts_with("File size: about"))
        .expect("what the file comes to");
    assert!(!size.interaction.supports_press);
}

#[test]
fn a_held_drag_and_an_open_picker_end_before_the_panel_opens() {
    let mut app = app();
    app.choose_tool(crate::tool::Tool::Select);
    app.floating = Some(plain_floating(Image::new(40, 40, RED).unwrap(), 10, 10));
    let (x, y) = crate::test_support::at(&app, 20, 20);
    app.pointer_moved(x, y);
    app.pointer_pressed(x, y, false);
    crate::test_support::moved(&mut app, 50, 60);
    assert!(matches!(app.drag, Some(Drag::Move { .. })));
    let image = opened(&mut app).shown.image.clone();
    assert!(app.drag.is_none());
    assert_eq!(image.pixel(45, 55), RED, "where the piece was carried to");
    assert!(app.floating.is_some());
    app.dialog = None;
    app.open_picker(Choosing::Second);
    opened(&mut app);
    assert!(app.picking().is_none());
}

#[test]
fn a_picture_too_long_for_a_jpeg_is_refused_before_anything_is_asked() {
    let mut app = app();
    app.image = Image::new(65_536, 1, RED).unwrap();
    app.run(Command::ExportJpeg);
    assert!(app.dialog.is_none());
    assert!(app.status.is_trouble());
    assert!(app.status.text().contains("65535"), "{}", app.status.text());
}

#[test]
fn a_retry_writes_the_same_way_again_with_the_piece_still_floating() {
    let directory = Directory::new("paint-export-retry-as-before");
    let folder = directory.join("missing");
    let path = folder.join("copy.jpg");
    let mut app = app();
    app.image = Image::new(16, 16, image::TRANSPARENT).unwrap();
    app.floating = Some(plain_floating(Image::new(8, 16, RED).unwrap(), 0, 0));
    app.secondary = BLUE;
    opened(&mut app);
    app.activate(Target::Quality(95));
    app.activate(Target::Matte(Matte::Secondary));
    let dialog = app.dialog.take().unwrap();
    let draft = dialog.export.clone().unwrap();
    let request = Request {
        encoding: draft.encoding(dialog.quality().unwrap()),
        shown: draft.shown,
    };
    app.export_jpeg(request, path.clone());
    app.tick(0);
    let failure = app
        .jpeg_export
        .failures()
        .next()
        .expect("no folder")
        .clone();
    assert_eq!(
        failure.encoding,
        Encoding {
            quality: 95,
            background: [0, 0, 255]
        }
    );
    std::fs::create_dir(&folder).unwrap();
    assert!(app.retry_jpeg_export(failure.id));
    app.tick(0);
    assert!(app.jpeg_export.wrote(&path));
    let written = formats::read(&path).unwrap();
    assert_near(written.pixel(2, 8), RED);
    assert_near(written.pixel(13, 8), BLUE);
    assert!(app.floating.is_some() && app.image.is_see_through());
    // Carried elsewhere, it is no longer the picture that was asked for.
    app.jpeg_export.poll();
    app.export_for_test(directory.join("gone/copy.jpg"), 85);
    app.tick(0);
    let id = app.jpeg_export.failures().next().unwrap().id;
    assert!(app.can_retry_jpeg_export(id));
    app.key(&named(Key::Right));
    assert!(!app.can_retry_jpeg_export(id));
}

#[test]
fn a_window_closing_after_a_save_stays_open_for_the_copy_asked_for_meanwhile() {
    let directory = Directory::new("paint-export-before-leaving");
    let path = directory.join("kept.png");
    let mut app = app();
    app.document.opened(&path);
    app.image.set(0, 0, RED);
    app.touched();
    let script = app.save_script.take().unwrap();
    app.request_close();
    app.key(&named(Key::Enter));
    script.take_resolution().unwrap().finish(Ok(path));
    app.tick(0);
    let write = script.take_write().expect("the save the close waits for");
    let held = app.jpeg_export.withhold_for_test();
    app.export_for_test("copy.jpg", 85);
    write.finish();
    app.tick(0);
    assert!(!app.document.unsaved(), "it was saved");
    assert!(!app.effects.contains(&super::super::Effect::Exit));
    held.borrow_mut().remove(0).1.send(Ok(())).unwrap();
    app.tick(0);
    assert!(app.jpeg_export.wrote("copy.jpg".as_ref()));
    app.request_close();
    assert!(app.effects.contains(&super::super::Effect::Exit));
}

#[test]
fn a_size_that_cannot_be_worked_out_is_said_and_the_copy_can_still_be_asked_for() {
    let mut app = app();
    let held = hold_work(&mut app.estimate_work);
    opened(&mut app);
    let (_, reply) = held.borrow_mut().remove(0);
    reply.send(Err("no memory".into())).unwrap();
    app.tick(0);
    let draft = app.dialog.as_ref().unwrap().export.as_ref().unwrap();
    assert_eq!(draft.estimate, Estimate::Failed);
    assert_eq!(draft.size_words(), "The file size could not be worked out.");
    app.activate(Target::Quality(65));
    let draft = app.dialog.as_ref().unwrap().export.as_ref().unwrap();
    assert_eq!(draft.estimate, Estimate::Working(None), "tried again");
}

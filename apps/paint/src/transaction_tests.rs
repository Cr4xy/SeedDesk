//! Command order is controlled by receipts, never thread timing.
use super::tests::app;
use super::*;
use crate::test_support::{
    chose_file, finish_scripted_save, hold_work, named, offered_clipboard_image, publish_external,
    HeldWork, BLUE, RED,
};
use seeddesk_app_storage::test_support::Directory;
use seeddesk_app_widgets::field_input::Host;

type Held = HeldWork<ImageJob, Result<Image, crate::messages::Notice>>;
fn hold(app: &mut App) -> Held {
    hold_work(&mut app.image_work)
}
fn finish(requests: &Held, app: &mut App, image: Image) {
    requests.borrow_mut().remove(0).1.send(Ok(image)).unwrap();
    app.tick(0);
}
fn picture(app: &mut App) {
    app.image = Image::new(3, 2, RED).unwrap();
}

#[test]
fn pending_undo_preserves_completed_history_and_rejects_late_success() {
    let mut app = app();
    picture(&mut app);
    app.remember_now();
    app.image.set(0, 0, BLUE);
    app.touched();
    let completed = app.image.clone();
    let revision = app.document.revision();
    let requests = hold(&mut app);
    app.resize_to(6, 4);
    app.run(Command::Undo);
    assert_eq!(app.image, completed);
    assert_eq!(app.document.revision(), revision);
    assert!(app.can_undo());
    finish(&requests, &mut app, Image::new(6, 4, BLUE).unwrap());
    assert_eq!(app.image, completed);
    app.run(Command::Undo);
    assert_eq!(app.image.pixel(0, 0), RED);
}

#[test]
fn same_size_correction_retires_active_and_queued_transforms() {
    for canvas in [false, true] {
        let mut app = app();
        picture(&mut app);
        let completed = app.image.clone();
        let revision = app.document.revision();
        let requests = hold(&mut app);
        app.resize_to(6, 4);
        app.resize_to(9, 6);
        if canvas {
            app.recanvas_to(app.image.bounds());
        } else {
            app.resize_to(3, 2);
        }
        finish(&requests, &mut app, Image::new(6, 4, BLUE).unwrap());
        assert!(
            requests.borrow().is_empty(),
            "cancelled queued work never starts"
        );
        assert_eq!(app.image, completed);
        assert_eq!(app.document.revision(), revision);
        assert!(!app.has_unsaved_work());
    }
}

#[test]
fn save_and_close_wait_for_transform_then_exact_save_completion() {
    let directory = Directory::new("paint-transform-save-close");
    let path = directory.join("kept.png");
    let mut app = app();
    picture(&mut app);
    app.document.opened(&path);
    let script = app.save_script.take().unwrap();
    let requests = hold(&mut app);
    app.resize_to(6, 4);
    assert!(app.has_unsaved_work());
    app.run(Command::Save);
    app.request_close();
    assert!(script.take_resolution().is_none());
    assert!(script.take_write().is_none());
    assert!(!app.effects.contains(&Effect::Exit));
    let resized = Image::new(6, 4, BLUE).unwrap();
    finish(&requests, &mut app, resized.clone());
    assert!(!app.effects.contains(&Effect::Exit));
    finish_scripted_save(&script, &mut app, &path);
    assert_eq!(formats::read(&path).unwrap(), resized);
    assert_eq!(app.effects, [Effect::Exit]);
}

#[test]
fn ordinary_leave_waits_then_protects_the_transformed_unsaved_picture() {
    for command in [None, Some(Command::New), Some(Command::Open)] {
        let (_questions, _explorer) = super::tests::file_explorer();
        let mut app = app();
        picture(&mut app);
        let requests = hold(&mut app);
        app.resize_to(6, 4);
        match command {
            Some(command) => app.run(command),
            None => app.request_close(),
        }
        assert!(!app.document.standing());
        assert!(!app.effects.contains(&Effect::Exit));
        let resized = Image::new(6, 4, BLUE).unwrap();
        finish(&requests, &mut app, resized.clone());
        assert_eq!(app.image, resized);
        assert!(
            app.document.standing(),
            "Save/Don't save/Cancel protects the accepted edit"
        );
        assert!(!app.effects.contains(&Effect::Exit));
    }
}

#[test]
fn transform_failure_refuses_deferred_save_and_leave_and_keeps_source() {
    let directory = Directory::new("paint-transform-failure");
    let path = directory.join("kept.png");
    let mut app = app();
    picture(&mut app);
    let original = app.image.clone();
    app.document.opened(&path);
    let script = app.save_script.take().unwrap();
    let requests = hold(&mut app);
    app.resize_to(6, 4);
    app.run(Command::Save);
    app.request_close();
    requests
        .borrow_mut()
        .remove(0)
        .1
        .send(Err("controlled failure".into()))
        .unwrap();
    app.tick(0);
    assert_eq!(app.image, original);
    assert!(!app.effects.contains(&Effect::Exit));
    assert!(script.take_resolution().is_none());
    assert!(app.status.is_trouble());
    assert!(!path.exists());
}

#[test]
fn cut_waits_for_publication_and_erases_only_its_captured_source() {
    for accepted in [false, true] {
        let mut app = app();
        picture(&mut app);
        let source = Rect::new(0, 0, 1, 1);
        app.selection = Some(source);
        app.secondary = BLUE;
        app.run(Command::Cut);
        let id = app.copy_id;
        assert_eq!(
            offered_clipboard_image(&app),
            Image::new(1, 1, RED).unwrap()
        );
        assert_eq!(app.image.pixel(0, 0), RED);
        assert!(!app.can_undo());
        app.selection = Some(Rect::new(2, 1, 1, 1));
        app.secondary = image::WHITE;
        app.clipboard_offered(id, accepted);
        assert_eq!(app.image.pixel(0, 0), if accepted { BLUE } else { RED });
        assert_eq!(app.image.pixel(2, 1), RED);
        assert_eq!(app.selection, Some(Rect::new(2, 1, 1, 1)));
        assert_eq!(app.can_undo(), accepted);
        if accepted {
            app.run(Command::Undo);
            assert_eq!(app.image.pixel(0, 0), RED);
        } else {
            assert!(app.status.is_trouble());
            assert!(!app.has_unsaved_work());
        }
    }
}

#[test]
fn late_cut_cannot_erase_a_later_edit_and_copy_is_an_immediate_snapshot() {
    let mut app = app();
    picture(&mut app);
    app.selection = Some(Rect::new(0, 0, 1, 1));
    app.run(Command::Cut);
    let id = app.copy_id;
    app.image.set(0, 0, BLUE);
    app.touched();
    app.clipboard_offered(id, true);
    assert_eq!(app.image.pixel(0, 0), BLUE);
    assert_eq!(app.effects[1], Effect::OfferClipboard(id));
    assert_eq!(offered_clipboard_image(&app).pixel(0, 0), RED);
}

#[test]
fn incompatible_whole_colour_paste_preserves_field_selection_and_drawn_ink() {
    for choosing in [Choosing::First, Choosing::Second] {
        let mut app = app();
        picture(&mut app);
        app.open_picker(choosing);
        let before = app.picking.as_ref().unwrap().digits.clone();
        let ink = app.colour_of(choosing);
        let text = app.text.clone();
        let mut host = FieldHost {
            app: &mut app,
            text: &text,
        };
        assert!(!host.paste_field_text("rgb(255, 0, 0)"));
        let after = &host.app.picking.as_ref().unwrap().digits;
        assert_eq!(after.text(), before.text());
        assert_eq!(after.copy_selection(), before.copy_selection());
        assert_eq!(host.app.colour_of(choosing), ink);
        assert!(host.app.status.is_trouble());
        host.app.keep_picked();
        host.app
            .image
            .fill(
                Rect::new(0, 0, 1, 1),
                host.app.colour_of(choosing),
                image::Paint::Replace,
            )
            .unwrap();
        assert_eq!(
            formats::decode(&formats::encode(&host.app.image).unwrap())
                .unwrap()
                .pixel(0, 0),
            ink
        );
        host.app.open_picker(choosing);
        assert!(host.paste_field_text("#ff0000"));
        host.text_field_changed();
        assert_eq!(host.app.colour_of(choosing), RED);
    }
}

#[test]
fn quarter_turns_preserve_exact_pixels_and_undo_and_save() {
    let directory = Directory::new("paint-quarter-turn");
    let path = directory.join("upright.png");
    let mut app = app();
    app.image = Image::from_argb(
        3,
        2,
        vec![RED, BLUE, image::WHITE, 0, 0x8000_ff00, 0xff00_0000],
    )
    .unwrap();
    let original = app.image.clone();
    app.document.opened(&path);
    app.rotate_picture(true);
    assert_eq!((app.image.width(), app.image.height()), (2, 3));
    assert_eq!(app.image.pixel(0, 0), 0);
    assert_eq!(app.image.pixel(1, 0), RED);
    assert!(app.has_unsaved_work());
    app.run(Command::Save);
    assert_eq!(formats::read(&path).unwrap(), app.image);
    app.run(Command::Undo);
    assert_eq!(app.image, original);
    app.run(Command::Redo);
    app.rotate_picture(false);
    assert_eq!(app.image, original);
}

#[test]
fn turns_requested_during_resize_finish_in_order_before_save() {
    let directory = Directory::new("paint-turn-after-resize");
    let path = directory.join("turned.png");
    let mut app = app();
    picture(&mut app);
    app.document.opened(&path);
    let requests = hold(&mut app);
    app.resize_to(6, 4);
    app.rotate_picture(true);
    app.rotate_picture(true);
    app.run(Command::Save);
    app.request_close();
    let resized = Image::from_argb(6, 4, (0..24).map(|i| 0xff00_0000 + i).collect()).unwrap();
    finish(&requests, &mut app, resized.clone());
    assert!(!path.exists());
    assert!(!app.effects.contains(&Effect::Exit));
    let (job, send) = requests.borrow_mut().remove(0);
    assert!(matches!(job.operation, ImageOperation::Rotate(2)));
    assert_eq!(job.base, resized);
    let turned = work_image(job).unwrap();
    assert_eq!(turned.pixel(0, 0), resized.pixel(5, 3));
    send.send(Ok(turned.clone())).unwrap();
    app.tick(0);
    assert_eq!(formats::read(&path).unwrap(), turned);
    assert_eq!(app.effects, [Effect::Exit]);
}

#[test]
fn an_export_asked_for_during_a_transform_opens_on_the_picture_it_makes() {
    let directory = Directory::new("paint-export-after-resize");
    let path = directory.join("adapted.jpg");
    let mut app = app();
    picture(&mut app);
    let requests = hold(&mut app);
    app.resize_to(6, 4);
    app.run(Command::ExportJpeg);
    assert!(app.dialog.is_none());
    finish(&requests, &mut app, Image::new(6, 4, image::WHITE).unwrap());
    assert_eq!(app.dialog.take().map(|d| d.panel), Some(Panel::Export));
    app.export_for_test(&path, 85);
    app.tick(0);
    assert!(app.jpeg_export.wrote(&path));
    let written = formats::read(&path).unwrap();
    assert_eq!((written.width(), written.height()), (6, 4));
    assert!(app.document.path().is_none());
    assert!(app.has_unsaved_work());
}

#[test]
fn giving_a_transform_up_gives_up_the_export_and_the_print_waiting_for_it() {
    for command in [Command::ExportJpeg, Command::Print] {
        let mut app = app();
        picture(&mut app);
        let requests = hold(&mut app);
        app.resize_to(6, 4);
        app.run(command);
        app.run(Command::Undo);
        finish(&requests, &mut app, Image::new(6, 4, BLUE).unwrap());
        assert!(app.dialog.is_none() && !app.print.active());
        assert!(!app.jpeg_export.busy());
        assert_eq!(app.jpeg_export.failures().count(), 0);
        // Asked for again, it goes ahead at once.
        app.run(command);
        assert!(app.dialog.is_some() || app.print.active());
        app.print.dismiss();
    }
}

#[test]
fn print_and_export_wait_for_a_fill_and_for_a_piece_let_go_at_a_new_size() {
    for command in [Command::ExportJpeg, Command::Print] {
        let shown = |app: &App| app.dialog.is_some() || app.print.active();
        let mut app = app();
        picture(&mut app);
        let held = hold_work(&mut app.region_work);
        app.settings.colour = BLUE;
        app.begin_region();
        let area = app.region_area.clone();
        app.queue_region(
            app.image.clone(),
            RegionOperation::Fill {
                point: (0, 0),
                colour: BLUE,
                tolerance: 0,
            },
            area,
        );
        app.run(command);
        app.run(command);
        assert!(!shown(&app), "the fill is not in the picture yet");
        let (job, reply) = held.borrow_mut().remove(0);
        reply.send(work_region(job)).unwrap();
        app.tick(0);
        assert!(shown(&app));
        assert_eq!(app.image.pixel(0, 0), BLUE);
        app.dialog = None;
        app.print.dismiss();

        let requests = hold(&mut app);
        let piece = Image::new(1, 1, RED).unwrap();
        app.floating = Some(crate::test_support::plain_floating(piece.clone(), 0, 0));
        assert!(app.scale_floating(&piece, Rect::new(0, 0, 1, 1), Rect::new(0, 0, 2, 2), true));
        app.run(command);
        assert!(!shown(&app), "the piece is still being made larger");
        finish(&requests, &mut app, Image::new(2, 2, RED).unwrap());
        assert!(shown(&app));
        assert!(app.floating.is_some(), "and it is still not put down");
        app.print.dismiss();
    }
}

#[test]
fn earlier_save_receipt_cannot_close_over_an_admitted_transform() {
    let directory = Directory::new("paint-old-save-new-transform");
    let path = directory.join("kept.png");
    let mut app = app();
    picture(&mut app);
    app.document.opened(&path);
    let script = app.save_script.take().unwrap();
    app.run(Command::Save);
    script.take_resolution().unwrap().finish(Ok(path));
    app.tick(0);
    let write = script.take_write().unwrap();
    app.request_close();
    let requests = hold(&mut app);
    app.resize_to(6, 4);
    write.finish();
    app.tick(0);
    assert!(!app.effects.contains(&Effect::Exit));
    app.request_close();
    finish(&requests, &mut app, Image::new(6, 4, BLUE).unwrap());
    assert!(!app.effects.contains(&Effect::Exit));
    assert!(app.document.standing());
}

#[test]
fn jpeg_destination_cancel_writes_nothing_and_answer_keeps_document_identity() {
    use seeddesk_app_services::file_question::{self, Answer};
    let directory = Directory::new("paint-export-chooser");
    let path = directory.join("export.jpg");
    let (_questions, _explorer) = super::tests::file_explorer();
    let mut app = app();
    picture(&mut app);
    let image = app.image.clone();
    let choose = |app: &mut App| {
        app.run(Command::ExportJpeg);
        assert!(app.dialog.is_some() && !app.choosing());
        app.key(&named(Key::Enter));
        assert!(app.dialog.is_none() && app.choosing());
    };
    choose(&mut app);
    assert!(file_question::stand_in::answer_waiting(Answer::Cancelled));
    app.tick(0);
    assert!(!app.choosing());
    assert!(!app.jpeg_export.busy() && app.jpeg_export.outcomes().count() == 0);
    assert!(!path.exists());
    choose(&mut app);
    assert!(file_question::stand_in::answer_waiting(chose_file(&path)));
    app.tick(0);
    app.tick(0);
    assert!(app.jpeg_export.wrote(&path));
    assert_eq!(app.image, image);
    assert!(app.document.path().is_none());
}

#[test]
fn successful_cut_uses_its_captured_shape_mask_after_selection_changes() {
    let mut app = app();
    app.image = Image::new(3, 3, RED).unwrap();
    app.image.set(1, 1, BLUE);
    let shape = Arc::new(app.image.flood_area(0, 0, 0).unwrap());
    app.selection = Some(shape.bounds());
    app.shape = Some(shape);
    app.secondary = image::WHITE;
    let original = app.image.clone();
    app.run(Command::Cut);
    let id = app.copy_id;
    let snapshot = offered_clipboard_image(&app);
    assert_eq!(snapshot.pixel(0, 0), RED);
    assert_eq!(snapshot.pixel(1, 1), image::TRANSPARENT);
    app.selection = Some(Rect::new(1, 1, 1, 1));
    app.shape = None;
    app.secondary = RED;
    app.clipboard_offered(id, true);
    assert_eq!(app.image.pixel(0, 0), image::WHITE);
    assert_eq!(app.image.pixel(1, 1), BLUE);
    app.run(Command::Undo);
    assert_eq!(app.image, original);
}

#[test]
fn an_earlier_export_failure_stays_actionable_after_later_success_and_close() {
    let mut app = app();
    picture(&mut app);
    let held = app.jpeg_export.withhold_for_test();
    app.export_for_test("first.jpg", 85);
    app.export_for_test("latest.jpg", 85);
    app.request_close();
    assert!(app.close_after_export);
    held.borrow_mut()
        .remove(0)
        .1
        .send(Err("controlled first write failure".into()))
        .unwrap();
    app.tick(0);
    assert!(app.status.is_trouble());
    assert!(app.status.text().contains("first.jpg"));
    assert!(app.status.text().contains("controlled first write failure"));
    assert!(app.jpeg_export.busy());
    let failure = app.jpeg_export.failures().next().unwrap().clone();
    assert_eq!(failure.path, PathBuf::from("first.jpg"));
    assert_eq!(held.borrow()[0].0, PathBuf::from("latest.jpg"));
    held.borrow_mut().remove(0).1.send(Ok(())).unwrap();
    app.tick(0);
    assert!(app.jpeg_export.wrote("latest.jpg".as_ref()));
    assert_eq!(app.jpeg_export.failures().count(), 1);
    assert_eq!(app.jpeg_export.outcomes().count(), 2);
    assert!(app.jpeg_export.outcomes().any(|outcome| outcome.path
        == std::path::Path::new("first.jpg")
        && outcome.result.is_err()));
    assert!(app
        .jpeg_export
        .outcomes()
        .any(|outcome| outcome.path == std::path::Path::new("latest.jpg")
            && outcome.result == Ok(())));
    assert!(!app.jpeg_export.busy());
    assert!(!app.effects.contains(&Effect::Exit));
    assert!(app.status.text().contains("first.jpg"));
    app.request_close();
    assert!(!app.effects.contains(&Effect::Exit));
    assert!(!app.jpeg_export.acknowledge_failure(failure.id + 1));
    assert!(app.jpeg_export.acknowledge_failure(failure.id));
    app.request_close();
    assert_eq!(app.effects, [Effect::Exit]);
}

#[test]
fn export_retry_binds_failure_identity_and_refuses_changed_picture_input() {
    let mut app = app();
    picture(&mut app);
    let held = app.jpeg_export.withhold_for_test();
    app.export_for_test("retry.jpg", 91);
    held.borrow_mut()
        .remove(0)
        .1
        .send(Err("controlled failure".into()))
        .unwrap();
    app.tick(0);
    let failure = app.jpeg_export.failures().next().unwrap().clone();
    assert!(!app.retry_jpeg_export(failure.id + 1));
    assert!(app.can_retry_jpeg_export(failure.id));
    assert!(app.retry_jpeg_export(failure.id));
    assert_eq!(held.borrow().len(), 1);
    assert_eq!(
        app.jpeg_export.failures().count(),
        1,
        "retry waits for actual success"
    );
    held.borrow_mut().remove(0).1.send(Ok(())).unwrap();
    app.tick(0);
    assert_eq!(app.jpeg_export.failures().count(), 0);
    assert!(!app.retry_jpeg_export(failure.id));
    app.export_for_test("changed.jpg", 91);
    held.borrow_mut()
        .remove(0)
        .1
        .send(Err("later failure".into()))
        .unwrap();
    app.tick(0);
    let id = app.jpeg_export.failures().next().unwrap().id;
    let transforms = hold(&mut app);
    app.resize_to(6, 4);
    assert!(
        !app.can_retry_jpeg_export(id),
        "an admitted transform changes the intended input"
    );
    app.run(Command::Undo);
    finish(&transforms, &mut app, Image::new(6, 4, BLUE).unwrap());
    assert!(
        app.can_retry_jpeg_export(id),
        "withdrawing the transform restores the exact source"
    );
    app.image.set(0, 0, BLUE);
    app.touched();
    assert!(!app.can_retry_jpeg_export(id));
    assert!(!app.retry_jpeg_export(id));
    assert!(held.borrow().is_empty());
    assert_eq!(app.jpeg_export.failures().count(), 1);
}

#[test]
fn deferred_png_save_cannot_replace_a_newer_native_write() {
    use seeddesk_app_documents::document::save_order::{Owner, Service};
    let directory = Directory::new("paint-deferred-png-order");
    let root = directory.join("order");
    let owner = Owner::open(&root).unwrap();
    let path = directory.join("picture.png");
    let mut app = app();
    app.document = Flow::new(document_kind()).with_save_order(Service::from_owner(owner.clone()));
    app.save_script = None;
    app.document.opened(&path);
    picture(&mut app);
    let requests = hold(&mut app);
    app.resize_to(6, 4);
    app.run(Command::Save);
    // Another native writer publishes after Save was chosen but before this
    // picture's transform supplies its PNG snapshot.
    let newer = Image::new(2, 1, BLUE).unwrap();
    publish_external(&owner, &path, &formats::encode(&newer).unwrap());
    finish(&requests, &mut app, Image::new(6, 4, RED).unwrap());
    app.document.finish_saves_for_test();
    assert_eq!(formats::read(&path).unwrap(), newer);
    assert!(app.document.unsaved());
}

#[test]
fn png_startup_refusal_never_queues_or_replays_a_deferred_save() {
    use seeddesk_app_documents::document::save_order::{Owner, Service, Status};
    let directory = Directory::new("paint-png-save-preparation");
    let (service, script) = Service::script_for_test();
    let path = directory.join("picture.png");
    let mut app = app();
    app.document = Flow::new(document_kind()).with_save_order(service.clone());
    app.save_script = None;
    app.document.opened(&path);
    picture(&mut app);
    let requests = hold(&mut app);
    app.resize_to(6, 4);
    app.run(Command::Save);
    assert!(app.whole_transform.as_ref().unwrap().save.is_none());
    assert!(!app.document.saves_pending());
    script
        .take_preparation()
        .unwrap()
        .finish(Err("unavailable".into()));
    app.run(Command::Save);
    assert!(matches!(service.status(), Status::Preparing));
    assert!(app.whole_transform.as_ref().unwrap().save.is_none());
    script
        .take_preparation()
        .unwrap()
        .finish(Ok(Owner::open(&directory.join("order")).unwrap()));
    app.tick(0);
    assert!(!path.exists());
    assert!(!app.document.saves_pending());
    let picture = Image::new(6, 4, BLUE).unwrap();
    finish(&requests, &mut app, picture.clone());
    assert!(
        !path.exists(),
        "readiness never replays either refused gesture"
    );
    app.run(Command::Save);
    app.document.finish_saves_for_test();
    assert_eq!(formats::read(&path).unwrap(), picture);
    assert!(!app.document.unsaved());
}

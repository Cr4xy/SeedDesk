//! Saving never replaces a file another program changed without asking, and
//! nothing the person has is dropped on the way out of a window.
use super::tests::{app, click, file_explorer};
use super::*;
use crate::follow::Heard;
use crate::test_support::{at, finish_scripted_save, hold_work, named, tablet_event, BLUE, RED};
use seeddesk_app_storage::test_support::Directory;
use seeddesk_app_window::shell::{TabletToolEventKind, TabletToolId, TabletToolType};

fn write(path: &Path, image: &Image) {
    seeddesk_atomic_file::write(path, formats::encode(image).unwrap()).unwrap();
}
fn saved(path: &Path) -> Image {
    formats::read(path).unwrap()
}

/// A window showing `shared.png`, opened the way the person opens it, and the
/// generation its file is followed under.
fn opened(scratch: &Directory) -> (App, PathBuf, u64) {
    let path = scratch.path.join("shared.png");
    write(&path, &Image::new(60, 40, RED).unwrap());
    let mut app = app();
    app.open_path(&path);
    app.tick(0);
    assert_eq!(app.document.path(), Some(path.as_path()));
    let generation = app.take_follow_request().unwrap().1;
    app.settings.colour = BLUE;
    (app, path, generation)
}

fn asked_labels(app: &App) -> Vec<String> {
    app.asked_words()
        .map(|(_, labels)| labels)
        .unwrap_or_default()
}

#[test]
fn a_save_over_a_file_another_program_changed_asks_first_and_loses_neither_picture() {
    let scratch = Directory::new("paint-changed-elsewhere");
    let (mut app, path, _) = opened(&scratch);
    click(&mut app, 20, 20);
    let mine = app.image.clone();
    let theirs = Image::new(8, 5, image::WHITE).unwrap();
    write(&path, &theirs);

    app.run(Command::Save);
    assert_eq!(asked_labels(&app), ["Cancel", "Save as…", "Replace"]);
    assert!(saved(&path) == theirs && app.image == mine && app.document.unsaved());
    assert!(app.status.is_trouble());
    // The question takes the window's keys, and an unthinking Enter cancels.
    app.key(&named(Key::Enter));
    assert!(app.asked_words().is_none());
    assert!(saved(&path) == theirs && app.image == mine && app.document.unsaved());

    app.run(Command::Save);
    app.answer_asked_for_test("Replace");
    assert!(app.asked_words().is_none());
    assert!(saved(&path) == mine && !app.document.unsaved());
    // What this window wrote is what it expects from now on.
    click(&mut app, 40, 30);
    app.run(Command::Save);
    assert!(app.asked_words().is_none());
    assert!(saved(&path) == app.image);
}

#[test]
fn save_as_keeps_both_the_changed_file_and_this_picture() {
    let scratch = Directory::new("paint-changed-save-as");
    let (questions, _explorer) = file_explorer();
    let (mut app, path, _) = opened(&scratch);
    click(&mut app, 20, 20);
    let theirs = Image::new(8, 5, image::WHITE).unwrap();
    write(&path, &theirs);
    app.run(Command::Save);
    app.answer_asked_for_test("Save as…");
    assert_eq!(questions.borrow().len(), 1);
    let beside = scratch.path.join("mine.png");
    assert!(
        seeddesk_app_services::file_question::stand_in::answer_waiting(
            crate::test_support::chose_file(&beside)
        )
    );
    app.tick(0);
    assert!(saved(&beside) == app.image && saved(&path) == theirs);
    assert_eq!(app.document.path(), Some(beside.as_path()));
    assert!(!app.document.unsaved());
}

#[test]
fn closing_waits_for_the_answer_and_cancel_keeps_the_window() {
    for replace in [false, true] {
        let scratch = Directory::new("paint-changed-closing");
        let (mut app, path, _) = opened(&scratch);
        click(&mut app, 20, 20);
        write(&path, &Image::new(8, 5, image::WHITE).unwrap());
        app.request_close();
        assert!(app.document.standing(), "Save changes? comes first");
        app.key(&named(Key::Enter));
        assert!(!app.effects.contains(&Effect::Exit));
        if replace {
            app.answer_asked_for_test("Replace");
            assert_eq!(app.effects, [Effect::Exit]);
            assert!(saved(&path) == app.image);
        } else {
            app.answer_asked_for_test("Cancel");
            // Saving later is not the close that was given up.
            app.run(Command::Save);
            app.answer_asked_for_test("Replace");
            assert!(saved(&path) == app.image);
            assert!(!app.effects.contains(&Effect::Exit));
        }
    }
}

#[test]
fn a_file_only_linked_rewritten_alike_or_removed_is_saved_without_a_question() {
    let scratch = Directory::new("paint-unchanged-elsewhere");
    let (mut app, path, _) = opened(&scratch);
    click(&mut app, 10, 10);
    std::fs::hard_link(&path, scratch.path.join("backup.png")).unwrap();
    app.run(Command::Save);
    assert!(app.asked_words().is_none());
    assert!(saved(&path) == app.image);
    click(&mut app, 20, 20);
    let same = std::fs::read(&path).unwrap();
    seeddesk_atomic_file::write(&path, same).unwrap();
    app.run(Command::Save);
    assert!(app.asked_words().is_none());
    assert!(saved(&path) == app.image);
    click(&mut app, 30, 30);
    std::fs::remove_file(&path).unwrap();
    app.run(Command::Save);
    assert!(app.asked_words().is_none());
    assert!(saved(&path) == app.image && !app.document.unsaved());
}

/// The second save was asked for while the first was still being written: it
/// expects what that one wrote, not what the file held before both.
#[test]
fn a_save_waiting_behind_this_windows_own_save_does_not_take_it_for_another_programs() {
    let scratch = Directory::new("paint-queued-own-saves");
    let (mut app, path, _) = opened(&scratch);
    let script = app.save_script.take().unwrap();
    click(&mut app, 10, 10);
    app.run(Command::Save);
    script.take_resolution().unwrap().finish(Ok(path.clone()));
    app.tick(0);
    let first = script.take_write().unwrap();
    click(&mut app, 30, 30);
    app.run(Command::Save);
    script.take_resolution().unwrap().finish(Ok(path.clone()));
    app.tick(0);
    first.finish();
    app.tick(0);
    script.take_write().unwrap().finish();
    app.tick(0);
    assert!(app.asked_words().is_none());
    assert!(saved(&path) == app.image && !app.document.unsaved());
    // A third still finds the second's file as it was written.
    click(&mut app, 40, 20);
    app.run(Command::Save);
    finish_scripted_save(&script, &mut app, &path);
    assert!(saved(&path) == app.image);
}

#[test]
fn a_change_under_unsaved_work_is_told_once_and_does_not_keep_the_window_awake() {
    let scratch = Directory::new("paint-changed-notice");
    let (mut app, path, generation) = opened(&scratch);
    let said = |app: &App| {
        app.status
            .text()
            .contains("Another program changed this picture")
    };
    click(&mut app, 20, 20);
    // The watch beginning says "read again" whatever the file holds.
    app.file_heard(Heard::Changed { generation });
    assert!(!said(&app));
    assert!(!app.looking_in_on_work(), "nothing is under way");
    // This window's own save sounds like any other write.
    app.run(Command::Save);
    click(&mut app, 30, 30);
    app.file_heard(Heard::Changed { generation });
    assert!(!said(&app));

    let drawn = app.image.clone();
    write(&path, &Image::new(8, 5, image::WHITE).unwrap());
    app.file_heard(Heard::Changed { generation });
    assert!(said(&app) && !app.status.is_trouble());
    assert!(app.image == drawn);
    assert!(app.refresh_wanted && !app.looking_in_on_work());
    app.report("");
    app.file_heard(Heard::Changed { generation });
    assert!(!said(&app), "it is said once");
}

#[test]
fn this_windows_own_save_is_not_decoded_again() {
    let scratch = Directory::new("paint-own-save-echo");
    let (mut app, path, generation) = opened(&scratch);
    click(&mut app, 20, 20);
    app.run(Command::Save);
    let held = hold_work(&mut app.refresh_work);
    app.file_heard(Heard::Changed { generation });
    let (job, send) = held.borrow_mut().remove(0);
    let reply = work_refresh(job);
    assert!(matches!(reply, Ok(Refreshed::Same(_))), "{reply:?}");
    send.send(reply).unwrap();
    app.tick(0);
    let newer = Image::new(8, 5, image::WHITE).unwrap();
    write(&path, &newer);
    app.file_heard(Heard::Changed { generation });
    let (job, send) = held.borrow_mut().remove(0);
    send.send(work_refresh(job)).unwrap();
    app.tick(0);
    assert!(app.image == newer, "another program's version still shows");
}

#[test]
fn a_pen_resting_on_the_picture_keeps_the_file_from_replacing_it() {
    let scratch = Directory::new("paint-pen-refresh");
    let (mut app, path, generation) = opened(&scratch);
    let shown = app.image.clone();
    let point = at(&app, 20, 20);
    app.tablet_tool(tablet_event(
        TabletToolId(1),
        TabletToolType::Pen,
        TabletToolEventKind::Down { serial: 1 },
        point,
        0.0,
        None,
    ));
    assert!(app.pen.active.is_some() && !app.has_unsaved_work());
    write(&path, &Image::new(60, 40, BLUE).unwrap());
    app.file_heard(Heard::Changed { generation });
    assert!(app.image == shown);
    app.finish_pen();
    app.tick(0);
    assert!(app.image == Image::new(60, 40, BLUE).unwrap());
}

#[test]
fn a_new_picture_there_is_no_memory_for_leaves_this_one_open() {
    use seeddesk_app_media::picture::memory::with_free;
    let scratch = Directory::new("paint-new-without-memory");
    let (mut app, path, _) = opened(&scratch);
    let (shown, context) = (app.image.clone(), app.document_context);
    with_free(Some(1 << 10), || app.run(Command::New));
    assert!(app.image == shown && app.document_context == context);
    assert_eq!(app.document.path(), Some(path.as_path()));
    assert!(app.status.is_trouble());
    with_free(Some(1 << 30), || app.run(Command::New));
    assert_eq!(app.document.path(), None);
}

fn failed_export() -> (App, impl Fn(&mut App, Result<(), Notice>)) {
    let mut app = app();
    let held = app.jpeg_export.withhold_for_test();
    app.export_for_test("copy.jpg", 85);
    let finish = move |app: &mut App, result| {
        held.borrow_mut().remove(0).1.send(result).unwrap();
        app.tick(0);
    };
    finish(&mut app, Err("disk full".into()));
    (app, finish)
}

#[test]
fn closing_over_a_failed_export_asks_what_to_do_with_it() {
    let (mut app, _) = failed_export();
    app.request_close();
    assert_eq!(
        asked_labels(&app),
        ["Cancel", "Retry export", "Close anyway"]
    );
    assert!(!app.effects.contains(&Effect::Exit));
    app.answer_asked_for_test("Cancel");
    assert_eq!(app.jpeg_export.failures().count(), 1);
    app.tick(0);
    assert!(app.asked_words().is_none() && !app.effects.contains(&Effect::Exit));
    app.request_close();
    app.answer_asked_for_test("Close anyway");
    assert_eq!(app.effects, [Effect::Exit]);
}

#[test]
fn retrying_an_export_on_the_way_out_closes_once_it_is_written() {
    let (mut app, finish) = failed_export();
    app.request_close();
    app.answer_asked_for_test("Retry export");
    assert!(!app.effects.contains(&Effect::Exit));
    finish(&mut app, Err("still full".into()));
    assert_eq!(asked_labels(&app).len(), 3, "it asks again");
    app.answer_asked_for_test("Retry export");
    finish(&mut app, Ok(()));
    assert_eq!(app.effects, [Effect::Exit]);
}

#[test]
fn a_changed_picture_offers_no_retry_and_still_asks_about_its_own_changes() {
    let (mut app, _) = failed_export();
    click(&mut app, 30, 30);
    app.request_close();
    assert_eq!(asked_labels(&app), ["Cancel", "Close anyway"]);
    app.answer_asked_for_test("Close anyway");
    assert!(app.document.standing() && !app.effects.contains(&Effect::Exit));
}

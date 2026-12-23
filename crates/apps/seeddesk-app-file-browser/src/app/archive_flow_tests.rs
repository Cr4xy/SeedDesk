use super::*;
use crate::test_helpers::{fixture_app, Directory};
use crate::{inspect, layout};

fn named(app: &App) -> &str {
    app.dialog
        .as_ref()
        .expect("a naming dialog")
        .field
        .as_ref()
        .expect("a name")
        .text()
}

/// The window on a folder holding a photo folder, an archive of it and one extracted before.
fn fixture() -> (Directory, App) {
    let root = Directory::new("archive-names");
    std::fs::create_dir(root.join("Photos")).unwrap();
    root.write("Photos.zip", b"taken");
    root.write("backup.tar.zst", b"archive");
    std::fs::create_dir(root.join("backup")).unwrap();
    let mut app = fixture_app(&root.path);
    app.resized(1100, 900);
    (root, app)
}

#[test]
fn suggested_names_are_free_and_a_format_changes_only_the_ending() {
    let (root, mut app) = fixture();
    app.prepare_archive_paths(vec![root.join("Photos")]);
    assert_eq!(named(&app), "Photos 2.zip");
    assert_eq!(app.archive_format(), Some(0));
    let field = app.dialog.as_ref().unwrap().field.as_ref().unwrap();
    assert_eq!(field.selected(), "Photos 2.zip");
    app.activate(Target::ArchiveFormat(3), false);
    assert_eq!(named(&app), "Photos 2.tar.zst");
    assert_eq!(app.archive_format(), Some(3));
    app.cancel_dialog();

    let entry = app
        .rows()
        .find(|row| row.name == "backup.tar.zst")
        .unwrap()
        .clone();
    app.begin_extract(entry);
    assert_eq!(named(&app), "backup 2");
    assert!(layout::compute(&app).dialog.unwrap().formats.is_empty());
}

#[test]
fn a_free_name_found_late_never_replaces_what_was_typed() {
    let (root, mut app) = fixture();
    app.hold_fixture_checks();
    app.prepare_archive_paths(vec![root.join("Photos")]);
    let late = app
        .take_requests()
        .into_iter()
        .find_map(|request| crate::worker::check_answer(request).ok())
        .expect("a free-name check");
    app.type_text("Holiday.7z");
    assert!(!app.worker_event(late.clone()));
    assert_eq!(named(&app), "Holiday.7z");
    assert_eq!(app.archive_format(), Some(1));
    app.cancel_dialog();
    app.prepare_archive_paths(vec![root.join("Photos")]);
    assert!(!app.worker_event(late), "an answer to an earlier dialog");
    assert_eq!(named(&app), "Photos.zip");
}

#[test]
fn formats_are_reached_from_the_keys_and_described_as_one_choice() {
    let (root, mut app) = fixture();
    app.prepare_archive_paths(vec![root.join("Photos")]);
    assert!(app.press_key(Key::Tab));
    assert!(app.press_key(Key::Right));
    assert_eq!(named(&app), "Photos 2.7z");
    assert!(app.press_key(Key::End));
    assert_eq!(named(&app), "Photos 2.tar.zst");

    let placed = layout::compute(&app).dialog.unwrap();
    assert_eq!(placed.formats.len(), archive::CREATION_PRESETS.len());
    let seen = inspect::inventory(&app, 128);
    let formats: Vec<_> = seen
        .nodes
        .iter()
        .filter(|node| node.role == "radio")
        .map(|node| (node.label.as_str(), node.interaction.checked))
        .collect();
    assert_eq!(
        formats,
        [
            (".zip", Some(false)),
            (".7z", Some(false)),
            (".tar.gz", Some(false)),
            (".tar.zst", Some(true)),
        ]
    );
    app.confirm_dialog();
    assert!(app.work_requests().iter().any(|request| matches!(
        request,
        Request::CreateArchive { destination, .. } if *destination == root.join("Photos 2.tar.zst")
    )));
}

use super::*;
use crate::app::{Focus, Request};
use crate::test_helpers::{control, entry_of, new_app, plain, search_batch_event, Directory};
use std::os::unix::ffi::OsStringExt;

#[track_caller]
fn searched(purpose: Purpose) -> (Directory, Chooser, PathBuf) {
    let root = Directory::new("chooser-filename-search");
    let mut chooser = Chooser::in_window(new_app(&root.path), purpose);
    chooser.lay_out(Rect::new(0, 0, 800, 680));
    chooser.press_char(control(), "f");
    assert!(chooser.browser.dialog.is_none());
    assert_eq!(chooser.browser.focus, Focus::Filter);
    chooser.press_char(plain(), "name");
    // First Enter flushes debounce and moves focus to the list without confirming.
    assert_eq!(chooser.press_key(Key::Enter), Outcome::Nothing);
    assert_eq!(chooser.browser.focus, Focus::List);
    let (generation, _) = chooser.browser.take_search_start();
    let path = root
        .join("sub")
        .join(std::ffi::OsString::from_vec(b"name-\xff.txt".to_vec()));
    let entry = entry_of(path.clone(), files::Kind::File, 1);
    chooser.worker_event(search_batch_event(generation, vec![entry], true, true));
    chooser.drive_listing();
    chooser.browser.select(0);
    chooser.drive_listing();
    (root, chooser, path)
}

#[test]
fn open_question_answers_an_exact_recursive_result_on_double_click_or_second_enter() {
    let (_root, mut chooser, path) = searched(Purpose::Open);
    assert_eq!(chooser.would_choose(), Some(Chosen::Path(path.clone())));
    let row = chooser.browser.layout_now().list.rows[0].0;
    assert_eq!(
        chooser.double_click_rect(row),
        (Outcome::Nothing, Outcome::Chose(Chosen::Path(path)))
    );
    assert!(!chooser
        .browser
        .has_request(|r| matches!(r, Request::Open { .. })));
}

#[test]
fn save_and_folder_questions_do_not_reconstruct_a_path_from_a_result_label() {
    let (_root, mut chooser, path) = searched(Purpose::Save);
    chooser
        .name
        .set(path.file_name().unwrap().to_string_lossy().into_owned());
    assert_eq!(chooser.would_choose(), Some(Chosen::Path(path)));
    chooser.name.set("another.txt");
    assert_eq!(
        chooser.would_choose(),
        None,
        "new save names need a deliberately browsed destination"
    );
    assert_eq!(chooser.confirm(), Outcome::Nothing);
    assert!(
        chooser.browser.notice.text().contains("open a folder"),
        "save notice explains why typing a new name during search cannot confirm"
    );
    let (_root, chooser, _) = searched(Purpose::Folder);
    assert!(
        chooser.answer_paths().is_empty(),
        "a file search result is never a chosen folder"
    );
}

#[test]
fn saving_a_search_result_checks_the_exact_destination_on_the_worker() {
    let (_root, mut chooser, path) = searched(Purpose::Save);
    chooser
        .name
        .set(path.file_name().unwrap().to_string_lossy().into_owned());
    chooser.browser.take_requests();
    assert_eq!(chooser.confirm(), Outcome::Nothing);
    assert_eq!(
        chooser
            .inspecting
            .as_ref()
            .map(|inspecting| &inspecting.path),
        Some(&path)
    );
    let request = chooser.browser.take_request_matching(
        "the exact destination is asked about",
        |r| match r {
            Request::InspectOwnedPath {
                request,
                path: requested,
            } if requested == path => Some(request),
            _ => None,
        },
    );
    chooser.worker_event(crate::worker::Event::OwnedPathInspected {
        request,
        path: path.clone(),
        exists: Ok(true),
        directory: false,
    });
    assert_eq!(
        chooser.answer_replace(true),
        Outcome::Chose(Chosen::Path(path))
    );
}

#[test]
fn escape_leaves_search_before_dismissing_the_question_and_respects_modals() {
    let (_root, mut chooser, path) = searched(Purpose::Save);
    chooser.ask_to_replace(path.clone(), vec![path]);
    assert!(chooser.replacing().is_some());
    assert_eq!(chooser.press_key(Key::Escape), Outcome::Nothing);
    assert!(chooser.replacing().is_none());
    assert!(chooser.browser.searching());
    assert_eq!(chooser.press_key(Key::Escape), Outcome::Nothing);
    assert!(!chooser.browser.searching());
    assert_eq!(chooser.press_key(Key::Escape), Outcome::Cancelled);
}

#[test]
fn folder_question_cannot_answer_with_a_file_result_on_double_click() {
    let (_root, mut chooser, _) = searched(Purpose::Folder);
    let row = chooser.browser.layout_now().list.rows[0].0;
    assert_eq!(
        chooser.double_click_rect(row),
        (Outcome::Nothing, Outcome::Nothing)
    );
    assert!(chooser.answer_paths().is_empty());
}

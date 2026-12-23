//! Opening, closing, deleting and keeping text while a save, a question or the store is still
//! being answered.
use super::*;
use crate::test_support::{
    drain_store, file_explorer, open_file, opened_app, reopen_after_release,
};
use seeddesk_app_services::file_question::{stand_in, SelectedFiles, SelectionKind};

fn edit(app: &mut App, text: &str, now: Instant) {
    let tab = app.active_tab_mut().unwrap();
    tab.document.insert(text);
    tab.touched(now);
}

fn kept_note(app: &mut App, text: &str) -> Record {
    edit(app, text, Instant::now());
    let id = app.tabs[0].record.id.clone();
    app.apply_name(&id, "Shopping", false).unwrap();
    app.tabs[0].record.clone()
}

#[test]
fn an_open_from_file_explorer_says_what_it_opened_after_an_earlier_one_failed() {
    let (mut app, scratch) = App::scratch("open-after-failure");
    app.open_path(&scratch.path("missing.txt"));
    app.finish_open_for_test();
    assert!(app.status_words().is_trouble());

    let path = scratch.path("there.txt");
    seeddesk_atomic_file::write(&path, "there").unwrap();
    let (_asked, _guard) = file_explorer();
    app.run_command(Command::Open);
    let chosen = SelectedFiles::capture(&[path], SelectionKind::File, 0).unwrap();
    assert!(stand_in::answer_waiting_selected(Ok(chosen)));
    app.tick(Instant::now());
    app.finish_open_for_test();
    let said = app.status_words();
    assert!(!said.is_trouble(), "{}", said.text);
    assert!(said.text.starts_with("Opened "), "{}", said.text);
}

#[test]
fn a_save_that_fails_keeps_a_closing_window_open() {
    let (mut app, scratch) = App::scratch("close-save-fails");
    edit(&mut app, "keep this", Instant::now());
    app.write_file(0, &scratch.path("missing/notes.txt"));
    assert!(!app.request_close());
    app.finish_saves_for_test();
    assert!(app.tabs[0].save_failure.is_some());
    assert!(!app.close_ready(), "the failure is still to be read");
    app.tick(Instant::now());
    assert!(!app.close_ready());
    assert!(app.status_words().is_trouble());
    // The text is in the store, so closing again after reading that closes.
    assert!(app.request_close());
}

/// A save of `file.txt`, which something else changed since it was opened, with the window
/// already asked to close.
fn closing_over_a_changed_file(name: &str) -> (App, ScratchStore, PathBuf) {
    let (mut app, scratch, path) = opened_app(name, "file.txt", "original");
    edit(&mut app, "mine ", Instant::now());
    seeddesk_atomic_file::write(&path, "theirs, and longer").unwrap();
    app.run_command(Command::Save);
    assert!(app.saves.busy());
    assert!(!app.request_close());
    (app, scratch, path)
}

#[test]
fn a_question_about_a_save_keeps_a_closing_window_open_until_it_is_answered() {
    let (mut app, _scratch, path) = closing_over_a_changed_file("close-save-asks");
    app.finish_saves_for_test();
    assert!(matches!(app.modal, Some(Modal::Action { .. })));
    assert!(!app.close_ready(), "the window stays to ask");
    let Some(Modal::Action { action, .. }) = app.modal.take() else {
        panic!("the question stands");
    };
    app.answer_action(ActionAnswer::Cancel, action);
    assert!(!app.close_ready(), "and answering it does not close it");
    assert_eq!(std::fs::read_to_string(path).unwrap(), "theirs, and longer");
    assert_eq!(app.active_tab().unwrap().document.text(), "mine original");
}

#[test]
fn a_save_question_waiting_behind_another_panel_keeps_the_window_open_too() {
    let (mut app, _scratch, _) = closing_over_a_changed_file("close-save-queued");
    app.run_command(Command::GoToLine);
    assert!(app.modal.is_some());
    app.finish_saves_for_test();
    assert_eq!(app.save_questions.len(), 1);
    assert!(!app.close_ready(), "a panel is open");
    app.modal = None;
    assert!(!app.close_ready(), "a question is waiting");
    app.tick(Instant::now());
    assert!(matches!(app.modal, Some(Modal::Action { .. })));
    assert!(!app.close_ready());
}

#[test]
fn a_note_edited_just_before_it_is_deleted_is_deleted() {
    let (mut app, _scratch) = App::scratch("delete-fresh-edit");
    let note = kept_note(&mut app, "milk");
    let start = Instant::now();
    edit(&mut app, " and bread", start);
    app.run_command(Command::DeleteLocalNote);
    // The question stands while the pause after which an edit is stored passes.
    app.tick(start + AUTOSAVE_IDLE);
    app.tick(start + AUTOSAVE_IDLE * 2);
    assert!(app.local_note_deletion_confirmation().is_some());
    assert!(app.confirm_local_note_deletion());
    app.poll_local_note_deletion();
    assert!(
        app.tab_index(&note.id).is_none(),
        "{}",
        app.status_words().text
    );
    assert_eq!(app.store.read_content(&note.id).unwrap(), None);
}

#[test]
fn deleting_a_note_waits_for_its_newest_text_to_be_stored() {
    let (mut app, _scratch) = App::scratch("delete-held-edit");
    let note = kept_note(&mut app, "milk");
    app.store.manual_for_test();
    let start = Instant::now();
    edit(&mut app, " and bread", start);
    app.run_command(Command::DeleteLocalNote);
    app.poll_local_note_deletion();
    assert!(app.local_note_deletion_pending());
    assert!(
        app.local_note_deletion_confirmation().is_none(),
        "the store has yet to take the edit"
    );
    drain_store(&mut app);
    app.tick(start);
    assert_eq!(
        app.local_note_deletion_confirmation().map(|r| &r.id),
        Some(&note.id)
    );
    assert!(app.confirm_local_note_deletion());
    app.poll_local_note_deletion();
    assert!(app.tab_index(&note.id).is_none());
}

#[test]
fn keeping_your_version_never_records_text_the_store_does_not_have() {
    let (mut app, scratch) = App::scratch("keep-mine-store");
    let path = open_file(&mut app, &scratch, "file.txt", "original");
    let id = app.active_tab().unwrap().record.id.clone();
    // The store lost this tab's text and cannot take it again yet.
    std::fs::remove_file(scratch.content_path(&id)).unwrap();
    app.store.content_failure = Some("disk full".into());
    let tab = app.active_tab_mut().unwrap();
    (tab.recorded, tab.stored_revision) = (false, None);
    tab.disk_change = Some(DiskChange {
        kind: DiskKind::Changed,
        message: "changed".into(),
        reloadable: true,
        signature: None,
    });
    app.keep_mine();
    assert!(app.active_tab().unwrap().disk_change.is_none());
    assert!(app.active_tab().unwrap().document.is_modified());
    assert!(app.status_words().text.contains("disk full"));

    let app = reopen_after_release(app, &scratch);
    let tab = app
        .tabs
        .iter()
        .find(|tab| tab.record.id == id)
        .expect("the tab comes back");
    assert!(matches!(&tab.record.backing, Backing::File { path: open } if *open == path));
    assert!(tab.content_state == ContentState::Ready);
    assert_eq!(tab.document.text(), "original");
}

#[test]
fn keeping_your_version_is_stored_like_any_other_edit() {
    let (mut app, _scratch, _) = opened_app("keep-mine-protects", "file.txt", "original");
    app.active_tab_mut().unwrap().disk_change = Some(DiskChange {
        kind: DiskKind::Changed,
        message: "changed".into(),
        reloadable: true,
        signature: None,
    });
    app.store.manual_for_test();
    app.keep_mine();
    let queued = app.store.queued_for_test();
    assert!(
        queued
            .iter()
            .all(|command| matches!(command, StoreCommand::Protect(_))),
        "nothing goes round the crash protection"
    );
    assert_eq!(queued.len(), 1);
    drain_store(&mut app);
    let tab = app.active_tab().unwrap();
    assert!(tab.record.modified && tab.recorded);
    assert_eq!(app.tab_safety(app.active), Safety::Safe);
}

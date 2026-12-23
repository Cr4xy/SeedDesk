use super::*;
use crate::{
    app::{ContextMenuAction, Request},
    file_search_worker::Command,
    files,
    keys::Key,
    test_helpers::{control, fixture_app, plain, search_batch_event, Directory},
};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

#[track_caller]
fn browser() -> (Directory, App, Host) {
    let root = Directory::new("file-manager-browser");
    root.write("ordinary", b"file");
    let app = fixture_app(&root.path);
    (root, app, Host::default())
}
fn intent(id: u64, kind: super::super::Kind, directory: &Path, paths: &[PathBuf]) -> Event {
    Event::Files {
        version: VERSION,
        intent: super::super::Intent {
            correlation: id,
            kind,
            directory: directory.as_os_str().as_encoded_bytes().to_vec(),
            selection: paths
                .iter()
                .map(|p| p.as_os_str().as_encoded_bytes().to_vec())
                .collect(),
            startup_id: "bearer-token".into(),
        },
    }
}
fn reveal(id: u64, directory: &Path, paths: &[PathBuf]) -> Event {
    intent(id, super::super::Kind::Items, directory, paths)
}
fn finish(app: &mut App, host: &mut Host) -> Update {
    let id = app.listing_identity().expect("a new listing");
    let path = app.directory.clone();
    app.directory_listed(id, path.clone(), files::list(&path));
    host.settle(app)
}
#[test]
fn navigation_cancels_search_clears_filter_and_selects_exact_hidden_byte_paths() {
    let (root, mut app, mut host) = browser();
    let first = root.join(OsString::from_vec(b".name-\xff".to_vec()));
    let other = root.join(OsString::from_vec(b".name-\xfe".to_vec()));
    root.write(first.file_name().unwrap(), b"one");
    root.write(other.file_name().unwrap(), b"two");
    app.focus_search(false);
    app.press_char(plain(), "name");
    app.flush_search_debounce();
    let (generation, _) = app.take_search_start();
    assert!(app.searching());
    let update = host.event(
        &mut app,
        reveal(1, &root.path, std::slice::from_ref(&first)),
    );
    assert_eq!(update.acknowledge, Some(1));
    assert_eq!(update.activation_token.as_deref(), Some("bearer-token"));
    assert!(!app.searching());
    assert!(app.show_hidden && app.filter.text().is_empty());
    assert!(app.has_request(|r| matches!(r, Request::Search(Command::Cancel))));
    assert!(!app.worker_event(search_batch_event(generation, Vec::new(), true, true)));
    assert!(finish(&mut app, &mut host).changed);
    assert_eq!(
        app.selections().map(|e| &e.path).collect::<Vec<_>>(),
        [&first]
    );
    assert_ne!(first, other);
    assert!(app
        .take_requests()
        .iter()
        .all(|r| !matches!(r, Request::Open { .. } | Request::Run { .. })));
    let duplicate = host.event(&mut app, reveal(1, &root.path, &[other]));
    assert!(duplicate.activation_token.is_none() && !duplicate.changed);
    assert_eq!(app.selection().unwrap().path, first);
}
/// Tests reveal in another folder: window raises immediately using the short-lived activation token
/// while a worker inspects the folder, selects the item on arrival, and selects nothing if not a
/// folder.
#[test]
fn an_item_in_another_folder_comes_forward_at_once_and_is_selected_on_arrival() {
    let (root, mut app, mut host) = browser();
    app.hold_fixture_checks();
    std::fs::create_dir(root.join("Wurzel")).unwrap();
    root.write("Wurzel/Wurzel.mp4", b"video");
    let folder = root.join("Wurzel");
    let video = root.join("Wurzel/Wurzel.mp4");
    let update = host.event(&mut app, reveal(1, &folder, std::slice::from_ref(&video)));
    assert_eq!(update.acknowledge, Some(1));
    assert_eq!(
        update.activation_token.as_deref(),
        Some("bearer-token"),
        "the window comes forward before the worker answers"
    );
    assert_eq!(app.directory, root.path, "the worker has not answered yet");
    assert!(!host.settle(&mut app).changed, "nothing arrived yet");
    let check = app.take_request_matching("the folder's navigation check", |request| {
        matches!(&request, Request::InspectNavigation { path, .. } if *path == folder)
            .then_some(request)
    });
    assert!(app.worker_event(crate::worker::check_answer(check).unwrap()));
    assert_eq!(app.directory, folder);
    let arrived = host.settle(&mut app);
    assert!(arrived.changed);
    assert!(arrived.activation_token.is_none(), "the token is used once");
    assert!(finish(&mut app, &mut host).changed);
    assert_eq!(
        app.selections().map(|e| &e.path).collect::<Vec<_>>(),
        [&video]
    );

    let (root, mut app, mut host) = browser();
    app.hold_fixture_checks();
    let nowhere = root.join("gone");
    let selected = app.selections().map(|e| e.path.clone()).collect::<Vec<_>>();
    let update = host.event(&mut app, reveal(1, &nowhere, &[root.join("gone/a.mp4")]));
    assert_eq!(update.activation_token.as_deref(), Some("bearer-token"));
    let check = app.take_request_matching("the missing folder's check", |request| {
        matches!(&request, Request::InspectNavigation { path, .. } if *path == nowhere)
            .then_some(request)
    });
    app.worker_event(crate::worker::check_answer(check).unwrap());
    assert!(host.settle(&mut app).changed);
    assert_eq!(app.directory, root.path);
    assert_eq!(
        app.selections().map(|e| e.path.clone()).collect::<Vec<_>>(),
        selected,
        "a request for no folder selects nothing"
    );
    assert!(!host.settle(&mut app).changed, "the request is over");
}
#[test]
fn newer_intent_and_repeated_manual_choice_fence_old_listing() {
    let (root, mut app, mut host) = browser();
    root.write("wanted", b"file");
    assert!(
        host.event(&mut app, reveal(1, &root.path, &[root.join("wanted")]))
            .changed
    );
    let old = app.listing_identity().unwrap();
    host.event(&mut app, reveal(2, &root.path, &[root.join("ordinary")]));
    assert_ne!(old, app.listing_identity().unwrap());
    app.directory_listed(old, root.path.clone(), Ok(Vec::new()));
    assert!(!host.settle(&mut app).changed);
    finish(&mut app, &mut host);
    host.event(&mut app, reveal(3, &root.path, &[root.join("wanted")]));
    let ordinary = app
        .rows()
        .position(|e| e.path == root.join("ordinary"))
        .unwrap();
    app.select(ordinary);
    let revision = app.file_manager_revision();
    app.select(ordinary);
    assert!(app.file_manager_revision() > revision);
    assert!(!finish(&mut app, &mut host).changed);
    assert_eq!(app.selection().unwrap().path, root.join("ordinary"));
    host.event(&mut app, reveal(4, &root.path, &[root.join("wanted")]));
    app.focus_search(false);
    host.settle(&mut app);
    app.clear_search();
    assert!(
        !host.settle(&mut app).changed,
        "leaving a manual search cannot resume old reveal"
    );
}
#[test]
fn missing_targets_and_failed_listing_never_pick_an_unrelated_row() {
    let (root, mut app, mut host) = browser();
    host.event(&mut app, reveal(1, &root.path, &[root.join("missing")]));
    finish(&mut app, &mut host);
    assert!(app.selection().is_none() && app.selection_count() == 0);
    host.event(&mut app, reveal(2, &root.path, &[root.join("ordinary")]));
    app.directory_listed(
        app.listing_identity().unwrap(),
        root.path.clone(),
        Err("read refused".into()),
    );
    assert!(host.settle(&mut app).changed);
    assert!(app.selection().is_none() && app.selection_count() == 0);
    host.event(&mut app, reveal(3, &root.path, &[root.join("ordinary")]));
    app.worker_stopped(crate::worker::WorkerSource::MainListing);
    assert!(host.settle(&mut app).changed);
    assert!(
        app.selection().is_none(),
        "retired readers cannot leave automatic landing selected"
    );
}
#[test]
fn live_mutation_dialog_defers_without_confirming_and_manual_choice_cancels_resume() {
    let (root, mut app, mut host) = browser();
    app.window_command(ContextMenuAction::NewFolder as u32);
    let owner = app.dialog.as_ref().unwrap().kind.clone();
    let update = host.event(&mut app, reveal(1, &root.path, &[root.join("ordinary")]));
    assert!(!update.changed && update.activation_token.is_none());
    assert_eq!(app.dialog.as_ref().unwrap().kind, owner);
    assert!(app.listing_identity().is_none());
    app.cancel_dialog();
    assert!(host.settle(&mut app).changed);
    finish(&mut app, &mut host);
    app.window_command(ContextMenuAction::NewFolder as u32);
    host.event(&mut app, reveal(2, &root.path, &[root.join("ordinary")]));
    app.cancel_dialog();
    app.select(0);
    assert!(!host.settle(&mut app).changed);
    assert!(app.listing_identity().is_none());
}
#[test]
fn properties_lifetime_defers_replacement_and_rejects_late_cancellation_and_show() {
    let (root, mut app, mut host) = browser();
    let paths = vec![root.join("ordinary")];
    let make = |id| intent(id, super::super::Kind::Properties, &root.path, &paths);
    let update = host.event(&mut app, make(1));
    assert!(update.changed);
    assert_eq!(host.properties_request(), Some(1));
    assert!(update.activation_token.is_none());
    assert!(host.properties_shown(9).is_none());
    assert_eq!(host.properties_shown(1).as_deref(), Some("bearer-token"));
    assert!(host.properties_shown(1).is_none());
    assert_eq!(app.file_manager_properties(), Some(1));
    let shown = app.dialog.as_ref().unwrap().identity();
    assert!(!host.event(&mut app, make(2)).changed, "one at a time");
    assert_eq!(host.properties_request(), Some(1));
    assert_eq!(app.dialog.as_ref().unwrap().identity(), shown);
    app.cancel_dialog();
    assert!(host.settle(&mut app).changed);
    assert_eq!(host.properties_request(), Some(2));
    assert_eq!(app.file_manager_properties(), Some(2));
    assert!(host.properties_shown(1).is_none(), "a late report");

    let cancelled = |correlation| super::super::Event::Cancelled {
        version: super::super::VERSION,
        correlation,
    };
    host.event(&mut app, cancelled(1));
    assert!(app.dialog.is_some(), "a late cancellation");
    assert!(host.event(&mut app, cancelled(2)).changed);
    assert!(app.dialog.is_none() && host.properties_request().is_none());
    assert!(host.properties_shown(2).is_none());

    host.event(&mut app, make(3));
    host.close();
    assert!(host.properties_request().is_none());
}

#[test]
fn foreground_transfer_and_its_consent_keep_their_owner_until_the_person_answers() {
    use crate::app::Clip;
    use crate::worker::Event;
    let (root, mut app, mut host) = browser();
    root.write("destination/kept", b"file");
    let destination = root.join("destination");
    app.go(&destination);
    app.finish_fixture_listing();
    app.take_requests();
    app.window_command(102); // Ask the owning window for its file clipboard.
    assert!(app.paste_files_from_window(Clip {
        paths: vec![root.join("ordinary")],
        cut: true
    }));
    let id = app.take_file_op().into_parts().0;
    assert!(app.foreground_pending() && app.dialog.is_none());
    let update = host.event(
        &mut app,
        intent(
            1,
            super::super::Kind::Properties,
            &root.path,
            &[root.join("ordinary")],
        ),
    );
    assert!(app.file_manager_properties().is_none() && update.activation_token.is_none());
    assert!(
        app.file_operation_event(id, Event::Progress { percent: 25 }),
        "the admitted operation still owns progress after an external intent"
    );
    assert!(app.file_operation_event(
        id,
        Event::CrossVolumeNeedsConsent {
            from: vec![root.join("ordinary")],
            into: destination.clone(),
        }
    ));
    let owner = app.dialog.as_ref().unwrap().identity();
    host.event(
        &mut app,
        reveal(2, &destination, &[destination.join("kept")]),
    );
    assert!(!host.settle(&mut app).changed);
    assert_eq!(app.dialog.as_ref().unwrap().identity(), owner);
    assert!(
        app.take_requests().is_empty(),
        "external requests never answer transfer consent"
    );
    app.cancel_dialog();
    assert!(host.settle(&mut app).changed);
    finish(&mut app, &mut host);
    assert_eq!(app.selection().unwrap().path, destination.join("kept"));
}

#[test]
fn refresh_during_reveal_binds_only_the_latest_accepted_read_and_selects_whole_batch() {
    let (root, mut app, mut host) = browser();
    root.write("second", b"file");
    let paths = vec![root.join("second"), root.join("ordinary")];
    host.event(&mut app, reveal(1, &root.path, &paths));
    let old = app.listing_identity().unwrap();
    app.reload(); // The watch marks the pending lane dirty.
    app.directory_listed(old, root.path.clone(), Ok(Vec::new()));
    let new = app.listing_identity().unwrap();
    assert_ne!(new, old);
    assert!(!host.settle(&mut app).changed);
    finish(&mut app, &mut host);
    assert_eq!(app.selection().unwrap().path, paths[0]);
    let selected = app
        .selections()
        .map(|e| e.path.clone())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(selected, paths.into_iter().collect());
}

#[test]
fn direct_window_typing_and_paste_retire_reveal_only_when_field_text_changes() {
    use crate::app::{Focus, WindowClipboard};
    for focus in [Focus::Path, Focus::Filter] {
        for paste in [false, true] {
            let (root, mut app, mut host) = browser();
            root.write("wanted", b"file");
            host.event(&mut app, reveal(1, &root.path, &[root.join("wanted")]));
            app.focus = focus;
            let before = app.file_manager_revision();
            app.window_key(Key::Left, plain(), None);
            assert_eq!(
                app.file_manager_revision(),
                before,
                "caret motion edits no text"
            );
            if paste {
                assert_eq!(
                    app.window_key(Key::Character, control(), Some("v")).1,
                    Some(WindowClipboard::Wanted)
                );
                assert_eq!(
                    app.file_manager_revision(),
                    before,
                    "asking the clipboard edits no text"
                );
                assert!(app.paste_from_window("unrelated"));
            } else {
                assert!(app.window_key(Key::Character, plain(), Some("unrelated")).0);
            }
            assert!(app.file_manager_revision() > before);
            assert!(!finish(&mut app, &mut host).changed);
            assert!(
                app.selection()
                    .is_none_or(|row| row.path != root.join("wanted")),
                "a delayed reveal never replaces a later text edit"
            );
        }
    }
}

#[test]
fn escape_reset_and_clear_are_manual_but_dialog_edits_preserve_deferred_owner() {
    use crate::app::{Focus, WindowClipboard};
    let (root, mut app, mut host) = browser();
    for focus in [Focus::Path, Focus::Filter, Focus::List] {
        app.focus = focus;
        if focus == Focus::Path {
            app.path.set("changed");
        } else {
            app.filter.set("changed");
        }
        let before = app.file_manager_revision();
        app.window_key(Key::Escape, plain(), None);
        assert!(app.file_manager_revision() > before);
        let after = app.file_manager_revision();
        app.window_key(Key::Escape, plain(), None);
        assert_eq!(
            app.file_manager_revision(),
            after,
            "clearing an empty filter edits no text"
        );
    }
    app.window_command(ContextMenuAction::NewFolder as u32);
    host.event(&mut app, reveal(1, &root.path, &[root.join("ordinary")]));
    let before = app.file_manager_revision();
    app.window_key(Key::Character, plain(), Some("owned name"));
    assert_eq!(
        app.window_key(Key::Character, control(), Some("v")).1,
        Some(WindowClipboard::Wanted)
    );
    assert!(app.paste_from_window(" more"));
    assert_eq!(
        app.file_manager_revision(),
        before,
        "editing the current dialog belongs to its operation"
    );
    app.cancel_dialog();
    assert!(
        host.settle(&mut app).changed,
        "dialog editing does not cancel a deferred service request"
    );
}

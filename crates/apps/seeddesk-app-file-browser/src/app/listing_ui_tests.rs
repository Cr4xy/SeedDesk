use super::*;
use crate::listing_model::{Configuration, Handle, Query};
use crate::listing_worker::{Command, Job, Replies, Reply, Response};
use crate::test_helpers::{
    carries_colour, control, control_shift, entry_of, fixture_app, plain, render_pixels,
    search_batch_event, shift, Directory,
};

fn rename_window(count: usize) -> (Directory, App) {
    let (scratch, app) = window(count, 512);
    for i in 0..count {
        scratch.write(format!("item-{i:05}.txt"), "kept");
    }
    (scratch, app)
}

#[track_caller]
fn complete_rename(app: &mut App) -> (PathBuf, PathBuf) {
    let (id, request) = app.take_file_op().into_parts();
    let Request::Rename { path, name } = request else {
        panic!("rename")
    };
    let renamed = files::rename(&path, &name).unwrap();
    assert!(app.file_operation_event(id, crate::worker::Event::Done(Outcome::default())));
    (path, renamed)
}

#[test]
fn inline_rename_keeps_the_file_selected_after_it_moves_out_of_the_old_viewport() {
    for view in View::ALL {
        let (scratch, mut app) = rename_window(80);
        app.resized(720, 440);
        app.set_view(view);
        app.select(1);
        app.press_key(Key::F2);
        pump(&mut app);
        let label = layout::compute(&app).rename.unwrap();
        app.pointer_moved(f64::from(label.centre_x()), f64::from(label.centre_y()));
        app.press_char(plain(), "zzz");
        app.press_key(Key::Enter);
        let (_, renamed) = complete_rename(&mut app);
        assert_eq!(renamed, scratch.join("zzz.txt"));
        pump(&mut app);
        assert_eq!(app.selected, Some(79), "{view:?}");
        assert_eq!(app.selection_count(), 1);
        assert_eq!(app.chosen_selection().unwrap().path, renamed);
        assert_eq!(app.selection_anchor, app.selected);
        assert!(layout::table(&app).drawn().contains(&79));
        app.press_key(Key::F2);
        pump(&mut app);
        assert_eq!(app.rename_path(), Some(renamed.as_path()));
    }
}

#[test]
fn inline_rename_ignores_an_older_read_and_yields_to_a_new_choice() {
    for change_selection in [false, true] {
        let (scratch, mut app) = rename_window(4);
        app.select(1);
        app.press_key(Key::F2);
        pump(&mut app);
        app.press_char(plain(), "zzz");
        app.reload();
        let read = app.take_listing_command();
        let replies = read.replies.clone();
        let old = execute(read);

        // Submit with a click and hold back the pre-rename listing until
        // after the filesystem confirms the new name.
        app.hover_rect(app.row_rect(3));
        app.press();
        app.release(1000);
        let (path, renamed) = complete_rename(&mut app);
        replies.replace(old);
        app.worker_event(crate::worker::Event::ListingReady(replies));
        assert_eq!(app.selection().unwrap().path, path);
        assert!(app.reading_directory());
        if change_selection {
            app.pointer_left();
            app.select(2);
        } else {
            // A later change can trigger another refresh, but the first
            // post-rename read already owns a usable selection.
            let fresh = app.take_listing_command();
            let replies = fresh.replies.clone();
            app.reload();
            replies.replace(execute(fresh));
            app.worker_event(crate::worker::Event::ListingReady(replies));
            assert_eq!(app.chosen_selection().unwrap().path, renamed);
            app.pointer_left();
        }
        pump(&mut app);
        let expected = if change_selection {
            scratch.join("item-00002.txt")
        } else {
            renamed
        };
        assert_eq!(app.chosen_selection().unwrap().path, expected);
        assert_eq!(app.selection_count(), 1);
    }
}

#[test]
fn inline_rename_to_a_hidden_name_does_not_choose_an_unrelated_file() {
    let (_scratch, mut app) = rename_window(2);
    app.select(1);
    app.press_key(Key::F2);
    pump(&mut app);
    app.press_char(plain(), ".hidden");
    app.press_key(Key::Enter);
    complete_rename(&mut app);
    pump(&mut app);
    assert_eq!(app.row_count(), 1);
    assert_eq!(app.selection_count(), 0);
    assert!(!app.notice.is_trouble());
}

#[test]
fn inline_rename_tabs_follow_the_original_neighbour_across_a_resort() {
    let (scratch, mut app) = rename_window(4);
    app.select(1);
    app.press_key(Key::F2);
    pump(&mut app);
    app.press_char(plain(), "zzz");
    app.press_key(Key::Tab);
    let (path, renamed) = complete_rename(&mut app);
    assert_eq!(path, scratch.join("item-00001.txt"));
    assert_eq!(renamed, scratch.join("zzz.txt"));
    pump(&mut app);
    assert_eq!(
        app.rename_path(),
        Some(scratch.join("item-00002.txt").as_path())
    );
    assert!(layout::compute(&app).rename.is_some());
    app.press_key_mod(Key::Tab, shift());
    assert!(
        pump(&mut app).is_empty(),
        "unchanged names need no file work"
    );
    assert_eq!(
        app.rename_path(),
        Some(scratch.join("item-00000.txt").as_path())
    );
    app.press_key_mod(Key::Tab, shift());
    pump(&mut app);
    assert!(!app.renaming());
}

#[test]
fn a_refresh_cannot_move_the_inline_editor_or_change_its_target() {
    let (scratch, mut app) = window(3, 4096);
    app.select(1);
    app.press_key(Key::F2);
    pump(&mut app);
    let before = layout::compute(&app).rename.unwrap();
    scratch.write("another.txt", "other");
    app.reload();
    pump(&mut app);
    assert_eq!(layout::compute(&app).rename, Some(before));
    assert_eq!(
        app.rename_path(),
        Some(scratch.join("item-00001.txt").as_path())
    );
    app.press_key(Key::Escape);
    pump(&mut app);
    assert_eq!(app.row_count(), 1);
    assert_eq!(app.row(0).unwrap().name, "another.txt");
}

#[test]
fn copy_path_gathers_every_selected_row_before_offering_it_to_the_host() {
    let (scratch, mut app) = window(1000, 256);
    app.select_all();
    // The terminal request follows the accepted desired selection, even while
    // that selection's worker reply has not arrived yet.
    app.activate_context_menu(ContextMenuAction::CopyPath);
    let export = app.take_listing_copy_started().unwrap();
    assert!(app.take_copied_paths().is_none());
    assert!(app.take_listing_path_copy().is_none());
    assert!(app.listing_copy_pending(export));
    assert!(pump(&mut app).is_empty());
    let (ready, paths, cleanup) = app.take_listing_path_copy().unwrap();
    assert_eq!(ready, export);
    assert_eq!(paths.len(), 1000);
    for (index, path) in paths.iter().enumerate() {
        assert_eq!(*path, scratch.join(format!("item-{index:05}.txt")));
    }
    assert!(!app.listing_copy_pending(export));
    cleanup.retire(paths);
}

#[test]
fn the_summary_says_the_branch_first_and_what_git_says_of_the_one_chosen_row() {
    let (_scratch, mut app) = window(3, 4096);
    let Some(Request::Git { request, .. }) = app.take_git_question() else {
        panic!("the window asks Git");
    };
    let marked = crate::git::Marked {
        mark: crate::git::Mark::Staged,
        inside: false,
    };
    let path = app.directory.clone();
    assert!(app.worker_event(crate::worker::Event::Git {
        request,
        path: path.clone(),
        reading: Some(Box::new(crate::git::Reading {
            work_tree: path,
            head: crate::git::Head::Branch("main".into()),
            operation: None,
            status: Some(crate::git::Status {
                marks: [("item-00000.txt".into(), marked)].into(),
                staged: 1,
                ..Default::default()
            }),
            unread: false,
            unknown_extension: None,
        })),
    }));
    app.land_on(0);
    pump(&mut app);
    let summary = app.summary();
    assert!(
        summary.starts_with(&ui::format("git.branch", &[("branch", "main")])),
        "{summary:?}"
    );
    assert!(
        summary.ends_with(ui::text("git.mark.staged")),
        "{summary:?}"
    );
}

#[track_caller]
fn execute(command: Command) -> Response {
    std::thread::spawn(move || crate::listing_worker::execute(&command, &|| false).unwrap())
        .join()
        .unwrap()
}

#[track_caller]
fn pump_inner(app: &mut App, queue_visible: bool, limit: Option<usize>) -> Vec<Request> {
    let mut other = Vec::new();
    let mut turns = 0;
    loop {
        if let Some(max) = limit {
            assert!(
                turns < max,
                "listing model failed to converge within {max} worker turns"
            );
            turns += 1;
        }
        let mut ran = false;
        for request in app.take_requests() {
            let slot = match request {
                Request::Listing(slot) => slot,
                request => {
                    other.push(request);
                    continue;
                }
            };
            if let Some(command) = slot.take() {
                let replies = command.replies.clone();
                replies.replace(execute(command));
                app.worker_event(crate::worker::Event::ListingReady(replies));
                if queue_visible {
                    app.queue_visible_work();
                }
                ran = true;
            }
        }
        if !ran {
            return other;
        }
    }
}

#[track_caller]
fn pump(app: &mut App) -> Vec<Request> {
    pump_inner(app, false, None)
}

#[track_caller]
pub(in crate::app) fn pump_with_visible_work(app: &mut App, limit: usize) -> Vec<Request> {
    pump_inner(app, true, Some(limit))
}

#[track_caller]
fn record_entry(session: &crate::listing_model::FactsSession, entry: Entry) {
    let input = session.clone();
    std::thread::spawn(move || input.record_entry(entry).unwrap())
        .join()
        .unwrap();
}

#[track_caller]
fn record_measurement(
    session: &crate::listing_model::FactsSession,
    row: u64,
    value: sizes::Measured,
) {
    let session = session.clone();
    std::thread::spawn(move || session.record_measurement(row, &value).unwrap())
        .join()
        .unwrap();
}

fn measured_done(path: PathBuf, bytes: u64, items: u64, generation: u64) -> sizes::Measured {
    crate::test_helpers::measured_entry(path, bytes, items, true, generation)
}

#[track_caller]
fn fail_listing_command(app: &mut App, error: &str) {
    let command = app.take_listing_command();
    command.replies.replace(Response {
        identity: command.identity,
        result: Err(error.into()),
    });
    app.worker_event(crate::worker::Event::ListingReady(command.replies));
}

#[track_caller]
fn install_listing_window(
    app: &mut App,
    entries: Vec<Entry>,
    page_bytes: usize,
    visible_work: bool,
) {
    let configuration = Configuration {
        page_bytes,
        page_rows: 256,
    };
    let window = std::thread::spawn(move || {
        Handle::from_source(entries, Query::default(), configuration, None, &mut || {
            false
        })
        .unwrap()
        .window(0, &mut || false)
        .unwrap()
    })
    .join()
    .unwrap();
    let identity = allocate_listing_request();
    app.pending_listing_request = Some(identity);
    app.directory_loading = true;
    app.navigating = true;
    let replies = Replies::default();
    replies.replace(Response {
        identity,
        result: Ok(Reply::Window(window)),
    });
    app.worker_event(crate::worker::Event::ListingReady(replies));
    if visible_work {
        pump_with_visible_work(app, 16);
    } else {
        pump(app);
    }
}

#[track_caller]
pub(in crate::app) fn window(count: usize, page_bytes: usize) -> (Directory, App) {
    window_named(count, page_bytes, "txt")
}

#[track_caller]
fn window_named(count: usize, page_bytes: usize, suffix: &'static str) -> (Directory, App) {
    let scratch = Directory::new("browser-listing-ui");
    let mut app = fixture_app(&scratch.path);
    let source = (0..count)
        .map(|index| {
            entry_of(
                scratch.join(format!("item-{index:05}.{suffix}")),
                files::Kind::File,
                index as u64,
            )
        })
        .collect();
    install_listing_window(&mut app, source, page_bytes, false);
    (scratch, app)
}

#[test]
fn byte_short_pages_fill_the_viewport_and_scroll_without_directory_sized_ui_vectors() {
    let (_scratch, mut app) = window(4096, 512);
    assert_eq!(app.row_count(), 4096);
    assert!(app.entries.is_empty() && app.shown.is_empty() && app.selected_rows.is_empty());
    for index in layout::table(&app).drawn() {
        assert!(app.row(index).is_some());
    }
    let retained = app.rows().count();
    assert!(retained < 256);
    app.scroll_by(1200);
    app.queue_visible_work();
    pump(&mut app);
    for index in layout::table(&app).drawn() {
        assert_eq!(app.row(index).unwrap().name, format!("item-{index:05}.txt"));
    }
    assert!(app.rows().count() <= retained + 1);
    assert!(app.summary().starts_with("4096 items"));
    let (receipts, max_payload) = app.listing_receipt_rows();
    assert!(
        receipts > 1,
        "the byte-short source required real continuation replies"
    );
    assert!(max_payload <= 256);
    let shown = app.listing.shown.as_ref().unwrap();
    let metadata_rows = usize::from(shown.cursor.is_some())
        + shown.selected_sample.len()
        + usize::from(shown.selected_directory.is_some());
    assert!(metadata_rows <= 5);
    println!("listing-ui: source_rows={} receipts={receipts} max_received_rows={max_payload} viewport_rows={} metadata_rows={metadata_rows} remembered_directories={} legacy_rows={} legacy_indices={} legacy_selection={}",
        app.row_count(), app.rows().count(), app.remembered_model_count(), app.entries.len(), app.shown.len(), app.selected_rows.len());
}

#[test]
fn shift_end_selects_across_pages_and_copy_returns_every_path_in_displayed_order() {
    let (_scratch, mut app) = window(1000, 512);
    app.move_selection_to(999, shift());
    pump(&mut app);
    assert_eq!(app.selection_count(), 1000);
    assert!(app.selected_rows.is_empty());
    assert_eq!(app.selected, Some(999));
    assert_eq!(app.clip_selection(false), (true, None));
    pump(&mut app);
    let (_, clip, _cleanup) = app.take_listing_file_copy().unwrap();
    assert_eq!(clip.paths.len(), 1000);
    assert_eq!(
        clip.paths.first().unwrap().file_name().unwrap(),
        "item-00000.txt"
    );
    assert_eq!(
        clip.paths.last().unwrap().file_name().unwrap(),
        "item-00999.txt"
    );
}

#[test]
fn permanent_delete_waits_for_the_whole_range_and_prepares_one_parent_without_deleting() {
    let (scratch, mut app) = window(1000, 512);
    let first = scratch.join("item-00000.txt");
    let last = scratch.join("item-00999.txt");
    scratch.write("item-00000.txt", b"keep first");
    scratch.write("item-00999.txt", b"keep last");
    assert!(app.press_key_mod(Key::End, shift()));
    assert!(app.press_key_mod(Key::Delete, shift()));
    assert!(app.dialog.is_none(), "selection has not committed yet");
    let mut requests = pump(&mut app);
    let command = requests
        .drain(..)
        .find_map(|request| match request {
            Request::PreparePermanentDelete(command) => Some(command),
            _ => None,
        })
        .expect("the accepted range reaches preparation exactly once");
    assert_eq!(command.paths().count(), 1000);
    assert_eq!(command.paths().next(), Some(first.as_path()));
    assert_eq!(command.paths().last(), Some(last.as_path()));
    let (request, paths, result) = std::thread::spawn(move || command.run()).join().unwrap();
    let prepared = result.unwrap();
    assert_eq!(prepared.parent_count(), 1);
    assert_eq!(prepared.paths().count(), 1000);
    app.worker_event(crate::worker::Event::PermanentDeletePrepared {
        request,
        paths,
        result: Ok(prepared),
    });
    let dialog = app.dialog.as_ref().unwrap();
    assert!(dialog.danger);
    assert!(dialog.title.contains("1000") || dialog.title.contains("1,000"));
    assert!(
        matches!(&dialog.kind, DialogKind::ConfirmPermanent { paths, items }
        if paths.is_empty() && items.is_empty())
    );
    assert_eq!(
        dialog.prepared_deletion.as_ref().unwrap().paths().count(),
        1000
    );
    app.cancel_dialog();
    assert!(app.dialog.is_none());
    assert!(app.take_requests().is_empty());
    assert_eq!(std::fs::read(first).unwrap(), b"keep first");
    assert_eq!(std::fs::read(last).unwrap(), b"keep last");
}

#[test]
fn permission_inspection_requires_one_settled_choice_even_when_the_cursor_is_resident() {
    let (scratch, mut app) = window(1000, 512);
    app.select(999);
    assert!(!app.inspect_selected_permissions());
    pump(&mut app);
    app.scroll_by(-1200);
    app.queue_visible_work();
    pump(&mut app);
    assert!(app.inspect_selected_permissions());
    assert_eq!(
        app.file_permissions().unwrap().path,
        scratch.join("item-00999.txt")
    );
    app.take_requests();
    app.close_file_permissions();
    app.select_all();
    pump(&mut app);
    assert!(!app.inspect_selected_permissions());
    assert!(app.take_requests().is_empty());
}

#[test]
fn copy_waits_for_the_accepted_range_and_escape_can_cancel_the_terminal_intent() {
    let (_scratch, mut app) = window(500, 512);
    app.move_selection_to(499, shift());
    assert_eq!(app.clip_selection(false), (true, None));
    pump(&mut app);
    let (_, clip, _cleanup) = app.take_listing_file_copy().unwrap();
    assert_eq!(clip.paths.len(), 500);
    app.window_clipboard_replaced();
    app.select(0);
    app.clip_selection(false);
    assert!(app.press_key(Key::Escape));
    pump(&mut app);
    assert_eq!(app.selection_count(), 1);
    assert!(app.clip.is_none());
    assert!(app.take_listing_file_copy().is_none());
}

#[test]
fn cancelling_or_superseding_an_export_keeps_receiving_the_displayed_sources_facts() {
    for key in [Key::Escape, Key::F2] {
        let (_scratch, mut app) = window(1000, 512);
        let session = app.listing.shown.as_ref().unwrap().inputs.clone();
        let mut changed = app.selection().unwrap().clone();
        app.clip_selection(false);
        let command = app.take_listing_command();
        let replies = command.replies.clone();
        let obsolete = execute(command);
        assert!(app.press_key(key));
        let mut cancellation = false;
        for request in app.take_requests() {
            assert!(
                !matches!(request, Request::CancelMainListing),
                "the folder remains live"
            );
            if let Request::Listing(slot) = request {
                if let Some(command) = slot.take() {
                    assert!(matches!(command.job, Job::Cancel));
                    cancellation = true;
                }
            }
        }
        assert!(cancellation);
        replies.replace(obsolete);
        assert!(!app.worker_event(crate::worker::Event::ListingReady(replies)));
        assert!(app.take_listing_file_copy().is_none());
        assert!(!session.closed());
        changed.size = 12_345;
        record_entry(&session, changed);
        assert!(app.listing_inputs_changed(session));
        pump(&mut app);
        assert_eq!(app.selection().unwrap().size, 12_345);
    }
}

#[test]
fn arriving_folder_sizes_neither_unsettle_the_selection_nor_drop_a_held_press() {
    let (_scratch, mut app) = window(1000, 512);
    app.select(0);
    pump(&mut app);
    assert_eq!(app.archive_action_label(), "Compress");
    let session = app.listing.shown.as_ref().unwrap().inputs.clone();
    let area = app.row_rect(2);
    app.hover_rect(area);
    for size in [4_242, 4_243, 4_244] {
        app.press();
        let mut measured = app.row(1).unwrap().clone();
        measured.size = size;
        record_entry(&session, measured);
        assert!(app.listing_inputs_changed(session.clone()));
        assert!(!app.listing_selection_pending());
        assert_eq!(app.archive_action_label(), "Compress");
        pump(&mut app);
        assert_eq!(app.row(1).unwrap().size, size);
        assert_eq!(app.press.armed(), Some(&Target::Row(2)));
        app.release(size as u32 * 1000);
        pump(&mut app);
        assert_eq!(app.selection().unwrap().name, "item-00002.txt");
        app.select(0);
        pump(&mut app);
    }
}

#[test]
fn reordered_rows_withdraw_a_row_press_but_keep_one_held_outside_the_list() {
    let (_scratch, mut app) = window(8, 512);
    let session = app.listing.shown.as_ref().unwrap().inputs.clone();
    let row = app.row_rect(2);
    let hidden = layout::compute(&app).toolbar.rect(Target::HiddenToggle);
    let shown_hidden = app.show_hidden;
    for (point, index) in [(row, 7), (hidden, 6)] {
        app.hover_rect(point);
        app.press();
        let armed = app.press.armed().copied();
        // Folders sort first, so learning this entry is one moves it to the
        // top and every drawn row below it down.
        let mut folder = app.row(index).unwrap().clone();
        folder.kind = files::Kind::Directory;
        let name = folder.name.clone();
        record_entry(&session, folder);
        app.listing_inputs_changed(session.clone());
        pump(&mut app);
        assert_eq!(app.row(0).unwrap().name, name);
        if armed == Some(Target::Row(2)) {
            assert_eq!(app.press.armed(), None);
        } else {
            assert_eq!(armed, Some(Target::HiddenToggle));
            assert_eq!(app.press.armed(), Some(&Target::HiddenToggle));
        }
        app.release(index as u32 * 1000);
    }
    assert_eq!(app.show_hidden, !shown_hidden);
}

#[test]
fn drag_gathers_the_whole_selection_but_a_released_press_cannot_start_it_later() {
    let (_scratch, mut app) = window(100, 512);
    app.select_all();
    pump(&mut app);
    let area = layout::compute(&app).list.rows[0].0;
    let point = (f64::from(area.centre_x()), f64::from(area.centre_y()));
    app.pointer_moved(point.0, point.1);
    app.press();
    app.pointer_moved(
        point.0 + f64::from(crate::theme::role_drag_threshold()),
        point.1,
    );
    assert!(app.take_listing_drag().is_none());
    pump(&mut app);
    let (drag, _cleanup) = app.take_listing_drag().unwrap();
    assert_eq!(drag.paths().len(), 100);
    app.release(1);
    app.pointer_moved(point.0, point.1);
    app.press();
    app.pointer_moved(
        point.0 + f64::from(crate::theme::role_drag_threshold()),
        point.1,
    );
    app.release(2);
    pump(&mut app);
    assert!(app.take_listing_drag().is_none());
}

#[test]
fn a_completed_path_gather_cannot_overwrite_a_newer_navigation() {
    let (scratch, mut app) = window(100, 512);
    app.select_all();
    pump(&mut app);
    app.clip_selection(false);
    let command = app.take_listing_command();
    assert!(matches!(command.job, Job::Paths { .. }));
    let replies = command.replies.clone();
    let response = execute(command);
    let next = scratch.join("next");
    std::fs::create_dir(&next).unwrap();
    app.go(&next);
    replies.replace(response);
    assert!(!app.worker_event(crate::worker::Event::ListingReady(replies)));
    assert!(app.take_listing_file_copy().is_none());
    assert!(app.clip.is_none());
    assert_eq!(app.directory, next);
}

#[test]
fn a_large_dialog_keeps_its_complete_choice_through_validation_then_moves_it_once() {
    for archive in [false, true] {
        let (scratch, mut app) = window(1000, 512);
        app.select_all();
        pump(&mut app);
        if archive {
            app.begin_compress();
        } else {
            app.begin_delete();
        }
        pump(&mut app);
        if archive {
            app.dialog
                .as_mut()
                .unwrap()
                .field
                .as_mut()
                .unwrap()
                .set("bad.unsupported");
            app.confirm_dialog();
            assert!(app.dialog.as_ref().unwrap().complaint.is_some());
            app.dialog
                .as_mut()
                .unwrap()
                .field
                .as_mut()
                .unwrap()
                .set("Everything.zip");
        }
        let dialog = app.dialog.as_ref().unwrap();
        let paths = match &dialog.kind {
            DialogKind::CreateArchive { paths } | DialogKind::ConfirmDelete { paths } => paths,
            _ => panic!("selected-path confirmation"),
        };
        let allocation = paths.as_ptr();
        assert_eq!(paths.len(), 1000);
        app.confirm_dialog();
        let paths = app
            .take_requests()
            .into_iter()
            .map(|request| match request {
                Request::FileOperation(operation) => operation.into_parts().1,
                request => request,
            })
            .find_map(|request| match request {
                Request::CreateArchive { from, destination } => {
                    assert_eq!(destination, scratch.join("Everything.zip"));
                    Some(from)
                }
                Request::DeleteMany { paths } => Some(paths),
                _ => None,
            })
            .unwrap();
        assert_eq!(paths.as_ptr(), allocation);
        assert_eq!(paths.len(), 1000);
        assert_eq!(paths.first(), Some(&scratch.join("item-00000.txt")));
        assert_eq!(paths.last(), Some(&scratch.join("item-00999.txt")));
        assert_eq!(
            app.busy.as_deref(),
            Some(if archive {
                "Compressing 1000 items…"
            } else {
                "Moving 1000 items to Trash…"
            })
        );
    }
}

#[test]
fn only_the_latest_query_is_published_and_initial_defaults_never_bypass_it() {
    let (_scratch, mut app) = window(100, 512);
    app.filter.set("item-0003");
    app.rebuild_preserving_selection();
    let command = app.take_listing_command();
    let replies = command.replies.clone();
    let response = execute(command);
    let original = app.listing_model().unwrap();
    app.filter.set("item-0007");
    app.rebuild_preserving_selection();
    replies.replace(response);
    app.worker_event(crate::worker::Event::ListingReady(replies));
    assert_eq!(app.listing_model(), Some(original));
    assert_eq!(
        app.location_state(),
        seeddesk_app_ui::inventory::ContentState::Pending
    );
    assert!(!app.file_row_available(0));
    pump(&mut app);
    assert_eq!(app.row_count(), 11);
    assert_eq!(app.row(0).unwrap().name, "item-00007.txt");

    let window = app.listing.shown.take().unwrap();
    app.reset_listing_model();
    app.filter.set("item-0005");
    let identity = allocate_listing_request();
    app.pending_listing_request = Some(identity);
    app.directory_loading = true;
    app.file_manager_listing = None;
    let replies = Replies::default();
    replies.replace(Response {
        identity,
        result: Ok(Reply::Window(window)),
    });
    app.worker_event(crate::worker::Event::ListingReady(replies));
    assert!(!app.uses_listing_model());
    assert!(app.reading_directory());
    assert!(app.file_manager_listing_outcome(identity).is_none());
    pump(&mut app);
    assert_eq!(app.row_count(), 11);
    assert_eq!(app.row(0).unwrap().name, "item-00005.txt");
    assert_eq!(app.file_manager_listing_outcome(identity), Some(Ok(())));
}

#[test]
fn subfolder_search_retires_the_directory_model_and_rejects_its_late_query() {
    let (scratch, mut app) = window(300, 512);
    let mut found = app.row(0).unwrap().clone();
    found.path = scratch.join("nested/needle.txt");
    found.name = "needle.txt".into();
    app.filter.set("item-0003");
    app.rebuild_preserving_selection();
    let command = app.take_listing_command();
    let replies = command.replies.clone();
    let response = execute(command);
    app.focus_search(false);
    app.press_char(plain(), "needle");
    app.flush_search_debounce();
    let generation = pump(&mut app)
        .into_iter()
        .find_map(|request| match request {
            Request::Search(crate::file_search_worker::Command::Start { generation, .. }) => {
                Some(generation)
            }
            _ => None,
        })
        .unwrap();
    replies.replace(response);
    // An obsolete pre-search filter reply cannot hijack the active search model.
    app.worker_event(crate::worker::Event::ListingReady(replies));
    app.worker_event(search_batch_event(
        generation,
        vec![found.clone()],
        true,
        true,
    ));
    pump(&mut app);
    assert!(app.searching());
    assert!(app.uses_listing_model());
    assert_eq!(app.row_count(), 1);
    assert_eq!(app.row(0), Some(&found));
}

/// Guards against a clock deadlock in footage recording: typing-debounce timers run on the
/// recording clock,
/// so waiting on them in recording_waits would freeze the clock and prevent the search walk from
/// starting.
#[test]
fn a_recording_waits_for_a_subfolder_walk_but_not_for_the_typing_pause_before_it() {
    let (_scratch, mut app) = window(300, 512);
    let now = std::time::Instant::now();
    app.set_control_clock_for_test(now);
    pump(&mut app);
    assert!(!app.recording_waits(), "the folder has been read");
    app.focus_search(false);
    app.press_char(plain(), "needle");
    pump(&mut app);
    assert!(app.search_running(), "the walk waits out the typing pause");
    assert!(
        !app.recording_waits(),
        "the typing pause runs on the recorder's clock, which holding would stop"
    );
    assert!(app.expire_status_controls(now + file_search::SEARCH_DEBOUNCE));
    let generation = pump(&mut app)
        .into_iter()
        .find_map(|request| match request {
            Request::Search(crate::file_search_worker::Command::Start { generation, .. }) => {
                Some(generation)
            }
            _ => None,
        })
        .expect("the pause fell due on the clock and the walk started");
    assert!(app.recording_waits(), "the walk itself is held for");
    app.worker_event(search_batch_event(generation, Vec::new(), true, true));
    pump(&mut app);
    assert!(!app.recording_waits(), "the finished walk holds nothing");
}

#[test]
fn rapid_pointer_toggles_compose_and_an_older_reply_cannot_commit_a_prefix() {
    let (scratch, mut app) = window(1000, 512);
    let click = |app: &mut App, index: usize, time| {
        let area = app.row_rect(index);
        app.hover_rect(area);
        assert_eq!(app.hovered(), Some(Target::Row(index)));
        app.press_with_modifiers(control());
        app.release(time);
    };
    click(&mut app, 3, 1);
    let command = app.take_listing_command();
    let replies = command.replies.clone();
    let prefix = execute(command);
    click(&mut app, 5, 2);
    click(&mut app, 3, 3);
    assert!(!app.is_selected(3));
    assert!(app.is_selected(5));
    app.clip_selection(false);
    replies.replace(prefix);
    assert!(!app.worker_event(crate::worker::Event::ListingReady(replies)));
    pump(&mut app);
    assert_eq!(app.selection_count(), 2);
    let (_, clip, _cleanup) = app.take_listing_file_copy().unwrap();
    assert_eq!(
        clip.paths,
        vec![
            scratch.join("item-00000.txt"),
            scratch.join("item-00005.txt")
        ]
    );
}

#[test]
fn a_new_sort_includes_the_unacknowledged_choice_and_preserves_its_raw_identity() {
    let (scratch, mut app) = window(1000, 512);
    app.select(3);
    app.sort_by(files::Column::Name);
    app.clip_selection(false);
    pump(&mut app);
    assert_eq!(app.selection_count(), 1);
    assert_eq!(
        app.chosen_selection().unwrap().path,
        scratch.join("item-00003.txt")
    );
    let (_, clip, _cleanup) = app.take_listing_file_copy().unwrap();
    assert_eq!(clip.paths, vec![scratch.join("item-00003.txt")]);
}

#[test]
fn an_unloaded_focus_waits_for_identity_before_space_and_composes_same_target_parity() {
    for presses in [1, 2, 3] {
        let (_scratch, mut app) = window(1000, 512);
        app.press_key_mod(Key::End, control());
        assert_eq!(app.selected, Some(0));
        assert_eq!(app.file_navigation_index(), Some(999));
        assert!(app.row(999).is_none());
        for _ in 0..presses {
            assert!(app.press_char(control(), " "));
        }
        assert!(!app.is_selected(999));
        pump(&mut app);
        assert_eq!(app.is_selected(999), presses % 2 == 1);
        assert!(app.is_selected(0));
        assert_eq!(app.selection_count(), 1 + presses % 2);
        assert_eq!(app.selected, Some(999));
    }
}

#[test]
fn a_second_distinct_unloaded_action_reports_loading_and_never_retargets_the_first() {
    let (_scratch, mut app) = window(1000, 512);
    app.press_key_mod(Key::End, control());
    app.press_char(control(), " ");
    app.press_key_mod(Key::Up, control());
    app.press_char(control(), " ");
    assert!(app.notice.text().contains("earlier row is still loading"));
    pump(&mut app);
    assert!(app.is_selected(999));
    assert!(!app.is_selected(998));
    assert_eq!(app.selection_count(), 2);
    assert_eq!(app.selected, Some(998));
}

#[test]
fn escape_or_a_view_change_cancels_a_deferred_row_action_and_stale_replies_cannot_revive_it() {
    for change_view in [false, true] {
        let (scratch, mut app) = window(1000, 512);
        app.press_key_mod(Key::End, control());
        app.press_char(control(), " ");
        let command = app.take_listing_command();
        let replies = command.replies.clone();
        let response = execute(command);
        if change_view {
            app.sort_by(files::Column::Name);
        } else {
            assert!(app.press_key(Key::Escape));
        }
        assert!(app
            .notice
            .text()
            .contains("pending row choice was cancelled"));
        replies.replace(response);
        app.worker_event(crate::worker::Event::ListingReady(replies));
        pump(&mut app);
        app.clip_selection(false);
        pump(&mut app);
        let (_, clip, _cleanup) = app.take_listing_file_copy().unwrap();
        assert_eq!(clip.paths, vec![scratch.join("item-00000.txt")]);
    }
}

#[test]
fn enter_on_missing_navigation_activates_its_real_identity_once_after_loading() {
    let (scratch, mut app) = window(1000, 512);
    app.press_key(Key::End);
    app.press_key(Key::Enter);
    app.press_key(Key::Enter);
    let requests = pump(&mut app);
    let paths = requests
        .into_iter()
        .filter_map(|request| match request {
            Request::Open { path, .. } => Some(path),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(paths, vec![scratch.join("item-00999.txt")]);
}

#[test]
fn immediate_copy_rename_permissions_and_archive_use_the_new_choice_after_an_empty_selection() {
    for action in 0..4 {
        let (scratch, mut app) = window_named(1000, 512, if action == 3 { "zip" } else { "txt" });
        app.clear_selection();
        pump(&mut app);
        assert_eq!(app.selection_count(), 0);
        app.select(3);
        let path = scratch.join(if action == 3 {
            "item-00003.zip"
        } else {
            "item-00003.txt"
        });
        match action {
            0 => assert!(app.press_char(control(), "c")),
            1 => assert!(app.press_key(Key::F2)),
            2 => {
                assert!(app.properties_available());
                app.begin_properties();
            }
            3 => {
                assert!(app.archive_action_enabled());
                app.begin_archive_action();
            }
            _ => unreachable!(),
        }
        assert!(app.dialog.is_none());
        let requests = pump(&mut app);
        match action {
            0 => {
                let (_, clip, _cleanup) = app.take_listing_file_copy().unwrap();
                assert_eq!(clip.paths, vec![path]);
            }
            1 => assert!(matches!(&app.dialog.as_ref().unwrap().kind, DialogKind::Rename { path: renamed } if *renamed == path)),
            2 => assert!(requests.iter().any(|request| matches!(request, Request::InspectFilePermissions { path: inspected, .. } if *inspected == path))),
            3 => assert!(matches!(&app.dialog.as_ref().unwrap().kind, DialogKind::ExtractArchive { archive } if *archive == path)),
            _ => unreachable!(),
        }
    }
}

#[test]
fn a_link_named_like_an_archive_opens_no_extract_dialog_and_says_why() {
    let scratch = Directory::new("browser-listing-ui");
    let mut app = fixture_app(&scratch.path);
    let source = (0..8)
        .map(|index| {
            let mut entry = entry_of(
                scratch.join(format!("item-{index:05}.zip")),
                files::Kind::File,
                index as u64,
            );
            entry.link = index == 3;
            entry
        })
        .collect();
    install_listing_window(&mut app, source, 512, false);
    app.select(3);
    pump(&mut app);
    assert!(app.archive_action_enabled());
    app.begin_archive_action();
    pump(&mut app);
    assert!(app.dialog.is_none());
    assert_eq!(
        app.notice.text(),
        "item-00003.zip is a link. Open the folder it points to and extract the archive there."
    );
}

#[test]
fn typed_capacity_reports_follow_the_latest_command_instead_of_an_old_read_identity() {
    let (_scratch, mut app) = window(1000, 512);
    app.select(3);
    let old = app.take_listing_command();
    app.select(5);
    let latest = app.take_listing_command();
    assert!(app.listing_capacity(latest.identity, true));
    assert!(app.listing_waiting_capacity());
    assert!(!app.listing_capacity(old.identity, false));
    assert!(app.listing_waiting_capacity());
    let replies = latest.replies.clone();
    replies.replace(execute(latest));
    app.worker_event(crate::worker::Event::ListingReady(replies));
    assert!(!app.listing_waiting_capacity());
    pump(&mut app);
    assert_eq!(app.chosen_selection().unwrap().name, "item-00005.txt");
}

#[test]
fn every_view_paints_loading_rows_without_an_active_file_identity() {
    for view in [
        crate::views::View::List,
        crate::views::View::Grid,
        crate::views::View::Preview,
    ] {
        let (_scratch, mut app) = window(4096, 512);
        app.set_view(view);
        app.scroll_by(1200);
        app.queue_visible_work();
        assert!(app.listing_viewport_pending());
        assert_eq!(
            app.location_state(),
            seeddesk_app_ui::inventory::ContentState::Pending
        );
        let frame = layout::compute(&app);
        let (area, index) = frame
            .list
            .rows
            .iter()
            .find(|(area, _)| area.intersect(frame.list.body).height == area.height)
            .unwrap();
        assert!(app.row(*index).is_none());
        let selection = (app.selected, app.selection_anchor, app.selection_count());
        app.hover_rect(*area);
        assert!(app.hovered().is_none());
        app.press();
        app.release(1);
        assert_eq!(
            (app.selected, app.selection_anchor, app.selection_count()),
            selection,
            "loading rows are inert rather than empty space"
        );
        let inventory =
            seeddesk_app_ui::inventory::semantic(|| crate::inspect::inventory(&app, 1024));
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.label == ui::text("listing.row.loading")
                && !node.interaction.supports_press));
        assert!(!inventory.nodes.iter().any(|node| node
            .control_id
            .as_deref()
            .is_some_and(|id| id.starts_with("file-entry-"))));
        let pixels = render_pixels(&app, true);
        let area = area.intersect(frame.list.body);
        assert!(
            carries_colour(&pixels, &app, area, crate::theme::role_text_muted()),
            "the missing row paints loading text in {view:?}"
        );
        pump(&mut app);
        assert!(!app.listing_viewport_pending());
        assert_eq!(
            (app.selected, app.selection_anchor, app.selection_count()),
            selection
        );
        assert_eq!(
            app.location_state(),
            seeddesk_app_ui::inventory::ContentState::Ready
        );
        let inventory =
            seeddesk_app_ui::inventory::semantic(|| crate::inspect::inventory(&app, 1024));
        assert!(inventory.nodes.iter().any(|node| node
            .control_id
            .as_deref()
            .is_some_and(|id| id.starts_with("file-entry-"))));
        render_pixels(&app, true);
    }
}

#[test]
fn loading_more_cached_rows_cannot_turn_a_failed_fresh_read_into_a_ready_folder() {
    let (_scratch, mut app) = window(1000, 512);
    app.reload();
    fail_listing_command(&mut app, "No space left for the complete listing");
    assert_eq!(
        app.location_state(),
        seeddesk_app_ui::inventory::ContentState::Failed
    );
    app.scroll_by(500);
    app.queue_visible_work();
    pump(&mut app);
    assert!(layout::table(&app)
        .drawn()
        .all(|index| app.row(index).is_some()));
    assert_eq!(
        app.location_state(),
        seeddesk_app_ui::inventory::ContentState::Failed
    );
}

#[test]
fn back_navigation_reuses_only_bounded_remembered_payload_then_reads_fresh_source() {
    let (scratch, mut app) = window(1000, 512);
    let cached = app.listing.shown.as_ref().unwrap().clone();
    app.remember_listing_model(&cached, 1000);
    let elsewhere = scratch.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    app.go(&elsewhere);
    app.go_back();
    assert!(app.showing_remembered());
    assert!(app.reading_directory());
    assert_eq!(
        app.location_state(),
        seeddesk_app_ui::inventory::ContentState::Pending
    );
    assert_eq!(app.row_count(), 1000);
    assert_eq!(app.row(0).unwrap().name, "item-00000.txt");
    assert!(app.entries.is_empty() && app.shown.is_empty());
    pump(&mut app);
    assert!(!app.showing_remembered());
    assert_eq!(
        app.location_state(),
        seeddesk_app_ui::inventory::ContentState::Ready
    );
    assert_eq!(
        app.row_count(),
        1,
        "the real source contains only the folder navigated to and back from"
    );
}

#[test]
fn a_completed_refresh_is_ready_while_hover_or_a_press_keeps_the_rows_still() {
    use seeddesk_app_ui::inventory::ContentState;

    for held in [false, true] {
        let (scratch, mut app) = window(8, 512);
        for index in 0..8 {
            scratch.write(format!("item-{index:05}.txt"), b"file");
        }
        scratch.write("new.txt", b"new");
        app.select(2);
        pump(&mut app);
        let area = app.row_rect(2);
        app.hover_rect(area);
        if held {
            app.press();
            pump(&mut app);
        }
        let pointer = app.pointer;
        let model = app.listing_model().unwrap();
        let selected = app.selection().unwrap().path.clone();
        app.reload();
        let request = app.pending_listing_request.unwrap();
        assert_eq!(app.location_state(), ContentState::Pending);
        pump(&mut app);

        assert!(!app.reading_directory() && !app.listing_working());
        assert_eq!(app.file_manager_listing_outcome(request), Some(Ok(())));
        assert!(app.listing_selection_pending());
        assert_eq!(app.listing_model(), Some(model));
        assert_eq!(app.row_count(), 8);
        assert_eq!(app.selection().unwrap().path, selected);
        assert_eq!(app.pointer, pointer);
        assert_eq!(app.press.armed().is_some(), held);
        assert_eq!(app.location_state(), ContentState::Ready);

        app.filter.set("new");
        app.rebuild_preserving_selection();
        assert_eq!(app.location_state(), ContentState::Pending);
        assert!(!app.file_row_available(0));
    }
}

#[test]
fn keyboard_copy_settles_a_completed_refresh_without_moving_the_resting_pointer() {
    let (scratch, mut app) = window(8, 512);
    for index in 0..8 {
        scratch.write(format!("item-{index:05}.txt"), b"file");
    }
    app.select(2);
    pump(&mut app);
    app.focus = Focus::List;
    let area = app.row_rect(2);
    app.hover_rect(area);
    let pointer = app.pointer;
    let selected = scratch.join("item-00002.txt");
    app.reload();
    pump(&mut app);
    assert!(!app.reading_directory() && !app.listing_working());
    assert!(app.listing_selection_pending());
    assert_eq!(
        app.row_count(),
        8,
        "the passive hover still holds old geometry"
    );

    assert!(app.press_char(control(), "c"));
    pump(&mut app);
    let (_, clip, cleanup) = app
        .take_listing_file_copy()
        .expect("the copy was completed");
    assert_eq!(clip.paths, vec![selected.clone()]);
    assert_eq!(app.chosen_selection().unwrap().path, selected);
    assert_eq!(app.pointer, pointer);
    assert!(!app.listing_selection_pending());
    cleanup.retire(clip);
}

#[test]
fn a_different_cached_query_is_prepared_before_provisional_rows_become_visible() {
    let (scratch, mut app) = window(1000, 512);
    let cached = app.listing.shown.as_ref().unwrap().clone();
    app.remember_listing_model(&cached, 1000);
    let elsewhere = scratch.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    app.go(&elsewhere);
    app.sort_by(files::Column::Name);
    app.go_back();
    assert!(app.showing_remembered());
    assert_eq!(
        app.row_count(),
        0,
        "the previous query is not published under new headings"
    );
    let command = app.take_listing_command();
    let replies = command.replies.clone();
    replies.replace(execute(command));
    app.worker_event(crate::worker::Event::ListingReady(replies));
    assert_eq!(app.row(0).unwrap().name, "item-00999.txt");
    assert!(app.showing_remembered() && app.reading_directory());
    pump(&mut app);
    assert!(!app.showing_remembered());
    assert_eq!(app.row_count(), 1, "only the folder navigated to is there");
}

#[test]
fn a_tiny_filtered_view_does_not_cache_an_oversized_original_source() {
    let (_scratch, mut app) = window(5001, 512);
    app.filter.set("item-00000");
    app.rebuild_preserving_selection();
    pump(&mut app);
    assert_eq!(app.row_count(), 1);
    let cached = app.listing.shown.as_ref().unwrap().clone();
    app.remember_listing_model(&cached, 5001);
    assert_eq!(app.remembered_model_entries(), 0);
    assert!(app.remembered_order.is_empty());
}

#[test]
fn refresh_discards_measured_folder_facts_while_an_ordinary_reload_keeps_them() {
    let scratch = Directory::new("browser-reread-facts");
    let directory = scratch.join("shown");
    let folder = directory.join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    let mut app = fixture_app(&directory);
    let replies = Replies::default();
    let configuration = Configuration {
        page_bytes: 4096,
        page_rows: 256,
    };
    let initial = execute(Command {
        identity: 1,
        replies: replies.clone(),
        job: Job::Read {
            directory,
            query: Query::default(),
            configuration,
            previous: None,
            renamed: None,
        },
    });
    let Reply::Window(window) = initial.into_result().unwrap() else {
        panic!("prepared read")
    };
    let session = window.model.facts_session();
    session
        .record_measurement(
            0,
            &measured_done(folder, 12345, 7, app.generation.load(Ordering::Relaxed)),
        )
        .unwrap();
    let measured = execute(Command {
        identity: 2,
        replies: replies.clone(),
        job: Job::Inputs {
            model: window.model,
            session,
            start: 0,
        },
    });
    let identity = allocate_listing_request();
    app.pending_listing_request = Some(identity);
    app.directory_loading = true;
    replies.replace(Response {
        identity,
        result: measured.into_result(),
    });
    app.worker_event(crate::worker::Event::ListingReady(replies));
    assert_eq!(app.listing.shown.as_ref().unwrap().summary.bytes, 12345);
    assert_eq!(app.size_text(app.row(0).unwrap()), "12 kB");

    app.reload();
    pump(&mut app);
    assert_eq!(app.listing.shown.as_ref().unwrap().summary.bytes, 12345);
    assert!(app.listing.shown.as_ref().unwrap().summary.bytes_complete());

    app.reread();
    pump(&mut app);
    let fresh = app.listing.shown.as_ref().unwrap();
    assert_eq!(fresh.summary.bytes, 0);
    assert!(!fresh.summary.bytes_complete());
    assert_eq!(
        app.selection_count(),
        1,
        "refresh retains the same raw choice"
    );
}

#[test]
fn offpage_fact_updates_recount_selection_and_reorder_without_an_entry_facade() {
    let (_scratch, mut app) = window(1000, 512);
    app.select(999);
    pump(&mut app);
    let mut changed = app.selection().unwrap().clone();
    app.select_all();
    pump(&mut app);
    app.scroll_by(-2000);
    app.queue_visible_work();
    pump(&mut app);
    assert!(app.entries.is_empty());
    let session = app.listing.shown.as_ref().unwrap().inputs.clone();
    changed.facts = files::Facts::Pending;
    record_entry(&session, changed.clone());
    app.listing_inputs_changed(session.clone());
    pump(&mut app);
    assert_eq!(app.selection_count(), 1000);
    assert!(
        !app.selection_verified(),
        "verification includes the absent selected row"
    );
    assert_eq!(
        app.listing
            .shown
            .as_ref()
            .unwrap()
            .summary
            .selected_unverified,
        1
    );

    changed.facts = files::Facts::Known;
    changed.kind = files::Kind::Directory;
    record_entry(&session, changed);
    app.listing_inputs_changed(session);
    pump(&mut app);
    assert!(app.selection_verified());
    assert_eq!(app.selection_count(), 1000);
    assert_eq!(app.row(0).unwrap().name, "item-00999.txt");
    assert_eq!(
        app.listing.shown.as_ref().unwrap().summary.selected_folders,
        1
    );
    assert!(app.entries.is_empty() && app.shown.is_empty() && app.selected_rows.is_empty());
}

#[test]
fn a_failed_fact_session_reports_failure_and_acknowledges_without_a_retry_loop() {
    let (_scratch, mut app) = window(1000, 512);
    let session = app.listing.shown.as_ref().unwrap().inputs.clone();
    let input = session.clone();
    std::thread::spawn(move || input.fail(std::io::Error::other("No space for folder facts")))
        .join()
        .unwrap();
    app.listing_inputs_changed(session);
    pump(&mut app);
    assert_eq!(
        app.location_state(),
        seeddesk_app_ui::inventory::ContentState::Failed
    );
    assert!(app.notice.is_trouble());
    app.queue_visible_work();
    assert!(!app.has_request(|request| matches!(request, Request::Listing(_))));
}

#[test]
fn a_worker_reveal_resolves_absent_raw_paths_and_never_selects_a_missing_fallback() {
    let (scratch, mut app) = window(1000, 512);
    let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire()
        .unwrap()
        .into_shared();
    let paths = vec![
        scratch.join("item-00999.txt"),
        scratch.join("missing"),
        scratch.join("item-00005.txt"),
    ];
    assert!(app.reveal_listing_paths(paths, cleanup));
    pump(&mut app);
    assert_eq!(app.selection_count(), 2);
    assert_eq!(app.selection().unwrap().name, "item-00999.txt");
    assert_eq!(
        app.selections()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["item-00005.txt", "item-00999.txt"]
    );
    assert!(app.notice.is_trouble());
    assert!(layout::table(&app).drawn().contains(&999));
    let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire()
        .unwrap()
        .into_shared();
    app.reveal_listing_paths(vec![scratch.join("absent")], cleanup);
    pump(&mut app);
    assert_eq!(app.selection_count(), 0);
    assert!(app.selection().is_none());
}

#[test]
fn failed_view_jobs_wait_for_new_input_and_never_activate_rows_from_an_old_query() {
    for query in [false, true] {
        let (_scratch, mut app) = window(1000, 512);
        if query {
            app.filter.set("item-0007");
            app.rebuild_preserving_selection();
        } else {
            app.scroll_by(500);
            app.queue_visible_work();
        }
        fail_listing_command(&mut app, "The prepared view could not be read");
        assert_eq!(
            app.location_state(),
            seeddesk_app_ui::inventory::ContentState::Failed
        );
        app.queue_visible_work();
        assert!(!app.has_request(|request| matches!(request, Request::Listing(_))));
        if query {
            assert!(!app.file_row_available(0));
            app.filter.set(String::new());
            app.rebuild_preserving_selection();
        } else {
            app.scroll_by(1);
            app.queue_visible_work();
        }
        pump(&mut app);
        assert_eq!(
            app.location_state(),
            seeddesk_app_ui::inventory::ContentState::Ready
        );
    }
}

#[test]
fn a_terminal_gather_failure_does_not_reclassify_a_complete_folder() {
    let (_scratch, mut app) = window(1000, 512);
    app.clip_selection(false);
    fail_listing_command(&mut app, "The selected output could not be prepared");
    assert!(app.notice.is_trouble());
    assert_eq!(
        app.location_state(),
        seeddesk_app_ui::inventory::ContentState::Ready
    );
    assert!(!app.listing_selection_pending());
    assert!(app.take_listing_file_copy().is_none());
}

#[track_caller]
fn directory_window(mut entries: Vec<Entry>, page_bytes: usize) -> (Directory, PathBuf, App) {
    let scratch = Directory::new("browser-listing-ui");
    let directory = scratch.join("shown");
    std::fs::create_dir_all(&directory).unwrap();
    let mut app = fixture_app(&directory);
    for entry in &mut entries {
        entry.path = directory.join(&entry.name);
    }
    install_listing_window(&mut app, entries, page_bytes, true);
    (scratch, directory, app)
}

#[track_caller]
fn dir_entry_modified(name: String, modified: i64) -> Entry {
    let mut entry = entry_of(PathBuf::from(name), files::Kind::Directory, 0);
    entry.modified = Some(modified);
    entry
}

#[test]
fn sort_and_filter_converge_while_folder_facts_stream_in_with_visible_work_servicing() {
    use seeddesk_app_ui::inventory::ContentState;

    let timestamps = [300_i64, 100, 500, 200, 400];
    let entries = timestamps
        .iter()
        .enumerate()
        .map(|(index, modified)| dir_entry_modified(format!("dir-{index:05}"), *modified))
        .collect::<Vec<_>>();
    let (_scratch, directory, mut app) = directory_window(entries, 512);
    let generation = app.generation.load(Ordering::Relaxed);
    let session = app.listing.shown.as_ref().unwrap().inputs.clone();

    record_measurement(
        &session,
        0,
        measured_done(directory.join("dir-00000"), 4096, 2, generation),
    );
    app.listing_inputs_changed(session.clone());
    app.sort_by(files::Column::Modified);
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.location_state(), ContentState::Ready);
    assert_eq!(
        (0..app.row_count())
            .map(|i| app.row(i).unwrap().name.as_str())
            .collect::<Vec<_>>(),
        [
            "dir-00002",
            "dir-00004",
            "dir-00000",
            "dir-00003",
            "dir-00001"
        ]
    );
    let shown = app.listing.shown.as_ref().unwrap();
    assert_eq!(shown.inputs_revision, shown.inputs.revision());
    assert_eq!(shown.summary.bytes, 4096);

    // Leave newer folder facts pending in the session while toggling sort direction
    // and filtering; queue_visible_work() after every ListingReady must not livelock.
    record_measurement(
        &session,
        1,
        measured_done(directory.join("dir-00001"), 8192, 4, generation),
    );
    app.sort_by(files::Column::Modified);
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.location_state(), ContentState::Ready);
    assert_eq!(
        (0..app.row_count())
            .map(|i| app.row(i).unwrap().name.as_str())
            .collect::<Vec<_>>(),
        [
            "dir-00001",
            "dir-00003",
            "dir-00000",
            "dir-00004",
            "dir-00002"
        ]
    );
    let shown = app.listing.shown.as_ref().unwrap();
    assert_eq!(shown.inputs_revision, shown.inputs.revision());
    assert_eq!(shown.summary.bytes, 4096 + 8192);

    record_measurement(
        &session,
        3,
        measured_done(directory.join("dir-00003"), 2048, 1, generation),
    );
    app.listing_inputs_changed(session.clone());
    app.filter.set("00003");
    app.rebuild_preserving_selection();
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.location_state(), ContentState::Ready);
    assert_eq!(app.row_count(), 1);
    assert_eq!(app.row(0).unwrap().name, "dir-00003");
    let shown = app.listing.shown.as_ref().unwrap();
    assert_eq!(shown.inputs_revision, shown.inputs.revision());
    assert_eq!(shown.summary.bytes, 2048);

    app.filter.set(String::new());
    app.rebuild_preserving_selection();
    pump_with_visible_work(&mut app, 16);
    record_measurement(
        &session,
        2,
        measured_done(directory.join("dir-00002"), 16384, 9, generation),
    );
    app.sort_by(files::Column::Size);
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.location_state(), ContentState::Ready);
    assert_eq!(app.row(0).unwrap().name, "dir-00002");
    assert_eq!(app.row(1).unwrap().name, "dir-00001");
    assert_eq!(app.row(2).unwrap().name, "dir-00000");

    // Changing sort while a fresh Read is in flight (awaiting_read) with stale
    // shown.inputs_revision must preserve the fresh read and converge cleanly.
    std::fs::create_dir(directory.join("aaa-fresh")).unwrap();
    std::fs::create_dir(directory.join("zzz-fresh")).unwrap();
    record_measurement(
        &session,
        4,
        measured_done(directory.join("dir-00004"), 512, 1, generation),
    );
    app.reload();
    app.sort_by(files::Column::Name);
    app.sort_by(files::Column::Name);
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.location_state(), ContentState::Ready);
    assert_eq!(app.row_count(), 2);
    assert_eq!(app.row(0).unwrap().name, "zzz-fresh");
    assert_eq!(app.row(1).unwrap().name, "aaa-fresh");
}

#[test]
fn failed_query_with_pending_inputs_does_not_retry_loop() {
    use seeddesk_app_ui::inventory::ContentState;

    let (_scratch, directory, mut app) = directory_window(
        vec![
            dir_entry_modified("alpha".into(), 10),
            dir_entry_modified("beta".into(), 20),
        ],
        512,
    );
    let session = app.listing.shown.as_ref().unwrap().inputs.clone();
    record_measurement(
        &session,
        0,
        measured_done(
            directory.join("alpha"),
            4096,
            2,
            app.generation.load(Ordering::Relaxed),
        ),
    );
    app.filter.set("beta");
    app.rebuild_preserving_selection();
    fail_listing_command(&mut app, "The prepared view could not be read");
    app.queue_visible_work();
    assert_eq!(app.location_state(), ContentState::Failed);
    assert!(!app.has_request(|request| matches!(request, Request::Listing(_))));

    app.filter.set(String::new());
    app.rebuild_preserving_selection();
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.location_state(), ContentState::Ready);
    let shown = app.listing.shown.as_ref().unwrap();
    assert_eq!(shown.inputs_revision, shown.inputs.revision());
    assert_eq!(shown.summary.bytes, 4096);
}

#[test]
fn cut_generation_mismatch_during_reveal_and_query_survives_pending_inputs() {
    use seeddesk_app_ui::inventory::ContentState;

    let (scratch, mut app) = window(1000, 512);
    app.select(1);
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.clip_selection(true), (true, None));
    pump_with_visible_work(&mut app, 16);
    let (_, clip, cut_cleanup) = app.take_listing_file_copy().unwrap();

    // Reveal reply arrives with stale cut_generation while inputs are pending.
    let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire()
        .unwrap()
        .into_shared();
    assert!(app.reveal_listing_paths(vec![scratch.join("item-00999.txt")], cleanup));
    let command = app.take_listing_command();
    let replies = command.replies.clone();
    let response = execute(command);
    assert!(app.bump_listing_cut_generation());
    let session = app.listing.shown.as_ref().unwrap().inputs.clone();
    record_measurement(
        &session,
        0,
        measured_done(
            scratch.join("item-00000.txt"),
            1234,
            1,
            app.generation.load(Ordering::Relaxed),
        ),
    );
    replies.replace(response);
    app.worker_event(crate::worker::Event::ListingReady(replies));
    app.queue_visible_work();
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.selection().unwrap().name, "item-00999.txt");
    assert!(layout::table(&app).drawn().contains(&999));
    let shown = app.listing.shown.as_ref().unwrap();
    assert_eq!(shown.inputs_revision, shown.inputs.revision());

    // Query reply arrives with stale cut_generation while inputs are pending.
    app.sort_by(files::Column::Name);
    let command = app.take_listing_command();
    let replies = command.replies.clone();
    let response = execute(command);
    assert!(app.bump_listing_cut_generation());
    record_measurement(
        &session,
        1,
        measured_done(
            scratch.join("item-00001.txt"),
            2345,
            1,
            app.generation.load(Ordering::Relaxed),
        ),
    );
    replies.replace(response);
    app.worker_event(crate::worker::Event::ListingReady(replies));
    assert_eq!(app.location_state(), ContentState::Pending);
    app.queue_visible_work();
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.location_state(), ContentState::Ready);
    assert_eq!(app.row(0).unwrap().name, "item-00999.txt");
    let shown = app.listing.shown.as_ref().unwrap();
    assert_eq!(shown.inputs_revision, shown.inputs.revision());
    cut_cleanup.retire(clip);
}

#[test]
fn column_heading_hover_does_not_defer_refresh_and_clicking_heading_sorts_immediately() {
    use seeddesk_app_ui::inventory::ContentState;
    use std::time::{Duration, UNIX_EPOCH};

    let (_scratch, directory, mut app) = directory_window(Vec::new(), 512);
    let write_with_mtime = |name: &str, secs: u64| {
        let path = directory.join(name);
        seeddesk_atomic_file::write(&path, b"file").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    };
    write_with_mtime("a.txt", 1_700_000_200);
    write_with_mtime("b.txt", 1_700_000_100);
    write_with_mtime("c.txt", 1_700_000_300);
    app.reload();
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.row_count(), 3);

    // Hovering a column heading must not defer a background refresh.
    let modified_heading = layout::compute(&app).list.table.headings[2];
    app.hover_rect(modified_heading);
    write_with_mtime("d.txt", 1_700_000_400);
    app.reload();
    pump_with_visible_work(&mut app, 16);
    assert!(!app.listing_selection_pending());
    assert_eq!(app.row_count(), 4);

    let row_area = app.row_rect(1);
    app.hover_rect(row_area);
    write_with_mtime("e.txt", 1_700_000_500);
    app.reload();
    pump_with_visible_work(&mut app, 16);
    assert!(app.listing_selection_pending());
    assert_eq!(app.row_count(), 4);

    let modified_heading = layout::compute(&app).list.table.headings[2];
    app.click_rect(modified_heading, 1);
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.location_state(), ContentState::Ready);
    assert_eq!(app.row_count(), 5);
    assert_eq!(app.row(0).unwrap().name, "e.txt");
    assert_eq!(app.row(4).unwrap().name, "b.txt");

    app.press();
    app.release(2000);
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.location_state(), ContentState::Ready);
    assert_eq!(app.row(0).unwrap().name, "b.txt");
    assert_eq!(app.row(4).unwrap().name, "e.txt");

    // Even if a refresh finishes while the heading press is held down, releasing
    // settles the refresh and applies the sort.
    write_with_mtime("f.txt", 1_700_000_600);
    app.press();
    app.reload();
    pump_with_visible_work(&mut app, 16);
    assert!(app.listing_selection_pending());
    app.release(4000);
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.location_state(), ContentState::Ready);
    assert_eq!(app.row_count(), 6);
    assert_eq!(app.row(0).unwrap().name, "f.txt");
}

#[test]
fn sorting_filtering_and_refresh_settle_deferred_refresh_under_resting_row_pointer() {
    use seeddesk_app_ui::inventory::ContentState;

    let initial = (0..8)
        .map(|index| {
            entry_of(
                PathBuf::from(format!("item-{index:05}.txt")),
                files::Kind::File,
                index as u64,
            )
        })
        .collect::<Vec<_>>();
    let (_scratch, directory, mut app) = directory_window(initial, 512);
    for index in 0..8 {
        seeddesk_atomic_file::write(directory.join(format!("item-{index:05}.txt")), b"file")
            .unwrap();
    }
    app.select(2);
    pump_with_visible_work(&mut app, 16);
    let area = app.row_rect(2);
    app.hover_rect(area);
    let pointer = app.pointer;

    seeddesk_atomic_file::write(directory.join("new.txt"), b"new").unwrap();
    app.reload();
    pump_with_visible_work(&mut app, 16);
    assert!(app.listing_selection_pending());
    assert_eq!(app.row_count(), 8);

    app.filter.set("new");
    app.rebuild_preserving_selection();
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.location_state(), ContentState::Ready);
    assert_eq!(app.row_count(), 1);
    assert_eq!(app.row(0).unwrap().name, "new.txt");
    assert_eq!(app.pointer, pointer);

    app.filter.set(String::new());
    app.rebuild_preserving_selection();
    pump_with_visible_work(&mut app, 16);
    seeddesk_atomic_file::write(directory.join("zzz.txt"), b"z").unwrap();
    app.reload();
    pump_with_visible_work(&mut app, 16);
    assert!(app.listing_selection_pending());
    assert_eq!(app.row_count(), 9);

    app.sort_by(files::Column::Name);
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.location_state(), ContentState::Ready);
    assert_eq!(app.row_count(), 10);
    assert_eq!(app.row(0).unwrap().name, "zzz.txt");
    assert_eq!(app.pointer, pointer);

    seeddesk_atomic_file::write(directory.join("aaa.txt"), b"a").unwrap();
    app.reload();
    pump_with_visible_work(&mut app, 16);
    assert!(app.listing_selection_pending());
    assert_eq!(app.row_count(), 10);

    app.reread();
    pump_with_visible_work(&mut app, 16);
    assert!(!app.reading_directory() && !app.listing_working());
    assert_eq!(app.location_state(), ContentState::Ready);
    assert_eq!(app.row_count(), 11);
    assert_eq!(app.pointer, pointer);

    let area = app.row_rect(2);
    app.hover_rect(area);
    app.press();
    pump_with_visible_work(&mut app, 16);
    seeddesk_atomic_file::write(directory.join("held.txt"), b"held").unwrap();
    app.reload();
    pump_with_visible_work(&mut app, 16);
    assert!(app.listing_selection_pending());
    assert_eq!(app.row_count(), 11);

    app.filter.set("held");
    app.rebuild_preserving_selection();
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.press.armed(), Some(&Target::Row(2)));
    assert!(app.file_row_available(2));
    assert!(!app.file_row_available(0));
    assert_eq!(app.location_state(), ContentState::Pending);
    assert_eq!(app.row_count(), 11);

    app.release(1);
    pump_with_visible_work(&mut app, 16);
    assert_eq!(app.location_state(), ContentState::Ready);
    assert_eq!(app.row_count(), 1);
    assert_eq!(app.row(0).unwrap().name, "held.txt");
}

#[test]
fn commands_act_on_the_choice_and_not_on_a_cursor_row_toggled_off() {
    let (scratch, mut app) = window_named(4, 512, "png");
    let click = |app: &mut App, index: usize, with_control: bool, time| {
        let area = app.row_rect(index);
        app.hover_rect(area);
        app.press_with_modifiers(if with_control { control() } else { plain() });
        app.release(time);
        pump(app);
    };
    click(&mut app, 1, false, 1);
    click(&mut app, 2, true, 1_000);
    click(&mut app, 2, true, 2_000);
    assert_eq!(
        app.selected,
        Some(2),
        "the cursor stays on the row toggled off"
    );
    assert!(app.is_selected(1) && !app.is_selected(2));
    assert_eq!(app.selection_count(), 1);
    let chosen = scratch.join("item-00001.png");

    assert!(app.window_command(ContextMenuAction::OpenWith as u32).0);
    pump(&mut app);
    match app.dialog.as_ref().map(|dialog| &dialog.kind) {
        Some(DialogKind::OpenWith { path }) => assert_eq!(*path, chosen),
        other => panic!("Open with… must open about the chosen row, got {other:?}"),
    }
    app.cancel_dialog();
    pump(&mut app);

    assert!(app.window_command(ContextMenuAction::Properties as u32).0);
    pump(&mut app);
    assert_eq!(app.file_permissions().unwrap().path, chosen);
    assert!(
        app.is_selected(1) && !app.is_selected(2),
        "the choice is kept"
    );
    app.close_file_permissions();
    app.cancel_dialog();
    pump(&mut app);

    assert!(
        app.window_command(ContextMenuAction::SetBackground as u32)
            .0
    );
    let asked: Vec<_> = pump(&mut app)
        .into_iter()
        .filter_map(|request| match request {
            Request::OpenWith { path, .. } => Some(path),
            _ => None,
        })
        .collect();
    assert_eq!(asked, [chosen]);
    assert!(app.is_selected(1) && !app.is_selected(2));
}

#[test]
fn finished_work_opens_its_result_only_while_the_window_stays_where_it_began() {
    for moved in [false, true] {
        let (scratch, mut app) = window(4, 512);
        let elsewhere = scratch.join("elsewhere");
        let unpacked = scratch.join("unpacked");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::create_dir(&unpacked).unwrap();
        app.ask(Request::ExtractArchive {
            archive: scratch.join("archive.tar"),
            into: unpacked.clone(),
            password: None,
        });
        let identity = app
            .pending_file_identity()
            .expect("extraction is file work");
        pump(&mut app);
        if moved {
            app.go(&elsewhere);
            pump(&mut app);
            assert_eq!(app.directory, elsewhere);
        }
        assert!(app.file_operation_event(
            identity,
            crate::worker::Event::Done(Outcome {
                message: "Extracted archive.tar.".into(),
                open: Some(unpacked.clone()),
                ..Outcome::default()
            })
        ));
        pump(&mut app);
        if moved {
            assert_eq!(app.directory, elsewhere, "the window stays where it went");
        } else {
            assert_eq!(app.directory, unpacked, "the window opens the result");
        }
        assert_eq!(app.notice.text(), "Extracted archive.tar.");
    }
}

#[test]
fn worker_questions_keep_what_was_typed_in_the_search_box() {
    let (scratch, mut app) = window(4, 512);
    assert!(app.press_char(control_shift(), "F"));
    assert!(app.dialog.is_none());
    assert!(app.search_contents);
    for typed in ["r", "e", "p", "o", "r", "t"] {
        app.press_char(plain(), typed);
    }
    assert_eq!(app.filter.text(), "report");

    let program = scratch.join("program.sh");
    app.worker_event(crate::worker::Event::AskBeforeOpening {
        path: program.clone(),
        question: crate::open_file::Question::Run {
            usual_program_runs_it: false,
        },
    });
    assert_eq!(
        app.dialog.as_ref().map(|dialog| &dialog.kind),
        Some(&DialogKind::ConfirmRun { path: program })
    );
    assert_eq!(app.filter.text(), "report", "the search keeps its words");

    app.press_key(Key::Escape);
    assert!(app.dialog.is_none());
    assert_eq!(app.filter.text(), "report");

    let archive = scratch.join("private.zip");
    let into = scratch.join("private");
    app.ask(Request::ExtractArchive {
        archive: archive.clone(),
        into: into.clone(),
        password: None,
    });
    let identity = app
        .pending_file_identity()
        .expect("extraction is file work");
    app.file_operation_event(
        identity,
        crate::worker::Event::ArchivePasswordNeeded {
            archive: archive.clone(),
            into: into.clone(),
            wrong: false,
        },
    );
    assert_eq!(
        app.dialog.as_ref().map(|dialog| &dialog.kind),
        Some(&DialogKind::ArchivePassphrase { archive, into })
    );
    assert_eq!(app.filter.text(), "report");

    app.press_key(Key::Escape);
    assert!(app.dialog.is_none());
    assert_eq!(app.filter.text(), "report");
}

#[test]
fn a_folder_scrolled_to_that_shows_no_size_interrupts_rechecks_and_nothing_else_does() {
    let entries = (0..200)
        .map(|index| dir_entry_modified(format!("dir-{index:05}"), 0))
        .collect::<Vec<_>>();
    let (_scratch, directory, mut app) = directory_window(entries, 1 << 20);
    let generation = app.generation.load(Ordering::Relaxed);
    let session = app.listing.shown.as_ref().unwrap().inputs.clone();
    let jobs = crate::size_frontier::Frontier::new(std::num::NonZeroUsize::new(256).unwrap());
    let total = |row: u64, done: bool| sizes::Measured {
        path: directory.join(format!("dir-{row:05}")),
        bytes: 4096,
        items: 1_000,
        done,
        complete: done,
        remembered: !done,
        generation,
    };

    app.admit_visible_sizes(&jobs, 256);
    let first = jobs.try_take().unwrap();
    assert_eq!(first.item.path(), directory.join("dir-00000"));
    let shown = 1 + jobs.waiting().len() as u64;
    for row in 0..shown {
        record_measurement(&session, row, total(row, false));
    }
    app.listing_inputs_changed(session.clone());
    pump_with_visible_work(&mut app, 16);
    app.size_page_rechecking(first.ticket.frontier());
    app.admit_visible_sizes(&jobs, 256);
    assert!(
        jobs.holds(&first.ticket),
        "folders that all show a size leave the recheck alone"
    );

    app.scroll_by(1_000_000);
    app.queue_visible_work();
    pump_with_visible_work(&mut app, 16);
    app.admit_visible_sizes(&jobs, 256);
    assert!(!jobs.holds(&first.ticket), "the recheck is interrupted");
    assert!(!app.measuring(&directory.join("dir-00000")));
    assert!(app.measuring(&directory.join("dir-00199")));
    assert!(
        !app.size_page_drained(first.ticket.frontier()),
        "the interrupted page ends nothing of the new one"
    );
    assert_eq!(jobs.finish(first.ticket), Ok(None));
    let second = jobs.try_take().unwrap();

    // Folders showing nothing are never interrupted.
    app.scroll_by(-1_000_000);
    app.queue_visible_work();
    pump_with_visible_work(&mut app, 16);
    app.admit_visible_sizes(&jobs, 256);
    assert!(jobs.holds(&second.ticket));

    // Nor does a screen of remembered sizes interrupt the rechecks.
    app.size_page_rechecking(second.ticket.frontier());
    app.admit_visible_sizes(&jobs, 256);
    assert!(jobs.holds(&second.ticket));
    jobs.close();
}

/// Reads the folder again the way a change seen in it does, with the pointer
/// off the list so nothing but the open menu speaks for the rows.
#[track_caller]
fn reread_behind_the_menu(app: &mut App) {
    let away = layout::compute(app).toolbar.rect(Target::Actions);
    app.hover_rect(away);
    let model = app.listing_model();
    app.reload();
    pump(app);
    assert_ne!(app.listing_model(), model, "the fresh rows were installed");
}

#[test]
fn a_refresh_keeps_the_actions_menu_and_a_press_on_it_while_its_choice_stands() {
    let (scratch, mut app) = window(3, 512);
    for index in 0..3 {
        scratch.write(format!("item-{index:05}.txt"), b"file");
    }
    app.select(1);
    pump(&mut app);
    app.activate(Target::Actions, false);
    let menu = app.context_menu.expect("the Actions menu");

    reread_behind_the_menu(&mut app);
    assert_eq!(app.context_menu, Some(menu), "nothing changed");

    scratch.write("another.txt", b"new");
    reread_behind_the_menu(&mut app);
    assert_eq!(app.row_count(), 4);
    assert_eq!(app.context_menu, Some(menu), "another file arrived");
    assert_eq!(
        app.single_selection().unwrap().path,
        scratch.join("item-00001.txt")
    );

    let (area, _, _) = layout::compute(&app).context_menu.unwrap().choices()[0];
    app.hover_rect(area);
    app.press();
    let armed = app.press.armed().copied();
    assert!(matches!(armed, Some(Target::ContextMenu(_))));
    app.stable_rows.release();
    app.stable_rows.pointer(false);
    app.reload();
    pump(&mut app);
    assert_eq!(app.press.armed().copied(), armed, "the press still lands");
    app.release(1);
    assert!(app.context_menu.is_none(), "the choice was taken");
}

#[test]
fn a_refresh_closes_the_actions_menu_when_its_choice_is_gone() {
    let (scratch, mut app) = window(3, 512);
    for index in 0..3 {
        scratch.write(format!("item-{index:05}.txt"), b"file");
    }
    app.select(1);
    pump(&mut app);
    app.activate(Target::Actions, false);
    assert!(app.context_menu.is_some());
    std::fs::remove_file(scratch.join("item-00001.txt")).unwrap();
    reread_behind_the_menu(&mut app);
    assert_eq!(app.row_count(), 2);
    assert!(
        app.context_menu.is_none(),
        "the menu must not act on a file the person did not choose"
    );
}

#[test]
fn a_refresh_keeps_an_entry_menu_on_its_own_entry_when_rows_move() {
    let (scratch, mut app) = window(3, 512);
    for index in 0..3 {
        scratch.write(format!("item-{index:05}.txt"), b"file");
    }
    pump(&mut app);
    app.hover_rect(app.row_rect(1));
    assert!(app.secondary_press());
    pump(&mut app);
    assert_eq!(app.context_menu.unwrap().about, MenuAbout::Entry(1));

    scratch.write("another.txt", b"new");
    reread_behind_the_menu(&mut app);
    assert_eq!(app.row(2).unwrap().path, scratch.join("item-00001.txt"));
    assert_eq!(
        app.context_menu.map(|menu| menu.about),
        Some(MenuAbout::Entry(2))
    );

    std::fs::remove_file(scratch.join("item-00001.txt")).unwrap();
    reread_behind_the_menu(&mut app);
    assert!(app.context_menu.is_none(), "its entry is gone");
}

#[test]
fn a_refresh_keeps_the_folder_menu_open() {
    let (scratch, mut app) = window(2, 512);
    for index in 0..2 {
        scratch.write(format!("item-{index:05}.txt"), b"file");
    }
    pump(&mut app);
    let body = layout::compute(&app).list.body;
    app.pointer_moved(f64::from(body.right() - 12), f64::from(body.bottom() - 12));
    assert!(app.secondary_press());
    pump(&mut app);
    let menu = app.context_menu.expect("the folder menu");
    assert_eq!(menu.about, MenuAbout::Directory);
    scratch.write("another.txt", b"new");
    reread_behind_the_menu(&mut app);
    assert_eq!(app.context_menu, Some(menu));
}

#[test]
fn a_refresh_that_settles_a_right_click_keeps_the_menu_it_opened() {
    let (scratch, mut app) = window(3, 512);
    for index in 0..3 {
        scratch.write(format!("item-{index:05}.txt"), b"file");
    }
    app.select(0);
    pump(&mut app);
    app.hover_rect(app.row_rect(1));
    assert!(app.secondary_press());
    assert!(app.choice_pending());
    reread_behind_the_menu(&mut app);
    assert_eq!(
        app.context_menu.map(|menu| menu.about),
        Some(MenuAbout::Entry(1))
    );
    assert_eq!(
        app.single_selection().unwrap().path,
        scratch.join("item-00001.txt")
    );
}

#[test]
fn a_tab_keeps_a_choice_larger_than_the_window_holds_and_where_it_was_scrolled() {
    let (scratch, mut app) = window(600, 512);
    for index in 0..600 {
        scratch.write(format!("item-{index:05}.txt"), b"");
    }
    app.select_all();
    app.toggle_selection(7);
    pump(&mut app);
    assert_eq!(app.selection_count(), 599);
    app.scroll_to_line(300);
    app.queue_visible_work();
    pump(&mut app);
    assert!(
        app.selected_paths().len() < 599,
        "the window itself knows only some of them"
    );

    for closing in [false, true] {
        app.open_tab(PathBuf::from("/"), true);
        pump(&mut app);
        if closing {
            app.close_tab(0);
            app.reopen_tab();
        } else {
            app.show_tab(0);
        }
        assert_eq!(app.scroll.offset(), 300, "at once, before it is read again");
        assert_eq!(app.selection_count(), 599);
        pump(&mut app);
        assert!(!app.showing_remembered());
        assert_eq!(app.scroll.offset(), 300);
        assert_eq!(app.selection_count(), 599);
        assert!(!app.is_selected(7));
        while app.tab_count() > 1 {
            app.close_tab(1);
        }
    }
}

#[test]
fn a_look_steps_onto_rows_that_were_never_loaded() {
    let (scratch, mut app) = window(600, 512);
    let last = layout::table(&app).drawn().last().unwrap();
    app.select(last);
    pump(&mut app);
    assert!(app.begin_look());
    let title = |app: &App| app.dialog.as_ref().unwrap().title.clone();
    for step in 1..=40 {
        assert!(app.press_key(Key::Right));
        pump(&mut app);
        let expected = format!("item-{:05}.txt", last + step);
        assert_eq!(title(&app), expected);
        assert_eq!(
            app.single_selection().unwrap().path,
            scratch.join(&expected)
        );
    }
    assert!(layout::table(&app).drawn().contains(&(last + 40)));
    app.press_key(Key::Left);
    pump(&mut app);
    assert_eq!(title(&app), format!("item-{:05}.txt", last + 39));
}

#[test]
fn a_prepared_listing_mixes_folders_into_the_order_when_they_do_not_come_first() {
    let scratch = Directory::new("browser-listing-mixed");
    let mut app = fixture_app(&scratch.path);
    let entry = |name: &str, kind| entry_of(scratch.join(name), kind, 1);
    let source = vec![
        entry("alpha", files::Kind::File),
        entry("beta", files::Kind::Directory),
        entry("gamma", files::Kind::File),
    ];
    install_listing_window(&mut app, source, 4096, false);
    assert_eq!(app.row_names(), ["beta", "alpha", "gamma"]);
    app.toggle_directories_first();
    pump(&mut app);
    assert_eq!(app.row_names(), ["alpha", "beta", "gamma"]);
}

#[test]
fn reading_the_folder_again_changes_the_window_only_when_the_folder_did() {
    let (scratch, mut app) = rename_window(40);
    pump(&mut app);
    let read_again = |app: &mut App| {
        app.reload();
        let read = app.take_listing_command();
        let replies = read.replies.clone();
        replies.replace(execute(read));
        let changed = app.worker_event(crate::worker::Event::ListingReady(replies));
        assert!(!app.reading_directory(), "the reading is over either way");
        changed
    };
    // The window starts with rows made up for it.
    read_again(&mut app);
    assert!(!read_again(&mut app), "the folder is as it was");
    app.select(3);
    pump(&mut app);
    assert!(!read_again(&mut app), "and so is what is chosen in it");
    scratch.write("item-00000.txt", "longer than it was");
    assert!(read_again(&mut app), "a file on screen grew");
    assert!(!read_again(&mut app));
    scratch.write("zzz.txt", "below the screen");
    assert!(read_again(&mut app), "the count in the status bar moved");
    assert_eq!(app.row_count(), 41);
}

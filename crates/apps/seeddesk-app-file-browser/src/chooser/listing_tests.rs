use super::*;
use crate::app::Request;
use crate::listing_model::{Configuration, Handle, Query};
use crate::listing_worker::{self, Replies, Reply, Response};
use crate::test_helpers::{control, entry_of, new_app, raw_app, shift, Directory};
use crate::worker::Event;

#[track_caller]
fn chooser_with_entries(root: &Directory, purpose: Purpose, entries: Vec<files::Entry>) -> Chooser {
    let mut browser = new_app(&root.path);
    let model = Handle::from_source(
        entries,
        Query::default(),
        Configuration {
            page_bytes: 16384,
            page_rows: 32,
        },
        None,
        &mut || false,
    )
    .unwrap();
    let replies = Replies::default();
    replies.replace(Response {
        identity: browser.listing_identity().unwrap(),
        result: Ok(Reply::Window(model.window(0, &mut || false).unwrap())),
    });
    browser.worker_event(Event::ListingReady(replies));
    let mut chooser = Chooser::in_window(browser, purpose);
    chooser.lay_out(Rect::new(0, 0, 800, 680));
    chooser
}

#[track_caller]
fn fixture(purpose: Purpose) -> (Directory, Chooser) {
    let root = Directory::new("bounded-chooser");
    let mut entries = Vec::new();
    for (prefix, count, kind) in [
        ("folder", 3, files::Kind::Directory),
        ("file", 137, files::Kind::File),
    ] {
        for index in (0..count).rev() {
            let name = format!("{prefix}-{index:03}.txt");
            if kind == files::Kind::Directory {
                std::fs::create_dir(root.join(&name)).unwrap();
            }
            entries.push(entry_of(root.join(&name), kind, 1));
        }
    }
    let chooser = chooser_with_entries(&root, purpose, entries);
    assert!(chooser.browser.uses_listing_model());
    (root, chooser)
}

#[track_caller]
fn run(chooser: &mut Chooser) {
    chooser.run_listing_command();
}

#[track_caller]
fn finish_selection(chooser: &mut Chooser) {
    while chooser.browser.listing_selection_pending() {
        run(chooser);
    }
    chooser.poll();
}

#[track_caller]
fn take_inspect_replacements(chooser: &mut Chooser) -> u64 {
    chooser
        .take_requests()
        .into_iter()
        .find_map(|request| match request {
            Request::InspectReplacements { request, .. } => Some(request),
            _ => None,
        })
        .expect("an InspectReplacements request")
}

fn all(chooser: &mut Chooser) {
    chooser.browser.press_char(control(), "a");
}

#[test]
fn pending_confirmation_returns_all_offpage_files_once_in_displayed_order() {
    let (root, mut chooser) = fixture(Purpose::Open);
    chooser.answer_several(true);
    chooser.browser.select(3);
    run(&mut chooser);
    chooser.browser.sort_by(files::Column::Name);
    run(&mut chooser);
    all(&mut chooser);
    assert!(chooser.browser.listing_selection_pending());
    assert_eq!(chooser.confirm(), Outcome::Nothing);
    assert!(chooser.confirm_busy());
    assert_eq!(chooser.confirm(), Outcome::Nothing);
    run(&mut chooser); // Selection completion services the retained terminal intent.
    run(&mut chooser);
    chooser.poll();
    let expected: Vec<_> = (0..137)
        .rev()
        .map(|index| root.join(format!("file-{index:03}.txt")))
        .collect();
    assert_eq!(
        chooser.take_outcome(),
        Some(Outcome::Chose(Chosen::Path(expected[0].clone())))
    );
    assert_eq!(chooser.take_answer_paths(), expected);
    assert!(chooser.take_answer_paths().is_empty());
    assert!(chooser.take_outcome().is_none());
    assert!(!chooser.confirm_busy());
    assert!(chooser.browser.rows().count() < chooser.browser.selection_count());
}

#[test]
fn a_single_offpage_selection_remains_eligible_after_scrolling_away() {
    let (root, mut chooser) = fixture(Purpose::Open);
    chooser.browser.select(130);
    finish_selection(&mut chooser);
    chooser.browser.scroll_by(-1000);
    run(&mut chooser);
    assert!(chooser.confirm_enabled());
    assert_eq!(chooser.confirm(), Outcome::Nothing);
    finish_selection(&mut chooser);
    assert_eq!(
        chooser.take_outcome(),
        Some(Outcome::Chose(Chosen::Path(root.join("file-127.txt"))))
    );
    assert_eq!(chooser.take_answer_paths(), vec![root.join("file-127.txt")]);
}

#[test]
fn a_later_choice_or_cancel_rejects_a_pending_and_a_completed_answer() {
    for completed in [false, true] {
        for cancel in [false, true] {
            let (_root, mut chooser) = fixture(Purpose::Open);
            chooser.browser.select(4);
            run(&mut chooser);
            assert_eq!(chooser.confirm(), Outcome::Nothing);
            let request = chooser.take_listing_command();
            if completed {
                chooser.deliver_listing_command(request.clone());
                chooser.poll();
            }
            if cancel {
                assert_eq!(chooser.request_close(), Outcome::Cancelled);
            } else {
                chooser.browser.select(5);
            }
            if !completed {
                chooser.deliver_listing_command(request);
            }
            chooser.poll();
            assert!(chooser.take_outcome().is_none());
            assert!(chooser.take_answer_paths().is_empty());
            assert!(!chooser.confirm_busy());
        }
    }
}

#[test]
fn a_failed_gather_clears_busy_without_a_partial_answer_and_can_retry() {
    let (_root, mut chooser) = fixture(Purpose::Open);
    chooser.browser.select(4);
    run(&mut chooser);
    chooser.confirm();
    let request = chooser.take_listing_command();
    request.replies.replace(Response {
        identity: request.identity,
        result: Err("The folder is no longer available.".into()),
    });
    chooser.worker_event(Event::ListingReady(request.replies));
    chooser.poll();
    assert!(!chooser.confirm_busy());
    assert!(chooser.take_outcome().is_none());
    assert!(chooser.take_answer_paths().is_empty());
    assert_eq!(
        chooser.browser.notice.text(),
        "The folder is no longer available."
    );
    chooser.confirm();
    run(&mut chooser);
    chooser.poll();
    assert!(matches!(chooser.take_outcome(), Some(Outcome::Chose(_))));
}

#[test]
fn folder_fallback_and_filtered_multiple_answers_do_not_collect_during_layout() {
    let (root, mut chooser) = fixture(Purpose::Folder);
    assert_eq!(
        chooser.would_choose(),
        Some(Chosen::Path(root.path.clone()))
    );
    assert_eq!(
        chooser.confirm(),
        Outcome::Chose(Chosen::Path(root.path.clone()))
    );
    chooser.answer_several(true);
    all(&mut chooser);
    run(&mut chooser);
    for _ in 0..3 {
        chooser.lay_out(Rect::new(0, 0, 800, 680));
        assert!(chooser.confirm_enabled());
        assert!(chooser.answering_folder_words().unwrap().0.contains('3'));
    }
    assert!(chooser.take_requests().is_empty());
    assert!(chooser.answer_paths().is_empty());
    assert_eq!(chooser.confirm(), Outcome::Nothing);
    run(&mut chooser);
    chooser.poll();
    let expected: Vec<_> = (0..3)
        .map(|index| root.join(format!("folder-{index:03}.txt")))
        .collect();
    assert_eq!(
        chooser.take_outcome(),
        Some(Outcome::Chose(Chosen::Path(expected[0].clone())))
    );
    assert_eq!(chooser.take_answer_paths(), expected);
}

#[test]
fn one_offpage_folder_among_selected_files_names_the_folder_the_worker_will_answer() {
    let (root, mut chooser) = fixture(Purpose::Folder);
    chooser.answer_several(true);
    chooser.browser.select(2);
    finish_selection(&mut chooser);
    for _ in 0..4 {
        chooser.browser.press_key_mod(Key::Down, shift());
    }
    finish_selection(&mut chooser);
    assert_eq!(chooser.browser.selection_count(), 5);
    assert_eq!(chooser.listing_answer_count(), Some(1));
    assert!(!chooser.browser.selection().unwrap().is_directory());

    chooser.browser.scroll_by(1000);
    chooser.browser.queue_visible_work();
    run(&mut chooser);
    let folder = root.join("folder-002.txt");
    assert!(chooser.browser.rows().all(|row| row.path != folder));
    assert!(chooser.browser.selections().all(|row| row.path != folder));
    chooser.take_requests();
    for _ in 0..3 {
        chooser.lay_out(Rect::new(0, 0, 800, 680));
        assert_eq!(chooser.would_choose(), Some(Chosen::Path(folder.clone())));
        assert_eq!(chooser.answering_folder(), Some(folder.clone()));
        assert_eq!(
            chooser.answering_folder_words().unwrap().0,
            "folder-002.txt"
        );
        assert!(chooser.confirm_enabled());
    }
    assert!(chooser.take_requests().is_empty());
    assert!(chooser.answer_paths().is_empty());
    assert_eq!(chooser.confirm(), Outcome::Nothing);
    finish_selection(&mut chooser);
    assert_eq!(
        chooser.take_outcome(),
        Some(Outcome::Chose(Chosen::Path(folder.clone())))
    );
    assert_eq!(chooser.take_answer_paths(), vec![folder]);

    chooser.browser.select(3);
    assert!(chooser.browser.listing_selection_pending());
    assert!(chooser.would_choose().is_none());
    assert!(chooser.answering_folder_words().is_none());
    finish_selection(&mut chooser);
    assert_eq!(chooser.listing_answer_count(), Some(0));
    assert_eq!(
        chooser.would_choose(),
        Some(Chosen::Path(root.path.clone()))
    );
}

#[test]
fn save_uses_the_typed_name_and_extension_without_gathering_the_selection() {
    let (root, mut chooser) = fixture(Purpose::Save);
    chooser.offer(vec![files::Filter::named("Text", ["txt"])]);
    run(&mut chooser);
    chooser.suggest("new-report");
    all(&mut chooser);
    run(&mut chooser);
    assert_eq!(chooser.confirm(), Outcome::Nothing);
    assert!(!chooser.confirm_enabled());
    let requests = chooser.take_requests();
    let [Request::InspectOwnedPath { request, path }] = requests.as_slice() else {
        panic!(
            "Save checks its typed destination without gathering the selected paths: {requests:?}"
        );
    };
    let destination = root.join("new-report.txt");
    assert_eq!(path, &destination);
    chooser.worker_event(Event::OwnedPathInspected {
        request: *request,
        path: destination.clone(),
        exists: Ok(false),
        directory: false,
    });
    assert_eq!(
        chooser.take_outcome(),
        Some(Outcome::Chose(Chosen::Path(destination)))
    );
    assert!(chooser.take_requests().is_empty());
}

#[test]
fn initial_listing_ready_failure_falls_back_only_for_the_unchanged_initial_choice() {
    for deliberate in [false, true] {
        let root = Directory::new("chooser-initial-listing");
        let initial = root.join("missing");
        let browser = raw_app(&root.path, &initial);
        let mut chooser = Chooser::in_window(browser, Purpose::Open);
        let request = chooser.browser.listing_identity().unwrap();
        if deliberate {
            std::fs::create_dir(root.join("elsewhere")).unwrap();
            chooser.browser.go(&root.join("elsewhere"));
            chooser.browser.finish_fixture_checks();
        }
        let replies = Replies::default();
        replies.replace(Response {
            identity: request,
            result: Err("The folder could not be read.".into()),
        });
        chooser.worker_event(Event::ListingReady(replies));
        assert_eq!(
            chooser.browser.directory,
            if deliberate {
                root.join("elsewhere")
            } else {
                root.path.clone()
            }
        );
        if !deliberate {
            assert!(chooser
                .browser
                .notice
                .text()
                .contains("home folder instead"));
        }
    }
}

#[test]
fn completed_answers_are_invalidated_by_filter_name_or_question_mode_changes() {
    for change in [0, 1, 2, 3, 4] {
        let (_root, mut chooser) = fixture(Purpose::Open);
        chooser.browser.select(4);
        run(&mut chooser);
        chooser.confirm();
        run(&mut chooser);
        chooser.poll();
        match change {
            0 => chooser.offer(vec![files::Filter::named("Text", ["txt"])]),
            1 => chooser.name.set("changed"),
            2 => chooser.answer_several(true),
            3 => chooser.browser.sort_by(files::Column::Size),
            _ => chooser.browser.reload(),
        }
        assert!(chooser.take_outcome().is_none());
        assert!(chooser.take_answer_paths().is_empty());
    }
}

#[test]
fn save_name_follows_the_completed_choice_without_overwriting_later_typing() {
    for typed_later in [false, true] {
        let (_root, mut chooser) = fixture(Purpose::Save);
        chooser.suggest("suggested.txt");
        let before = chooser.browser.choices();
        chooser.browser.select(130);
        chooser.name_follows_choice(before);
        assert_eq!(chooser.name.text(), "suggested.txt");
        assert_eq!(chooser.confirm(), Outcome::Nothing);
        if typed_later {
            chooser.name.set("my-name.txt");
        }
        run(&mut chooser);
        chooser.poll();
        assert_eq!(
            chooser.name.text(),
            if typed_later {
                "my-name.txt"
            } else {
                "file-127.txt"
            }
        );
    }
}

#[test]
fn save_name_follows_an_unloaded_choice_in_the_poll_that_receives_its_reply() {
    let (_root, mut chooser) = fixture(Purpose::Save);
    chooser.suggest("suggested.txt");
    let (requests, work) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    chooser.worker = Worker::Own { requests, events };
    let before = chooser.browser.choices();
    chooser.browser.select(130);
    chooser.name_follows_choice(before);
    assert!(chooser.following_name.is_some());
    assert_eq!(chooser.name.text(), "suggested.txt");
    chooser.poll();
    let request = work
        .try_iter()
        .find_map(|request| match request {
            Request::Listing(commands) => commands.take(),
            _ => None,
        })
        .expect("the panel queued its selection transaction");
    let response = listing_worker::execute(&request, &|| false).unwrap();
    request.replies.replace(response);
    answers.send(Event::ListingReady(request.replies)).unwrap();

    assert!(chooser.poll());
    assert!(!chooser.browser.listing_selection_pending());
    assert_eq!(chooser.name.text(), "file-127.txt");
    assert!(chooser.following_name.is_none());
    assert!(work
        .try_iter()
        .all(|request| !matches!(request, Request::InspectOwnedPath { .. })));
}

#[test]
fn a_failed_unknown_choice_does_not_rename_save_to_the_restored_old_file() {
    let (_root, mut chooser) = fixture(Purpose::Save);
    chooser.browser.select(3);
    finish_selection(&mut chooser);
    chooser.suggest("my-name.txt");
    let before = chooser.browser.choices();
    chooser.browser.select(130);
    chooser.name_follows_choice(before);
    assert!(chooser.following_name.is_some());
    let request = chooser.take_listing_command();
    request.replies.replace(Response {
        identity: request.identity,
        result: Err("The selection could not be prepared.".into()),
    });
    chooser.worker_event(Event::ListingReady(request.replies));
    chooser.poll();
    assert_eq!(
        chooser
            .browser
            .chosen_selection()
            .map(|row| row.name.as_str()),
        Some("file-000.txt")
    );
    assert_eq!(chooser.name.text(), "my-name.txt");
    assert!(chooser.following_name.is_none());
    assert!(chooser.take_outcome().is_none());
}

#[test]
fn a_loaded_save_row_remains_a_deliberate_choice_while_its_refresh_is_withheld() {
    let (root, mut chooser) = fixture(Purpose::Save);
    root.write("file-001.txt", b"a retained file");
    chooser.suggest("suggested.txt");
    chooser.browser.reload();
    let refresh = chooser.take_listing_command();
    let before = chooser.browser.choices();

    assert_eq!(click_listing(&mut chooser, 4, 1000), Outcome::Nothing);
    assert_ne!(chooser.browser.choices(), before);
    assert!(chooser.following_name.is_none());
    assert_eq!(chooser.name.text(), "file-001.txt");
    assert_eq!(
        chooser.browser.chosen_selection().map(|row| &row.path),
        Some(&root.join("file-001.txt"))
    );

    let replacement = chooser.take_listing_command();
    chooser.deliver_listing_command(replacement);
    chooser.poll();
    assert_eq!(chooser.name.text(), "file-001.txt");
    chooser.deliver_listing_command(refresh);
    chooser.poll();
    assert_eq!(chooser.name.text(), "file-001.txt");
    assert!(chooser.following_name.is_none());
    assert!(chooser.take_outcome().is_none());
}

#[test]
fn open_enter_during_a_pending_directory_choice_goes_into_that_directory() {
    let (root, mut chooser) = fixture(Purpose::Open);
    chooser.browser.select(1);
    assert_eq!(chooser.confirm(), Outcome::Nothing);
    run(&mut chooser);
    run(&mut chooser);
    chooser.poll();
    chooser.browser.finish_fixture_checks();
    assert_eq!(chooser.browser.directory, root.join("folder-001.txt"));
    assert!(chooser.take_outcome().is_none());
}

#[test]
fn pointer_and_enter_confirm_the_pending_selection_once() {
    for pointer in [false, true] {
        let (root, mut chooser) = fixture(Purpose::Open);
        chooser.answer_several(true);
        chooser.browser.select(3);
        run(&mut chooser);
        all(&mut chooser);
        assert!(chooser.browser.listing_selection_pending());
        assert!(chooser.confirm_enabled());
        let outcome = if pointer {
            let area = chooser.layout().confirm;
            chooser.pointer_moved(Some((area.centre_x(), area.centre_y())));
            assert_eq!(chooser.hovered(), Some(Target::Confirm));
            assert_ne!(chooser.hovered_button_state(), Some(ButtonState::Disabled));
            chooser.press();
            chooser.release(1)
        } else {
            chooser.press_key(Key::Enter)
        };
        assert_eq!(outcome, Outcome::Nothing);
        assert!(chooser.confirm_busy());
        assert!(!chooser.confirm_enabled());
        run(&mut chooser);
        run(&mut chooser);
        chooser.poll();
        assert_eq!(
            chooser.take_outcome(),
            Some(Outcome::Chose(Chosen::Path(root.join("file-000.txt"))))
        );
        let paths = chooser.take_answer_paths();
        assert_eq!(paths.len(), 137);
        assert_eq!(paths.last(), Some(&root.join("file-136.txt")));
        assert!(chooser.take_outcome().is_none());
    }
}

#[test]
fn a_source_refresh_cancels_the_exact_folder_replacement_check_and_reply() {
    for settle_first in [false, true] {
        let (root, mut chooser) = fixture(Purpose::Folder);
        chooser.check_replacements_when_choosing_folder(vec!["report.txt".into()]);
        chooser.browser.select(1);
        run(&mut chooser);
        chooser.confirm();
        run(&mut chooser);
        chooser.poll();
        let request = take_inspect_replacements(&mut chooser);
        assert!(chooser.checking_replacements());
        chooser.browser.reload();
        if settle_first {
            run(&mut chooser);
            chooser.poll();
        }
        chooser.worker_event(Event::ReplacementsInspected {
            request,
            folder: root.join("folder-001.txt"),
            existing: Ok(Vec::new()),
        });
        assert!(!chooser.checking_replacements());
        assert!(chooser.replacing().is_none());
        assert!(chooser.take_outcome().is_none());
        assert!(chooser.take_answer_paths().is_empty());
    }
}

#[test]
fn a_source_refresh_cancels_the_visible_replace_question_before_agreement() {
    let (root, mut chooser) = fixture(Purpose::Folder);
    chooser.check_replacements_when_choosing_folder(vec!["report.txt".into()]);
    chooser.browser.select(1);
    run(&mut chooser);
    chooser.confirm();
    run(&mut chooser);
    chooser.poll();
    let request = take_inspect_replacements(&mut chooser);
    chooser.worker_event(Event::ReplacementsInspected {
        request,
        folder: root.join("folder-001.txt"),
        existing: Ok(vec![root.join("folder-001.txt/report.txt")]),
    });
    assert!(chooser.replacing().is_some());
    chooser.browser.reload();
    assert_eq!(chooser.answer_replace(true), Outcome::Nothing);
    assert!(chooser.replacing().is_none());
    assert!(chooser.take_outcome().is_none());
    assert!(chooser.take_answer_paths().is_empty());
}

#[track_caller]
fn click_listing(chooser: &mut Chooser, index: usize, time: u32) -> Outcome {
    let area = chooser.browser.row_rect(index);
    chooser.pointer_moved(Some((area.centre_x(), area.centre_y())));
    assert_eq!(chooser.hovered(), Some(Target::Browser));
    chooser.press();
    chooser.release(time)
}

#[test]
fn a_file_double_click_answers_the_observed_path_before_selection_acknowledgment() {
    let (root, mut chooser) = fixture(Purpose::Open);
    let clicked = root.join("file-001.txt");
    assert_ne!(chooser.browser.selection().unwrap().path, clicked);
    assert_eq!(click_listing(&mut chooser, 4, 1000), Outcome::Nothing);
    assert!(chooser.browser.listing_selection_pending());
    assert_eq!(
        click_listing(&mut chooser, 4, 1150),
        Outcome::Chose(Chosen::Path(clicked)),
    );
    assert!(chooser.take_outcome().is_none());
    assert!(!chooser
        .take_requests()
        .iter()
        .any(|request| matches!(request, Request::Open { .. })));
}

#[test]
fn a_folder_double_click_enters_the_observed_path_before_selection_acknowledgment() {
    let (root, mut chooser) = fixture(Purpose::Open);
    let clicked = root.join("folder-001.txt");
    assert_ne!(chooser.browser.selection().unwrap().path, clicked);
    assert_eq!(click_listing(&mut chooser, 1, 1000), Outcome::Nothing);
    assert!(chooser.browser.listing_selection_pending());
    assert_eq!(click_listing(&mut chooser, 1, 1150), Outcome::Nothing);
    chooser.browser.finish_fixture_checks();
    assert_eq!(chooser.browser.directory, clicked);
    assert!(chooser.take_outcome().is_none());
    assert!(!chooser
        .take_requests()
        .iter()
        .any(|request| matches!(request, Request::Open { .. })));
}

#[test]
fn retained_answers_keep_export_admission_until_the_terminal_owner_releases_them() {
    use seeddesk_app_ui::clipboard::ContentRetirement;
    seeddesk_app_ui::retirement::finish_retirements_for_test();
    let (_root, mut chooser) = fixture(Purpose::Open);
    chooser.answer_several(true);
    chooser.browser.select(3);
    run(&mut chooser);
    all(&mut chooser);
    run(&mut chooser);
    chooser.confirm();
    run(&mut chooser);
    chooser.poll();
    assert!(matches!(chooser.take_outcome(), Some(Outcome::Chose(_))));
    let others: Vec<_> = (0..7)
        .map(|_| ContentRetirement::acquire().unwrap())
        .collect();
    assert!(
        ContentRetirement::acquire().is_none(),
        "the cached answer owns the eighth slot"
    );
    let (paths, cleanup) = chooser.take_retained_answer_paths().unwrap();
    assert_eq!(paths.len(), 137);
    assert!(chooser.take_retained_answer_paths().is_none());
    chooser.request_close();
    assert!(
        ContentRetirement::acquire().is_none(),
        "the host now owns the same slot"
    );
    cleanup.retire(paths);
    seeddesk_app_ui::retirement::finish_retirements_for_test();
    assert!(ContentRetirement::acquire().is_some());
    drop(others);
}

/// For SSHFS mounts under /run/seeddesk-filesystems (no kernel watch, 2s fallback App::reload()
/// timer), pressing Select mid-refresh enters the gather path and must resolve once the refresh
/// lands instead of sticking on "Preparing selected items…".
#[test]
fn folder_select_during_a_fallback_refresh_answers_with_the_open_folder() {
    let root = Directory::new("folder-select-refresh");
    root.write("note", b"8 bytes!");
    root.write("created", b"thirteen byte");
    let entries = [("created", 13), ("note", 8)]
        .into_iter()
        .map(|(name, size)| entry_of(root.join(name), files::Kind::File, size))
        .collect::<Vec<_>>();
    let mut chooser = chooser_with_entries(&root, Purpose::Folder, entries);
    // What the portal window offers for a directory question.
    chooser.offer(vec![files::Filter::only_folders()]);
    let area = Rect::new(0, 0, 800, 680);
    chooser.lay_out(area);

    // Every queued listing command is executed and answered, and the host's
    // tick (`lay_out`, which polls) follows each answer. Bounded: a model
    // that has not settled within this many worker turns is itself a bug.
    const TURNS: usize = 16;
    fn settle(chooser: &mut Chooser, area: Rect) {
        for _ in 0..TURNS {
            let commands: Vec<_> = chooser
                .take_requests()
                .into_iter()
                .filter_map(|request| match request {
                    Request::Listing(commands) => commands.take(),
                    _ => None,
                })
                .collect();
            if commands.is_empty() {
                return;
            }
            for command in commands {
                chooser.deliver_listing_command(command);
                chooser.lay_out(area);
            }
        }
        panic!("the listing did not settle within {TURNS} worker turns");
    }
    settle(&mut chooser, area);
    assert!(chooser.browser.uses_listing_model());
    assert_eq!(
        chooser.browser.row_count(),
        0,
        "folder-only view of two files"
    );
    assert!(!chooser.browser.listing_selection_pending());

    // The fallback timer fires (main.rs, DIRECTORY_WATCH_RETRY) and the
    // person presses Select while that refresh is still being read.
    chooser.browser.reload();
    assert!(chooser.browser.listing_selection_pending());
    assert!(chooser.confirm_enabled());
    assert_eq!(chooser.confirm(), Outcome::Nothing);
    assert!(chooser.confirm_busy(), "Select started a gather");
    chooser.lay_out(area);

    // Let the refresh and everything after it land. Later timer ticks keep
    // refreshing, as they do on the mount, without another press.
    let mut outcome = None;
    for _tick in 0..4 {
        settle(&mut chooser, area);
        outcome = chooser.take_outcome();
        if outcome.is_some() {
            break;
        }
        chooser.browser.reload();
    }
    assert_eq!(
        outcome,
        Some(Outcome::Chose(Chosen::Path(root.path.clone()))),
        "Select was lost: gathering={} confirm_busy={} pending={} notice={:?}",
        chooser.gathering.is_some(),
        chooser.confirm_busy(),
        chooser.browser.listing_selection_pending(),
        chooser.browser.notice.text(),
    );
}

#[track_caller]
fn folder_chooser_at(home: &Path, start: &Path, entries: Vec<files::Entry>) -> Chooser {
    let mut browser = raw_app(home, start);
    let model = Handle::from_source(
        entries,
        Query::default(),
        Configuration {
            page_bytes: 16384,
            page_rows: 32,
        },
        None,
        &mut || false,
    )
    .unwrap();
    let replies = Replies::default();
    replies.replace(Response {
        identity: browser.listing_identity().unwrap(),
        result: Ok(Reply::Window(model.window(0, &mut || false).unwrap())),
    });
    browser.worker_event(Event::ListingReady(replies));
    let mut chooser = Chooser::in_window(browser, Purpose::Folder);
    chooser.offer(vec![files::Filter::only_folders()]);
    chooser.ask_before_sharing(start.to_path_buf());
    chooser.lay_out(Rect::new(0, 0, 800, 680));
    while let Some(command) = chooser.take_requests().into_iter().find_map(|request| {
        if let Request::Listing(commands) = request {
            commands.take()
        } else {
            None
        }
    }) {
        chooser.deliver_listing_command(command);
        chooser.lay_out(Rect::new(0, 0, 800, 680));
    }
    chooser
}

#[track_caller]
fn click_point(chooser: &mut Chooser, x: i32, y: i32, time: u32) -> Outcome {
    chooser.pointer_moved(Some((x, y)));
    chooser.press();
    chooser.release(time)
}

#[test]
fn broad_folder_enter_asks_and_repeated_enters_never_answer() {
    let root = Directory::new("share-enter-repeat");
    let home = root.join("home");
    let start = home.join("proposed-folder");
    let child = start.join("sub");
    std::fs::create_dir_all(&child).unwrap();
    let mut chooser = folder_chooser_at(
        &home,
        &start,
        vec![entry_of(child, files::Kind::Directory, 0)],
    );

    assert_eq!(chooser.press_key(Key::Enter), Outcome::Nothing);
    assert!(chooser.question_stands());
    assert!(chooser.replacing().is_none());
    assert_eq!(chooser.replacement_title(), "Share this folder?");
    assert_eq!(
        chooser.replacement_name().as_deref(),
        Some("proposed-folder")
    );
    let message = chooser.replacement_message();
    assert!(message.contains("proposed-folder"), "{message}");
    assert!(
        message.contains("The program that asks can read everything in it from now on."),
        "{message}"
    );
    assert!(chooser.take_outcome().is_none());

    for _ in 0..6 {
        assert_eq!(chooser.press_key(Key::Enter), Outcome::Nothing);
        assert!(chooser.take_outcome().is_none());
    }
}

#[test]
fn repeated_verb_clicks_never_share_a_broad_folder_at_any_size_or_text_scale() {
    use seeddesk_ui::appearance::{self, Snapshot, TextSize};

    struct RestoreAppearance(Snapshot);
    impl Drop for RestoreAppearance {
        fn drop(&mut self) {
            appearance::adopt(self.0.clone());
        }
    }

    let previous = appearance::current();
    let _restore = RestoreAppearance(previous.clone());

    let root = Directory::new("share-pointer-repeat");
    let home = root.join("home");
    let long_name = "very-long-proposed-folder-name-".repeat(5);
    let start = home.join(&long_name);
    std::fs::create_dir_all(&start).unwrap();

    let sizes = [
        Rect::new(0, 0, 800, 680),
        Rect::new(
            0,
            0,
            i32::try_from(theme::MINIMUM_WIDTH).unwrap(),
            i32::try_from(theme::MINIMUM_HEIGHT).unwrap(),
        ),
    ];

    for text_size in TextSize::CHECKED {
        let mut snapshot = previous.clone();
        snapshot.preferences.text_size = text_size;
        appearance::adopt(snapshot);

        for fills_window in [true, false] {
            for area in sizes {
                let mut chooser = folder_chooser_at(&home, &start, Vec::new());
                if fills_window {
                    chooser.fill_the_window();
                }
                chooser.lay_out(area);
                let verb = chooser.layout().confirm;
                assert!(!verb.is_empty(), "{fills_window} {area:?} {text_size:?}");

                // First press on the verb raises the question; five more clicks on
                // the same point never hand the folder over.
                let mut time = 100;
                for _ in 0..6 {
                    assert_eq!(
                        click_point(&mut chooser, verb.centre_x(), verb.centre_y(), time),
                        Outcome::Nothing,
                        "{fills_window} {area:?} {text_size:?}"
                    );
                    assert!(
                        chooser.take_outcome().is_none(),
                        "{fills_window} {area:?} {text_size:?}"
                    );
                    time += 50;
                }
                if !chooser.question_stands() {
                    assert_eq!(
                        click_point(&mut chooser, verb.centre_x(), verb.centre_y(), time),
                        Outcome::Nothing
                    );
                    time += 50;
                }
                assert!(
                    chooser.question_stands(),
                    "{fills_window} {area:?} {text_size:?}"
                );

                // The long folder name and its parent are each cut to one line so
                // the warning sentence stays right below them.
                let message = chooser.replacement_message();
                let parts: Vec<&str> = message.lines().collect();
                assert_eq!(
                    parts.len(),
                    3,
                    "{fills_window} {area:?} {text_size:?}: {message:?}"
                );
                assert!(
                    parts[0].ends_with('…'),
                    "{fills_window} {area:?} {text_size:?}: {:?}",
                    parts[0]
                );
                assert_eq!(
                    parts[2],
                    "The program that asks can read everything in it from now on."
                );

                let layout = chooser.layout().clone();
                let question = layout.replacement.as_ref().expect("share question placed");
                if area.height >= 600 {
                    let shown_lines: String = question
                        .frame
                        .lines
                        .iter()
                        .map(|(_, line)| line.as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    assert!(
                        shown_lines.contains("read everything in it"),
                        "{fills_window} {area:?} {text_size:?}: {shown_lines:?}"
                    );
                }

                // No point of the verb's rectangle may ever hit the sharing button.
                for y in verb.y..verb.bottom() {
                    for x in verb.x..verb.right() {
                        assert_ne!(
                            layout.target(f64::from(x), f64::from(y)),
                            Some(Target::Confirm),
                            "verb point ({x}, {y}) hit Share folder in {area:?} (fills={fills_window}) at {text_size:?}"
                        );
                    }
                }

                // And the sharing button still has a pressable point that answers.
                let share_button = question.confirm();
                let pressable = (share_button.y..share_button.bottom())
                    .flat_map(|y| (share_button.x..share_button.right()).map(move |x| (x, y)))
                    .find(|&(x, y)| {
                        layout.target(f64::from(x), f64::from(y)) == Some(Target::Confirm)
                    })
                    .unwrap_or_else(|| {
                        panic!(
                            "Share folder button {share_button:?} has no pressable point in {area:?} (fills={fills_window}) at {text_size:?}"
                        )
                    });
                assert_eq!(
                    click_point(&mut chooser, pressable.0, pressable.1, time),
                    Outcome::Chose(Chosen::Path(start.clone())),
                    "{fills_window} {area:?} {text_size:?}"
                );
            }
        }
    }
}

#[test]
fn broad_folder_question_answers_on_share_or_tab_enter_and_dismisses_safely() {
    let root = Directory::new("share-answers");
    let home = root.join("home");
    let start = home.join("proposed");
    std::fs::create_dir_all(&start).unwrap();
    let mut chooser = folder_chooser_at(&home, &start, Vec::new());

    let verb = chooser.layout().confirm;
    assert_eq!(
        click_point(&mut chooser, verb.centre_x(), verb.centre_y(), 100),
        Outcome::Nothing
    );
    assert!(chooser.question_stands());
    let share_button = chooser
        .layout()
        .replacement
        .as_ref()
        .expect("question")
        .confirm();
    assert_eq!(
        click_point(
            &mut chooser,
            share_button.centre_x(),
            share_button.centre_y(),
            200
        ),
        Outcome::Chose(Chosen::Path(start.clone()))
    );
    assert!(!chooser.question_stands());

    assert_eq!(chooser.press_key(Key::Enter), Outcome::Nothing);
    assert!(chooser.question_stands());
    assert_eq!(chooser.question_focused(), Some(0));
    assert_eq!(chooser.press_key(Key::Tab), Outcome::Nothing);
    assert_eq!(chooser.question_focused(), Some(1));
    assert_eq!(
        chooser.press_key(Key::Enter),
        Outcome::Chose(Chosen::Path(start.clone()))
    );
    assert!(!chooser.question_stands());

    assert_eq!(chooser.press_key(Key::Enter), Outcome::Nothing);
    assert_eq!(chooser.press_key(Key::Right), Outcome::Nothing);
    assert_eq!(chooser.question_focused(), Some(1));
    assert_eq!(chooser.key(Key::Tab, shift(), None), Outcome::Nothing);
    assert_eq!(chooser.question_focused(), Some(0));
    assert_eq!(chooser.press_key(Key::Left), Outcome::Nothing);
    assert_eq!(chooser.question_focused(), Some(1));
    assert_eq!(chooser.press_key(Key::Escape), Outcome::Nothing);
    assert!(!chooser.question_stands());
    assert!(chooser.take_outcome().is_none());

    assert_eq!(chooser.press_key(Key::Enter), Outcome::Nothing);
    let cancel_button = chooser
        .layout()
        .replacement
        .as_ref()
        .expect("question")
        .cancel();
    assert_eq!(
        click_point(
            &mut chooser,
            cancel_button.centre_x(),
            cancel_button.centre_y(),
            300
        ),
        Outcome::Nothing
    );
    assert!(!chooser.question_stands());
    assert!(chooser.take_outcome().is_none());
}

#[test]
fn subfolders_answer_immediately_while_ancestors_and_home_ask() {
    let root = Directory::new("share-folder-rules");
    let home = root.join("home");
    let other = root.join("alpha");
    let work = root.join("work");
    let start = work.join("project");
    let child = start.join("docs");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::create_dir_all(&child).unwrap();

    let mut chooser = folder_chooser_at(
        &home,
        &start,
        vec![entry_of(child.clone(), files::Kind::Directory, 0)],
    );
    chooser.browser.select(0);
    finish_selection(&mut chooser);
    assert_eq!(chooser.confirm(), Outcome::Nothing);
    finish_selection(&mut chooser);
    assert!(!chooser.question_stands());
    assert_eq!(
        chooser.take_outcome(),
        Some(Outcome::Chose(Chosen::Path(child.clone())))
    );
    assert_eq!(chooser.take_answer_paths(), vec![child.clone()]);

    chooser.browser.go(&child);
    chooser.browser.finish_fixture_checks();
    chooser.browser.finish_fixture_listing();
    chooser.lay_out(Rect::new(0, 0, 800, 680));
    assert_eq!(chooser.browser.directory, child);
    assert_eq!(chooser.confirm(), Outcome::Chose(Chosen::Path(child)));
    assert!(!chooser.question_stands());

    chooser.browser.go(&work);
    chooser.browser.finish_fixture_checks();
    chooser.browser.finish_fixture_listing();
    chooser.lay_out(Rect::new(0, 0, 800, 680));
    assert_eq!(chooser.browser.directory, work);
    assert_eq!(chooser.confirm(), Outcome::Nothing);
    assert!(chooser.question_stands());
    assert_eq!(chooser.replacement_name().as_deref(), Some("work"));
    assert_eq!(chooser.press_key(Key::Escape), Outcome::Nothing);

    chooser.browser.go(&home);
    chooser.browser.finish_fixture_checks();
    chooser.browser.finish_fixture_listing();
    chooser.lay_out(Rect::new(0, 0, 800, 680));
    assert_eq!(chooser.confirm(), Outcome::Nothing);
    assert!(chooser.question_stands());
    assert_eq!(chooser.replacement_name().as_deref(), Some("home"));
    assert_eq!(chooser.press_key(Key::Escape), Outcome::Nothing);

    // 5. The home folder asks when it is a chosen row (rows sort alphabetically:
    // alpha at 0, home at 1).
    let mut at_root = folder_chooser_at(
        &home,
        &start,
        vec![
            entry_of(home.clone(), files::Kind::Directory, 0),
            entry_of(other.clone(), files::Kind::Directory, 0),
        ],
    );
    at_root.browser.directory = root.path.clone();
    at_root.browser.select(1);
    finish_selection(&mut at_root);
    assert_eq!(at_root.confirm(), Outcome::Nothing);
    finish_selection(&mut at_root);
    assert!(at_root.question_stands());
    assert_eq!(at_root.replacement_name().as_deref(), Some("home"));
    assert!(at_root.take_outcome().is_none());
    assert_eq!(at_root.press_key(Key::Escape), Outcome::Nothing);

    let mut multi = folder_chooser_at(
        &home,
        &start,
        vec![
            entry_of(other.clone(), files::Kind::Directory, 0),
            entry_of(home.clone(), files::Kind::Directory, 0),
        ],
    );
    multi.browser.directory = root.path.clone();
    multi.answer_several(true);
    all(&mut multi);
    finish_selection(&mut multi);
    assert_eq!(multi.confirm(), Outcome::Nothing);
    finish_selection(&mut multi);
    assert!(multi.question_stands());
    assert_eq!(multi.replacement_name().as_deref(), Some("home"));
    assert!(multi.take_outcome().is_none());
    assert_eq!(multi.press_key(Key::Tab), Outcome::Nothing);
    assert_eq!(
        multi.press_key(Key::Enter),
        Outcome::Chose(Chosen::Path(other.clone()))
    );
    assert_eq!(multi.take_answer_paths(), vec![other, home]);
}

#[test]
fn vanished_drive_clears_folder_share_question_and_next_press_asks_about_home() {
    use crate::removable_devices_protocol::VolumeState;
    let root = Directory::new("share-vanished-drive");
    let home = root.join("home");
    let mount = root.join("stick");
    let start = mount.join("photos");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&start).unwrap();

    let mut chooser = folder_chooser_at(&home, &start, Vec::new());
    let mounted = crate::test_support::device_service_reply(&[(
        "USB Stick",
        VolumeState::Mounted,
        Some(mount.as_path()),
    )]);
    assert!(chooser.worker_event(Event::Removable(Box::new(Ok(mounted)))));

    assert_eq!(chooser.confirm(), Outcome::Nothing);
    assert!(chooser.question_stands());
    assert_eq!(chooser.replacement_name().as_deref(), Some("photos"));

    let gone = crate::test_support::device_service_reply(&[]);
    assert!(chooser.worker_event(Event::Removable(Box::new(Ok(gone)))));
    chooser.browser.finish_fixture_checks();
    chooser.poll();
    assert_eq!(chooser.browser.directory, home);
    assert!(!chooser.question_stands());
    assert!(chooser.take_outcome().is_none());

    assert_eq!(chooser.confirm(), Outcome::Nothing);
    assert!(chooser.question_stands());
    assert_eq!(chooser.replacement_name().as_deref(), Some("home"));
}

#[test]
fn same_folder_reread_leaves_folder_share_question_standing_locally_and_for_directory_lists() {
    let root = Directory::new("share-reread");
    let home = root.join("home");
    let start = home.join("proposed");
    std::fs::create_dir_all(&start).unwrap();

    // Local listing-model folder reload leaves the question standing.
    let mut local = folder_chooser_at(&home, &start, Vec::new());
    assert_eq!(local.confirm(), Outcome::Nothing);
    assert!(local.question_stands());
    local.browser.reload();
    run(&mut local);
    local.poll();
    assert!(local.question_stands());
    assert_eq!(local.press_key(Key::Tab), Outcome::Nothing);
    assert_eq!(
        local.press_key(Key::Enter),
        Outcome::Chose(Chosen::Path(start.clone()))
    );

    // Network/non-listing-model ListDirectory reload of the same folder leaves
    // the question standing as well.
    let browser = raw_app(&home, &start);
    let initial = browser.listing_identity().unwrap();
    let mut remote = Chooser::in_window(browser, Purpose::Folder);
    remote.ask_before_sharing(start.clone());
    remote.lay_out(Rect::new(0, 0, 800, 680));
    remote.deliver_listed(initial, start.clone(), Ok(files::Listing::default()));
    let _ = remote.take_requests();

    assert_eq!(remote.confirm(), Outcome::Nothing);
    assert!(remote.question_stands());
    remote.browser.reload();
    let reload_request = remote
        .take_requests()
        .into_iter()
        .find_map(|request| match request {
            Request::ListDirectory { request, path, .. } if path == start => Some(request),
            _ => None,
        })
        .expect("a same-folder ListDirectory reload");
    assert!(
        remote.question_stands(),
        "same-folder ListDirectory must not retire the share question"
    );
    remote.deliver_listed(reload_request, start.clone(), Ok(files::Listing::default()));
    assert!(remote.question_stands());
    assert_eq!(remote.press_key(Key::Tab), Outcome::Nothing);
    assert_eq!(
        remote.press_key(Key::Enter),
        Outcome::Chose(Chosen::Path(start))
    );
}

#[test]
fn standing_folder_share_question_keeps_replacing_empty_and_blocks_panel_controls() {
    let root = Directory::new("share-modal-isolation");
    let home = root.join("home");
    let start = home.join("proposed");
    let sub_a = start.join("alpha");
    let sub_b = start.join("beta");
    std::fs::create_dir_all(&sub_a).unwrap();
    std::fs::create_dir_all(&sub_b).unwrap();

    let mut chooser = folder_chooser_at(
        &home,
        &start,
        vec![
            entry_of(sub_a, files::Kind::Directory, 0),
            entry_of(sub_b, files::Kind::Directory, 0),
        ],
    );
    chooser.offer(vec![
        files::Filter::only_folders(),
        files::Filter::everything(),
    ]);
    chooser.offer_place(Place {
        label: "Recent".into(),
        when_empty: "Empty".into(),
        items: vec![Item {
            id: "one".into(),
            label: "One".into(),
            detail: String::new(),
        }],
    });
    chooser.lay_out(Rect::new(0, 0, 800, 680));
    while let Some(command) = chooser.take_requests().into_iter().find_map(|request| {
        if let Request::Listing(commands) = request {
            commands.take()
        } else {
            None
        }
    }) {
        chooser.deliver_listing_command(command);
        chooser.lay_out(Rect::new(0, 0, 800, 680));
    }

    assert_eq!(chooser.confirm(), Outcome::Nothing);
    assert!(chooser.question_stands());
    assert!(chooser.replacing().is_none());
    assert!(chooser.replacing_files().is_empty());

    let commands = chooser.commands();
    let labels: Vec<&str> = commands
        .commands
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(labels, vec!["Share folder", "Choose another folder"]);

    assert_eq!(chooser.confirm(), Outcome::Nothing);
    assert_eq!(chooser.command(Target::Filter(1)), Outcome::Nothing);
    assert_eq!(chooser.command(Target::Place(0)), Outcome::Nothing);
    assert_eq!(chooser.active_filter(), 0);
    assert!(chooser.showing_place().is_none());
    assert!(!chooser.scroll_by(1));
    assert!(!chooser.secondary_press());
    assert!(!chooser.middle_press());

    let before_choices = chooser.browser.choices();
    let row = chooser.browser.row_rect(1);
    assert_eq!(
        click_point(&mut chooser, row.centre_x(), row.centre_y(), 100),
        Outcome::Nothing
    );
    assert_eq!(chooser.press_key(Key::Down), Outcome::Nothing);
    assert_eq!(
        chooser.press_char(crate::test_helpers::plain(), "a"),
        Outcome::Nothing
    );
    assert_eq!(chooser.browser.choices(), before_choices);
    assert!(!chooser.browser.searching());
    assert!(chooser.question_stands());
}

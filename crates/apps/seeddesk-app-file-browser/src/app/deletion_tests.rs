use super::*;
use crate::test_helpers::{fixture_app, run_worker_requests, Directory};
use crate::worker::{self, Event};
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::symlink;
use std::sync::mpsc;

#[track_caller]
fn run(request: Request) -> Vec<Event> {
    std::thread::spawn(move || run_worker_requests([request]))
        .join()
        .unwrap()
}

impl App {
    pub(crate) fn finish_fixture_deletion_preparation(&mut self) {
        for request in self.take_requests() {
            if matches!(request, Request::PreparePermanentDelete(_)) {
                for event in run(request) {
                    self.worker_event(event);
                }
            } else {
                self.requests.push(request);
            }
        }
    }
}

#[track_caller]
fn assert_retired_off_caller(
    parent: std::sync::Weak<std::fs::File>,
    retired: mpsc::Receiver<std::thread::ThreadId>,
) {
    assert_paths_retired_off_caller(retired);
    assert!(parent.upgrade().is_none(), "retirement releases the parent");
}

#[track_caller]
fn assert_paths_retired_off_caller(retired: mpsc::Receiver<std::thread::ThreadId>) {
    // Wait for both the witness drop and sender closure so queued destructors drain.
    let thread = retired.recv().expect("the final payload was retired");
    assert!(retired.recv().is_err(), "the final payload retires once");
    assert_ne!(thread, std::thread::current().id());
}

#[test]
fn nested_deletion_retirement_is_observed_after_an_earlier_queue_barrier() {
    struct Held {
        prepared: Option<crate::deletion::PreparedDeletion>,
        entered: mpsc::Sender<()>,
        released: mpsc::Receiver<()>,
    }
    impl Drop for Held {
        fn drop(&mut self) {
            let _ = self.entered.send(());
            // A test panic drops the release sender, so it also unblocks the
            // process worker and lets all remaining resources retire.
            let _ = self.released.recv();
            drop(self.prepared.take());
        }
    }

    let fixture = crate::test_support::Directory::new("delete-nested-retirement");
    fixture.write("file", b"keep");
    let mut prepared = crate::deletion::prepare_for_test(vec![fixture.join("file")]);
    let parent = prepared.parent_witness();
    let retired = prepared.retirement_witness();
    let (outer_entered, outer_waiting) = mpsc::channel();
    let (release_outer, outer_held) = mpsc::channel();
    crate::owned_work::retire(Held {
        prepared: Some(prepared),
        entered: outer_entered,
        released: outer_held,
    });
    outer_waiting.recv().unwrap();
    let (barrier_entered, barrier_waiting) = mpsc::channel();
    let (release_barrier, barrier_held) = mpsc::channel();
    crate::owned_work::retire(Held {
        prepared: None,
        entered: barrier_entered,
        released: barrier_held,
    });
    release_outer.send(()).unwrap();
    barrier_waiting.recv().unwrap();
    // The outer object was dropped before this barrier; its target payload
    // was enqueued after it and cannot have been destroyed yet.
    assert!(parent.upgrade().is_some());
    assert_eq!(retired.try_recv(), Err(mpsc::TryRecvError::Empty));
    release_barrier.send(()).unwrap();
    assert_retired_off_caller(parent, retired);
    assert!(fixture.join("file").exists());
}

fn many_paths(fixture: &Directory) -> Vec<PathBuf> {
    (0..512)
        .map(|n| fixture.join(format!("item-{n}")))
        .collect()
}

#[track_caller]
fn prepared_witnesses(
    app: &mut App,
) -> (
    std::sync::Weak<std::fs::File>,
    mpsc::Receiver<std::thread::ThreadId>,
) {
    let prepared = app
        .dialog
        .as_mut()
        .unwrap()
        .prepared_deletion
        .as_mut()
        .unwrap();
    (prepared.parent_witness(), prepared.retirement_witness())
}

#[track_caller]
fn take_watched_preparation(
    app: &mut App,
) -> (
    crate::deletion::Prepare,
    mpsc::Receiver<std::thread::ThreadId>,
) {
    let Request::PreparePermanentDelete(mut command) = app.take_requests().pop().unwrap() else {
        panic!("expected deletion preparation");
    };
    let retired = command.paths_retirement_witness();
    (command, retired)
}

#[test]
fn permanent_deletion_display_paths_keep_custody_through_every_exit() {
    // Run sequentially: these cases share one global content slot.
    many_display_paths_retire_after_stale_success_and_error_replies();
    matching_failed_preparation_retires_all_display_paths();
    preparation_clones_share_display_paths_until_the_final_request_drops();
    cancelled_preparation_and_worker_stop_keep_display_custody_until_reply_or_request_drop();
    large_confirmation_keeps_only_four_names_and_retires_display_paths_before_answer();
}

fn many_display_paths_retire_after_stale_success_and_error_replies() {
    let fixture = Directory::new("delete-stale-display-paths");
    for fail in [false, true] {
        let mut app = fixture_app(&fixture.path);
        let mut paths = many_paths(&fixture);
        if fail {
            paths.push(fixture.join("missing/item"));
        }
        let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire()
            .unwrap()
            .into_shared();
        app.prepare_permanent_paths_retained(paths, cleanup);
        let (command, retired) = take_watched_preparation(&mut app);
        let mut events = run(Request::PreparePermanentDelete(command));
        assert!(
            matches!(&events[0], Event::PermanentDeletePrepared { result, .. } if result.is_err() == fail)
        );
        app.cancel_dialog();
        assert!(!app.worker_event(events.pop().unwrap()));
        assert!(app.dialog.is_none());
        assert_paths_retired_off_caller(retired);
    }
}

fn matching_failed_preparation_retires_all_display_paths() {
    let fixture = Directory::new("delete-failed-display-paths");
    let mut app = fixture_app(&fixture.path);
    let mut paths = many_paths(&fixture);
    paths.push(fixture.join("missing/item"));
    let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire()
        .unwrap()
        .into_shared();
    app.prepare_permanent_paths_retained(paths, cleanup);
    let (command, retired) = take_watched_preparation(&mut app);
    let mut events = run(Request::PreparePermanentDelete(command));
    assert!(app.worker_event(events.pop().unwrap()));
    assert!(app.dialog.is_none());
    assert_eq!(app.notice.tone(), Some(crate::status_line::Tone::Trouble));
    assert_paths_retired_off_caller(retired);
}

fn preparation_clones_share_display_paths_until_the_final_request_drops() {
    let fixture = Directory::new("delete-shared-display-paths");
    let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire()
        .unwrap()
        .into_shared();
    let mut paths = crate::deletion::Paths::retained(many_paths(&fixture), cleanup);
    let retired = paths.retirement_witness();
    let (owner, command) = crate::deletion::Preparation::with_paths(1, paths);
    let alias = command.clone();
    for (original, cloned) in command.paths().zip(alias.paths()) {
        assert_eq!(original, cloned);
        assert!(
            std::ptr::eq(original, cloned),
            "clones share every path allocation"
        );
    }
    drop(owner);
    drop(command);
    crate::owned_work::finish_retirements_for_test();
    assert_eq!(retired.try_recv(), Err(mpsc::TryRecvError::Empty));
    drop(alias);
    assert_paths_retired_off_caller(retired);
}

fn cancelled_preparation_and_worker_stop_keep_display_custody_until_reply_or_request_drop() {
    let fixture = Directory::new("delete-cancel-display-paths");
    for stopped in [false, true] {
        let mut app = fixture_app(&fixture.path);
        let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire()
            .unwrap()
            .into_shared();
        app.prepare_permanent_paths_retained(many_paths(&fixture), cleanup);
        let (command, retired) = take_watched_preparation(&mut app);
        if stopped {
            app.worker_stopped(worker::WorkerSource::File);
            drop(command);
        } else {
            app.cancel_dialog();
            let mut events = run(Request::PreparePermanentDelete(command));
            assert!(matches!(
                &events[0],
                Event::PermanentDeletePrepared { result: Err(_), .. }
            ));
            assert!(!app.worker_event(events.pop().unwrap()));
        }
        assert!(app.dialog.is_none());
        assert_paths_retired_off_caller(retired);
    }
}

fn large_confirmation_keeps_only_four_names_and_retires_display_paths_before_answer() {
    let fixture = Directory::new("delete-confirm-display-paths");
    for answer in ["cancel", "close", "confirm"] {
        let mut app = fixture_app(&fixture.path);
        let paths = many_paths(&fixture);
        for path in &paths {
            seeddesk_atomic_file::write(path, b"selected").unwrap();
        }
        let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire()
            .unwrap()
            .into_shared();
        app.prepare_permanent_paths_retained(paths.clone(), cleanup);
        let (command, retired) = take_watched_preparation(&mut app);
        let mut events = run(Request::PreparePermanentDelete(command));
        assert!(app.worker_event(events.pop().unwrap()));
        assert_paths_retired_off_caller(retired);
        let dialog = app.dialog.as_mut().unwrap();
        assert!(
            matches!(&dialog.kind, DialogKind::ConfirmPermanent { paths, items } if paths.is_empty() && items.is_empty())
        );
        assert_eq!(
            dialog.localized[0],
            Some(ui::counted("delete.title.count", paths.len(), &[]))
        );
        assert_eq!(
            dialog.localized_details[1].as_deref(),
            Some("item-0, item-1, item-2, item-3")
        );
        let prepared = dialog.prepared_deletion.as_mut().unwrap();
        let parent = prepared.parent_witness();
        let target_retired = prepared.retirement_witness();
        let alias = prepared.clone();
        match answer {
            "cancel" => app.cancel_dialog(),
            "close" => {
                assert!(app.request_file_close());
            }
            "confirm" => {
                app.confirm_dialog();
                let requests = app.take_requests();
                assert!(
                    matches!(&requests[..], [Request::FileOperation(operation)] if matches!(operation.request.as_ref(), Request::PermanentDelete { .. }))
                );
                for request in requests {
                    for event in run(request) {
                        app.worker_event(event);
                    }
                }
            }
            _ => unreachable!(),
        }
        crate::owned_work::finish_retirements_for_test();
        assert!(
            parent.upgrade().is_some(),
            "the last capability alias keeps the parent"
        );
        assert_eq!(target_retired.try_recv(), Err(mpsc::TryRecvError::Empty));
        drop(alias);
        assert_retired_off_caller(parent, target_retired);
        assert!(paths
            .iter()
            .all(|path| path.exists() == (answer != "confirm")));
    }
}

#[test]
fn deletion_confirmation_and_worker_keep_the_parent_from_before_the_question() {
    let fixture = Directory::new("delete-confirmation-parent");
    fixture.write("offered/tree/file", b"selected");
    fixture.write("private/tree/sentinel", b"private");
    let parent = fixture.join("offered");
    let mut app = fixture_app(&parent);
    app.select(0);
    app.begin_permanent(false);
    assert!(app
        .dialog
        .as_ref()
        .is_some_and(|dialog| dialog.confirm.is_empty()));
    app.finish_fixture_deletion_preparation();
    assert_eq!(
        app.dialog
            .as_ref()
            .unwrap()
            .prepared_deletion
            .as_ref()
            .unwrap()
            .parent_count(),
        1
    );
    let (witness, retired) = prepared_witnesses(&mut app);
    assert!(matches!(
        app.dialog.as_ref().unwrap().kind,
        DialogKind::ConfirmPermanent { .. }
    ));
    std::fs::rename(&parent, fixture.join("moved")).unwrap();
    symlink(fixture.join("private"), &parent).unwrap();
    app.confirm_dialog();
    assert!(app.dialog.is_none());
    let mut requests = app.take_requests();
    assert_eq!(requests.len(), 1);
    for event in run(requests.pop().unwrap()) {
        app.worker_event(event);
    }
    assert!(!fixture.join("moved/tree").exists());
    assert_eq!(
        std::fs::read(fixture.join("private/tree/sentinel")).unwrap(),
        b"private"
    );
    assert_retired_off_caller(witness, retired);
}

#[test]
fn deletion_preparation_reuses_parents_and_cancelling_or_closing_releases_them() {
    let fixture = Directory::new("delete-parent-lifetime");
    let paths = (0..64)
        .map(|n| {
            let name = format!("item-{n}");
            fixture.write(&name, b"keep");
            fixture.join(name)
        })
        .collect::<Vec<_>>();
    let mut app = fixture_app(&fixture.path);
    app.prepare_permanent_paths(paths.clone());
    app.finish_fixture_deletion_preparation();
    assert_eq!(
        app.dialog
            .as_ref()
            .unwrap()
            .prepared_deletion
            .as_ref()
            .unwrap()
            .parent_count(),
        1,
        "64 selected siblings share one FD"
    );
    let (witness, retired) = prepared_witnesses(&mut app);
    app.cancel_dialog();
    assert_retired_off_caller(witness, retired);
    assert!(paths.iter().all(|path| path.exists()));
    app.prepare_permanent_paths(paths.clone());
    app.finish_fixture_deletion_preparation();
    let (witness, retired) = prepared_witnesses(&mut app);
    assert!(app.request_file_close());
    assert_retired_off_caller(witness, retired);
    assert!(app.dialog.is_none());
    assert!(paths.iter().all(|path| path.exists()));
}

#[test]
fn cancelled_preparation_and_stale_ready_replies_never_reopen_a_question() {
    let fixture = Directory::new("delete-stale-preparation");
    fixture.write("file", b"keep");
    let mut app = fixture_app(&fixture.path);
    app.prepare_permanent_paths(vec![fixture.join("file")]);
    let request = app.take_requests().pop().unwrap();
    app.cancel_dialog();
    let events = run(request);
    assert!(matches!(
        events.as_slice(),
        [Event::PermanentDeletePrepared { result: Err(_), .. }]
    ));
    for event in events {
        assert!(!app.worker_event(event));
    }
    assert!(app.dialog.is_none());
    app.prepare_permanent_paths(vec![fixture.join("file")]);
    let request = app.take_requests().pop().unwrap();
    let mut events = run(request);
    let (witness, retired) = match events.first_mut().unwrap() {
        Event::PermanentDeletePrepared {
            result: Ok(prepared),
            ..
        } => (prepared.parent_witness(), prepared.retirement_witness()),
        event => panic!("unexpected preparation {event:?}"),
    };
    app.cancel_dialog();
    assert!(!app.worker_event(events.pop().unwrap()));
    assert_retired_off_caller(witness, retired);
    assert!(fixture.join("file").exists());
    assert!(app.dialog.is_none());
}

#[test]
fn prepared_deletion_preserves_raw_link_names_and_symlinked_parent_semantics() {
    let fixture = Directory::new("delete-raw-link");
    fixture.write("real/keep", b"private");
    symlink(fixture.join("real"), fixture.join("alias")).unwrap();
    let name = std::ffi::OsString::from_vec(b"link-\xff".to_vec());
    let path = fixture.join("alias").join(&name);
    symlink(fixture.join("real/keep"), &path).unwrap();
    let mut app = fixture_app(&fixture.path);
    app.prepare_permanent_paths(vec![path.clone()]);
    app.finish_fixture_deletion_preparation();
    app.confirm_dialog();
    for request in app.take_requests() {
        for event in run(request) {
            app.worker_event(event);
        }
    }
    assert!(std::fs::symlink_metadata(path).is_err());
    assert_eq!(
        std::fs::read(fixture.join("real/keep")).unwrap(),
        b"private"
    );
}

#[test]
fn a_failed_preparation_or_lost_worker_never_offers_destructive_confirmation() {
    let fixture = Directory::new("delete-preparation-failure");
    fixture.write("file", b"keep");
    let mut app = fixture_app(&fixture.path);
    app.prepare_permanent_paths(vec![fixture.join("absent/file")]);
    app.finish_fixture_deletion_preparation();
    assert!(app.dialog.is_none());
    assert_eq!(app.notice.tone(), Some(crate::status_line::Tone::Trouble));
    app.prepare_permanent_paths(vec![fixture.join("file")]);
    app.finish_fixture_deletion_preparation();
    let (witness, retired) = prepared_witnesses(&mut app);
    app.worker_stopped(worker::WorkerSource::File);
    assert!(app.dialog.is_none());
    assert_retired_off_caller(witness, retired);
    assert!(fixture.join("file").exists());
}

#[test]
fn deletion_parent_preparation_reports_local_cost_without_a_timing_assertion() {
    let fixture = crate::test_support::Directory::new("delete-preparation-cost");
    for parents in [1, 8] {
        let paths = (0..64)
            .map(|item| {
                let relative = format!("case-{parents}/parent-{}/item-{item}", item % parents);
                fixture.write(&relative, b"keep");
                fixture.join(relative)
            })
            .collect::<Vec<_>>();
        let start = std::time::Instant::now();
        let prepared = crate::deletion::prepare_for_test(paths);
        let elapsed = start.elapsed();
        assert_eq!(prepared.parent_count(), parents);
        // Retain content-free observations even when libtest captures output
        // from a passing test. No assertion depends on this wall-clock sample.
        writeln!(std::io::stdout().lock(), "deletion_preparation roots=64 parents={} elapsed_us={} (owned local fixture; observation only)", prepared.parent_count(), elapsed.as_micros()).unwrap();
        let witness = prepared.parent_witness();
        drop(prepared);
        crate::owned_work::finish_retirements_for_test();
        assert!(witness.upgrade().is_none());
    }
}

#[test]
fn only_the_final_capability_owner_retires_its_payload_once_off_the_caller() {
    let fixture = crate::test_support::Directory::new("delete-final-retirement");
    fixture.write("file", b"keep");
    let mut prepared = crate::deletion::prepare_for_test(vec![fixture.join("file")]);
    let parent = prepared.parent_witness();
    let retired = prepared.retirement_witness();
    let final_owner = prepared.clone();
    drop(prepared);
    crate::owned_work::finish_retirements_for_test();
    assert!(
        parent.upgrade().is_some(),
        "another clone still owns the parent"
    );
    assert_eq!(retired.try_recv(), Err(mpsc::TryRecvError::Empty));
    drop(final_owner);
    assert_retired_off_caller(parent, retired);
    assert!(fixture.join("file").exists());
}

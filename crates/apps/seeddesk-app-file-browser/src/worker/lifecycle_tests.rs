//! Controlled reader boundaries prove capacity and retirement without a network.
use super::*;
use std::sync::{Arc, Mutex};

struct Held {
    lane: Arc<ListingLane>,
    service: &'static str,
    entered: std::sync::mpsc::Receiver<u64>,
    releases: Arc<Mutex<Vec<std::sync::mpsc::Sender<()>>>>,
    answers: std::sync::mpsc::Receiver<Event>,
    reads: Arc<Mutex<Vec<u64>>>,
}

/// Each test reads from a native place of its own, so tests running at the
/// same time never share, and never fill, one another's storage cell.
fn held_lane(service: &'static str, held: &'static [u64]) -> Held {
    let lane = Arc::new(ListingLane::default());
    let (entered_send, entered) = std::sync::mpsc::channel();
    let (answer_send, answers) = std::sync::mpsc::channel();
    let releases = Arc::new(Mutex::new(Vec::new()));
    let reads = Arc::new(Mutex::new(Vec::new()));
    let (release_list, read_list) = (Arc::clone(&releases), Arc::clone(&reads));
    lane.start(
        Arc::new(move |event| answer_send.send(event).is_ok()),
        Arc::new(move |(request, path, _), _, _| {
            read_list.lock().unwrap().push(request);
            if held.contains(&request) {
                let (release, wait) = std::sync::mpsc::channel::<()>();
                release_list.lock().unwrap().push(release);
                entered_send.send(request).unwrap();
                let _ = wait.recv();
            }
            Some(
                Event::DirectoryListed {
                    request,
                    path,
                    entries: Ok(crate::files::Listing::default()),
                }
                .into(),
            )
        }),
    );
    Held {
        lane,
        service,
        entered,
        releases,
        answers,
        reads,
    }
}

impl Held {
    fn navigate(&self, request: u64, path: &str) {
        self.lane.replace_native(
            request,
            PathBuf::from(path),
            Some(crate::gvfs_protocol::ObjectRef {
                mount: crate::gvfs_protocol::Handle {
                    service: self.service.into(),
                    id: "fixture".into(),
                    epoch: 1,
                },
                relative_path: String::new(),
            }),
        );
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.lane.close();
        for release in self.releases.lock().unwrap().drain(..) {
            let _ = release.send(());
        }
    }
}

#[test]
fn operation_lifecycle_listing_runs_fresh_local_work_while_old_provider_is_held() {
    let held = held_lane("lifecycle-fresh", &[1]);
    held.navigate(1, "held-provider");
    assert_eq!(held.entered.recv().unwrap(), 1);
    held.navigate(2, "healthy-local");
    loop {
        if let Event::DirectoryListed { request, .. } = held.answers.recv().unwrap() {
            assert_eq!(request, 2, "obsolete provider has not been released");
            break;
        }
    }
    for release in held.releases.lock().unwrap().drain(..) {
        release.send(()).unwrap();
    }
    assert!(!held
        .answers
        .try_iter()
        .any(|event| matches!(event, Event::DirectoryListed { request: 1, .. })));
}

#[test]
fn operation_lifecycle_saturation_keeps_only_the_newest_pending_request() {
    let held = held_lane("lifecycle-saturation", &[1, 2]);
    held.navigate(1, "blocked-a");
    assert_eq!(held.entered.recv().unwrap(), 1);
    held.navigate(2, "blocked-b");
    assert_eq!(held.entered.recv().unwrap(), 2);
    let events = Mutex::new(Vec::new());
    for request in 3..100 {
        held.navigate(request, "local");
        held.lane.report_capacity(request, &|event| {
            events.lock().unwrap().push(event);
            true
        });
    }
    assert!(events
        .lock()
        .unwrap()
        .iter()
        .all(|event| matches!(event, Event::ListingCapacity { waiting: true, .. })));
    for release in held.releases.lock().unwrap().drain(..) {
        release.send(()).unwrap();
    }
    loop {
        if let Event::DirectoryListed { request, .. } = held.answers.recv().unwrap() {
            assert_eq!(request, 99);
            break;
        }
    }
    assert_eq!(*held.reads.lock().unwrap(), vec![1, 2, 99]);
}

#[test]
fn operation_lifecycle_completed_destructive_prefix_retires_history_before_batch_error() {
    let f = crate::trash::tests::Fixture::new("destructive-history-prefix");
    let source = f.root.join("source");
    let renamed = f.root.join("renamed");
    seeddesk_atomic_file::write(&source, b"kept until deletion").unwrap();
    let mut history = crate::recovery::History::default();
    let renamed_outcome = perform_with_history(
        Request::Rename {
            path: source,
            name: "renamed".into(),
        },
        &mut history,
        &mut |_| {},
    );
    assert!(!renamed_outcome.failed);
    assert!(history.available());
    let deleted = perform_with_history(
        Request::PermanentDelete {
            prepared: crate::deletion::prepare_for_test(vec![
                renamed.clone(),
                f.root.join("missing"),
            ]),
        },
        &mut history,
        &mut |_| {},
    );
    assert!(deleted.failed);
    assert!(!renamed.exists());
    assert!(
        !history.available(),
        "the deleted prefix must not pin obsolete Undo roots"
    );
}

#[test]
fn operation_lifecycle_purge_retires_only_the_deleted_root() {
    let f = crate::trash::tests::Fixture::new("purge-history-roots");
    let source = f.root.join("source");
    let unrelated = f.root.join("unrelated");
    seeddesk_atomic_file::write(&source, b"purged").unwrap();
    seeddesk_atomic_file::write(&unrelated, b"recoverable").unwrap();
    let prepared = crate::recovery::Record::prepare(&source).unwrap();
    let item = f.put(&source).unwrap();
    let trashed =
        crate::recovery::Record::finish(prepared, item.entry.path.clone(), Some(item.clone()))
            .unwrap();
    let mut history = crate::recovery::History::default();
    history.push(vec![trashed]);
    assert!(
        !perform_with_history(
            Request::Rename {
                path: unrelated.clone(),
                name: "other".into()
            },
            &mut history,
            &mut |_| {}
        )
        .failed
    );
    let purged = perform_with_history(
        Request::PurgeTrash { items: vec![item] },
        &mut history,
        &mut |_| {},
    );
    assert!(!purged.failed, "{}", purged.display_message());
    assert_eq!(history.undo(|_, _| {}).unwrap(), 1);
    assert_eq!(std::fs::read(unrelated).unwrap(), b"recoverable");
    assert!(!history.available());
}

#[test]
fn operation_lifecycle_already_stopped_copy_creates_no_destination() {
    let f = crate::trash::tests::Fixture::new("copy-stopped-before-start");
    let source = f.root.join("source");
    let destination = f.root.join("destination");
    seeddesk_atomic_file::write(&source, b"original").unwrap();
    std::fs::create_dir(&destination).unwrap();
    let events = Mutex::new(Vec::new());
    assert!(copy_items(
        std::slice::from_ref(&source),
        &destination,
        None,
        &mut crate::recovery::History::default(),
        &|event| {
            events.lock().unwrap().push(event);
            true
        },
        &std::sync::atomic::AtomicBool::new(true)
    ));
    let events = events.lock().unwrap();
    assert!(matches!(events.last(), Some(Event::Done(outcome)) if outcome.failed));
    assert_eq!(std::fs::read(source).unwrap(), b"original");
    assert_eq!(std::fs::read_dir(destination).unwrap().count(), 0);
}

#[test]
fn holder_stop_uses_an_independent_bounded_lane_and_keeps_its_exact_owner() {
    let volume = crate::removable_devices_protocol::Attachment::new(
        "11111111111111111111111111111111",
        "volumes/stick",
        1,
    );
    let command = crate::app::HolderCancellation {
        identity: 43,
        volume: volume.clone(),
        query: 17,
    };
    let second = crate::app::HolderCancellation {
        identity: 44,
        volume: volume.clone(),
        query: 18,
    };
    let third = crate::app::HolderCancellation {
        identity: 45,
        volume: volume.clone(),
        query: 19,
    };
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let (replied, receipt) = std::sync::mpsc::channel();
    let (entered, started) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let mut calls = 0;
            run_holder_cancellations(&receive, &|event| replied.send(event).is_ok(), |request| {
                calls += 1;
                assert!(matches!(request, crate::removable_devices_protocol::Request::CancelHolderInspection { volume: target, query } if target == &volume && *query == 16 + calls));
                if calls == 1 { entered.send(()).unwrap(); resume.recv().unwrap(); }
                Err("controlled cancellation receipt".into())
            });
        });
        send.send(command).unwrap();
        started.recv().unwrap();
        send.try_send(second).unwrap();
        assert!(
            matches!(
                send.try_send(third),
                Err(std::sync::mpsc::TrySendError::Full(_))
            ),
            "one active call plus one waiting command is the entire capacity"
        );
        release.send(()).unwrap();
        for expected in [43, 44] {
            let Event::HolderCancellation { identity, result } = receipt.recv().unwrap() else {
                panic!("holder stop receipt")
            };
            assert_eq!(identity, expected);
            assert!(result.unwrap_err().contains("controlled"));
        }
        drop(send);
    });
}

#[test]
fn cancelling_terminal_model_work_keeps_the_displayed_source_and_fact_producers_alive() {
    let session = crate::listing_model::FactsSession::new(1);
    let lane = Arc::new(ListingLane::default());
    lane.current.store(17, Ordering::Relaxed);
    lane.model_current.store(23, Ordering::Relaxed);
    *lane.active_inputs.lock().unwrap() = Some((17, session.clone()));
    let source_generation = lane.owner.generation();
    let model_generation = lane.model_owner.generation();
    let replies = crate::listing_worker::Replies::default();
    lane.replace_model(crate::listing_worker::Command {
        identity: 24,
        job: crate::listing_worker::Job::Cancel,
        replies: replies.clone(),
    });
    assert!(lane.is_current(17));
    assert_eq!(lane.owner.generation(), source_generation);
    assert_ne!(lane.model_owner.generation(), model_generation);
    assert_eq!(lane.model_current.load(Ordering::Relaxed), 0);
    assert!(!session.closed());
    assert!(replies.take().is_none());
    assert!(session
        .record_measurement(
            0,
            &crate::test_helpers::measured_entry("/fixture/folder".into(), 12, 1, true, 1),
        )
        .is_ok());
    assert!(session.completed(0).unwrap());
    lane.cancel();
    assert!(
        session.closed(),
        "navigation still ends the source generation"
    );
    drop((lane, session));
    crate::owned_work::finish_retirements_for_test();
}

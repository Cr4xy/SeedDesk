use super::*;
use crate::app::Request;
use crate::test_helpers::{fixture_app, german_preferences, Directory};
use crate::worker::Event;

const MEGABYTE: u64 = 1_000_000;

struct Copying {
    app: App,
    identity: u64,
    began: Instant,
    _home: Directory,
}

impl Copying {
    #[track_caller]
    fn start(request: impl FnOnce(&Directory) -> Request) -> Self {
        let home = Directory::new("transfer-words");
        let mut app = fixture_app(&home.path);
        let began = Instant::now();
        app.set_control_clock_for_test(began);
        app.set_busy_owned(ui::owned("Copying {name}…", &[("name", "film.mkv")]));
        let request = request(&home);
        app.ask(request);
        let identity = app.pending_file_identity().expect("the copy was admitted");
        Self {
            app,
            identity,
            began,
            _home: home,
        }
    }

    fn copy() -> Self {
        Self::start(|home| Request::Copy {
            from: home.path.join("film.mkv"),
            into: home.path.clone(),
        })
    }

    #[track_caller]
    fn hear(&mut self, at: Duration, transfer: Transfer) {
        self.app.set_control_clock_for_test(self.began + at);
        assert!(self
            .app
            .file_operation_event(self.identity, Event::TransferProgress(transfer)));
    }

    fn line(&self) -> String {
        crate::paint::status_message(&self.app).text
    }
}

fn at(phase: TransferPhase, bytes: u64, verified: u64, bytes_total: Option<u64>) -> Transfer {
    Transfer {
        phase,
        bytes,
        verified,
        bytes_total,
        name: Some("film.mkv".into()),
    }
}

fn copied(bytes: u64) -> Transfer {
    at(TransferPhase::Copying, bytes, 0, Some(1000 * MEGABYTE))
}

#[test]
fn the_meter_follows_the_bytes_and_is_never_taken_away() {
    let mut copy = Copying::copy();
    copy.hear(Duration::ZERO, at(TransferPhase::Copying, 0, 0, None));
    assert_eq!(copy.app.busy_progress, None, "nothing is measured yet");
    assert_eq!(copy.line(), "Copying film.mkv… · film.mkv");

    copy.hear(Duration::from_millis(100), copied(250 * MEGABYTE));
    assert_eq!(copy.app.busy_progress, Some(25));
    assert!(!copy.app.spinning());
    assert_eq!(copy.line(), "Copying 250 MB of 1.0 GB · 25% · film.mkv");

    // A report that cannot say how much is left keeps what was known.
    copy.hear(
        Duration::from_millis(200),
        at(TransferPhase::Copying, 260 * MEGABYTE, 0, None),
    );
    assert_eq!(copy.app.busy_progress, Some(25));

    copy.hear(Duration::from_millis(300), copied(1000 * MEGABYTE));
    assert_eq!(copy.app.busy_progress, Some(100));
    assert!(copy.line().contains("waiting for filesystem confirmation"));
    // A source that grew never passes the end.
    copy.hear(Duration::from_millis(400), copied(1500 * MEGABYTE));
    assert_eq!(copy.app.busy_progress, Some(100));

    assert!(copy
        .app
        .file_operation_event(copy.identity, Event::Done(crate::app::Outcome::default())));
    assert_eq!(copy.app.busy_progress, None);
    assert_eq!(copy.app.transfer_entry(), None);
}

#[test]
fn a_move_says_whether_it_copies_or_checks_and_fills_one_meter_over_both() {
    let total = Some(400 * MEGABYTE);
    let mut moving = Copying::start(|home| Request::CrossVolumeMove {
        from: vec![home.path.join("film.mkv")],
        into: home.path.clone(),
    });
    moving.hear(
        Duration::ZERO,
        at(TransferPhase::CopyingToMove, 200 * MEGABYTE, 0, total),
    );
    assert_eq!(
        moving.line(),
        "Moving: copying 200 MB of 400 MB · 25% · film.mkv"
    );
    moving.hear(
        Duration::from_millis(100),
        at(
            TransferPhase::Verifying,
            400 * MEGABYTE,
            100 * MEGABYTE,
            total,
        ),
    );
    assert_eq!(
        moving.line(),
        "Moving: checking the copy, 100 MB of 400 MB · 62% · film.mkv"
    );
    crate::regional::with_preferences(&german_preferences(), || {
        moving.app.appearance_changed();
        assert_eq!(
            moving.line(),
            "Verschieben: Kopie wird geprüft, 100 MB von 400 MB · 62% · film.mkv"
        );
    });
}

#[test]
fn a_speed_is_smoothed_and_shown_only_while_it_means_something() {
    let mut copy = Copying::copy();
    copy.hear(Duration::ZERO, copied(0));
    copy.hear(Duration::from_millis(500), copied(25 * MEGABYTE));
    assert!(!copy.line().contains("/s"), "{}", copy.line());
    copy.hear(Duration::from_secs(1), copied(50 * MEGABYTE));
    assert_eq!(
        copy.line(),
        "Copying 50 MB of 1.0 GB · 50 MB/s · 5% · film.mkv"
    );
    // One stretch at four times the speed moves the number part of the way.
    copy.hear(Duration::from_secs(2), copied(250 * MEGABYTE));
    let speed = copy
        .app
        .transfer_shown
        .throughput
        .shown(copy.began + Duration::from_secs(2))
        .unwrap();
    assert!((100 * MEGABYTE..180 * MEGABYTE).contains(&speed), "{speed}");

    // A stick that flushes says nothing for a while: the old speed goes.
    let quiet = copy.began + Duration::from_secs(5);
    assert_eq!(
        copy.app.status_wait(copy.began + Duration::from_secs(2)),
        Some(Duration::from_secs(3))
    );
    assert!(copy.app.expire_status_controls(quiet));
    assert_eq!(copy.line(), "Copying 250 MB of 1.0 GB · 25% · film.mkv");
    assert!(!copy.app.expire_status_controls(quiet));
}

#[test]
fn stopping_keeps_its_own_words_over_late_reports() {
    let mut copy = Copying::copy();
    copy.hear(Duration::ZERO, copied(250 * MEGABYTE));
    copy.app.transfer_active = true;
    assert!(copy.app.cancel_file_operation());
    let line = copy.line();
    copy.hear(Duration::from_secs(1), copied(500 * MEGABYTE));
    assert_eq!(copy.line(), line);
}

#[test]
fn the_worker_measures_every_item_before_the_first_is_copied() {
    let home = Directory::new("transfer-total");
    home.write("one", [1; 3000]);
    std::fs::create_dir_all(home.path.join("folder")).unwrap();
    home.write("folder/two", [2; 5000]);
    std::fs::create_dir_all(home.path.join("into")).unwrap();
    let events = crate::test_helpers::run_worker_requests([Request::CopyMany {
        from: vec![home.path.join("one"), home.path.join("folder")],
        into: home.path.join("into"),
    }]);
    let transfers: Vec<&Transfer> = events
        .iter()
        .filter_map(|event| match event {
            Event::TransferProgress(transfer) => Some(transfer),
            _ => None,
        })
        .collect();
    let first = transfers
        .iter()
        .find(|transfer| transfer.bytes_total.is_some())
        .expect("the whole copy was measured");
    assert_eq!(first.bytes_total, Some(8000));
    assert_eq!(first.phase, TransferPhase::Copying);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Progress { .. })),
        "the bytes say how far it is, not the count of items"
    );
    assert!(matches!(events.last(), Some(Event::Done(outcome)) if !outcome.failed));
    assert_eq!(
        std::fs::read(home.path.join("into/folder/two")).unwrap(),
        [2; 5000]
    );
}

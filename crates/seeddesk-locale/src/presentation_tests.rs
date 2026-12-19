use super::*;
use crate::{FirstWeekday, HourCycle, Language, Region};

/// Leaf-crate test baseline instant (`seeddesk-locale` does not depend on
/// `seeddesk-core::clock`).
#[allow(clippy::disallowed_methods)]
fn baseline_instant() -> Instant {
    Instant::now()
}

#[test]
fn initial_read_is_due_without_inline_service_work_and_never_duplicates_a_pending_read() {
    use std::cell::Cell;
    let now = baseline_instant();
    let starts = Cell::new(0);
    let mut state = ReadState::<Option<Preferences>>::new(now, Some(READ_PERIOD));
    assert_eq!(starts.get(), 0);
    assert_eq!(state.wait(now), Some(Duration::ZERO));
    let start = || {
        starts.set(starts.get() + 1);
        Some(Some(Preferences::default()))
    };
    assert!(!state.poll(
        now,
        |_| false,
        |value| value,
        start,
        |_| panic!("no completion")
    ));
    for seconds in [0, 1, 2, 100] {
        assert!(!state.poll(
            now + Duration::from_secs(seconds),
            |_| false,
            |value| value,
            || panic!("only one outstanding read"),
            |_| panic!("pending")
        ));
    }
    assert_eq!(state.wait(now), Some(Duration::from_millis(100)));
    let delivered = RefCell::new(None);
    let completed = now + Duration::from_secs(100);
    assert!(state.poll(
        completed,
        |_| true,
        |value| value,
        || panic!("completion starts no read"),
        |value| {
            *delivered.borrow_mut() = value;
            true
        }
    ));
    assert_eq!(*delivered.borrow(), Some(Preferences::default()));
    assert_eq!(state.wait(completed), Some(Duration::from_secs(2)));
    assert!(!state.poll(
        completed + Duration::from_secs(1),
        |_| false,
        |value| value,
        || panic!("not due"),
        |_| panic!("no result")
    ));
    // A spawn failure is bounded by the same interval and loses no snapshot.
    assert!(!state.poll(
        completed + Duration::from_secs(2),
        |_| false,
        |value| value,
        || None,
        |_| panic!("failed spawn")
    ));
    assert_eq!(*delivered.borrow(), Some(Preferences::default()));
    assert_eq!(
        state.wait(completed + Duration::from_secs(2)),
        Some(Duration::from_secs(2))
    );
}
#[test]
fn a_session_reading_on_request_reads_once_and_then_only_when_asked() {
    let now = baseline_instant();
    let mut state = ReadState::<Option<Preferences>>::new(now, None);
    assert_eq!(
        state.wait(now),
        Some(Duration::ZERO),
        "the first read is due"
    );
    assert!(!state.poll(
        now,
        |_| false,
        |value| value,
        || Some(Some(Preferences::default())),
        |_| panic!("no completion")
    ));
    // Asked again while the first read runs: that read cannot have seen
    // what changed, so another follows it.
    state.next = Some(now);
    let done = now + Duration::from_millis(5);
    assert!(state.poll(done, |_| true, |value| value, || Some(None), |_| true));
    assert_eq!(
        state.wait(done),
        Some(Duration::from_millis(100)),
        "reading again"
    );
    assert!(state.poll(
        done,
        |_| true,
        |value| value,
        || panic!("one read at a time"),
        |_| true
    ));
    assert_eq!(state.wait(done), None, "nothing more until asked");
    for seconds in [2, 60, 3600] {
        assert!(!state.poll(
            done + Duration::from_secs(seconds),
            |_| false,
            |value| value,
            || panic!("no read was asked for"),
            |_| panic!("no result")
        ));
    }
    assert_eq!(state.wait(done + Duration::from_secs(3600)), None);
}
#[test]
fn failed_unchanged_and_discarded_reads_leave_the_local_snapshot_alone() {
    let now = baseline_instant();
    let p = Preferences {
        region: Some(Region::Germany),
        ..Preferences::default()
    };
    let current = RefCell::new(Some(p.clone()));
    for result in [None, Some(p.clone())] {
        let mut state = ReadState {
            next: Some(now),
            period: Some(READ_PERIOD),
            worker: Some(result),
        };
        assert!(!state.poll(
            now,
            |_| true,
            |value| value,
            || panic!("not due"),
            |value| {
                if value.is_none() || *current.borrow() == value {
                    false
                } else {
                    *current.borrow_mut() = value;
                    true
                }
            }
        ));
        assert_eq!(*current.borrow(), Some(p.clone()));
        assert_eq!(state.wait(now), Some(Duration::from_secs(2)));
    }
    let state = ReadState {
        next: Some(now),
        period: Some(READ_PERIOD),
        worker: Some(Some(Preferences::default())),
    };
    drop(state);
    assert_eq!(
        *current.borrow(),
        Some(p),
        "closing discards an unread completion"
    );
}
#[test]
fn launch_snapshot_is_complete_bounded_and_seeded_only_once() {
    let mut p = Preferences {
        region: Some(Region::Germany),
        hour_cycle: Some(HourCycle::Twelve),
        first_weekday: Some(FirstWeekday::Saturday),
        show_seconds: Some(false),
        show_date: Some(true),
        show_weekday: Some(true),
        show_week_numbers: Some(false),
        ..Preferences::default()
    };
    let bytes = |p: &Preferences| {
        serde_json::to_vec(&crate::Reply::Preferences {
            version: 1,
            preferences: p.clone(),
        })
        .unwrap()
    };
    assert_eq!(launch_preferences(Some(&bytes(&p))), Some(p.clone()));
    assert_eq!(
        launch_preferences(Some(&bytes(&Preferences::default()))),
        Some(Preferences::default())
    );
    assert_eq!(launch_preferences(None), None);
    assert_eq!(launch_preferences(Some(b"bad")), None);
    assert_eq!(launch_preferences(Some(&vec![b' '; 4097])), None);
    let initial = bytes(&p);
    let state = LazyLock::new(|| RefCell::new(launch_preferences(Some(&initial))));
    assert_eq!(*state.borrow(), Some(p.clone()));
    p.hour_cycle = Some(HourCycle::TwentyFour);
    *state.borrow_mut() = Some(p.clone());
    LazyLock::force(&state);
    assert_eq!(
        *state.borrow(),
        Some(p),
        "constructing another session cannot reseed an existing cache"
    );
}
#[test]
fn unavailable_or_foreign_locale_replies_do_not_replace_a_snapshot() {
    let p = Preferences {
        region: Some(Region::Germany),
        ..Preferences::default()
    };
    let answer = serde_json::to_vec(&crate::Reply::Preferences {
        version: 1,
        preferences: p.clone(),
    })
    .unwrap();
    assert_eq!(decode_preferences(&answer), Some(p.clone()));
    let answer = serde_json::to_vec(&crate::Reply::Preferences {
        version: 2,
        preferences: p,
    })
    .unwrap();
    assert_eq!(decode_preferences(&answer), None);
    assert_eq!(
        decode_preferences(br#"{"result":"unavailable","version":1,"reason":"offline"}"#),
        None
    );
    assert_eq!(decode_preferences(b"invalid"), None);
}

#[test]
fn thread_local_contexts_are_nested_isolated_and_restored_after_unwind() {
    let baseline = preferences();
    let german = Preferences {
        language: Language::German,
        ..Preferences::default()
    };
    let english = Preferences::default();
    with_preferences(&german, || {
        assert!(preferences_available());
        assert_eq!(preferences(), german);
        let result = std::panic::catch_unwind(|| {
            with_preferences(&english, || {
                assert_eq!(preferences(), english);
                panic!("unwind formatting context");
            })
        });
        assert!(result.is_err());
        assert_eq!(preferences(), german);
        let baseline = baseline.clone();
        std::thread::spawn(move || {
            assert_eq!(
                preferences(),
                baseline,
                "another thread sees only the process snapshot"
            );
        })
        .join()
        .unwrap();
        assert_eq!(preferences(), german);
    });
    assert_eq!(preferences(), baseline);
}

#[test]
fn snapshot_changes_are_reported_once_and_failed_reads_preserve_it() {
    let current = RwLock::new(None);
    let english = Preferences::default();
    assert!(apply_to(&current, english.clone()));
    assert!(!apply_to(&current, english));
    let german = Preferences {
        language: Language::German,
        ..Preferences::default()
    };
    assert!(apply_to(&current, german.clone()));
    assert_eq!(*current.read().unwrap(), Some(german));
}

#[test]
fn session_construction_and_cached_reads_never_call_transport_and_drop_joins() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let called = Arc::new(AtomicBool::new(false));
    let worker_called = Arc::clone(&called);
    let caller = std::thread::current().id();
    let now = baseline_instant();
    let baseline = preferences();
    let mut session = Session::new(now, move || {
        assert_ne!(std::thread::current().id(), caller);
        worker_called.store(true, Ordering::SeqCst);
        Some(Preferences {
            language: Language::German,
            ..Preferences::default()
        })
    });
    assert!(!called.load(Ordering::SeqCst));
    for _ in 0..10 {
        assert_eq!(preferences(), baseline);
    }
    assert!(!called.load(Ordering::SeqCst));
    assert!(!session.poll(now));
    assert!(session.state.worker.is_some());
    drop(session);
    assert!(called.load(Ordering::SeqCst), "shutdown joined the worker");
    assert_eq!(
        preferences(),
        baseline,
        "shutdown discarded its unread completion"
    );
}

#[test]
fn a_read_asked_for_while_the_last_reader_is_still_leaving_starts_at_once() {
    use std::sync::atomic::AtomicUsize;
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reads);
    // The first reader stays inside its wake-up until released, so its
    // thread has answered but has not yet ended when the next read is asked
    // for: the moment a publication can arrive in.
    let (woke, woken) = mpsc::channel::<()>();
    let (release, released) = mpsc::channel::<()>();
    let released = std::sync::Mutex::new(Some(released));
    let mut session = Session::on_request(
        baseline_instant(),
        move || {
            counted.fetch_add(1, Ordering::SeqCst);
            None
        },
        Arc::new(move || {
            let _ = woke.send(());
            if let Some(released) = released.lock().unwrap().take() {
                let _ = released.recv();
            }
        }),
    );
    // Declared after session so a test panic drops release first, unblocking the reader before
    // Session::drop joins.
    let release = release;
    session.poll(baseline_instant());
    woken.recv().expect("the first read finished");
    session.poll(baseline_instant());
    assert!(
        session.state.worker.is_none(),
        "the first read was taken in"
    );
    assert_eq!(session.retired.len(), 1, "its thread has not ended yet");

    session.request(baseline_instant());
    session.poll(baseline_instant());
    assert!(
        session.state.worker.is_some(),
        "the asked-for read started without waiting for the last thread"
    );
    assert_eq!(session.next_wait(baseline_instant()), None);
    woken.recv().expect("the second read finished");
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    release.send(()).unwrap();
    drop(session);
}

#[test]
fn every_session_owner_observes_changes_by_other_sessions_once() {
    let english = Some(Preferences::default());
    let german = Some(Preferences {
        language: Language::German,
        ..Preferences::default()
    });
    let mut window = english.clone();
    let mut background = english.clone();
    assert!(!observe(&mut window, english));
    assert!(observe(&mut background, german.clone()));
    assert!(observe(&mut window, german.clone()));
    assert!(!observe(&mut window, german.clone()));
    assert!(!observe(&mut background, german));
}

#[test]
fn a_completion_notification_follows_publication_and_pending_work_has_no_poll_deadline() {
    use std::sync::{mpsc, Mutex};
    let now = baseline_instant();
    let (release, held) = mpsc::sync_channel(1);
    let held = Mutex::new(held);
    let (notify, notified) = mpsc::sync_channel(1);
    let mut session = Session::notifying(
        now,
        move || {
            held.lock().unwrap().recv().unwrap();
            None
        },
        Arc::new(move || {
            notify.send(()).unwrap();
        }),
    );
    session.poll(now);
    assert_eq!(session.wait(now), Duration::MAX);
    release.send(()).unwrap();
    // Synchronization, not elapsed time, establishes completion.
    notified.recv().unwrap();
    session.poll(now);
    assert_eq!(session.wait(now), Duration::from_secs(2));
    drop(session);
}
#[test]
fn chinese_character_forms_follow_the_scoped_preferences_without_copying_them() {
    let japanese = Preferences {
        chinese_characters: crate::ChineseCharacters::Japanese,
        ..Preferences::default()
    };
    with_preferences(&japanese, || {
        assert_eq!(chinese_characters(), crate::ChineseCharacters::Japanese);
        with_preferences(&Preferences::default(), || {
            assert_eq!(chinese_characters(), crate::ChineseCharacters::Simplified);
        });
        assert_eq!(chinese_characters(), crate::ChineseCharacters::Japanese);
    });
}

#[test]
fn the_layout_direction_follows_the_language_unless_a_scope_names_one() {
    use crate::LayoutDirection::{LeftToRight, RightToLeft};
    for language in Language::ALL {
        let preferences = Preferences {
            language,
            ..Preferences::default()
        };
        assert_eq!(
            with_preferences(&preferences, layout_direction),
            language.layout_direction()
        );
    }
    assert_eq!(layout_direction(), LeftToRight);
    let inner = with_layout_direction(RightToLeft, || {
        assert_eq!(layout_direction(), RightToLeft);
        let nested = with_layout_direction(LeftToRight, layout_direction);
        (nested, layout_direction())
    });
    assert_eq!(inner, (LeftToRight, RightToLeft));
    assert_eq!(layout_direction(), LeftToRight);
    let unwound = std::panic::catch_unwind(|| {
        with_layout_direction(RightToLeft, || panic!("the body unwinds"))
    });
    assert!(unwound.is_err());
    assert_eq!(
        layout_direction(),
        LeftToRight,
        "an unwound scope is restored"
    );
}

use super::*;

/// Identifiers of one width, so every test event's line is the same size.
const FIRST_EVENT: u64 = 1_000_000;

fn test_event(event_id: u64, timestamp_unix_ms: u64) -> ManagerEvent {
    ManagerEvent {
        event_id,
        timestamp_unix_ms,
        kind: ManagerEventKind::CanonicalObserved {
            branch: "main".to_owned(),
            oid: "a".repeat(40),
            clean: true,
        },
    }
}

fn record(history: &mut EventHistory, event: &ManagerEvent) {
    history.push(RecordedEvent::encode(event).unwrap(), &event.kind);
}

fn retained_ids(history: &EventHistory) -> Vec<u64> {
    history.iter().map(|event| event.event_id).collect()
}

fn inode(path: &Path) -> u64 {
    fs::metadata(path).unwrap().ino()
}

#[test]
fn events_of_any_age_survive_recording_and_a_restart() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join(EVENT_FILE_NAME);
    let year = 365 * 24 * 60 * 60 * 1000;
    let now = unix_millis();
    let mut history = EventHistory::default();
    // From the first moment of the Unix clock to now, with a quiet year
    // between each: nothing here is recent enough for the seventy-five
    // minutes that used to be all a restarted manager kept.
    for (event_id, timestamp_unix_ms) in [(1, 0), (2, year), (3, 2 * year), (4, now)] {
        record(&mut history, &test_event(event_id, timestamp_unix_ms));
        history.persist_newest(&path).unwrap();
    }
    assert_eq!(retained_ids(&history), [1, 2, 3, 4]);

    let reloaded = EventHistory::load(&path).unwrap();
    assert_eq!(retained_ids(&reloaded), [1, 2, 3, 4]);
    assert_eq!(reloaded.oldest_id(), Some(1));
}

#[test]
fn how_many_events_are_retained_is_limited_by_their_bytes_alone() {
    let mut history = EventHistory::default();
    // Far more than the 4,096 events the history once stopped at, and far
    // less than its bytes.
    for event_id in 1..=10_000 {
        record(&mut history, &test_event(event_id, 1));
    }
    assert_eq!(history.len(), 10_000);
    assert!(history.retained_bytes() < MAX_RETAINED_EVENT_BYTES);
}

#[test]
fn the_oldest_events_leave_only_when_newer_ones_need_their_bytes() {
    let budget = 8 * 1024;
    let mut history = EventHistory::new(budget, 0);
    let mut event_id = FIRST_EVENT;
    while history.len() == usize::try_from(event_id - FIRST_EVENT).unwrap() {
        event_id += 1;
        record(&mut history, &test_event(event_id, 1));
    }
    // The first event that did not fit let exactly the oldest ones go.
    let retained = retained_ids(&history);
    assert!(
        history.retained_bytes() <= budget,
        "{}",
        history.retained_bytes()
    );
    assert_eq!(retained.last(), Some(&event_id));
    assert!(retained.first() > Some(&(FIRST_EVENT + 1)));
    assert!(retained.windows(2).all(|pair| pair[1] == pair[0] + 1));

    let before = retained.len();
    for next in event_id + 1..=event_id + 100 {
        record(&mut history, &test_event(next, 1));
    }
    assert!(history.retained_bytes() <= budget);
    assert_eq!(history.len(), before, "equal events take equal room");
    assert_eq!(history.newest_id(), Some(event_id + 100));
}

#[test]
fn recording_appends_one_line_and_rewrites_the_log_only_past_its_slack() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join(EVENT_FILE_NAME);
    let slack = 2 * 1024;
    let mut history = EventHistory::new(4 * 1024, slack);
    let line_bytes = u64::try_from(
        RecordedEvent::encode(&test_event(FIRST_EVENT, 1))
            .unwrap()
            .line
            .len(),
    )
    .unwrap()
        + 1;

    record(&mut history, &test_event(FIRST_EVENT, 1));
    history.persist_newest(&path).unwrap();
    let mut log = inode(&path);
    let mut rewrites = 0;
    let mut appended = 0;
    for event_id in FIRST_EVENT + 1..=FIRST_EVENT + 400 {
        record(&mut history, &test_event(event_id, 1));
        history.persist_newest(&path).unwrap();
        appended += line_bytes;
        let written = fs::metadata(&path).unwrap().len();
        let retained = u64::try_from(history.len()).unwrap() * line_bytes;
        assert!(
            written <= retained + slack,
            "the log holds {written} bytes for {retained} retained"
        );
        if inode(&path) != log {
            log = inode(&path);
            rewrites += 1;
        }
    }
    // Every other write appended: one rewrite per slack's worth of lines the
    // history let go, however long it ran.
    assert!(rewrites >= 2, "{rewrites}");
    assert!(
        rewrites <= appended / slack + 1,
        "{rewrites} for {appended}"
    );

    // The log holds every retained event after whatever it has not yet
    // rewritten away.
    let reloaded = retained_ids(&EventHistory::load(&path).unwrap());
    assert!(reloaded.ends_with(&retained_ids(&history)), "{reloaded:?}");
}

#[test]
fn a_torn_final_append_is_dropped_and_the_next_write_replaces_it() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join(EVENT_FILE_NAME);
    let mut written = Vec::new();
    for event_id in 1..=3 {
        written.extend_from_slice(
            serde_json::to_string(&test_event(event_id, 1))
                .unwrap()
                .as_bytes(),
        );
        written.push(b'\n');
    }
    let torn = serde_json::to_string(&test_event(4, 1)).unwrap();
    written.extend_from_slice(&torn.as_bytes()[..torn.len() / 2]);
    seeddesk_atomic_file::write(&path, &written).unwrap();

    let mut history = EventHistory::load(&path).unwrap();
    assert_eq!(retained_ids(&history), [1, 2, 3]);

    record(&mut history, &test_event(5, 1));
    history.persist_newest(&path).unwrap();
    let log = fs::read_to_string(&path).unwrap();
    assert!(log.ends_with('\n'));
    let lines = log
        .lines()
        .map(|line| serde_json::from_str::<ManagerEvent>(line).unwrap().event_id)
        .collect::<Vec<_>>();
    assert_eq!(lines, [1, 2, 3, 5]);
}

#[test]
fn a_subscriber_is_sent_what_encoding_the_event_response_produces() {
    let events = [
        test_event(1, 2),
        ManagerEvent {
            event_id: 7,
            timestamp_unix_ms: 8,
            kind: ManagerEventKind::Diagnostic {
                message: "quoted \"text\", a tab\t and ünïcödé\n".to_owned(),
            },
        },
        ManagerEvent {
            event_id: 9,
            timestamp_unix_ms: 10,
            kind: ManagerEventKind::PhaseChanged {
                from: Box::new(ManagerPhase::Idle),
                to: Box::new(ManagerPhase::InspectingCanonical),
            },
        },
    ];
    for event in events {
        let mut sent = Vec::new();
        RecordedEvent::encode(&event)
            .unwrap()
            .write_response(&mut sent)
            .unwrap();
        let mut expected = serde_json::to_vec(&ManagerResponse::Event { event }).unwrap();
        expected.push(b'\n');
        assert_eq!(
            String::from_utf8(sent).unwrap(),
            String::from_utf8(expected).unwrap()
        );
    }
}

#[test]
fn a_subscriber_resumes_after_the_last_event_it_was_sent() {
    let mut history = EventHistory::default();
    for event_id in [3, 4, 9, 12] {
        record(&mut history, &test_event(event_id, 1));
    }
    let after = |cursor| {
        history
            .after(cursor)
            .iter()
            .map(|record| record.event_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(after(0), [3, 4, 9, 12]);
    assert_eq!(after(4), [9, 12]);
    assert_eq!(after(5), [9, 12]);
    assert_eq!(after(12), Vec::<u64>::new());
    assert!(history.has_after(11));
    assert!(!history.has_after(12));
}

#[test]
fn a_restated_wait_is_recognised_however_long_ago_the_phase_began() {
    let mut history = EventHistory::new(4 * 1024, 0);
    let waiting = |event_id, reason: &str| ManagerEvent {
        event_id,
        timestamp_unix_ms: 1,
        kind: ManagerEventKind::Waiting {
            reason: reason.to_owned(),
        },
    };
    record(
        &mut history,
        &ManagerEvent {
            event_id: 1,
            timestamp_unix_ms: 1,
            kind: ManagerEventKind::PhaseChanged {
                from: Box::new(ManagerPhase::Idle),
                to: Box::new(ManagerPhase::InspectingCanonical),
            },
        },
    );
    record(&mut history, &waiting(2, "canonical is dirty"));
    // A long wait observes canonical again and again. The history lets the
    // phase change and the diagnosis go long before the wait ends, and the
    // wait is still the one the manager already described.
    for event_id in 3..=500 {
        record(&mut history, &test_event(event_id, 1));
    }
    assert!(history.oldest_id() > Some(2));
    assert_eq!(history.waiting_reason(), Some("canonical is dirty"));

    record(
        &mut history,
        &ManagerEvent {
            event_id: 501,
            timestamp_unix_ms: 1,
            kind: ManagerEventKind::PhaseChanged {
                from: Box::new(ManagerPhase::InspectingCanonical),
                to: Box::new(ManagerPhase::Idle),
            },
        },
    );
    assert_eq!(history.waiting_reason(), None);
}

/// What a manager recorded about repair agents it ran itself is let go when
/// a later manager loads the history, and everything else stays. A line no
/// manager wrote still refuses the load.
#[test]
fn a_restarted_manager_lets_go_of_what_its_own_repair_agents_did() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join(EVENT_FILE_NAME);
    let kept = serde_json::to_string(&test_event(1, 10)).unwrap();
    let agent_started = serde_json::json!({
        "event_id": 2,
        "timestamp_unix_ms": 20,
        "kind": {
            "event": "repair_agent_started",
            "operation_id": "repair-1",
            "backend": "codex",
            "model": "codex-sol",
            "attempt": 1,
            "output_path": "/state/repair.log",
        },
    })
    .to_string();
    let retired_phase = serde_json::json!({
        "event_id": 3,
        "timestamp_unix_ms": 30,
        "kind": {
            "event": "phase_changed",
            "from": {"phase": "idle"},
            "to": {
                "phase": "awaiting_conflict_repair",
                "operation_id": "repair-1",
                "operation": "validation_failure",
                "proposal_id": null,
                "worktree": "/scratch",
                "instructions": "repair it",
            },
        },
    })
    .to_string();
    let later = serde_json::to_string(&test_event(4, 40)).unwrap();
    seeddesk_atomic_file::write(
        &path,
        format!("{kept}\n{agent_started}\n{retired_phase}\n{later}\n"),
    )
    .unwrap();

    let history = EventHistory::load(&path).unwrap();
    assert_eq!(retained_ids(&history), [1, 4]);

    seeddesk_atomic_file::write(&path, format!("{kept}\n{{\"event_id\":5}}\n")).unwrap();
    assert!(EventHistory::load(&path).is_err());
}

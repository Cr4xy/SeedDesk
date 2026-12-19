use super::*;

#[test]
fn resting_and_looking_for_work_are_one_entry_rather_than_a_row_a_glance() {
    let mut model = MergeManagerModel::default();
    for (event_id, phase) in [
        (1, ManagerPhase::Idle),
        (2, ManagerPhase::InspectingCanonical),
        (3, ManagerPhase::Idle),
    ] {
        model.apply_event(&test_phase_change(
            event_id,
            1_725_000_000_000 + event_id * 10,
            phase,
        ));
    }
    model.apply_event(&ManagerEvent {
        event_id: 4,
        timestamp_unix_ms: 1_725_000_000_100,
        kind: ManagerEventKind::CanonicalObserved {
            branch: "main".to_owned(),
            oid: "a".repeat(40),
            clean: true,
        },
    });
    let entries = model.entries();
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Watching for work"]
    );
    assert!(entries[0]
        .latest_line()
        .is_some_and(|line| line.contains("Canonical main")));

    model.apply_event(&test_phase_change(
        5,
        1_725_000_000_200,
        test_working_phase(),
    ));
    model.apply_event(&test_phase_change(6, 1_725_000_000_300, ManagerPhase::Idle));
    assert_eq!(
        model
            .entries()
            .iter()
            .map(|entry| entry.title.as_str())
            .collect::<Vec<_>>(),
        vec![
            "Watching for work",
            "Building and testing",
            "Watching for work"
        ],
        "newest first, and the repair keeps its own row between the two rests"
    );
}

#[test]
fn a_replayed_activity_window_repeats_no_line_the_view_already_holds() {
    let mut model = MergeManagerModel::default();
    model.apply_activity(&test_activity_stream("stream-1", 1, &["one", "two"]));
    // Exactly what a reconnected subscription replays: the manager's whole
    // retained window, most of which this window already has.
    model.apply_activity(&test_activity_stream(
        "stream-1",
        1,
        &["one", "two", "three"],
    ));
    assert_eq!(
        test_child_lines(&model, "stream-1"),
        vec!["one".to_owned(), "two".to_owned(), "three".to_owned()]
    );
    assert_eq!(model.entries[0].lines, 3, "each line is counted once");

    // The next child starts its own numbering, and what the last one said
    // stays readable where it happened.
    model.apply_activity(&test_activity_stream("stream-2", 1, &["next child"]));
    assert_eq!(
        test_child_lines(&model, "stream-1"),
        vec!["one".to_owned(), "two".to_owned(), "three".to_owned()],
        "a new child never drops what the previous one said"
    );
    assert_eq!(
        test_child_lines(&model, "stream-2"),
        vec!["next child".to_owned()]
    );

    let flood = (0..MANAGER_CHILD_LINE_LIMIT + 10)
        .map(|index| format!("line {index}"))
        .collect::<Vec<_>>();
    model.apply_activity(&test_activity_stream(
        "stream-3",
        1,
        &flood.iter().map(String::as_str).collect::<Vec<_>>(),
    ));
    let held = test_child_lines(&model, "stream-3");
    assert_eq!(
        held.len(),
        MANAGER_ACTIVITY_LINES_PER_FEED,
        "one corrupt feed cannot exceed the UI-turn processing bound"
    );
    assert_eq!(
        held.last().cloned(),
        Some(format!("line {}", flood.len() - 1)),
        "the newest lines are the ones kept"
    );
}

fn test_child_lines(model: &MergeManagerModel, stream_id: &str) -> Vec<String> {
    model
        .entries
        .iter()
        .find_map(|entry| entry.child(stream_id))
        .map(|child| child.lines.iter().map(|(_, text)| text.clone()).collect())
        .unwrap_or_default()
}

#[test]
fn manager_detail_streaming_has_one_global_line_byte_and_structure_budget() {
    let mut detail = ManagerDetailBuilder::new().unwrap();
    let oversized = "x".repeat(MANAGER_DETAIL_LINE_BYTES * 2);
    for _ in 0..MANAGER_DETAIL_LINE_LIMIT * 3 {
        detail.push(&oversized).unwrap();
    }
    let lines = detail.finish().unwrap();
    assert!(lines.len() <= MANAGER_DETAIL_LINE_LIMIT);
    assert!(lines.iter().map(String::len).sum::<usize>() <= MANAGER_DETAIL_RETAINED_BYTES);
    assert!(lines
        .iter()
        .all(|line| line.len() <= MANAGER_DETAIL_LINE_BYTES));
    assert!(lines[0].contains("not retained"));
    assert!(lines.capacity() <= MANAGER_DETAIL_LINE_LIMIT);
}

/// A window that connects while a child runs is sent that child before
/// the history naming the phase it belongs to.
#[test]
fn a_child_met_before_the_phase_naming_it_stays_one_entry() {
    let mut model = MergeManagerModel::default();
    model.apply_activity(&test_activity_stream(
        "stream-1",
        1,
        &["Bash: cargo test scene"],
    ));
    assert_eq!(
        model.entries().len(),
        1,
        "the running child names an entry of its own until the history arrives"
    );

    model.apply_event(&test_phase_change(1, 1_724_999_000_000, ManagerPhase::Idle));
    model.apply_event(&test_phase_change(
        2,
        1_724_999_900_000,
        test_working_phase(),
    ));

    let entries = model.entries();
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Building and testing", "Watching for work"],
        "the phase claims the child's entry instead of adding a second row for it"
    );
    assert_eq!(
        entries[0].timestamp_unix_ms, 1_724_999_900_000,
        "and the work began when the manager said it did"
    );
    assert!(entries[0].running);
    model.apply_activity(&test_activity_stream("stream-1", 2, &["→ 1 test failed"]));
    assert_eq!(
        model.entries()[0].latest_line(),
        Some("→ 1 test failed"),
        "and what the child says next still joins it"
    );
}

fn test_titles(model: &MergeManagerModel) -> Vec<&str> {
    model
        .entries()
        .into_iter()
        .map(|entry| entry.title.as_str())
        .collect()
}

fn test_landing(event_id: u64, timestamp_unix_ms: u64) -> ManagerEvent {
    ManagerEvent {
        event_id,
        timestamp_unix_ms,
        kind: ManagerEventKind::Landed {
            oid: format!("{event_id:040}"),
        },
    }
}

/// A milestone large enough that a few dozen fill the list's whole budget.
fn test_bulky_milestone(event_id: u64, timestamp_unix_ms: u64) -> ManagerEvent {
    ManagerEvent {
        event_id,
        timestamp_unix_ms,
        kind: ManagerEventKind::PauseRequested {
            reason: format!(
                "bulk {event_id}:{}",
                "x".repeat(MANAGER_NOTE_RETAINED_BYTES)
            ),
        },
    }
}

#[test]
fn nothing_the_manager_did_is_dropped_for_its_age() {
    let hour = 60 * 60 * 1000;
    let year = 365 * 24 * hour;
    let mut model = MergeManagerModel::default();
    model.apply_event(&test_phase_change(1, 1_000, ManagerPhase::Idle));
    model.apply_event(&test_landing(2, 2_000));
    model.apply_event(&test_phase_change(3, 3_000, test_working_phase()));
    model.apply_event(&ManagerEvent {
        event_id: 4,
        timestamp_unix_ms: 3_000 + 5 * hour,
        kind: ManagerEventKind::Diagnostic {
            message: "the repair is still going".to_owned(),
        },
    });
    assert_eq!(
        test_titles(&model),
        [
            "Building and testing",
            "Landed 0000000000",
            "Watching for work"
        ]
    );

    model.apply_event(&test_phase_change(5, 3_000 + year, ManagerPhase::Idle));
    assert_eq!(
        test_titles(&model),
        [
            "Watching for work",
            "Building and testing",
            "Landed 0000000000",
            "Watching for work"
        ]
    );
    assert_eq!(model.entries()[1].lines, 1);
}

#[test]
fn how_many_entries_are_kept_is_limited_by_their_bytes_alone() {
    let mut model = MergeManagerModel::default();
    // Well past the four hundred entries the list once stopped at.
    for event_id in 1..=2_000 {
        model.apply_event(&test_landing(event_id, event_id));
    }
    assert_eq!(model.entries.len(), 2_000);
    assert!(model.retained_bytes() <= MANAGER_MODEL_RETAINED_BYTES);
    assert_eq!(
        model.entries()[1_999].kind,
        ManagerEntryKind::Milestone { event_id: 1 }
    );
}

/// A window that connects mid-run meets the running child first and the
/// history before it afterwards. What leaves when the bytes run out is what
/// began longest ago, never what merely arrived first.
#[test]
fn the_entry_that_began_longest_ago_leaves_first_whatever_order_it_arrived_in() {
    let mut model = MergeManagerModel::default();
    let mut running = test_activity_stream("stream-now", 1, &["cargo test scene"]);
    running.started_unix_ms = 1_000_000;
    model.apply_activity(&running);
    for (event_id, timestamp_unix_ms) in [(1, 10), (2, 20), (3, 30)] {
        model.apply_event(&test_bulky_milestone(event_id, timestamp_unix_ms));
    }
    let mut event_id = 3;
    while model
        .entries
        .iter()
        .any(|entry| entry.timestamp_unix_ms == 10)
    {
        event_id += 1;
        model.apply_event(&test_bulky_milestone(event_id, 500_000 + event_id));
    }
    assert!(
        model
            .entries
            .iter()
            .any(|entry| entry.timestamp_unix_ms == 20),
        "only the oldest left while one entry's room was needed"
    );
    assert!(
        model
            .entries()
            .iter()
            .any(|entry| entry.child("stream-now").is_some()),
        "the running work arrived first and stays"
    );
    assert!(model.retained_bytes() <= MANAGER_MODEL_RETAINED_BYTES);

    let newest_first = model
        .entries()
        .iter()
        .map(|entry| entry.timestamp_unix_ms)
        .collect::<Vec<_>>();
    assert!(newest_first.windows(2).all(|pair| pair[0] >= pair[1]));
    assert_eq!(newest_first.first(), Some(&1_000_000));
}

#[test]
fn entries_of_one_millisecond_are_listed_in_the_order_they_were_recorded() {
    let mut model = MergeManagerModel::default();
    for (event_id, timestamp_unix_ms) in [(1, 5), (2, 7), (3, 7), (4, 7), (5, 9), (6, 5)] {
        model.apply_event(&test_landing(event_id, timestamp_unix_ms));
    }
    let listed = model
        .entries()
        .iter()
        .map(|entry| match entry.kind {
            ManagerEntryKind::Milestone { event_id } => event_id,
            ManagerEntryKind::Episode => 0,
        })
        .collect::<Vec<_>>();
    assert_eq!(listed, [5, 2, 3, 4, 1, 6]);
}

/// What the list retains is kept up to date as entries change rather than
/// measured again for every event, and it must never drift from what a
/// fresh measurement finds.
#[test]
fn the_bytes_kept_for_the_list_always_equal_a_fresh_measurement() {
    let mut model = MergeManagerModel::default();
    let check = |model: &MergeManagerModel, step: &str| {
        assert_eq!(
            model.kept_entry_bytes(),
            model.measured_entry_bytes(),
            "{step}"
        );
    };
    model.apply_snapshot(&test_manager_snapshot(ManagerPhase::Idle));
    let mut child = test_activity_stream("stream-1", 1, &["compiling", "testing"]);
    child.started_unix_ms = 5_000;
    model.apply_activity(&child);
    check(&model, "a child met before its phase");
    model.apply_event(&test_phase_change(1, 4_000, ManagerPhase::Idle));
    model.apply_event(&test_phase_change(2, 4_500, test_working_phase()));
    check(
        &model,
        "the phase that claims it moves its beginning earlier",
    );
    model.apply_activity(&test_activity_stream("stream-1", 3, &["more", "output"]));
    child.finished = true;
    child.lines.clear();
    model.apply_activity(&child);
    check(&model, "the child's further lines and its end");
    for event_id in 3..=600 {
        model.apply_event(&ManagerEvent {
            event_id,
            timestamp_unix_ms: 6_000 + event_id,
            kind: ManagerEventKind::Diagnostic {
                message: format!("note {event_id}"),
            },
        });
    }
    check(&model, "notes past the entry's own ceiling");
    model.apply_event(&test_landing(601, 7_000));
    let fill = u64::try_from(MANAGER_MODEL_RETAINED_BYTES / MANAGER_NOTE_RETAINED_BYTES).unwrap();
    for event_id in 602..=602 + fill {
        model.apply_event(&test_bulky_milestone(event_id, 8_000 + event_id));
    }
    assert!(
        !model
            .entries
            .iter()
            .any(|entry| entry.timestamp_unix_ms == 7_000),
        "the list was full enough to let entries go"
    );
    check(&model, "entries let go for their bytes");
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot.boot_id = "another-manager".to_owned();
    model.apply_snapshot(&snapshot);
    check(&model, "a new manager replaces the list");
    assert_eq!(model.kept_entry_bytes(), 0);
}

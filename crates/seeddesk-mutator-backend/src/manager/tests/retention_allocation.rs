use super::*;

#[test]
fn manager_model_bounds_unique_children_that_never_finish() {
    let mut model = MergeManagerModel::default();
    for index in 0..MANAGER_ENTRY_CHILD_LIMIT * 4 {
        model.apply_activity(&test_activity_stream(
            &format!("stream-{index}"),
            1,
            &["still running"],
        ));
    }

    let entry = model.entries.back().unwrap();
    let children = entry
        .body
        .iter()
        .filter(|segment| matches!(segment, ManagerSegment::Child(_)))
        .count();
    assert_eq!(children, MANAGER_ENTRY_CHILD_LIMIT);
    assert!(entry
        .child(&format!("stream-{}", MANAGER_ENTRY_CHILD_LIMIT * 4 - 1))
        .is_some());
    assert!(entry.retained_bytes() <= MANAGER_ENTRY_RETAINED_BYTES);
}

#[test]
fn manager_model_bounds_child_identity_metadata_before_retaining_it() {
    let mut model = MergeManagerModel::default();
    let mut activity = test_activity_stream(
        &"\u{00e9}".repeat(MANAGER_CHILD_METADATA_BYTES),
        1,
        &["one line"],
    );
    activity.source = ActivitySource::Validation {
        oid: "a".repeat(40),
        attempt: 1,
        stage: "s".repeat(MANAGER_CHILD_METADATA_BYTES * 2),
    };
    activity.output_path = PathBuf::from("p".repeat(MANAGER_CHILD_METADATA_BYTES * 2));
    model.apply_activity(&activity);
    activity.lines.clear();
    model.apply_activity(&activity);

    let entry = model.entries.back().unwrap();
    let child = entry.running_child().unwrap();
    assert!(child.stream_id.len() <= MANAGER_CHILD_METADATA_BYTES);
    assert!(child.label.len() <= MANAGER_CHILD_METADATA_BYTES);
    assert!(child.output_path.as_os_str().len() <= MANAGER_CHILD_METADATA_BYTES);
    assert_eq!(
        entry
            .body
            .iter()
            .filter(|segment| matches!(segment, ManagerSegment::Child(_)))
            .count(),
        1,
        "the same oversized stream id must still deduplicate after bounding"
    );
}

#[test]
fn manager_model_does_not_merge_oversized_stream_ids_with_a_common_prefix() {
    let mut model = MergeManagerModel::default();
    let common = "stream-prefix-".repeat(MANAGER_CHILD_METADATA_BYTES / 8);
    let first = format!("{common}first");
    let second = format!("{common}second");

    model.apply_activity(&test_activity_stream(&first, 1, &["first child"]));
    model.apply_activity(&test_activity_stream(&second, 1, &["second child"]));

    let children = model.entries[0]
        .body
        .iter()
        .filter_map(|segment| match segment {
            ManagerSegment::Child(child) => Some(child),
            ManagerSegment::Note(_) => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(children.len(), 2);
    assert_ne!(children[0].stream_id, children[1].stream_id);
    assert!(children
        .iter()
        .all(|child| child.stream_id.len() <= MANAGER_CHILD_METADATA_BYTES));
    assert_eq!(children[0].lines.back().unwrap().1, "first child");
    assert_eq!(children[1].lines.back().unwrap().1, "second child");
}

#[test]
fn manager_model_charges_empty_activity_slots_against_the_heap_limit() {
    use seeddesk_workflow::merge_manager_protocol::ActivityLine;

    let mut model = MergeManagerModel::default();
    for stream in 0..MANAGER_ENTRY_CHILD_LIMIT {
        for batch in 0..3 {
            let first = batch * MANAGER_ACTIVITY_LINES_PER_FEED + 1;
            let mut activity = test_activity_stream(&format!("empty-{stream}"), 1, &[]);
            activity.lines = (first..first + MANAGER_ACTIVITY_LINES_PER_FEED)
                .map(|sequence| ActivityLine {
                    sequence: u64::try_from(sequence).unwrap(),
                    timestamp_unix_ms: 0,
                    text: String::new(),
                })
                .collect();
            model.apply_activity(&activity);
        }
    }

    let entry = model.entries.back().unwrap();
    let children = entry
        .body
        .iter()
        .filter(|segment| matches!(segment, ManagerSegment::Child(_)))
        .count();
    assert!(
        children < MANAGER_ENTRY_CHILD_LIMIT,
        "empty text must not make line-slot allocations free"
    );
    assert!(entry.retained_bytes() <= MANAGER_ENTRY_RETAINED_BYTES);
    assert!(model.retained_bytes() <= MANAGER_MODEL_RETAINED_BYTES);
}

#[test]
fn manager_model_bounds_status_responses_that_outlive_their_frames() {
    let mut model = MergeManagerModel::default();
    let oversized = "status".repeat(MANAGER_STATUS_TEXT_BYTES);

    model.apply_feed(ManagerFeedMessage::Offline(oversized.clone()));
    assert!(model.detail().len() <= MANAGER_STATUS_TEXT_BYTES);
    assert!(model.detail().ends_with("[truncated]"));

    model.apply_payload(ManagerResponse::Error {
        message: oversized.clone(),
    });
    assert!(model.detail().len() <= MANAGER_STATUS_TEXT_BYTES);
    assert!(model.detail().ends_with("[truncated]"));

    model.apply_payload(ManagerResponse::ActionAccepted {
        proposal_id: None,
        operation_id: None,
        message: oversized,
    });
    assert!(model.detail().len() <= MANAGER_STATUS_TEXT_BYTES);
    assert!(model.detail().ends_with("[truncated]"));
}

#[test]
fn complete_queue_snapshots_outgrow_history_without_losing_cleanup_authority() {
    let mut model = MergeManagerModel::default();
    model.apply_event(&test_phase_change(1, 1, ManagerPhase::Idle));
    model.apply_event(&test_phase_change(
        2,
        2,
        ManagerPhase::Paused {
            reason: "pause".to_owned(),
        },
    ));
    let history = model.entries.len();
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot.newest_event_id = 2;
    snapshot.proposals = (0..24_000)
        .map(|index| {
            let mut proposal = test_proposal(&format!("chat-{index}"), ProposalStatus::Queued);
            proposal.proposal_id = format!("proposal-{index}");
            proposal.title = "t".repeat(512);
            proposal
        })
        .collect();
    let expected = snapshot.proposals.clone();
    assert!(manager_snapshot_allocation_bytes(&snapshot) > MANAGER_MODEL_RETAINED_BYTES);
    let bytes = super::transport::test_response_lines([
        ManagerResponse::Snapshot {
            snapshot: Box::new(snapshot),
        },
        ManagerResponse::Pong {
            protocol_version: MERGE_MANAGER_PROTOCOL_VERSION,
            manager_pid: 1,
            build_id: "test".to_owned(),
        },
    ]);
    assert!(bytes.len() > MAX_MERGE_MANAGER_MESSAGE_BYTES);
    let mut reader = std::io::Cursor::new(bytes);
    let response = read_manager_response(&mut reader).unwrap();
    let accepted = model
        .apply_feed_and_take_snapshot(ManagerFeedMessage::Payload(response))
        .unwrap();
    assert_eq!(accepted.proposals, expected);
    assert_eq!(
        model.workspace_cleanup_snapshot().unwrap().proposals,
        expected
    );
    assert_eq!(
        model.entries.len(),
        history,
        "queue size must not evict history"
    );
    assert!(model.retained_bytes() > MANAGER_MODEL_RETAINED_BYTES);
    assert!(model.history_retained_bytes() <= MANAGER_MODEL_RETAINED_BYTES);
    assert!(matches!(
        read_manager_response(&mut reader).unwrap(),
        ManagerResponse::Pong { .. }
    ));
}

#[test]
fn proposal_status_growth_keeps_the_complete_snapshot() {
    let mut model = MergeManagerModel::default();
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot.proposals = (0..2_500)
        .map(|index| {
            let mut proposal = test_proposal(&format!("chat-{index}"), ProposalStatus::Queued);
            proposal.proposal_id = format!("proposal-{index}");
            proposal
        })
        .collect();
    model.apply_snapshot(&snapshot);
    let before = model.snapshot_retained_bytes;
    assert!(before > MAX_MERGE_MANAGER_MESSAGE_BYTES);
    let status = ProposalStatus::Blocked {
        reason: "x".repeat(16 * 1024),
    };
    model.apply_event(&ManagerEvent {
        event_id: 1,
        timestamp_unix_ms: 1,
        kind: ManagerEventKind::ProposalStatusChanged {
            proposal_id: "proposal-1".to_owned(),
            status: status.clone(),
        },
    });
    assert_eq!(model.snapshot.as_ref().unwrap().proposals[1].status, status);
    assert!(model.snapshot_retained_bytes >= before + 16 * 1024);
    assert!(model.snapshot_event_watermark.is_some());
    assert!(model.history_retained_bytes() <= MANAGER_MODEL_RETAINED_BYTES);
}

#[test]
fn manager_model_bounds_work_and_retention_for_one_activity_feed() {
    use seeddesk_workflow::merge_manager_protocol::ActivityLine;

    let mut model = MergeManagerModel::default();
    let total = MANAGER_ACTIVITY_LINES_PER_FEED * 4;
    let mut activity = test_activity_stream("stream-flood", 1, &[]);
    activity.lines = (1..=total)
        .map(|sequence| ActivityLine {
            sequence: u64::try_from(sequence).unwrap(),
            timestamp_unix_ms: u64::try_from(sequence).unwrap(),
            text: "x".repeat(4 * 1024),
        })
        .collect();

    model.apply_activity(&activity);

    let entry = model.entries.back().unwrap();
    let child = entry.running_child().unwrap();
    let retained = child
        .lines
        .iter()
        .map(|(_, text)| text.len())
        .sum::<usize>();
    assert!(child.lines.len() <= MANAGER_ACTIVITY_LINES_PER_FEED);
    assert!(retained <= MANAGER_ACTIVITY_BYTES_PER_FEED);
    assert_eq!(child.highest_sequence, u64::try_from(total).unwrap());
    assert_eq!(
        entry.lines, total,
        "sequence gaps account for output omitted by the bounded live window"
    );
    assert!(model.retained_bytes() <= MANAGER_MODEL_RETAINED_BYTES);
}

#[test]
fn manager_model_truncates_oversized_milestone_text_and_title() {
    let mut model = MergeManagerModel::default();
    model.apply_event(&ManagerEvent {
        event_id: 1,
        timestamp_unix_ms: 1,
        kind: ManagerEventKind::PauseRequested {
            reason: "x".repeat(MANAGER_ENTRY_RETAINED_BYTES * 4),
        },
    });

    let entry = model.entries.back().unwrap();
    assert!(entry.title.len() <= MANAGER_ENTRY_TITLE_BYTES);
    assert!(entry.retained_bytes() <= MANAGER_ENTRY_RETAINED_BYTES);
    assert!(entry
        .latest_line()
        .is_some_and(|line| line.ends_with("[truncated]")));
}

#[test]
fn manager_history_has_a_byte_ceiling_and_preserves_current_work() {
    let mut model = MergeManagerModel::default();
    model.apply_event(&test_phase_change(1, 1, ManagerPhase::Idle));
    let current = model.current.unwrap();
    for event_id in 2..=100 {
        model.apply_event(&ManagerEvent {
            event_id,
            timestamp_unix_ms: event_id,
            kind: ManagerEventKind::PauseRequested {
                reason: format!(
                    "milestone {event_id}:{}",
                    "x".repeat(MANAGER_NOTE_RETAINED_BYTES)
                ),
            },
        });
    }

    let retained = model
        .entries
        .iter()
        .map(ManagerEntry::retained_bytes)
        .sum::<usize>();
    assert!(retained <= MANAGER_MODEL_RETAINED_BYTES, "{retained}");
    assert!(
        model.entries.len() < 100,
        "the byte cap performed no eviction"
    );
    assert_eq!(model.current, Some(current));
    assert!(model.entry(current).is_some_and(|entry| entry.running));

    let snapshot = test_manager_snapshot(ManagerPhase::Paused {
        reason: "snapshot detail".repeat(48 * 1024),
    });
    model.apply_snapshot(&snapshot);
    assert!(model.snapshot_retained_bytes > 512 * 1024);
    assert!(model.history_retained_bytes() <= MANAGER_MODEL_RETAINED_BYTES);
    assert_eq!(model.current, Some(current));
    assert!(model.entry(current).is_some_and(|entry| entry.running));
}

#[test]
fn one_manager_episode_has_a_byte_and_segment_ceiling() {
    let mut model = MergeManagerModel::default();
    for event_id in 1..=5_000 {
        model.apply_event(&ManagerEvent {
            event_id,
            timestamp_unix_ms: event_id,
            kind: ManagerEventKind::Diagnostic {
                message: format!("{event_id}:{}", "x".repeat(4_096)),
            },
        });
    }
    let entry = model.entries.back().unwrap();
    assert!(entry.body.len() <= MANAGER_ENTRY_SEGMENT_LIMIT);
    assert!(
        entry
            .body
            .iter()
            .map(ManagerSegment::retained_bytes)
            .sum::<usize>()
            <= MANAGER_ENTRY_RETAINED_BYTES
    );
}

use super::*;

#[test]
fn manager_model_keeps_history_while_reporting_disconnects() {
    let mut model = MergeManagerModel::default();
    let event = ManagerEvent {
        event_id: 12,
        timestamp_unix_ms: 1_725_000_000_123,
        kind: ManagerEventKind::Waiting {
            reason: "canonical checkout is dirty".to_owned(),
        },
    };
    model.apply_feed(ManagerFeedMessage::Payload(ManagerResponse::Event {
        event: event.clone(),
    }));
    model.apply_feed(ManagerFeedMessage::Payload(ManagerResponse::Event {
        event,
    }));
    assert!(model.online);
    assert_eq!(model.entries.len(), 1, "replayed events are deduplicated");
    assert_eq!(
        model.entries[0].lines, 1,
        "and a replayed event is recorded once inside its entry"
    );
    assert!(model.entries[0]
        .latest_line()
        .is_some_and(|line| line.contains("canonical checkout is dirty")));

    model.apply_feed(ManagerFeedMessage::Offline("socket closed".to_owned()));
    assert!(!model.online);
    assert_eq!(model.phase, "Manager offline");
    assert_eq!(
        model.entries.len(),
        1,
        "offline state retains recent history"
    );
    assert!(
        !model.entries[0].running,
        "nothing is running as far as a window that cannot hear the manager knows"
    );
}

#[test]
fn manager_restart_resets_event_deduplication_to_the_new_boot() {
    let mut model = MergeManagerModel::default();
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot.boot_id = "boot-one".to_owned();
    snapshot.newest_event_id = 99;
    model.apply_snapshot(&snapshot);
    model.apply_event(&ManagerEvent {
        event_id: 100,
        timestamp_unix_ms: 100,
        kind: ManagerEventKind::Diagnostic {
            message: "old incarnation".to_owned(),
        },
    });
    assert_eq!(model.last_event_id, Some(100));

    snapshot.boot_id = "boot-two".to_owned();
    snapshot.newest_event_id = 0;
    model.apply_snapshot(&snapshot);
    assert_eq!(model.last_event_id, None);
    assert!(
        model.entries.is_empty(),
        "old-boot rows must not be replayed twice"
    );
    model.apply_event(&ManagerEvent {
        event_id: 1,
        timestamp_unix_ms: 101,
        kind: ManagerEventKind::Started,
    });
    let entries_after_new_event = model.entries.len();
    assert_eq!(model.last_event_id, Some(1));
    assert!(model.entries.iter().any(|entry| {
        matches!(entry.kind, ManagerEntryKind::Milestone { event_id: 1 })
            && entry.latest_line() == Some("Merge manager started")
    }));

    model.apply_event(&ManagerEvent {
        event_id: 1,
        timestamp_unix_ms: 101,
        kind: ManagerEventKind::Started,
    });
    assert_eq!(model.entries.len(), entries_after_new_event);
}

#[test]
fn manager_restart_detects_oversized_boot_ids_with_a_common_prefix() {
    let mut model = MergeManagerModel::default();
    let common = "boot-prefix-".repeat(MANAGER_BOOT_ID_BYTES * 2);
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot.boot_id = format!("{common}first");
    model.apply_snapshot(&snapshot);
    model.apply_event(&ManagerEvent {
        event_id: 9,
        timestamp_unix_ms: 9,
        kind: ManagerEventKind::Started,
    });
    assert_eq!(model.last_event_id, Some(9));

    snapshot.boot_id = format!("{common}second");
    snapshot.newest_event_id = 0;
    model.apply_snapshot(&snapshot);

    assert_eq!(model.last_event_id, None);
    assert!(model.entries.is_empty());
    assert!(model.boot_id.as_ref().unwrap().len() <= MANAGER_BOOT_ID_BYTES);
    assert_ne!(
        bounded_manager_identity(&format!("{common}first"), MANAGER_BOOT_ID_BYTES),
        bounded_manager_identity(&format!("{common}second"), MANAGER_BOOT_ID_BYTES)
    );
}

#[test]
fn a_replacement_manager_owes_this_window_nothing_the_old_one_left_unapplied() {
    let mut model = MergeManagerModel::default();
    let mut opening = test_manager_snapshot(ManagerPhase::Idle);
    opening.newest_event_id = 10;
    model.apply_snapshot(&opening);
    model.apply_event(&ManagerEvent {
        event_id: 11,
        timestamp_unix_ms: 11,
        kind: ManagerEventKind::ProposalSubmitted {
            proposal_id: "proposal-9".to_owned(),
            commit_oid: "c".repeat(40),
        },
    });
    assert!(model.snapshot_is_stale());

    // Event identifiers restart with each incarnation, so an outstanding
    // one cannot be compared with the new numbering at all. The
    // replacement's snapshot is the state authority outright.
    let mut restarted = test_manager_snapshot(ManagerPhase::Idle);
    restarted.boot_id = "test-boot-2".to_owned();
    restarted.newest_event_id = 1;
    model.apply_snapshot(&restarted);
    assert!(!model.snapshot_is_stale());
}

#[test]
fn workspace_cleanup_never_uses_a_snapshot_older_than_manager_events() {
    let mut model = MergeManagerModel::default();
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot.newest_event_id = 4;
    model.apply_feed(ManagerFeedMessage::Payload(ManagerResponse::Snapshot {
        snapshot: Box::new(snapshot.clone()),
    }));
    assert!(model.workspace_cleanup_snapshot().is_some());

    model.apply_event(&ManagerEvent {
        event_id: 5,
        timestamp_unix_ms: 1,
        kind: ManagerEventKind::ProposalSubmitted {
            proposal_id: "proposal-new".to_owned(),
            commit_oid: "a".repeat(40),
        },
    });
    assert!(
        model.workspace_cleanup_snapshot().is_none(),
        "an event without a complete proposal record invalidates deletion evidence"
    );

    snapshot.newest_event_id = 5;
    model.apply_feed(ManagerFeedMessage::Payload(ManagerResponse::Snapshot {
        snapshot: Box::new(snapshot.clone()),
    }));
    assert!(model.workspace_cleanup_snapshot().is_some());
    model.apply_feed(ManagerFeedMessage::Offline("gone".to_owned()));
    assert!(
        model.workspace_cleanup_snapshot().is_none(),
        "an offline manager cannot attest that no merge is pending"
    );
}

#[test]
fn manager_snapshot_watermark_keeps_replayed_history_from_overwriting_current_wait() {
    use seeddesk_workflow::merge_manager_protocol::{CanonicalState, IntegrationState};

    let mut model = MergeManagerModel::default();
    let snapshot = ManagerSnapshot {
        protocol_version: MERGE_MANAGER_PROTOCOL_VERSION,
        manager_pid: 123,
        boot_id: "boot-1".to_owned(),
        repository_root: PathBuf::from("/repo"),
        state_directory: PathBuf::from("/state"),
        socket_path: PathBuf::from("/state/manager.sock"),
        phase: ManagerPhase::WaitingForRepairCapacity {
            operation_id: "repair-1".to_owned(),
            retry_not_before_unix_ms: 1_000,
            reason: "authentication service unavailable".to_owned(),
        },
        pause_requested: None,
        canonical: CanonicalState::default(),
        integration: IntegrationState {
            repositories: Vec::new(),
            reference: "refs/seeddesk/merge-manager/integration".to_owned(),
            scratch_worktree: PathBuf::from("/scratch"),
            oid: None,
            validated_oid: None,
            pending_publication_oid: None,
            prepared_candidate_id: None,
            expected_canonical_candidate_id: None,
            validation: None,
        },
        proposals: Vec::new(),
        repairs: Vec::new(),
        activity: None,
        oldest_event_id: Some(10),
        newest_event_id: 20,
        next_reconcile_unix_ms: 1_000,
        flake_gate: None,
        dependency_approval: None,
    };
    model.apply_payload(ManagerResponse::Snapshot {
        snapshot: Box::new(snapshot),
    });
    let snapshot_detail = model.detail();
    assert!(snapshot_detail.contains("authentication service unavailable"));

    model.apply_event(&ManagerEvent {
        event_id: 10,
        timestamp_unix_ms: 10,
        kind: ManagerEventKind::PhaseChanged {
            from: Box::new(ManagerPhase::Starting),
            to: Box::new(ManagerPhase::Idle),
        },
    });
    assert_eq!(model.detail(), snapshot_detail);
    assert_eq!(model.entries.len(), 1);

    model.apply_event(&ManagerEvent {
        event_id: 21,
        timestamp_unix_ms: 21,
        kind: ManagerEventKind::PhaseChanged {
            from: Box::new(ManagerPhase::WaitingForRepairCapacity {
                operation_id: "repair-1".to_owned(),
                retry_not_before_unix_ms: 1_000,
                reason: "authentication service unavailable".to_owned(),
            }),
            to: Box::new(ManagerPhase::WaitingForValidationPrerequisite {
                oid: "a".repeat(40),
                reason: "KVM is unavailable".to_owned(),
                output_path: PathBuf::from("/logs/preflight.log"),
            }),
        },
    });
    assert_eq!(model.phase, "Waiting for validation prerequisite");
    assert!(model.detail().contains("KVM is unavailable"));
    assert!(model.detail().contains("/logs/preflight.log"));
}

#[test]
fn manager_flake_gate_names_the_running_test_without_authoritative_estimates() {
    let mut snapshot = test_manager_snapshot(ManagerPhase::Validating {
        oid: "a".repeat(40),
        attempt: 1,
        started_unix_ms: 100,
        output_path: PathBuf::from("/logs/flake.log"),
        failures_since_merge: 0,
    });
    snapshot.flake_gate = Some(
        seeddesk_workflow::merge_manager_protocol::FlakeGateProgress {
            check: Some("fixture_repair".into()),
            required_repetitions: 5,
            attempt_id: "merge-manager:flake".into(),
        },
    );
    let mut model = MergeManagerModel::default();
    model.apply_snapshot(&snapshot);
    model.online = true;
    let status: seeddesk_workflow::sdscheduler_ipc::OverallStatus = serde_json::from_value(
        serde_json::json!({"attempts": [{"attempt_id": "merge-manager:flake", "repetition": 3}]}),
    )
    .unwrap();
    assert!(model.observe_scheduler(&status));
    assert!(
        model.gate_in_progress(),
        "progress snapshots and Stop remain available"
    );
    assert_eq!(model.phase, "Flake Gate");
    assert_eq!(model.phase_line(1000), model.detail());
    assert!(model.detail().contains("fixture_repair") && model.detail().contains("3 of 5"));
    assert!(model.forget_scheduler());
    assert!(model.detail().contains("1 of 5"), "{}", model.detail());
}

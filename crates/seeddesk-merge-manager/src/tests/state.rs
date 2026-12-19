use super::*;

#[test]
fn durable_state_requires_every_field_the_current_manager_writes() {
    let state = test_synthetic_persistent(&"a".repeat(40), ManagerPhase::Idle);
    let mut encoded = serde_json::to_value(state).unwrap();
    assert!(encoded
        .get("publication_debt")
        .is_some_and(serde_json::Value::is_null));
    encoded.as_object_mut().unwrap().remove("publication_debt");
    assert!(serde_json::from_value::<PersistentState>(encoded).is_err());
}

/// No manager owes a landing's publication any more: a saved state that
/// still records one is refused at start rather than dropped, and the empty
/// key every manager writes loads.
#[test]
fn a_saved_state_owing_a_publication_is_refused_at_start() {
    let (_repository, base_oid, _, paths, state) =
        TestManagerFixture::builder().build_parts(|_, _| {});
    fs::create_dir_all(paths.state_path.parent().unwrap()).unwrap();
    let mut encoded = serde_json::to_value(&state).unwrap();
    encoded["publication_debt"] = serde_json::json!({
        "landed_oid": base_oid,
        "publication_expected_candidate_id": "d".repeat(64),
        "rollback": {"source_oid": base_oid, "candidate_id": "d".repeat(64)},
    });
    seeddesk_atomic_file::write(&paths.state_path, serde_json::to_vec(&encoded).unwrap()).unwrap();
    let refused = format!("{:#}", load_or_initialize_state(&paths).unwrap_err());
    assert!(
        refused.contains("an older merge manager still owed"),
        "{refused}"
    );

    encoded["publication_debt"] = serde_json::Value::Null;
    seeddesk_atomic_file::write(&paths.state_path, serde_json::to_vec(&encoded).unwrap()).unwrap();
    let loaded = load_or_initialize_state(&paths).unwrap();
    assert!(loaded.publication_debt.is_none());
}

#[test]
fn terminal_evidence_keeps_superseded_sol_records_readable_during_the_transition() {
    let oid = "a".repeat(40);
    let mut state = test_synthetic_persistent(&oid, ManagerPhase::Idle);
    state.repairs.push(RepairRecord {
        exhausted_terminal_models: vec![
            RepairModel::CodexSol,
            RepairModel::CodexAstra,
            RepairModel::ClaudeOpus,
        ],
        attempt: 3,
        ..test_repair_record("terminal-transition", &oid, RepairModel::CodexAstra)
    });
    assert!(validate_loaded_repair_models(&state).is_ok());

    state.repairs[0]
        .exhausted_terminal_models
        .push(RepairModel::CodexAstra);
    assert!(validate_loaded_repair_models(&state).is_err());
}

#[test]
fn failed_preparation_is_normalized_before_block_and_resume() {
    let builder = TestManagerFixture::builder();
    let proposal_id = "normalize-proposal".to_owned();
    let proposal = test_approved_proposal(
        &proposal_id,
        builder.repo(),
        &builder.base_oid,
        &builder.base_oid,
        ProposalStatus::Integrating,
    );
    let fixture = builder
        .git_state("normalization-state")
        .with_scratch()
        .phase(ManagerPhase::PreparingProposal {
            proposal_id: proposal_id.clone(),
        })
        .proposal(proposal)
        .build();

    assert!(normalize_failed_reconciliation(&fixture.shared).unwrap());
    {
        let state = fixture.state();
        assert_eq!(state.persistent.phase, ManagerPhase::Idle);
        assert_eq!(state.persistent.proposals[0].status, ProposalStatus::Queued);
        assert!(state.events.iter().any(|event| matches!(
            &event.kind,
            ManagerEventKind::PhaseChanged { from, to }
                if matches!(from.as_ref(), ManagerPhase::PreparingProposal { proposal_id: from_id }
                    if from_id == &proposal_id)
                    && matches!(to.as_ref(), ManagerPhase::Idle)
        )));
    }
    fixture
        .shared
        .block("synthetic worker failure", "resume test")
        .unwrap();
    resume_manager(&fixture.shared).unwrap();
    let state = fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(state.persistent.proposals[0].status, ProposalStatus::Queued);
}

#[test]
fn interrupted_proposal_retry_records_its_queued_transition() {
    let builder = TestManagerFixture::builder();
    let proposal_id = "retry-event-proposal";
    let proposal = test_proposal(
        proposal_id,
        builder.repo(),
        &builder.base_oid,
        &builder.base_oid,
        ProposalStatus::Integrating,
    );
    let phase = ManagerPhase::RebasingProposal {
        proposal_id: proposal_id.to_owned(),
        onto_oid: builder.base_oid.clone(),
    };
    let fixture = builder
        .git_state("retry-event-state")
        .phase(phase)
        .proposal(proposal)
        .build();

    restore_interrupted_operation_for_retry(&fixture.shared, Some(proposal_id)).unwrap();

    let state = fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(state.persistent.proposals[0].status, ProposalStatus::Queued);
    assert!(proposal_status_events(&state, proposal_id).contains(&ProposalStatus::Queued));
}

#[test]
fn startup_requeues_integrating_proposal_without_matching_transaction() {
    let mut state = PersistentState {
        proposals: vec![test_proposal(
            "stranded",
            Path::new("/worktree"),
            &"a".repeat(40),
            &"b".repeat(40),
            ProposalStatus::Integrating,
        )],
        ..test_empty_persistent(ManagerPhase::Idle)
    };
    recover_interrupted_phase(&mut state);
    assert_eq!(state.proposals[0].status, ProposalStatus::Queued);
}

#[test]
fn startup_reconstructs_awaiting_approval_phase_and_proposal_mirror() {
    let operation_id = "repair-split".to_owned();
    let before_oid = "a".repeat(40);
    let target_oid = "b".repeat(40);
    let repaired_oid = "c".repeat(40);
    let mut state = test_empty_persistent(ManagerPhase::Idle);
    state.integration.oid = Some(before_oid.clone());
    state.proposals.push(test_proposal(
        "owner",
        Path::new("/worktree"),
        &before_oid,
        &target_oid,
        ProposalStatus::Integrating,
    ));
    state.repairs.push(RepairRecord {
        operation: GitOperationKind::RebaseProposal,
        proposal_id: Some("owner".to_owned()),
        target_oid,
        resulting_oid: Some(repaired_oid.clone()),
        status: RepairStatus::AwaitingApproval,
        ..test_repair_record(&operation_id, &before_oid, RepairModel::CodexSol)
    });
    recover_interrupted_phase(&mut state);
    assert_eq!(
        state.phase,
        ManagerPhase::AwaitingRepairApproval {
            operation_id: operation_id.clone(),
            repaired_oid: repaired_oid.clone(),
        }
    );
    assert_eq!(
        state.proposals[0].status,
        ProposalStatus::AwaitingRepairApproval {
            operation_id,
            repaired_oid,
        }
    );
}

#[test]
fn logs_in_use_survive_a_budget_that_removes_everything_else() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let operation_id = "retained-repair".to_owned();
    let mut validation_log = PathBuf::new();
    let mut phase_log = PathBuf::new();
    let mut obsolete_log = PathBuf::new();
    let mut retired_sessions = PathBuf::new();
    let fixture = builder
        .git_state("log-retention-state")
        .validation_dir()
        .repair(RepairRecord {
            attempt: 7,
            ..test_repair_record(&operation_id, &base_oid, RepairModel::CodexSol)
        })
        .build_with(|paths, persistent| {
            validation_log = paths.validation_directory.join("validation.log");
            phase_log = paths.validation_directory.join("phase.log");
            obsolete_log = paths.validation_directory.join("obsolete.log");
            for path in [&validation_log, &phase_log, &obsolete_log] {
                seeddesk_atomic_file::write(path, "old output\n").unwrap();
                set_file_times(path, UNIX_EPOCH);
            }
            persistent.phase = ManagerPhase::RepairingInChat {
                repositories: Vec::new(),
                operation_id: operation_id.clone(),
                operation: GitOperationKind::ValidationFailure,
                proposal_id: None,
                base_oid: base_oid.clone(),
                incoming_oid: None,
                validation_output_path: Some(phase_log.clone()),
                model: RepairModel::CodexSol,
                attempt: 7,
                instruction_id: None,
                notice: None,
                repair_chat: None,
            };
            persistent.integration.validation = Some(test_active_validation(
                &base_oid,
                1,
                1,
                validation_log.clone(),
            ));
            retired_sessions = paths
                .validation_directory
                .join(RETIRED_REPAIR_SESSION_DIRECTORY);
            fs::create_dir_all(retired_sessions.join("repair-0").join("sessions")).unwrap();
            seeddesk_atomic_file::write(
                retired_sessions
                    .join("repair-0")
                    .join("sessions")
                    .join("conversation.jsonl"),
                b"{}\n",
            )
            .unwrap();
        });

    // The ordinary budget leaves logs that fit it alone, however old, and
    // removes the conversations a manager running its own repair agents kept.
    prune_manager_output_logs(&fixture.shared).unwrap();
    assert!(obsolete_log.is_file());
    assert!(!retired_sessions.exists());

    let protected = manager_output_logs_in_use(&fixture.shared).unwrap();
    prune_output_logs(&fixture.paths().validation_directory, &protected, 0).unwrap();

    assert!(validation_log.is_file());
    assert!(phase_log.is_file());
    assert!(!obsolete_log.exists());
}

/// State a manager wrote while it ran its own repair agents is read as a
/// repair waiting for a chat: nothing an agent left in the scratch checkout
/// or said about itself is carried over.
#[test]
fn state_from_a_manager_that_ran_its_own_repair_agents_is_read_as_a_repair_for_a_chat() {
    let operation_id = "legacy-repair";
    let mut legacy = serde_json::json!({
        "schema": STATE_SCHEMA,
        "repository_root": "/repo",
        "phase": {
            "phase": "repairing",
            "operation_id": operation_id,
            "backend": "codex",
            "model": "codex-sol",
            "attempt": 3,
            "started_unix_ms": 10,
            "output_path": "/state/validation/repair.log",
        },
        "pause_requested": null,
        "canonical": serde_json::to_value(CanonicalState::default()).unwrap(),
        "integration": {
            "reference": INTEGRATION_REFERENCE,
            "scratch_worktree": "/scratch",
            "oid": "a".repeat(40),
            "validated_oid": null,
            "pending_publication_oid": null,
            "prepared_candidate_id": null,
            "expected_canonical_candidate_id": null,
            "validation": null,
        },
        "publication_debt": null,
        "pending_landing": null,
        "proposals": [],
        "repairs": [{
            "operation_id": operation_id,
            "operation": "validation_failure",
            "proposal_id": null,
            "backend": "codex",
            "model": "codex-sol",
            "before_oid": "a".repeat(40),
            "target_oid": "a".repeat(40),
            "resulting_oid": null,
            "status": "awaiting_edits",
            "attempt": 3,
            "output_path": "/state/validation/repair.log",
            "created_unix_ms": 1,
            "guidance": [{
                "redirected_attempt": 2,
                "text": "look at the log",
                "given_unix_ms": 5,
                "delivered": true,
            }],
            "provider_session": {"model": "codex-sol", "id": "session-1"},
        }],
        "stable_repair_authorization": null,
        "next_event_id": 1,
        "validation_attempt": 0,
        "usage_limits": [{
            "model": "codex-astra",
            "account": "default",
            "until_unix_ms": 1,
            "stated": true,
        }],
    });
    retire_manager_run_repairs(&mut legacy);
    let mut state: PersistentState = serde_json::from_value(legacy).unwrap();
    assert_eq!(state.phase, ManagerPhase::Idle);
    recover_interrupted_phase(&mut state);
    assert!(matches!(
        &state.phase,
        ManagerPhase::RepairingInChat {
            operation_id: recovered,
            model: RepairModel::CodexSol,
            instruction_id: None,
            ..
        } if recovered == operation_id
    ));
    assert_eq!(state.repairs[0].status, RepairStatus::AwaitingEdits);
    assert_eq!(state.repairs[0].attempt, 3);

    // A decision a person was asked about edits staged in the old scratch
    // checkout goes back to a chat as well, and so does one they accepted
    // but that was never carried out.
    let mut decision = serde_json::json!({
        "phase": {
            "phase": "awaiting_unexpected_stable_repair",
            "operation_id": operation_id,
            "before_oid": "a".repeat(40),
            "scratch_head_oid": "a".repeat(40),
            "diff_sha256": "c".repeat(64),
            "stable_paths": ["src/compositor.rs"],
            "patch_path": "/state/repair.patch",
            "validation_output_path": null,
            "repair_output_path": "/state/repair.log",
            "repair_chat": null,
        },
        "repairs": [
            {"operation_id": operation_id, "status": "awaiting_stable_decision"},
            {"operation_id": "accepted", "status": "accepted_decision_edits"},
            {"operation_id": "other", "status": "awaiting_decision"},
        ],
    });
    retire_manager_run_repairs(&mut decision);
    assert_eq!(decision["phase"], serde_json::json!({"phase": "idle"}));
    assert_eq!(decision["repairs"][0]["status"], "awaiting_edits");
    assert_eq!(decision["repairs"][1]["status"], "awaiting_edits");
    assert_eq!(
        decision["repairs"][2]["status"], "awaiting_decision",
        "only the decision the phase named is reopened"
    );
}

#[track_caller]
fn set_file_times(path: &Path, time: std::time::SystemTime) {
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(time).set_accessed(time))
        .unwrap();
}

#[track_caller]
fn write_output_log(directory: &Path, name: &str, bytes: usize, modified_unix_seconds: u64) {
    let path = directory.join(name);
    seeddesk_atomic_file::write(&path, vec![b'x'; bytes]).unwrap();
    set_file_times(
        &path,
        UNIX_EPOCH + Duration::from_secs(modified_unix_seconds),
    );
}

#[test]
fn output_logs_are_never_removed_for_age_while_they_fit_the_budget() {
    let directory = TempDir::new().unwrap();
    // Written the day the Unix clock started and a year later: far past the
    // seventy-five minutes that once removed every log.
    write_output_log(directory.path(), "first.log", 1_000, 0);
    write_output_log(directory.path(), "second.log", 1_000, 365 * 24 * 60 * 60);

    prune_output_logs(directory.path(), &HashSet::new(), 2_000).unwrap();

    assert!(directory.path().join("first.log").is_file());
    assert!(directory.path().join("second.log").is_file());
}

#[test]
fn the_least_recently_written_logs_leave_first_once_over_the_budget() {
    let directory = TempDir::new().unwrap();
    write_output_log(directory.path(), "oldest-in-use.log", 400, 10);
    write_output_log(directory.path(), "old.log", 300, 20);
    write_output_log(directory.path(), "middle.log", 300, 30);
    write_output_log(directory.path(), "new.log", 300, 40);
    write_output_log(directory.path(), "newest.log", 300, 50);
    let protected = HashSet::from([directory.path().join("oldest-in-use.log")]);

    prune_output_logs(directory.path(), &protected, 1_000).unwrap();

    let mut left = fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    left.sort();
    assert_eq!(left, ["new.log", "newest.log", "oldest-in-use.log"]);
}

#[test]
fn finished_records_are_archived_toward_the_history_target() {
    let directory = TempDir::new().unwrap();
    let archive = directory.path().join("archive.jsonl");
    let mut proposals = (0..PROPOSAL_HISTORY_TARGET)
        .map(|index| {
            test_proposal(
                &format!("proposal-{index}"),
                directory.path(),
                &"a".repeat(40),
                &"b".repeat(40),
                ProposalStatus::Withdrawn,
            )
        })
        .collect::<Vec<_>>();
    archive_finished_proposals(&archive, &mut proposals).unwrap();
    assert_eq!(proposals.len(), PROPOSAL_HISTORY_TARGET - 1);
    let archived = fs::read_to_string(&archive).unwrap();
    assert!(archived.contains("proposal-0"));
    assert!(archived.contains("\"record\":\"proposal\""));
}

#[test]
fn finished_history_is_archived_even_when_active_proposals_exceed_the_target() {
    let directory = TempDir::new().unwrap();
    let archive = directory.path().join("archive.jsonl");
    let mut proposals = (0..64)
        .map(|index| {
            test_proposal(
                &format!("active-{index}"),
                directory.path(),
                &"a".repeat(40),
                &"b".repeat(40),
                ProposalStatus::Queued,
            )
        })
        .collect::<Vec<_>>();
    let active = proposals.clone();
    for (index, status) in [
        ProposalStatus::Landed {
            canonical_oid: "b".repeat(40),
        },
        ProposalStatus::Withdrawn,
        ProposalStatus::Blocked {
            reason: "finished".to_owned(),
        },
    ]
    .into_iter()
    .enumerate()
    {
        proposals.insert(
            index * 10,
            test_proposal(
                &format!("finished-{index}"),
                directory.path(),
                &"a".repeat(40),
                &"b".repeat(40),
                status,
            ),
        );
    }
    archive_finished_proposals(&archive, &mut proposals).unwrap();
    assert_eq!(proposals, active);
    let archived = fs::read_to_string(&archive).unwrap();
    assert_eq!(archived.lines().count(), 3);
    for index in 0..3 {
        assert!(archived.contains(&format!("finished-{index}")));
    }
    archive_finished_proposals(&archive, &mut proposals).unwrap();
    assert_eq!(fs::read_to_string(&archive).unwrap(), archived);
}

#[test]
fn restart_keeps_an_approved_repository_repair_live_until_adoption_finishes() {
    let builder = TestManagerFixture::builder();
    let phase = ManagerPhase::AwaitingRepairApproval {
        operation_id: "adoption".to_owned(),
        repaired_oid: builder.base_oid.clone(),
    };
    let (_repository, oid, _, _, mut persistent) = builder.phase(phase).build_parts(|_, _| {});
    persistent.integration.validated_oid = Some(oid.clone());
    persistent.repairs.push(serde_json::from_value(serde_json::json!({ "operation_id": "adoption", "operation": "validation_failure", "proposal_id": null, "backend": "codex", "before_oid": oid, "target_oid": oid, "resulting_oid": oid, "status": "approved", "attempt": 1, "created_unix_ms": 1, "repositories": [{ "name": "our-apps", "before_oid": oid, "target_oid": null, "resulting_oid": oid }] })).unwrap());
    let encoded = serde_json::to_vec(&persistent).unwrap();
    let mut restarted: PersistentState = serde_json::from_slice(&encoded).unwrap();
    recover_interrupted_phase(&mut restarted);
    assert!(
        repository_in_use(&restarted, "our-apps"),
        "durable approval before adoption must retain the integration and its hold"
    );
    restarted.phase = ManagerPhase::Idle;
    assert!(
        !repository_in_use(&restarted, "our-apps"),
        "completed adoption may retire approved history"
    );
}

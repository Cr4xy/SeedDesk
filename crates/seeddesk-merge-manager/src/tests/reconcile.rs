use super::*;

#[track_caller]
fn hold_canonical_build_lock(shared: &Shared) -> HeldFlock {
    acquire_exclusive_lock(
        &shared.paths.canonical_operation_lock_path,
        CrossProcessLockPurpose::CanonicalBuild,
    )
}

#[test]
fn pause_and_competing_phase_transition_are_serialized_with_their_events() {
    let fixture = TestManagerFixture::builder()
        .git_state("atomic-pause-state")
        .unused_scratch()
        .build();
    let competing_phase = ManagerPhase::SyncingCanonical {
        from_oid: fixture.base_oid.clone(),
        onto_oid: "b".repeat(40),
    };
    let (start_sender, start_receiver) = std::sync::mpsc::channel();
    let (entered_sender, entered_receiver) = std::sync::mpsc::channel();
    let (finished_sender, finished_receiver) = std::sync::mpsc::channel();

    thread::scope(|scope| {
        let competing_phase = competing_phase.clone();
        let shared_ref = &fixture.shared;
        let worker = scope.spawn(move || {
            start_receiver.recv().unwrap();
            entered_sender.send(()).unwrap();
            assert!(!shared_ref.begin_transaction(competing_phase).unwrap());
            finished_sender.send(()).unwrap();
        });

        pause_manager_with_hook(&fixture.shared, "atomic pause", || {
            start_sender.send(()).unwrap();
            entered_receiver.recv().unwrap();
            assert!(matches!(
                fixture.shared.state.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            assert!(matches!(
                finished_receiver.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            ));
            Ok(())
        })
        .unwrap();
        finished_receiver.recv().unwrap();
        worker.join().unwrap();
    });

    let state = fixture.state();
    assert!(matches!(
        &state.persistent.phase,
        ManagerPhase::Paused { reason } if reason == "atomic pause"
    ));
    assert_eq!(
        state.persistent.pause_requested.as_deref(),
        Some("atomic pause")
    );
    assert_eq!(state.events.len(), 2);
    assert_eq!(state.events.get(0).unwrap().event_id, 1);
    assert!(matches!(
        &state.events.get(0).unwrap().kind,
        ManagerEventKind::PhaseChanged { from, to }
            if matches!(from.as_ref(), ManagerPhase::Idle)
                && matches!(to.as_ref(), ManagerPhase::Paused { reason }
                    if reason == "atomic pause")
    ));
    assert!(matches!(
        &state.events.get(1).unwrap().kind,
        ManagerEventKind::PauseRequested { reason } if reason == "atomic pause"
    ));
}

#[test]
fn pause_preserves_an_inflight_transaction_and_records_only_the_request() {
    let builder = TestManagerFixture::builder();
    let transactional_phase = ManagerPhase::SyncingCanonical {
        from_oid: builder.base_oid.clone(),
        onto_oid: "b".repeat(40),
    };
    let fixture = builder
        .git_state("transactional-pause-state")
        .unused_scratch()
        .phase(transactional_phase.clone())
        .build();

    pause_manager_with_hook(&fixture.shared, "pause after transaction", || {
        assert!(matches!(
            fixture.shared.state.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
        Ok(())
    })
    .unwrap();

    let state = fixture.state();
    assert_eq!(&state.persistent.phase, &transactional_phase);
    assert_eq!(
        state.persistent.pause_requested.as_deref(),
        Some("pause after transaction")
    );
    assert_eq!(state.events.len(), 1);
    assert!(matches!(
        &state.events.get(0).unwrap().kind,
        ManagerEventKind::PauseRequested { reason } if reason == "pause after transaction"
    ));
    let persisted = read_persisted_state(fixture.paths());
    assert_eq!(&persisted.phase, &transactional_phase);
    assert_eq!(
        persisted.pause_requested.as_deref(),
        Some("pause after transaction")
    );
}

#[test]
fn idle_settlement_after_a_racing_inspection_restores_the_durable_pause() {
    let fixture = TestManagerFixture::builder()
        .git_state("racing-inspection-pause-state")
        .unused_scratch()
        .build();

    pause_manager(&fixture.shared, "pause raced inspection").unwrap();
    // Model an inspection that passed its initial pause check before the
    // request became durable and therefore overwrote the visible phase.
    fixture
        .shared
        .set_phase(ManagerPhase::InspectingCanonical)
        .unwrap();
    fixture.shared.set_phase(ManagerPhase::Idle).unwrap();

    let state = fixture.state();
    assert_eq!(
        state.persistent.phase,
        ManagerPhase::Paused {
            reason: "pause raced inspection".to_owned(),
        }
    );
    assert_eq!(
        state.persistent.pause_requested.as_deref(),
        Some("pause raced inspection")
    );
    assert!(matches!(
        &state.events.iter().next_back().unwrap().kind,
        ManagerEventKind::PhaseChanged { from, to }
            if matches!(from.as_ref(), ManagerPhase::InspectingCanonical)
                && matches!(to.as_ref(), ManagerPhase::Paused { reason }
                    if reason == "pause raced inspection")
    ));
}

#[test]
fn canonical_git_operation_markers_make_the_checkout_dirty() {
    let (repository, head) = initialize_repository();
    let merge_head = test_git_path(repository.path(), "MERGE_HEAD");
    seeddesk_atomic_file::write(&merge_head, format!("{head}\n")).unwrap();
    let observation = inspect_canonical(repository.path()).unwrap();
    assert!(!observation.clean);
    assert!(observation
        .dirty_detail
        .as_deref()
        .is_some_and(|detail| detail.contains("MERGE_HEAD")));
    fs::remove_file(merge_head).unwrap();

    let rebase_apply = test_git_path(repository.path(), "rebase-apply");
    fs::create_dir(&rebase_apply).unwrap();
    assert_eq!(
        canonical_git_operation(repository.path())
            .unwrap()
            .as_deref(),
        Some("rebase/git-am (rebase-apply)")
    );
}

#[test]
fn detached_in_progress_canonical_operation_waits_instead_of_blocking() {
    let builder = TestManagerFixture::builder();
    git_success(
        builder.repo(),
        ["checkout", "--quiet", "--detach", &builder.base_oid],
        "detach canonical test checkout",
    )
    .unwrap();
    let marker = test_git_path(builder.repo(), "rebase-apply");
    fs::create_dir(&marker).unwrap();

    let error = inspect_canonical(builder.repo()).unwrap_err();
    assert!(canonical_checkout_busy(&error));
    let fixture = builder
        .git_state("detached-wait-state")
        .phase(ManagerPhase::InspectingCanonical)
        .build();
    wait_for_busy_canonical(&fixture.shared, &error).unwrap();
    let state = fixture.state();
    assert_eq!(
        state.persistent.phase,
        ManagerPhase::WaitingForCleanCheckout {
            integration_oid: fixture.base_oid.clone(),
        }
    );
    assert!(has_waiting_event_containing(
        &state,
        &["rebase-apply", "finish or abort"]
    ));
}

#[test]
fn a_rebase_that_detached_before_writing_its_marker_waits_instead_of_blocking() {
    let (repository, head) = initialize_repository();
    git_success(
        repository.path(),
        ["checkout", "--quiet", "--detach", &head],
        "detach canonical test checkout",
    )
    .unwrap();

    // git rebase --apply detaches HEAD before writing rebase-apply, so premature checks misread it
    // as user-detached.
    let awaited = CANONICAL_DETACHED_AWAITED.subscribe().unwrap();
    let inspection = {
        let repository = repository.path().to_owned();
        seeddesk_wait::spawn(thread::Builder::new(), move || {
            inspect_canonical(&repository).map_err(|error| format!("{error:#}"))
        })
        .unwrap()
    };
    let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
    let first = seeddesk_wait::first_ready(
        &[
            (awaited.as_fd(), seeddesk_wait::Interest::Readable),
            (inspection.as_fd(), seeddesk_wait::Interest::Readable),
        ],
        &|| seeddesk_test_seal::hang_guard::remaining(deadline),
    )
    .unwrap();
    if first != Some(0) {
        let outcome = inspection.is_finished().then(|| inspection.join().unwrap());
        panic!("inspection never waited for the detached checkout to change: {outcome:?}");
    }
    let marker = test_git_path(repository.path(), "rebase-apply");
    fs::create_dir(&marker).unwrap();
    let error = inspection.join().unwrap().unwrap_err();
    assert!(
        error.contains("rebase-apply") && error.contains("temporarily unavailable"),
        "{error}"
    );
    assert!(!error.contains("must remain on a branch"), "{error}");
}

#[test]
fn retryable_worker_errors_preserve_durable_canonical_adoption_phase() {
    let builder = TestManagerFixture::builder();
    let adoption = ManagerPhase::AdoptingCanonical {
        branch: builder.branch.clone(),
        oid: builder.base_oid.clone(),
    };
    let fixture = builder
        .git_state("adoption-retry-state")
        .phase(adoption.clone())
        .build();

    handle_canonical_observation_contention(&fixture.shared).unwrap();
    assert_eq!(fixture.state().persistent.phase, adoption);
    handle_launcher_lock_contention(&fixture.shared).unwrap();
    assert_eq!(fixture.state().persistent.phase, adoption);
    handle_busy_canonical(
        &fixture.shared,
        &anyhow!("canonical checkout busy with in-progress rebase"),
    )
    .unwrap();
    let state = fixture.state();
    assert_eq!(state.persistent.phase, adoption);
    assert!(has_waiting_event_containing(
        &state,
        &["durable transaction phase was retained"]
    ));
}

#[test]
fn later_queued_proposal_does_not_disqualify_a_validated_checkpoint() {
    let base_oid = "a".repeat(40);
    let integration_oid = "b".repeat(40);
    let mut persistent = test_synthetic_persistent(&base_oid, ManagerPhase::Idle);
    persistent.integration.oid = Some(integration_oid.clone());
    persistent.integration.validated_oid = Some(integration_oid.clone());
    persistent.proposals.push(test_integrated_proposal(
        "validated",
        Path::new("/validated"),
        &base_oid,
        &integration_oid,
        &integration_oid,
    ));
    persistent.proposals.push(test_proposal(
        "arrived-during-validation",
        Path::new("/queued"),
        &base_oid,
        &"c".repeat(40),
        ProposalStatus::Queued,
    ));

    assert_eq!(
        validated_integration_checkpoint(&persistent).unwrap(),
        Some((base_oid, integration_oid.clone())),
        "the tested integration commit must land before the later queue advances it"
    );

    persistent.integration.validated_oid = Some("d".repeat(40));
    assert_eq!(
        validated_integration_checkpoint(&persistent).unwrap(),
        None,
        "validation for any other commit cannot create a landing checkpoint"
    );
}

#[test]
fn reconciliation_prioritizes_a_validated_checkpoint_over_a_later_queue() {
    let builder = TestManagerFixture::builder();
    let integration_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"validated checkpoint\"); }\n",
        "validated checkpoint",
    );
    let queued_oid = builder.commit_and_reset(
        "docs/QUEUED.md",
        "approved while validation ran\n",
        "later queued proposal",
    );
    let fixture = builder
        .git_state("checkpoint-priority-state")
        .validated_at(&integration_oid)
        .with_proposal(|repo, base_oid| {
            test_integrated_proposal(
                "validated",
                repo,
                base_oid,
                &integration_oid,
                &integration_oid,
            )
        })
        .with_proposal(|repo, base_oid| {
            test_approved_proposal(
                "arrived-during-validation",
                repo,
                base_oid,
                &queued_oid,
                ProposalStatus::Queued,
            )
        })
        .build();

    let canonical_lock = hold_canonical_build_lock(&fixture.shared);
    publish_lock_context(
        canonical_lock.file(),
        CrossProcessLockPurpose::CanonicalBuild,
        LockMode::Exclusive,
        LockProvenance::ExclusiveAcquisition,
    )
    .unwrap();
    let contention = canonical_operation_contention_detail(
        &fixture.shared,
        CrossProcessLockPurpose::CanonicalLanding,
    );
    assert!(contention.contains("requested purpose=canonical_landing"));
    assert!(contention.contains("purpose=canonical_build"));

    assert!(
        !reconcile_once(&fixture.shared).unwrap(),
        "lock contention should leave the validated checkpoint waiting to land"
    );
    let state = fixture.state();
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(integration_oid.as_str())
    );
    assert_eq!(
        state.persistent.integration.validated_oid.as_deref(),
        Some(integration_oid.as_str())
    );
    assert_eq!(
        state.persistent.proposals[1].status,
        ProposalStatus::Queued,
        "the later proposal must not advance and invalidate the tested checkpoint"
    );
    assert_eq!(
        state.persistent.phase,
        ManagerPhase::ReadyToLand { integration_oid }
    );
}

#[test]
fn settled_paused_and_blocked_passes_only_advance_runtime_scheduling() {
    for blocked in [false, true] {
        let fixture = TestManagerFixture::builder().with_scratch().build();
        let paths = fixture.paths();
        if blocked {
            fixture.shared.block("settled refusal", "retry").unwrap();
        } else {
            pause_manager(&fixture.shared, "settled pause").unwrap();
        }
        let saved = File::open(&paths.state_path).unwrap();
        let identity = (
            saved.metadata().unwrap().dev(),
            saved.metadata().unwrap().ino(),
        );
        let bytes = fs::read(&paths.state_path).unwrap();
        let events = fixture.state().events.len();
        let now = seeddesk_core::clock::behaviour();
        for wall in [10_000, 80_000] {
            let mut due = schedule_reconcile_interval(&mut fixture.state(), now, wall);
            assert!(!reconcile_once(&fixture.shared).unwrap());
            schedule_after_reconciliation(&mut fixture.state(), &mut due, false, now, wall + 10);
            let current = fs::metadata(&paths.state_path).unwrap();
            assert_eq!((current.dev(), current.ino()), identity);
            assert_eq!(fs::read(&paths.state_path).unwrap(), bytes);
            assert_eq!(fixture.state().events.len(), events);
            assert_eq!(
                fixture.shared.snapshot().unwrap().next_reconcile_unix_ms,
                wall + 60_000
            );
        }
        if !blocked {
            // A new requested reason is a real durable phase transition.
            fixture.state().persistent.pause_requested = Some("new reason".to_owned());
            assert!(!reconcile_once(&fixture.shared).unwrap());
            assert!(
                matches!(load_or_initialize_state(paths).unwrap().phase, ManagerPhase::Paused { reason } if reason == "new reason")
            );
            resume_manager(&fixture.shared).unwrap();
            assert!(load_or_initialize_state(paths)
                .unwrap()
                .pause_requested
                .is_none());
        }
    }
}

#[test]
fn scheduling_preserves_capacity_deadlines_and_explicit_wake_generation() {
    let fixture = TestManagerFixture::new();
    let now = seeddesk_core::clock::behaviour();
    let mut state = fixture.state();
    let mut due = now;
    let generation = state.reconcile_generation;
    assert!(schedule_after_reconciliation(
        &mut state, &mut due, true, now, 100
    ));
    assert_eq!(state.next_reconcile_unix_ms, 100);
    assert_eq!(state.reconcile_generation, generation + 1);
    state.persistent.phase = ManagerPhase::WaitingForRepairCapacity {
        operation_id: "capacity".to_owned(),
        retry_not_before_unix_ms: 10_000,
        reason: "waiting".to_owned(),
    };
    assert!(!schedule_after_reconciliation(
        &mut state, &mut due, false, now, 5_000
    ));
    assert_eq!(due.duration_since(now), Duration::from_millis(5_000));
    assert_eq!(state.next_reconcile_unix_ms, 10_000);
    state.persistent.phase = ManagerPhase::WaitingForRetryableOperation {
        operation: RetryableOperationKind::PublishCanonical,
        proposal_id: None,
        oid: fixture.base_oid.clone(),
        reason: "retry".to_owned(),
    };
    assert!(!schedule_after_reconciliation(
        &mut state, &mut due, false, now, 20_000
    ));
    assert_eq!(due.duration_since(now), RECONCILE_INTERVAL);
    assert_eq!(state.next_reconcile_unix_ms, 80_000);
}

#[test]
fn equal_phase_writer_still_commits_adjacent_durable_changes() {
    let fixture = TestManagerFixture::new();
    let mut state = fixture.state();
    state.persistent.validation_attempt = 9;
    let events = state.events.len();
    assert!(!fixture
        .shared
        .set_phase_locked_with_hook(&mut state, ManagerPhase::Idle, || {
            assert_eq!(
                load_or_initialize_state(fixture.paths())
                    .unwrap()
                    .validation_attempt,
                9
            );
            Ok(())
        })
        .unwrap());
    assert_eq!(state.events.len(), events);
}

#[test]
fn canonical_lock_watcher_wakes_immediately_when_lock_releases() {
    let builder = TestManagerFixture::builder();
    let phase = ManagerPhase::ReadyToLand {
        integration_oid: builder.base_oid.clone(),
    };
    let fixture = builder.phase(phase).build();
    let _repository = fixture.repository;
    let shared = Arc::new(fixture.shared);
    let held = hold_canonical_build_lock(&shared);
    let before = shared.lock_state().unwrap().reconcile_generation;
    assert!(
        try_lock_canonical_operation(&shared, CrossProcessLockPurpose::CanonicalLanding)
            .unwrap()
            .is_none()
    );
    assert!(shared.canonical_lock_contended.load(Ordering::Acquire));
    assert!(watch_canonical_lock_free(Arc::clone(&shared)));
    assert!(
        !watch_canonical_lock_free(Arc::clone(&shared)),
        "at most one lock watcher thread may run at a time"
    );
    drop(held);
    let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
    let state = shared.lock_state().unwrap();
    let (state, met) = seeddesk_wait::wait_condvar_until(
        &shared.changed,
        state,
        &|| seeddesk_test_seal::hang_guard::remaining(deadline),
        |state| state.reconcile_generation != before,
    );
    assert!(
        met,
        "watcher did not wake manager after canonical lock release"
    );
    assert!(state.reconcile_generation > before);
}

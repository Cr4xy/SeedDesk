use super::*;

/// One validation failure whose repair waits for a chat: a repository whose
/// integration commit failed its gate, a manager whose scratch checkout
/// stands on that commit, and a repair record for `model`.
struct ValidationRepair {
    fixture: TestManagerFixture,
    integration_oid: String,
    operation_id: String,
    proposal_id: String,
}

impl ValidationRepair {
    #[track_caller]
    fn phase(&self) -> ManagerPhase {
        phase(&self.fixture.shared)
    }

    #[track_caller]
    fn register_chat(&self, chat_id: &str, worktree: &Path) -> Result<ActionResult> {
        register_repair_chat(
            &self.fixture.shared,
            &self.operation_id,
            chat_id,
            worktree,
            &self.integration_oid,
        )
    }

    #[track_caller]
    fn accept(&self, chat_id: &str, commit_oid: &str) -> Result<ActionResult> {
        accept_repair_chat(
            &self.fixture.shared,
            &self.operation_id,
            chat_id,
            commit_oid,
        )
    }

    #[track_caller]
    fn publish_and_bind(&self, name: &str) -> (String, PathBuf) {
        reconcile_repair_chat(&self.fixture.shared).unwrap();
        bind_chat(self, name)
    }
}

#[track_caller]
fn validation_repair(name: &str, model: RepairModel) -> ValidationRepair {
    let builder = TestManagerFixture::builder();
    let integration_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"candidate\"); }\n",
        "candidate that failed its gate",
    );
    let operation_id = format!("{name}-repair");
    let proposal_id = format!("{name}-proposal");
    let repair = RepairRecord {
        proposal_id: Some(proposal_id.clone()),
        attempt: 0,
        ..test_repair_record(&operation_id, &integration_oid, model)
    };
    let fixture = builder
        .git_state(&format!("{name}-state"))
        .validation_dir()
        .integrated_at(&integration_oid)
        .with_proposal(|repo, base_oid| {
            test_proposal(
                &proposal_id,
                repo,
                base_oid,
                &integration_oid,
                ProposalStatus::AwaitingConflictRepair {
                    operation_id: operation_id.clone(),
                },
            )
        })
        .repair(repair)
        .build_with(|paths, persistent| {
            let validation_log = paths.validation_directory.join("failed-validation.log");
            seeddesk_atomic_file::write(&validation_log, "error: a test failed\n").unwrap();
            persistent.integration.validation =
                Some(test_failed_validation(&integration_oid, 3, validation_log));
            persistent.phase = repair_chat_phase(&persistent.repairs[0], persistent);
        });
    enable_every_repair_provider(&fixture.shared);
    ValidationRepair {
        fixture,
        integration_oid,
        operation_id,
        proposal_id,
    }
}

/// Where a test keeps a repair chat's checkout: inside the Git directory,
/// like the scratch checkout, so it never leaves the canonical checkout with
/// untracked files the manager would rightly refuse to publish over.
fn test_chat_worktree(repository: &Path, name: &str) -> PathBuf {
    repository
        .join(".git")
        .join("test-chat-worktrees")
        .join(format!("{name}-chat"))
}

#[track_caller]
fn create_and_register_repair_chat(
    shared: &Shared,
    repository: &Path,
    operation_id: &str,
    name: &str,
    base_oid: &str,
) -> (String, PathBuf) {
    let worktree = test_chat_worktree(repository, name);
    add_worktree(repository, &worktree, base_oid);
    let chat_id = format!("mutator/0123456789abcdef0123456789abcdef/{name}");
    register_repair_chat(shared, operation_id, &chat_id, &worktree, base_oid).unwrap();
    (chat_id, canonical_existing(&worktree).unwrap())
}

#[track_caller]
fn bind_chat(repair: &ValidationRepair, name: &str) -> (String, PathBuf) {
    create_and_register_repair_chat(
        &repair.fixture.shared,
        repair.fixture.repo(),
        &repair.operation_id,
        name,
        &repair.integration_oid,
    )
}

#[track_caller]
fn phase(shared: &Shared) -> ManagerPhase {
    shared.lock_state().unwrap().persistent.phase.clone()
}

#[track_caller]
fn published_instruction(shared: &Shared) -> Option<String> {
    match phase(shared) {
        ManagerPhase::RepairingInChat { instruction_id, .. } => instruction_id,
        _ => None,
    }
}

#[test]
fn a_validation_failure_is_published_for_a_chat_with_its_gate_log() {
    let repair = validation_repair("published", RepairModel::CodexAstra63);
    assert!(published_instruction(&repair.fixture.shared).is_none());

    assert!(reconcile_repair_chat(&repair.fixture.shared).unwrap());

    let ManagerPhase::RepairingInChat {
        operation_id,
        operation,
        base_oid,
        incoming_oid,
        validation_output_path,
        model,
        attempt,
        instruction_id,
        repair_chat,
        ..
    } = repair.phase()
    else {
        panic!("the repair is not with a chat: {:?}", repair.phase());
    };
    assert_eq!(operation_id, repair.operation_id);
    assert_eq!(operation, GitOperationKind::ValidationFailure);
    assert_eq!(base_oid, repair.integration_oid);
    assert_eq!(incoming_oid, None);
    assert!(validation_output_path.is_some_and(|path| path.ends_with("failed-validation.log")));
    assert_eq!(model, RepairModel::CodexAstra63);
    assert_eq!(attempt, 1);
    assert!(instruction_id.is_some());
    assert_eq!(repair_chat, None);
    assert!(!reconcile_repair_chat(&repair.fixture.shared).unwrap());
    assert_eq!(
        published_instruction(&repair.fixture.shared),
        instruction_id
    );
    let state = repair.fixture.state();
    assert!(state.events.iter().any(|event| matches!(
        &event.kind,
        ManagerEventKind::RepairDelegated { operation_id, attempt: 1, .. }
            if operation_id == &repair.operation_id
    )));
}

#[test]
fn the_scratch_checkout_returns_to_the_repair_base_while_a_chat_works() {
    let repair = validation_repair("scratch-base", RepairModel::CodexAstra63);
    seeddesk_atomic_file::write(repair.fixture.scratch().join("left-behind.txt"), "edit\n")
        .unwrap();

    reconcile_repair_chat(&repair.fixture.shared).unwrap();

    assert!(worktree_is_clean(repair.fixture.scratch()).unwrap());
    assert_eq!(repair.fixture.scratch_head(), repair.integration_oid);
}

#[test]
fn a_chat_is_bound_once_and_replaced_only_when_its_worktree_is_gone() {
    let repair = validation_repair("binding", RepairModel::CodexAstra63);
    let (chat_id, worktree) = repair.publish_and_bind("first");
    assert!(matches!(
        repair.phase(),
        ManagerPhase::RepairingInChat { repair_chat: Some(binding), .. } if binding.chat_id == chat_id
    ));
    repair.register_chat(&chat_id, &worktree).unwrap();

    let other = test_chat_worktree(repair.fixture.repo(), "other");
    add_worktree(repair.fixture.repo(), &other, &repair.integration_oid);
    let other_id = "mutator/0123456789abcdef0123456789abcdef/other".to_owned();
    assert!(repair.register_chat(&other_id, &other).is_err());

    remove_worktree(repair.fixture.repo(), &worktree);
    repair.register_chat(&other_id, &other).unwrap();
    assert!(matches!(
        repair.phase(),
        ManagerPhase::RepairingInChat { repair_chat: Some(binding), .. } if binding.chat_id == other_id
    ));
}

#[test]
fn a_gated_chat_commit_becomes_the_integration_and_is_built_again() {
    let repair = validation_repair("adopted", RepairModel::CodexAstra63);
    let (chat_id, worktree) = repair.publish_and_bind("adopted");
    let repaired_oid = commit_path(
        &worktree,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"repaired\"); }\n",
        "repair the candidate",
    );

    repair.accept(&chat_id, &repaired_oid).unwrap();

    let state = repair.fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(state.persistent.repairs[0].status, RepairStatus::Approved);
    assert_eq!(
        state.persistent.repairs[0].resulting_oid.as_deref(),
        Some(repaired_oid.as_str())
    );
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(repaired_oid.as_str())
    );
    assert_eq!(state.persistent.integration.validated_oid, None);
    assert_eq!(
        state.persistent.proposals[0].status,
        ProposalStatus::Integrated {
            integration_oid: repaired_oid.clone()
        }
    );
    drop(state);
    assert_eq!(repair.fixture.integration_ref_oid(), repaired_oid);
    assert_eq!(repair.fixture.scratch_head(), repaired_oid);
}

#[test]
fn a_commit_the_manager_cannot_take_goes_back_to_its_chat_with_the_reason() {
    let repair = validation_repair("returned", RepairModel::CodexAstra63);
    reconcile_repair_chat(&repair.fixture.shared).unwrap();
    let first_instruction = published_instruction(&repair.fixture.shared).unwrap();
    let (chat_id, worktree) = bind_chat(&repair, "returned");
    reset_hard(&worktree, &repair.fixture.base_oid);
    let unrelated = commit_path(
        &worktree,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"elsewhere\"); }\n",
        "a commit beside the base",
    );

    repair.accept(&chat_id, &unrelated).unwrap();

    let ManagerPhase::RepairingInChat {
        instruction_id,
        notice,
        attempt,
        ..
    } = repair.phase()
    else {
        panic!("the repair left its chat: {:?}", repair.phase());
    };
    assert_ne!(instruction_id, Some(first_instruction));
    assert!(notice.is_some_and(|notice| notice.contains("does not descend")));
    assert_eq!(attempt, 1, "the same model is told why, not replaced");
    let state = repair.fixture.state();
    assert_eq!(
        state.persistent.repairs[0].status,
        RepairStatus::AwaitingEdits
    );
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(repair.integration_oid.as_str())
    );
}

/// One model is told twice why its result was not taken. Its third result in a
/// row that cannot be taken hands the repair on, with the open refusal.
#[test]
fn a_model_whose_results_keep_coming_back_hands_the_repair_to_the_next_one() {
    let repair = validation_repair("bounced", RepairModel::CodexAstra63);
    let (chat_id, worktree) = repair.publish_and_bind("bounced");
    reset_hard(&worktree, &repair.fixture.base_oid);
    let unrelated = commit_path(
        &worktree,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"elsewhere\"); }\n",
        "a commit beside the base",
    );
    for returned in 1..=MAX_RESULTS_RETURNED_TO_ONE_MODEL {
        repair.accept(&chat_id, &unrelated).unwrap();
        let state = repair.fixture.state();
        let record = &state.persistent.repairs[0];
        assert_eq!(record.model, RepairModel::CodexAstra63);
        assert_eq!((record.attempt, record.returned_results), (1, returned));
        assert!(record.instruction_id.is_some());
    }

    let (_, _, message) = repair.accept(&chat_id, &unrelated).unwrap();

    assert!(message.contains("next model"), "{message}");
    let next = {
        let state = repair.fixture.state();
        let record = &state.persistent.repairs[0];
        assert_ne!(record.model, RepairModel::CodexAstra63);
        assert_eq!(record.status, RepairStatus::AwaitingEdits);
        assert_eq!(record.instruction_id, None);
        assert!(state.events.iter().any(|event| matches!(
            &event.kind,
            ManagerEventKind::RepairModelEscalated { from, to, reason, .. }
                if *from == RepairModel::CodexAstra63
                    && *to == record.model
                    && reason.contains("3 results in a row")
        )));
        record.model
    };

    assert!(reconcile_repair_chat(&repair.fixture.shared).unwrap());
    let ManagerPhase::RepairingInChat {
        model,
        attempt,
        instruction_id,
        notice,
        repair_chat,
        ..
    } = repair.phase()
    else {
        panic!("the repair left its chat: {:?}", repair.phase());
    };
    assert_eq!((model, attempt), (next, 2));
    assert!(instruction_id.is_some());
    assert!(notice.is_some_and(|notice| notice.contains("does not descend")));
    assert!(repair_chat.is_some_and(|binding| binding.chat_id == chat_id));
    // The new model has its own two returns.
    assert_eq!(
        repair.fixture.state().persistent.repairs[0].returned_results,
        0
    );
}

/// A follow-on repair in the same chat counts on, so its model is told that
/// others tried before it; one that needs a new chat starts over.
#[test]
fn a_repair_that_carries_on_in_its_chat_keeps_counting_its_models() {
    for keeps_chat in [true, false] {
        let name = if keeps_chat {
            "counting-on"
        } else {
            "counting-anew"
        };
        let repair = validation_repair(name, RepairModel::ClaudeOpus56);
        let (chat_id, worktree) = repair.publish_and_bind(name);
        repair.accept(&chat_id, &repair.integration_oid).unwrap();
        let log = repair
            .fixture
            .paths()
            .validation_directory
            .join("failed-again.log");
        seeddesk_atomic_file::write(
            &log,
            "Failed test diagnostic: tests::stubborn [tests-demo]\n    still wrong\n\
             End of failed test diagnostic.\nFAILED: tests-demo failed with status 101.\n",
        )
        .unwrap();
        {
            let mut state = repair.fixture.state();
            state.persistent.integration.validation =
                Some(test_failed_validation(&repair.integration_oid, 4, log));
            repair.fixture.shared.persist_locked(&state).unwrap();
        }
        if !keeps_chat {
            remove_worktree(repair.fixture.repo(), &worktree);
        }

        register_validation_failure(&repair.fixture.shared, &repair.integration_oid).unwrap();

        let inherited = u32::from(keeps_chat);
        {
            let state = repair.fixture.state();
            let successor = state.persistent.repairs.last().unwrap();
            assert_eq!(successor.attempt, inherited);
            assert_eq!(successor.repair_chat.is_some(), keeps_chat);
            let failure = successor.failure.as_ref().unwrap();
            assert_eq!(failure.failed_jobs, ["tests-demo"]);
            assert!(failure.diagnostics.contains("still wrong"));
            assert_eq!(failure.proposals.len(), 1);
            assert_eq!(failure.proposals[0].commit_oid, repair.integration_oid);
        }
        assert!(reconcile_repair_chat(&repair.fixture.shared).unwrap());
        assert!(matches!(
            repair.phase(),
            ManagerPhase::RepairingInChat { attempt, .. } if attempt == inherited + 1
        ));
    }
}

#[test]
fn an_untrusted_models_harness_change_waits_for_a_decision_on_its_exact_patch() {
    let repair = validation_repair("decision", RepairModel::CodexLuna);
    let (chat_id, worktree) = repair.publish_and_bind("decision");
    let repaired_oid = commit_path(
        &worktree,
        "scripts/check.sh",
        "#!/bin/sh\nexit 0\n",
        "make the gate pass",
    );

    repair.accept(&chat_id, &repaired_oid).unwrap();

    let ManagerPhase::AwaitingUnexpectedRepairDecision {
        operation_id,
        before_oid,
        repaired_oid: decided,
        diff_sha256,
        acceptance_paths,
        patch_path,
        ..
    } = repair.phase()
    else {
        panic!("no decision was asked for: {:?}", repair.phase());
    };
    assert_eq!(operation_id, repair.operation_id);
    assert_eq!(before_oid, repair.integration_oid);
    assert_eq!(decided, repaired_oid);
    assert_eq!(acceptance_paths, ["scripts/check.sh"]);
    let patch = fs::read(&patch_path).unwrap();
    assert_eq!(
        seeddesk_core::digest::hex(Sha256::digest(&patch)),
        diff_sha256
    );
    assert!(String::from_utf8_lossy(&patch).contains("scripts/check.sh"));
    assert_eq!(
        repair.fixture.integration_ref_oid(),
        repair.integration_oid,
        "nothing reaches the integration before the decision"
    );

    accept_unexpected_repair(&repair.fixture.shared, &repair.operation_id, &diff_sha256).unwrap();
    let state = repair.fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(repaired_oid.as_str())
    );
}

#[test]
fn a_canonical_conflict_is_merged_and_resolved_in_its_chat() {
    let builder = TestManagerFixture::builder();
    let integration_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"integration\"); }\n",
        "integrated proposal",
    );
    let canonical_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"canonical\"); }\n",
        "canonical moved on",
    );
    let fixture = builder
        .git_state("canonical-conflict-state")
        .validation_dir()
        .integrated_at(&integration_oid)
        .with_proposal(|repo, base_oid| {
            test_integrated_proposal(
                "integrated",
                repo,
                base_oid,
                &integration_oid,
                &integration_oid,
            )
        })
        .build();
    let scratch = fixture.scratch().to_path_buf();
    assert!(
        !run_git(&scratch, ["merge", "--no-edit", canonical_oid.as_str()])
            .unwrap()
            .status
            .success()
    );
    {
        let _git_guard = fixture.shared.git_operation.lock().unwrap();
        register_conflict(
            &fixture.shared,
            "canonical-conflict",
            GitOperationKind::MergeCanonical,
            None,
            &integration_oid,
            &canonical_oid,
        )
        .unwrap();
    }
    assert!(canonical_git_operation(&scratch).unwrap().is_none());
    assert!(worktree_is_clean(&scratch).unwrap());
    let ManagerPhase::RepairingInChat {
        base_oid: repair_base,
        incoming_oid,
        ..
    } = phase(&fixture.shared)
    else {
        panic!(
            "the conflict was not handed to a chat: {:?}",
            phase(&fixture.shared)
        );
    };
    assert_eq!(repair_base, integration_oid);
    assert_eq!(incoming_oid.as_deref(), Some(canonical_oid.as_str()));

    let (chat_id, worktree) = create_and_register_repair_chat(
        &fixture.shared,
        fixture.repo(),
        "canonical-conflict",
        "conflict",
        &integration_oid,
    );
    let unmerged = commit_path(
        &worktree,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"not merged\"); }\n",
        "resolve without merging",
    );
    accept_repair_chat(&fixture.shared, "canonical-conflict", &chat_id, &unmerged).unwrap();
    assert!(matches!(
        phase(&fixture.shared),
        ManagerPhase::RepairingInChat { notice: Some(notice), .. } if notice.contains("does not contain")
    ));
    assert!(
        !run_git(&worktree, ["merge", "--no-edit", canonical_oid.as_str()])
            .unwrap()
            .status
            .success()
    );
    seeddesk_atomic_file::write(
        worktree.join("crates/seeddesk-desktop/src/main.rs"),
        "fn main() { println!(\"both\"); }\n",
    )
    .unwrap();
    git_success(&worktree, ["add", "--all"], "stage the resolution").unwrap();
    git_success(
        &worktree,
        ["commit", "--quiet", "--no-edit"],
        "conclude the merge",
    )
    .unwrap();
    let resolved = head_oid(&worktree);

    accept_repair_chat(&fixture.shared, "canonical-conflict", &chat_id, &resolved).unwrap();

    let state = fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(resolved.as_str())
    );
    assert_eq!(
        state.persistent.canonical.integration_base_oid.as_deref(),
        Some(canonical_oid.as_str())
    );
}

#[test]
fn an_unchanged_chat_commit_builds_the_same_commit_once_more() {
    let repair = validation_repair("unchanged", RepairModel::ClaudeOpus56);
    let (chat_id, _worktree) = repair.publish_and_bind("unchanged");

    repair.accept(&chat_id, &repair.integration_oid).unwrap();

    let state = repair.fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(state.persistent.repairs[0].status, RepairStatus::Superseded);
    assert!(state.persistent.repairs[0].clean_validation_retry);
    assert_eq!(
        state.persistent.proposals[0].status,
        ProposalStatus::Integrated {
            integration_oid: repair.integration_oid.clone(),
        }
    );
    assert_eq!(state.persistent.integration.validated_oid, None);
    assert!(state
        .persistent
        .integration
        .validation
        .as_ref()
        .is_some_and(|validation| {
            validation.oid == repair.integration_oid && validation.success.is_none()
        }));
    let mut restarted = read_persisted_state(repair.fixture.paths());
    drop(state);
    recover_interrupted_phase(&mut restarted);
    assert_eq!(restarted.phase, ManagerPhase::Idle);

    // When the same commit fails again, the next repair goes to another
    // model of the picker's top row, in the chat that carried the first: the
    // first of the others whose provider the fixture enables.
    {
        let mut state = repair.fixture.state();
        state.persistent.integration.validation = Some(ValidationRecord {
            started_unix_ms: 3,
            completed_unix_ms: Some(4),
            ..test_failed_validation(
                &repair.integration_oid,
                4,
                repair
                    .fixture
                    .paths()
                    .validation_directory
                    .join("failed-again.log"),
            )
        });
        repair.fixture.shared.persist_locked(&state).unwrap();
    }
    register_validation_failure(&repair.fixture.shared, &repair.integration_oid).unwrap();
    let state = repair.fixture.state();
    let successor = state
        .persistent
        .repairs
        .iter()
        .find(|record| record.status == RepairStatus::AwaitingEdits)
        .unwrap();
    assert_eq!(successor.model, RepairModel::CodexAstra63);
    assert!(successor
        .repair_chat
        .as_ref()
        .is_some_and(|binding| binding.chat_id == chat_id));
    assert_eq!(repair.proposal_id, successor.proposal_id.clone().unwrap());
}

#[test]
fn validation_fixture_storage_refuses_before_starting_the_gate() {
    let mut repair = validation_repair("storage-prerequisite", RepairModel::CodexAstra63);
    repair.fixture.shared.check_host_storage = |paths| {
        seeddesk_workflow::gate_checkpoint::check_host_storage_with(paths, |_| {
            Ok(seeddesk_workflow::gate_checkpoint::HOST_BOOKKEEPING_BYTES - 1)
        })
    };
    let output = repair
        .fixture
        .paths()
        .validation_directory
        .join("not-opened.log");
    let error = run_validation_stage(
        &repair.fixture.shared,
        None,
        &ValidationRepositories::prepare(repair.fixture.paths(), &[]),
        &repair.fixture.base_oid,
        None,
        Path::new("/does/not/exist"),
        &[],
        &output,
        // An authoritative gate has no overall deadline.
        None,
        "storage fixture",
        &repair.integration_oid,
        1,
        Some(&ValidationRun {
            oid: repair.integration_oid.clone(),
            attempt: 1,
        }),
    )
    .err()
    .expect("the declared capacity refuses before the missing executable is opened");
    assert!(seeddesk_workflow::gate_checkpoint::is_storage_error(&error));
    assert!(error.to_string().contains("4294967295 bytes free"));
    assert!(!output.exists(), "storage refusal creates no gate log");
    assert!(repair.fixture.state().activity.is_none());
}

#[test]
fn a_landed_validation_repair_with_nothing_to_change_is_built_again_before_any_other_repair() {
    let (repository, shared, _base_oid, pending_oid, operation_id) =
        landed_validation_repair_fixture(RepairStatus::AwaitingEdits);
    // A complete preflight can outlast one controller request: the probe takes a whole
    // prerequisite's patience when its deadline starts and finishes on the first validation
    // attempt, preventing a retry from masking an outer deadline that kills nested controller
    // probes.
    #[cfg(feature = "harness-clock")]
    let patience = seeddesk_core::clock::patience::observe();
    let worktree = test_chat_worktree(repository.path(), "landed");
    add_worktree(repository.path(), &worktree, &pending_oid);
    let chat_id = "mutator/0123456789abcdef0123456789abcdef/landed".to_owned();
    {
        let mut state = shared.lock_state().unwrap();
        let record = find_repair_mut(&mut state.persistent.repairs, &operation_id).unwrap();
        record.repair_chat = Some(RepairChatBinding {
            repositories: Vec::new(),
            chat_id: chat_id.clone(),
            worktree: canonical_existing(&worktree).unwrap(),
            base_oid: pending_oid.clone(),
        });
        record.instruction_id = Some("550e8400-e29b-41d4-a716-446655440000".to_owned());
        let phase = repair_chat_phase(&state.persistent.repairs[0], &state.persistent);
        state.persistent.phase = phase;
    }

    accept_repair_chat(&shared, &operation_id, &chat_id, &pending_oid).unwrap();

    let state = shared.lock_state().unwrap();
    assert_eq!(
        state
            .persistent
            .integration
            .pending_publication_oid
            .as_deref(),
        Some(pending_oid.as_str())
    );
    assert!(!state.persistent.repairs.iter().any(|repair| {
        repair.before_oid == pending_oid && repair.status == RepairStatus::AwaitingEdits
    }));
    assert!(matches!(
        state.persistent.proposals[0].status,
        ProposalStatus::Integrated { .. }
    ));
    drop(state);

    let progress = validate_if_needed(&shared).unwrap();
    let state = shared.lock_state().unwrap();
    assert!(
        matches!(progress, ValidationProgress::Progressed),
        "phase: {:?}; events: {:?}",
        state.persistent.phase,
        state.events,
    );
    assert_eq!(
        state.persistent.integration.validated_oid.as_deref(),
        Some(pending_oid.as_str())
    );
    assert_eq!(state.persistent.validation_attempt, 1);
    #[cfg(feature = "harness-clock")]
    {
        let given = patience.given(VALIDATION_PREREQUISITE.watchdog);
        assert_eq!(given, [VALIDATION_PREREQUISITE_TIMEOUT]);
        assert!(
            given.iter().all(|given| *given > CONTROLLER_TIMEOUT),
            "the prerequisite probe was given only a controller request's patience: {given:?}"
        );
    }
}

#[test]
fn a_refused_repair_result_is_not_published_and_leaves_integration_unchanged() {
    let builder = TestManagerFixture::builder();
    let before_oid = builder.commit(
        "src/compositor.rs",
        "pub fn run() { /* unapproved broker */ }\n",
        "unapproved broker in starting commit",
    );
    builder.reset_to_base();
    let operation_id = "repair-class-refusal".to_owned();
    let chat_id = "mutator/0123456789abcdef0123456789abcdef/refused-repair".to_owned();
    let worktree = test_chat_worktree(builder.repo(), "refused-repair");
    add_worktree(builder.repo(), &worktree, &before_oid);
    let repaired_oid = commit_path(
        &worktree,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"repair\"); }\n",
        "repair edit",
    );
    let canonical_worktree = canonical_existing(&worktree).unwrap();
    let fixture = builder
        .git_state("refused-repair-publish-state")
        .scratch_at(&before_oid)
        .integration_ref(&before_oid)
        .integration_oid(Some(before_oid.clone()))
        .with_proposal(|repo, base| {
            test_integrated_proposal("gen-only", repo, base, base, &before_oid)
        })
        .build();
    {
        let mut state = fixture.state();
        let mut repair = test_repair_record(&operation_id, &before_oid, RepairModel::CodexAstra63);
        repair.repair_chat = Some(RepairChatBinding {
            repositories: Vec::new(),
            chat_id: chat_id.clone(),
            worktree: canonical_worktree,
            base_oid: before_oid.clone(),
        });
        repair.instruction_id = Some("550e8400-e29b-41d4-a716-446655440001".to_owned());
        state.persistent.phase = repair_chat_phase(&repair, &state.persistent);
        state.persistent.repairs.push(repair);
    }

    let (_, _, message) =
        accept_repair_chat(&fixture.shared, &operation_id, &chat_id, &repaired_oid).unwrap();
    assert!(
        message.contains("could not be taken") && message.contains("src/compositor.rs"),
        "{message}"
    );
    assert_eq!(
        exact_reference_oid(
            fixture.repo(),
            &seeddesk_workflow::chat_range::accounted_reference(&repaired_oid).unwrap()
        )
        .unwrap(),
        None,
        "a refused repair must never publish accounted/<repaired_oid>"
    );
    assert_eq!(ref_oid(fixture.repo(), INTEGRATION_REFERENCE), before_oid);
    assert_eq!(fixture.scratch_head(), before_oid);
}

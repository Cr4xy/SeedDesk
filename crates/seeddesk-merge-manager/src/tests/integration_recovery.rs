use super::*;

#[track_caller]
fn hold_integration_ref_lock(repository: &Path) -> PathBuf {
    write_git_ref_lock(repository, INTEGRATION_REFERENCE)
}

#[track_caller]
fn hold_index_lock(worktree: &Path) -> PathBuf {
    write_git_ref_lock(worktree, "index")
}

#[track_caller]
fn write_foreign_scratch_sentinel(scratch: &Path, name: &str, contents: &str) -> PathBuf {
    fs::create_dir_all(scratch).unwrap();
    let sentinel = scratch.join(name);
    seeddesk_atomic_file::write(&sentinel, contents).unwrap();
    sentinel
}

#[track_caller]
fn obstruct_vm_cache_path(root: &Path) {
    fs::create_dir_all(root.join("tests/vm")).unwrap();
    seeddesk_atomic_file::write(root.join("tests/vm/cache"), "not a directory\n").unwrap();
}

#[track_caller]
fn assert_idle_synced_at(fixture: &TestManagerFixture, expected_oid: &str) {
    let state = fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(expected_oid)
    );
    assert_eq!(
        state.persistent.canonical.integration_base_oid.as_deref(),
        Some(expected_oid)
    );
}

#[track_caller]
fn install_rewritten_root(repository: &Path, path: &str, contents: &str, message: &str) -> String {
    let target = repository.join(path);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(target, contents).unwrap();
    git_success(repository, ["add", "--all"], "stage rewritten root").unwrap();
    let tree = git_stdout(repository, ["write-tree"]).unwrap();
    let rewritten_oid =
        git_stdout(repository, ["commit-tree", tree.as_str(), "-m", message]).unwrap();
    reset_hard(repository, &rewritten_oid);
    rewritten_oid
}

#[test]
fn initialization_adopts_valid_pre_state_worktree_and_preserves_foreign_partial_one() {
    let (repository, base_oid) = initialize_repository();
    let manager_root = TempDir::new().unwrap();

    let valid_shared = test_manager_for(
        repository.path(),
        Some(&manager_root.path().join("valid-manager-state")),
        &base_oid,
        ManagerPhase::Idle,
        |paths, state| {
            add_worktree(repository.path(), &paths.scratch_worktree, &base_oid);
            clear_integration_state(state);
        },
    );
    let observation = inspect_canonical(repository.path()).unwrap();
    assert!(matches!(
        initialize_integration_if_needed(&valid_shared, &observation).unwrap(),
        IntegrationInitializationProgress::Progressed
    ));
    assert_eq!(
        valid_shared
            .lock_state()
            .unwrap()
            .persistent
            .integration
            .oid
            .as_deref(),
        Some(base_oid.as_str())
    );

    let partial_shared = test_manager_for(
        repository.path(),
        Some(&manager_root.path().join("partial-manager-state")),
        &base_oid,
        ManagerPhase::Idle,
        |paths, state| {
            write_foreign_scratch_sentinel(&paths.scratch_worktree, "partial", "junk\n");
            clear_integration_state(state);
        },
    );
    assert!(!recover_startup_scratch(&partial_shared).unwrap());
    assert!(partial_shared
        .paths
        .scratch_worktree
        .join("partial")
        .is_file());
    assert!(matches!(
        partial_shared.lock_state().unwrap().persistent.phase,
        ManagerPhase::WaitingForRetryableOperation { .. }
    ));

    // Once the user removes the foreign content, the ordinary timed retry
    // may remove the now-empty partial directory and initialize exactly at
    // canonical HEAD without an explicit resume.
    fs::remove_file(partial_shared.paths.scratch_worktree.join("partial")).unwrap();
    assert!(recover_startup_scratch(&partial_shared).unwrap());
    assert!(!partial_shared.paths.scratch_worktree.exists());
    assert!(matches!(
        initialize_integration_if_needed(&partial_shared, &observation).unwrap(),
        IntegrationInitializationProgress::Progressed
    ));
    assert_eq!(head_oid(&partial_shared.paths.scratch_worktree), base_oid);
}

#[test]
fn clean_unpersisted_initial_scratch_follows_advanced_canonical_head() {
    let fixture = TestManagerFixture::builder()
        .git_state("initialization-crash-state")
        .with_scratch()
        .uninitialized_integration()
        .with_proposal(|repo, base_oid| {
            test_proposal(
                "manual-only-before-initialization",
                repo,
                base_oid,
                base_oid,
                ProposalStatus::Blocked {
                    reason: "manual integration required".to_owned(),
                },
            )
        })
        .build_with(|_, persistent| {
            persistent.integration.validated_oid = None;
            persistent.integration.pending_publication_oid = None;
            persistent.integration.prepared_candidate_id = None;
            persistent.integration.expected_canonical_candidate_id = None;
            persistent.integration.validation = None;
        });
    let advanced_oid = fixture.commit(
        "docs/AFTER-INITIALIZATION-CRASH.md",
        "canonical advanced after scratch creation\n",
        "advance after initialization crash",
    );
    let observation = inspect_canonical(fixture.repo()).unwrap();

    assert!(matches!(
        initialize_integration_if_needed(&fixture.shared, &observation).unwrap(),
        IntegrationInitializationProgress::Progressed
    ));
    assert_eq!(fixture.scratch_head(), advanced_oid);
    assert_eq!(fixture.integration_ref_oid(), advanced_oid);
    let state = fixture.state();
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(advanced_oid.as_str())
    );
    assert_eq!(
        state.persistent.canonical.integration_base_oid.as_deref(),
        Some(advanced_oid.as_str())
    );
}

#[test]
fn attached_same_repository_scratch_is_never_reset() {
    let attached_branch = "manager-attached-scratch-test";
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let fixture = builder
        .git_state("attached-scratch-state")
        .build_with(|paths, persistent| {
            add_branch_worktree(
                &persistent.repository_root,
                &paths.scratch_worktree,
                attached_branch,
                &base_oid,
            );
        });
    let advanced_oid = fixture.commit(
        "docs/ATTACHED-SCRATCH-TARGET.md",
        "must not move the attached branch\n",
        "create attached scratch reset target",
    );

    assert!(!scratch_is_same_repository(&fixture.shared).unwrap());
    let error = reset_scratch_to(&fixture.shared, &advanced_oid).unwrap_err();
    assert!(format!("{error:#}").contains("unverified manager scratch"));
    assert_eq!(ref_oid(fixture.repo(), attached_branch), fixture.base_oid);
    assert_eq!(fixture.scratch_head(), fixture.base_oid);
}

#[test]
fn symlinked_scratch_git_pointer_is_preserved_and_never_mutated() {
    let fixture = TestManagerFixture::builder()
        .git_state("symlinked-scratch-pointer-state")
        .with_scratch()
        .build_with(|paths, _| {
            let git_pointer = paths.scratch_worktree.join(".git");
            let redirected_pointer = paths.scratch_worktree.join(".git-real");
            fs::rename(&git_pointer, &redirected_pointer).unwrap();
            std::os::unix::fs::symlink(".git-real", &git_pointer).unwrap();
        });
    let git_pointer = fixture.scratch().join(".git");
    let advanced_oid = fixture.commit(
        "docs/SYMLINKED-SCRATCH-TARGET.md",
        "must not mutate redirected Git metadata\n",
        "create symlinked scratch reset target",
    );

    assert!(!scratch_is_same_repository(&fixture.shared).unwrap());
    let error = reset_scratch_to(&fixture.shared, &advanced_oid).unwrap_err();
    assert!(format!("{error:#}").contains("unverified manager scratch"));
    assert!(fs::symlink_metadata(&git_pointer)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fixture.integration_ref_oid(), fixture.base_oid);
    assert_eq!(fixture.scratch_head(), fixture.base_oid);
}

#[test]
fn persisted_idle_foreign_directory_waits_then_reconstructs_exact_oid() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let fixture = builder
        .git_state("idle-foreign-state")
        .integration_ref(&base_oid)
        .build();
    let sentinel =
        write_foreign_scratch_sentinel(fixture.scratch(), "foreign-sentinel", "never delete me\n");

    assert!(!recover_startup_scratch(&fixture.shared).unwrap());
    assert!(sentinel.is_file());
    assert_eq!(fixture.integration_ref_oid(), fixture.base_oid);
    assert!(matches!(
        fixture.state().persistent.phase,
        ManagerPhase::WaitingForRetryableOperation { .. }
    ));

    fs::remove_file(&sentinel).unwrap();
    assert!(recover_startup_scratch(&fixture.shared).unwrap());
    assert!(scratch_is_same_repository(&fixture.shared).unwrap());
    assert_eq!(fixture.scratch_head(), fixture.base_oid);
}

#[test]
fn persisted_dirty_scratch_waits_without_resetting_to_advanced_canonical() {
    let mut builder = TestManagerFixture::builder();
    builder.advance_base(".gitignore", "tests/vm/cache\n", "ignore VM cache");
    let dirty_contents = "fn main() { println!(\"private dirty edit\"); }\n";
    let fixture = builder
        .git_state("dirty-scratch-state")
        .with_scratch()
        .build_with(|paths, _| {
            seeddesk_atomic_file::write(
                paths
                    .scratch_worktree
                    .join("crates/seeddesk-desktop/src/main.rs"),
                dirty_contents,
            )
            .unwrap();
            seeddesk_atomic_file::write(
                paths.scratch_worktree.join("private-untracked.txt"),
                "private untracked edit\n",
            )
            .unwrap();
        });
    let untracked = fixture.scratch().join("private-untracked.txt");
    let advanced_oid = fixture.commit(
        "docs/CANONICAL-ADVANCE.md",
        "canonical advanced\n",
        "advance canonical",
    );

    assert!(!reconcile_once(&fixture.shared).unwrap());
    assert_eq!(fixture.scratch_head(), fixture.base_oid);
    assert_eq!(
        fs::read_to_string(
            fixture
                .scratch()
                .join("crates/seeddesk-desktop/src/main.rs")
        )
        .unwrap(),
        dirty_contents
    );
    assert!(untracked.is_file());
    assert_eq!(fixture.integration_ref_oid(), fixture.base_oid);
    assert_eq!(
        fixture.state().persistent.canonical.observed_oid.as_deref(),
        Some(advanced_oid.as_str())
    );
    assert!(matches!(
        fixture.state().persistent.phase,
        ManagerPhase::WaitingForRetryableOperation { .. }
    ));
}

#[test]
fn prestate_dirty_scratch_is_preserved_until_it_is_clean() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let fixture = builder
        .git_state("dirty-prestate")
        .scratch_at(&base_oid)
        .uninitialized_integration()
        .build();
    let dirty_path = fixture
        .scratch()
        .join("crates/seeddesk-desktop/src/main.rs");
    seeddesk_atomic_file::write(&dirty_path, "fn main() { /* preserve me */ }\n").unwrap();
    let observation = inspect_canonical(fixture.repo()).unwrap();

    assert!(matches!(
        initialize_integration_if_needed(&fixture.shared, &observation).unwrap(),
        IntegrationInitializationProgress::Waiting
    ));
    assert_eq!(
        fs::read_to_string(&dirty_path).unwrap(),
        "fn main() { /* preserve me */ }\n"
    );
    assert_eq!(fixture.scratch_head(), fixture.base_oid);
    assert!(fixture.state().persistent.integration.oid.is_none());
}

#[test]
fn landed_scratch_with_an_operation_marker_is_not_adopted() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let advanced_oid = builder.commit("docs/LANDED.md", "landed\n", "advance canonical");
    let fixture = builder
        .git_state("operation-marker-state")
        .scratch_at(&advanced_oid)
        .integration_ref(&base_oid)
        .build_with(|paths, _| {
            seeddesk_atomic_file::write(
                test_git_path(&paths.scratch_worktree, "BISECT_LOG"),
                "synthetic unfinished operation\n",
            )
            .unwrap();
        });
    let observation = inspect_canonical(fixture.repo()).unwrap();

    assert!(matches!(
        initialize_integration_if_needed(&fixture.shared, &observation).unwrap(),
        IntegrationInitializationProgress::Waiting
    ));
    assert_eq!(fixture.integration_ref_oid(), fixture.base_oid);
    assert_eq!(
        fixture.state().persistent.integration.oid.as_deref(),
        Some(fixture.base_oid.as_str())
    );
    assert_eq!(fixture.scratch_head(), advanced_oid);
}

#[test]
fn vm_cache_setup_wait_stops_reconciliation_without_erasing_its_phase() {
    let mut builder = TestManagerFixture::builder();
    builder.advance_base(".gitignore", "tests/vm/cache\n", "ignore VM cache");
    let fixture = builder
        .git_state("vm-cache-wait-state")
        .with_scratch()
        .build();
    obstruct_vm_cache_path(fixture.scratch());

    assert!(!reconcile_once(&fixture.shared).unwrap());
    let state = fixture.state();
    assert!(matches!(
        state.persistent.phase,
        ManagerPhase::WaitingForValidationPrerequisite { ref oid, .. } if oid == &fixture.base_oid
    ));
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(fixture.base_oid.as_str())
    );
    assert_eq!(
        state.persistent.canonical.integration_base_oid.as_deref(),
        Some(fixture.base_oid.as_str())
    );
}

#[test]
fn startup_cache_outage_does_not_strand_an_interrupted_proposal() {
    let mut builder = TestManagerFixture::builder();
    builder.advance_base(".gitignore", "tests/vm/cache\n", "ignore VM cache");
    obstruct_vm_cache_path(builder.repo());
    let fixture = builder
        .git_state("startup-cache-state")
        .phase(ManagerPhase::PreparingProposal {
            proposal_id: "interrupted".to_owned(),
        })
        .with_proposal(|repo, base_oid| {
            test_approved_proposal(
                "interrupted",
                repo,
                base_oid,
                base_oid,
                ProposalStatus::Integrating,
            )
        })
        .build_with(|_, persistent| recover_interrupted_phase(persistent));

    recover_startup_scratch(&fixture.shared).unwrap();
    recover_interrupted_git_transaction(&fixture.shared).unwrap();
    assert_eq!(
        fixture.state().persistent.proposals[0].status,
        ProposalStatus::Queued
    );

    assert!(!reconcile_once(&fixture.shared).unwrap());
    let state = fixture.state();
    assert_eq!(state.persistent.proposals[0].status, ProposalStatus::Queued);
    assert!(matches!(
        state.persistent.phase,
        ManagerPhase::WaitingForValidationPrerequisite { ref oid, .. } if oid == &fixture.base_oid
    ));
}

#[test]
fn startup_scratch_recreation_preserves_an_existing_safety_block() {
    let mut builder = TestManagerFixture::builder();
    builder.advance_base(".gitignore", "tests/vm/cache\n", "ignore VM cache");
    obstruct_vm_cache_path(builder.repo());
    let blocked = ManagerPhase::Blocked {
        reason: "ambiguous durable state".to_owned(),
        recovery: "inspect it".to_owned(),
    };
    let fixture = builder
        .git_state("blocked-startup-state")
        .phase(blocked.clone())
        .build();

    recover_startup_scratch(&fixture.shared).unwrap();
    recover_interrupted_git_transaction(&fixture.shared).unwrap();
    assert!(!reconcile_once(&fixture.shared).unwrap());
    let state = fixture.state();
    assert!(!state.events.iter().any(|event| matches!(
        &event.kind,
        ManagerEventKind::ValidationPrerequisiteUnavailable { .. }
    )));
    assert_eq!(state.persistent.phase, blocked);
    drop(state);

    let foreign_shared = test_manager_for(
        fixture.repo(),
        Some(&fixture.repo().join(".git/blocked-foreign-startup-state")),
        &fixture.base_oid,
        blocked,
        |_, _| {},
    );
    let sentinel = write_foreign_scratch_sentinel(
        &foreign_shared.paths.scratch_worktree,
        "foreign-sentinel",
        "preserve blocked foreign path\n",
    );
    assert!(!recover_startup_scratch(&foreign_shared).unwrap());
    assert!(sentinel.is_file());
    assert!(matches!(
        foreign_shared.lock_state().unwrap().persistent.phase,
        ManagerPhase::Blocked { .. }
    ));
}

#[test]
fn canonical_rewrite_stays_blocked_and_does_not_touch_a_queued_proposal() {
    let mut builder = TestManagerFixture::builder();
    let base_oid = builder.advance_base(".gitignore", "tests/vm/cache/\n", "ignore VM cache");
    let integration_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"integration\"); }\n",
        "integration commit",
    );
    install_rewritten_root(
        builder.repo(),
        "docs/REWRITTEN.md",
        "rewritten root\n",
        "rewritten root",
    );

    let fixture = builder
        .git_state("rewrite-manager-state")
        .integrated_at(&integration_oid)
        .with_proposal(|repo, _| {
            test_approved_proposal(
                "queued-after-rewrite",
                repo,
                &base_oid,
                &integration_oid,
                ProposalStatus::Queued,
            )
        })
        .build();

    assert!(!reconcile_once(&fixture.shared).unwrap());
    let state = fixture.state();
    assert!(matches!(
        state.persistent.phase,
        ManagerPhase::Blocked { ref reason, .. } if reason.contains("history was rewritten")
    ));
    assert_eq!(state.persistent.proposals[0].status, ProposalStatus::Queued);
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(integration_oid.as_str())
    );
}

#[test]
fn canonical_adoption_serializes_a_concurrent_proposal_approval() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let proposal_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"proposal awaiting approval\"); }\n",
        "proposal awaiting approval",
    );
    let adopted_oid = install_rewritten_root(
        builder.repo(),
        "docs/ADOPTED.md",
        "adopted rewritten root\n",
        "adopted rewritten root",
    );

    let fixture = builder
        .git_state("adoption-race-state")
        .with_scratch()
        .phase(ManagerPhase::Blocked {
            reason: "canonical history was rewritten".to_owned(),
            recovery: "explicitly adopt it".to_owned(),
        })
        .build_with(|_, persistent| {
            let mut proposal = test_proposal(
                "approval-during-adoption",
                &persistent.repository_root,
                &base_oid,
                &proposal_oid,
                ProposalStatus::AwaitingApproval,
            );
            proposal.approved_unix_ms = None;
            persistent.proposals.push(proposal);
        });
    let shared = Arc::new(fixture.shared);

    let (confirmed_sender, confirmed_receiver) = std::sync::mpsc::sync_channel(0);
    let (release_sender, release_receiver) = std::sync::mpsc::sync_channel(0);
    let approval_shared = Arc::clone(&shared);
    let approval_oid = proposal_oid.clone();
    let approval = thread::spawn(move || {
        approve_proposal_with_confirmation(
            &approval_shared,
            "approval-during-adoption",
            &approval_oid,
            TEST_CANDIDATE_ID,
            TEST_ACTIVATION_TOKEN,
            |_, _, _| {
                confirmed_sender.send(()).unwrap();
                release_receiver.recv().unwrap();
                Ok(())
            },
        )
    });
    confirmed_receiver.recv().unwrap();

    adopt_canonical_with_hook(&shared, &fixture.branch, &adopted_oid, || {
        assert!(matches!(
            shared.state.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
        assert!(matches!(
            shared.git_operation.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
        release_sender.send(()).unwrap();
        Ok(())
    })
    .unwrap();
    approval.join().unwrap().unwrap();

    let state = shared.lock_state().unwrap();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(adopted_oid.as_str())
    );
    assert_eq!(state.persistent.proposals[0].status, ProposalStatus::Queued);
    drop(state);
    assert_eq!(
        ref_oid(fixture.repository.path(), INTEGRATION_REFERENCE),
        adopted_oid
    );
    assert_eq!(head_oid(&shared.paths.scratch_worktree), adopted_oid);
}

#[test]
fn interrupted_canonical_adoption_recovers_from_durable_intent() {
    let mut builder = TestManagerFixture::builder();
    builder.advance_base(
        ".gitignore",
        "abandoned-adoption-cache/\n",
        "ignore abandoned adoption cache",
    );
    let adopted_oid = builder.commit(
        "docs/ADOPTED.md",
        "durable adopted source\n",
        "durable adopted source",
    );
    let fixture = builder
        .git_state("interrupted-adoption-state")
        .with_scratch()
        .phase(ManagerPhase::Blocked {
            reason: "canonical history was rewritten".to_owned(),
            recovery: "explicitly adopt it".to_owned(),
        })
        .build_with(|paths, _| {
            seeddesk_atomic_file::write(
                paths.scratch_worktree.join("untracked-adoption-test.rs"),
                "abandoned untracked input\n",
            )
            .unwrap();
            fs::create_dir(paths.scratch_worktree.join("abandoned-adoption-cache")).unwrap();
            seeddesk_atomic_file::write(
                paths
                    .scratch_worktree
                    .join("abandoned-adoption-cache/sentinel"),
                "abandoned ignored input\n",
            )
            .unwrap();
        });

    let error = adopt_canonical_with_hook(&fixture.shared, &fixture.branch, &adopted_oid, || {
        bail!("simulated process death after durable intent")
    })
    .unwrap_err();
    assert!(format!("{error:#}").contains("simulated process death"));
    {
        let state = fixture.state();
        assert_eq!(
            state.persistent.phase,
            ManagerPhase::AdoptingCanonical {
                branch: fixture.branch.clone(),
                oid: adopted_oid.clone(),
            }
        );
        assert_eq!(
            state.persistent.integration.oid.as_deref(),
            Some(fixture.base_oid.as_str())
        );
    }
    assert_eq!(fixture.integration_ref_oid(), fixture.base_oid);
    assert_eq!(fixture.scratch_head(), fixture.base_oid);

    // The adoption guard released its lock for every copy of the descriptor,
    // so a fork another test was making meanwhile cannot keep it held. Take
    // it again to force contention, then exercise the durable retry path.
    let guard = try_lock_canonical_operation(
        &fixture.shared,
        CrossProcessLockPurpose::CanonicalBranchAdoption,
    )
    .unwrap()
    .expect("adoption lock was not released");
    assert!(normalize_failed_reconciliation(&fixture.shared).unwrap());
    assert_eq!(
        fixture.state().persistent.phase,
        ManagerPhase::AdoptingCanonical {
            branch: fixture.branch.clone(),
            oid: adopted_oid.clone(),
        }
    );
    assert_eq!(
        fixture.state().persistent.integration.oid.as_deref(),
        Some(fixture.base_oid.as_str())
    );
    drop(guard);

    assert!(normalize_failed_reconciliation(&fixture.shared).unwrap());
    let state = fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(adopted_oid.as_str())
    );
    drop(state);
    assert_eq!(fixture.integration_ref_oid(), adopted_oid);
    assert_eq!(fixture.scratch_head(), adopted_oid);
    assert!(!fixture
        .scratch()
        .join("untracked-adoption-test.rs")
        .exists());
    assert!(!fixture.scratch().join("abandoned-adoption-cache").exists());
}

#[test]
fn recovered_adoption_with_a_preexisting_queued_proposal_blocks_fail_closed() {
    let builder = TestManagerFixture::builder();
    let branch = builder.branch.clone();
    let adopted_oid = builder.commit(
        "docs/RACED-ADOPTION.md",
        "adoption target\n",
        "raced adoption target",
    );
    let fixture = builder
        .git_state("raced-adoption-state")
        .with_scratch()
        .phase(ManagerPhase::AdoptingCanonical {
            branch: branch.clone(),
            oid: adopted_oid.clone(),
        })
        .with_proposal(|repo, base_oid| {
            test_proposal(
                "proposal-raced-with-adoption",
                repo,
                base_oid,
                &adopted_oid,
                ProposalStatus::Queued,
            )
        })
        .build();

    recover_canonical_adoption(&fixture.shared, &branch, &adopted_oid).unwrap();

    let state = fixture.state();
    assert!(matches!(
        &state.persistent.phase,
        ManagerPhase::Blocked { reason, recovery }
            if reason.contains(&adopted_oid)
                && recovery.contains("withdraw")
                && recovery.contains("explicitly adopt")
    ));
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(fixture.base_oid.as_str())
    );
    assert_eq!(state.persistent.proposals[0].status, ProposalStatus::Queued);
    drop(state);
    assert_eq!(fixture.integration_ref_oid(), fixture.base_oid);
}

#[test]
fn canonical_adoption_reconstructs_an_uninitialized_missing_scratch_at_its_target() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let branch = builder.branch.clone();
    let adopted_oid = builder.commit(
        "docs/FIRST-ADOPTION.md",
        "first durable adoption\n",
        "first durable adoption",
    );
    let fixture = builder
        .git_state("uninitialized-adoption-state")
        .integration_ref(&base_oid)
        .phase(ManagerPhase::AdoptingCanonical {
            branch,
            oid: adopted_oid.clone(),
        })
        .uninitialized_integration()
        .build();

    recover_interrupted_git_transaction(&fixture.shared).unwrap();

    assert_idle_synced_at(&fixture, &adopted_oid);
    assert_eq!(fixture.integration_ref_oid(), adopted_oid);
    assert_eq!(fixture.scratch_head(), adopted_oid);
}

#[test]
fn canonical_adoption_recovers_after_ref_reset_precedes_state_completion() {
    let builder = TestManagerFixture::builder();
    let branch = builder.branch.clone();
    let adopted_oid = builder.commit(
        "docs/RESET-BEFORE-STATE.md",
        "reset happened before state persistence\n",
        "reset before adoption state",
    );
    let fixture = builder
        .git_state("reset-before-adoption-state")
        .with_scratch()
        .phase(ManagerPhase::AdoptingCanonical {
            branch: branch.clone(),
            oid: adopted_oid.clone(),
        })
        .build();
    fixture.shared.persist().unwrap();

    let error = {
        let _git_guard = fixture.shared.git_operation.lock().unwrap();
        let mut state = fixture.state();
        complete_canonical_adoption_locked_with_hook(
            &fixture.shared,
            &mut state,
            &branch,
            &adopted_oid,
            unix_millis(),
            || bail!("simulated death after scratch and ref reset"),
        )
        .unwrap_err()
    };
    assert!(format!("{error:#}").contains("simulated death"));
    assert_eq!(fixture.integration_ref_oid(), adopted_oid);
    assert_eq!(fixture.scratch_head(), adopted_oid);
    let persisted = read_persisted_state(fixture.paths());
    assert!(matches!(
        persisted.phase,
        ManagerPhase::AdoptingCanonical {
            branch: ref persisted_branch,
            oid: ref persisted_oid,
        } if persisted_branch == &branch && persisted_oid == &adopted_oid
    ));
    assert_eq!(
        persisted.integration.oid.as_deref(),
        Some(fixture.base_oid.as_str())
    );

    recover_interrupted_git_transaction(&fixture.shared).unwrap();
    assert_idle_synced_at(&fixture, &adopted_oid);
}

#[test]
fn already_contained_queued_commit_is_landed_not_merely_integrated() {
    let mut builder = TestManagerFixture::builder();
    let original_base = builder.base_oid.clone();
    let proposal_oid = builder.advance_base(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"already landed\"); }\n",
        "already landed proposal",
    );
    let fixture = builder
        .git_state("contained-manager-state")
        .with_scratch()
        .with_proposal(|repo, _| {
            test_approved_proposal(
                "contained",
                repo,
                &original_base,
                &proposal_oid,
                ProposalStatus::Queued,
            )
        })
        .build();
    assert!(matches!(
        integrate_next_proposal(&fixture.shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));
    assert_eq!(
        fixture.state().persistent.proposals[0].status,
        ProposalStatus::Landed {
            canonical_oid: proposal_oid,
        }
    );
}

#[test]
fn proposal_index_lock_waits_and_retries_without_blocking_the_proposal() {
    let builder = TestManagerFixture::builder();
    let proposal_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"proposal\"); }\n",
        "proposal commit",
    );
    let fixture = builder
        .git_state("proposal-lock-state")
        .with_scratch()
        .with_proposal(|repo, base_oid| {
            test_approved_proposal(
                "locked-proposal",
                repo,
                base_oid,
                &proposal_oid,
                ProposalStatus::Queued,
            )
        })
        .build();
    let index_lock = hold_index_lock(fixture.scratch());

    assert!(matches!(
        integrate_next_proposal(&fixture.shared).unwrap(),
        ProposalIntegrationProgress::Halted
    ));
    {
        let state = fixture.state();
        assert_eq!(state.persistent.proposals[0].status, ProposalStatus::Queued);
        assert!(matches!(
            state.persistent.phase,
            ManagerPhase::WaitingForRetryableOperation {
                operation: RetryableOperationKind::IntegrateProposal,
                ref proposal_id,
                ..
            } if proposal_id.as_deref() == Some("locked-proposal")
        ));
    }

    fs::remove_file(index_lock).unwrap();
    assert!(matches!(
        integrate_next_proposal(&fixture.shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));
    assert!(matches!(
        fixture.state().persistent.proposals[0].status,
        ProposalStatus::Integrated { .. }
    ));
}

#[test]
fn canonical_merge_index_lock_waits_and_recovers_without_blocking() {
    let builder = TestManagerFixture::builder();
    let integration_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"integration\"); }\n",
        "integration commit",
    );
    let canonical_oid = builder.commit(
        "src/compositor.rs",
        "// canonical stable advance\n",
        "canonical stable advance",
    );
    let fixture = builder
        .git_state("canonical-lock-state")
        .integrated_at(&integration_oid)
        .build();
    let index_lock = hold_index_lock(fixture.scratch());
    let observation = inspect_canonical(fixture.repo()).unwrap();

    assert!(matches!(
        synchronize_canonical(&fixture.shared, &observation).unwrap(),
        CanonicalSynchronizationProgress::Halted
    ));
    // Git 2e5a63659301c46544fdb3c3e7a69b4693a2c384 stops writing
    // MERGE_HEAD after an index-write failure. Both Git lifecycles must retain
    // the exact retry intent; neither may block or advance either parent.
    // https://github.com/git/git/commit/2e5a63659301c46544fdb3c3e7a69b4693a2c384
    let has_merge_marker =
        operation_in_progress(fixture.scratch(), GitOperationKind::MergeCanonical).unwrap();
    let waiting_phase;
    {
        let state = fixture.state();
        assert_eq!(
            state.persistent.integration.oid.as_deref(),
            Some(integration_oid.as_str())
        );
        assert_eq!(
            state.persistent.canonical.integration_base_oid.as_deref(),
            Some(fixture.base_oid.as_str())
        );
        if has_merge_marker {
            assert_eq!(
                state.persistent.phase,
                ManagerPhase::MergingCanonical {
                    integration_oid: integration_oid.clone(),
                    canonical_oid: canonical_oid.clone(),
                }
            );
        } else {
            assert!(
                matches!(&state.persistent.phase,
                ManagerPhase::WaitingForRetryableOperation {
                    operation: RetryableOperationKind::SynchronizeCanonical,
                    proposal_id: None, oid, reason,
                } if oid == &integration_oid && reason.contains("index")),
                "{:?}",
                state.persistent.phase
            );
        }
        waiting_phase = state.persistent.phase.clone();
    }
    assert_eq!(fs::read_to_string(&index_lock).unwrap(), "busy\n");
    assert_eq!(fixture.scratch_head(), integration_oid);
    assert_eq!(fixture.head(), canonical_oid);
    assert!(worktree_is_clean(fixture.scratch()).unwrap());

    fs::remove_file(index_lock).unwrap();
    recover_interrupted_git_transaction(&fixture.shared).unwrap();
    {
        let state = fixture.state();
        assert_eq!(
            state.persistent.phase,
            if has_merge_marker {
                ManagerPhase::Idle
            } else {
                waiting_phase
            }
        );
        assert_eq!(
            state.persistent.integration.oid.as_deref(),
            Some(integration_oid.as_str()),
            "marker-only recovery rolls back before retrying the exact parents"
        );
    }
    assert!(matches!(
        synchronize_canonical(&fixture.shared, &observation).unwrap(),
        CanonicalSynchronizationProgress::Progressed
    ));
    let state = fixture.state();
    assert_eq!(
        state.persistent.canonical.integration_base_oid.as_deref(),
        Some(canonical_oid.as_str())
    );
    assert_ne!(
        state.persistent.integration.oid.as_deref(),
        Some(integration_oid.as_str())
    );
    let merged_oid = state.persistent.integration.oid.clone().unwrap();
    drop(state);
    assert_eq!(
        commit_parents(fixture.repo(), &merged_oid),
        vec![integration_oid, canonical_oid],
        "a divergent canonical synchronization preserves both exact parents"
    );
    assert_eq!(
        commit_subject(fixture.repo(), &merged_oid),
        "Merge canonical: canonical stable advance"
    );
}

#[test]
fn canonical_rebase_collapse_marks_integrated_records_landed() {
    let fixture = TestManagerFixture::builder()
        .git_state("collapse-manager-state")
        .with_proposal(|repo, base_oid| {
            test_integrated_proposal("collapsed", repo, base_oid, base_oid, &"f".repeat(40))
        })
        .build();
    update_synced_state(&fixture.shared, &fixture.base_oid, &fixture.base_oid).unwrap();
    let state = fixture.state();
    let landed_status = ProposalStatus::Landed {
        canonical_oid: fixture.base_oid.clone(),
    };
    assert_eq!(state.persistent.proposals[0].status, landed_status);
    assert!(proposal_status_events(&state, "collapsed").contains(&landed_status));
}

#[test]
fn successful_legacy_cherry_pick_is_finalized_after_restart() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let proposal_commit = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"replayed\"); }\n",
        "proposal commit",
    );
    let fixture = builder
        .with_scratch()
        .phase(ManagerPhase::RebasingProposal {
            proposal_id: "proposal-recovery".to_owned(),
            onto_oid: base_oid,
        })
        .with_proposal(|repo, base_oid| {
            test_approved_proposal(
                "proposal-recovery",
                repo,
                base_oid,
                &proposal_commit,
                ProposalStatus::Integrating,
            )
        })
        .build_with(|paths, _| {
            git_success(
                &paths.scratch_worktree,
                ["cherry-pick", &proposal_commit],
                "simulate completed replay before state persistence",
            )
            .unwrap();
        });
    let recovered_head = fixture.scratch_head();
    recover_interrupted_git_transaction(&fixture.shared).unwrap();
    let state = fixture.state();
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(recovered_head.as_str())
    );
    assert!(matches!(
        state.persistent.proposals[0].status,
        ProposalStatus::Integrated { .. }
    ));
    assert!(
        proposal_status_events(&state, "proposal-recovery").contains(&ProposalStatus::Integrated {
            integration_oid: recovered_head,
        })
    );
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
}

#[test]
fn successful_proposal_merge_retries_a_surviving_integration_ref_lock() {
    let builder = TestManagerFixture::builder();
    let proposal_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"proposal ref recovery\"); }\n",
        "proposal ref recovery",
    );
    let fixture = builder
        .git_state("proposal-ref-retry-state")
        .with_scratch()
        .with_proposal(|repo, base_oid| {
            test_approved_proposal(
                "proposal-ref-retry",
                repo,
                base_oid,
                &proposal_oid,
                ProposalStatus::Queued,
            )
        })
        .build();
    let reference_lock = hold_integration_ref_lock(fixture.repo());

    assert!(integrate_next_proposal(&fixture.shared).is_err());
    let merged_oid = fixture.scratch_head();
    assert_ne!(merged_oid, fixture.base_oid);
    fixture.shared.request_shutdown().unwrap();
    {
        let mut state = fixture.state();
        assert!(matches!(
            state.persistent.phase,
            ManagerPhase::MergingProposal { .. }
        ));
        state.shutdown = false;
    }
    assert!(normalize_failed_reconciliation(&fixture.shared).unwrap());
    {
        let state = fixture.state();
        assert!(matches!(
            state.persistent.phase,
            ManagerPhase::MergingProposal { .. }
        ));
        assert_eq!(
            state.persistent.integration.oid.as_deref(),
            Some(fixture.base_oid.as_str())
        );
        assert!(!matches!(
            state.persistent.phase,
            ManagerPhase::Blocked { .. }
        ));
    }

    fs::remove_file(reference_lock).unwrap();
    assert!(reconcile_once(&fixture.shared).unwrap());
    let state = fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(merged_oid.as_str())
    );
    assert!(matches!(
        state.persistent.proposals[0].status,
        ProposalStatus::Integrated { .. }
    ));
}

#[test]
fn simple_canonical_advance_recovers_after_post_reset_ref_lock() {
    let builder = TestManagerFixture::builder();
    let canonical_oid = builder.commit(
        "docs/CANONICAL-REF-RETRY.md",
        "canonical ref retry\n",
        "canonical ref retry",
    );
    let fixture = builder
        .git_state("canonical-ref-retry-state")
        .with_scratch()
        .build();
    let reference_lock = hold_integration_ref_lock(fixture.repo());
    let observation = inspect_canonical(fixture.repo()).unwrap();

    assert!(synchronize_canonical(&fixture.shared, &observation).is_err());
    assert_eq!(fixture.scratch_head(), canonical_oid);
    assert!(normalize_failed_reconciliation(&fixture.shared).unwrap());
    assert!(matches!(
        fixture.state().persistent.phase,
        ManagerPhase::SyncingCanonical { .. }
    ));

    fs::remove_file(reference_lock).unwrap();
    assert!(reconcile_once(&fixture.shared).unwrap());
    assert_idle_synced_at(&fixture, &canonical_oid);
}

#[test]
fn approved_repair_adoption_retries_a_surviving_ref_lock() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let repaired_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"approved ref retry\"); }\n",
        "approved ref retry",
    );
    let fixture = builder
        .git_state("approved-ref-retry-state")
        .scratch_at(&repaired_oid)
        .integration_ref(&base_oid)
        .awaiting_repair_approval(
            "approved-ref-retry",
            &base_oid,
            &repaired_oid,
            RepairStatus::Approved,
            12,
        )
        .build();
    let reference_lock = hold_integration_ref_lock(fixture.repo());

    assert!(reconcile_once(&fixture.shared).is_err());
    fixture.shared.request_shutdown().unwrap();
    {
        let mut state = fixture.state();
        assert!(matches!(
            state.persistent.phase,
            ManagerPhase::AwaitingRepairApproval { .. }
        ));
        state.shutdown = false;
    }
    assert!(normalize_failed_reconciliation(&fixture.shared).unwrap());
    {
        let state = fixture.state();
        assert!(matches!(
            state.persistent.phase,
            ManagerPhase::AwaitingRepairApproval { .. }
        ));
        assert_eq!(state.persistent.repairs[0].status, RepairStatus::Approved);
    }

    fs::remove_file(reference_lock).unwrap();
    assert!(reconcile_once(&fixture.shared).unwrap());
    let state = fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(repaired_oid.as_str())
    );
    assert_eq!(state.persistent.repairs[0].attempt, 12);
}

#[test]
fn dirty_base_after_failed_landing_retries_source_after_cleanup() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let integration_oid = "b".repeat(40);
    let fixture = builder
        .git_state("dirty-failed-landing-state")
        .in_landing(&base_oid, &integration_oid)
        .build();
    seeddesk_atomic_file::write(fixture.repo().join("uncommitted-source"), "dirty\n").unwrap();

    assert!(matches!(
        handle_failed_landing(
            &fixture.shared,
            &fixture.base_oid,
            &integration_oid,
            &failed_git_output("index.lock is busy"),
        )
        .unwrap(),
        LandingProgress::Halted
    ));
    let state = fixture.state();
    assert!(state.persistent.pending_landing.is_none());
    assert!(state
        .persistent
        .integration
        .pending_publication_oid
        .is_none());
    assert_eq!(
        state.persistent.phase,
        ManagerPhase::ReadyToLand { integration_oid }
    );
}

#[test]
fn shared_vm_cache_rejects_intermediate_symlink_components() {
    let redirected = TempDir::new().unwrap();
    let fixture = TestManagerFixture::with_git_state("cache-symlink-state");
    std::os::unix::fs::symlink(redirected.path(), fixture.repo().join("tests")).unwrap();

    let error = ensure_shared_vm_cache(&fixture.shared).unwrap_err();
    assert!(format!("{error:#}").contains("must be a real directory"));
    assert!(!redirected.path().join("vm/cache").exists());
}

#[test]
fn exact_approved_repair_recreates_an_empty_partial_scratch_and_recovers() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let repaired_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"missing approved scratch\"); }\n",
        "missing approved scratch",
    );
    let fixture = builder
        .git_state("missing-approved-scratch-state")
        .integration_ref(&base_oid)
        .awaiting_repair_approval(
            "missing-approved-scratch",
            &base_oid,
            &repaired_oid,
            RepairStatus::Approved,
            9,
        )
        .build_with(|paths, _| {
            fs::create_dir_all(&paths.scratch_worktree).unwrap();
        });

    recover_startup_scratch(&fixture.shared).unwrap();
    assert_eq!(fixture.scratch_head(), repaired_oid);
    assert!(reconcile_once(&fixture.shared).unwrap());
    let state = fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(repaired_oid.as_str())
    );
}

#[test]
fn inconclusive_startup_scratch_inspection_preserves_pending_repair() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let operation_id = "inspection-retry".to_owned();
    let fixture = builder
        .git_state("scratch-inspection-retry-state")
        .phase(test_repair_chat_phase(
            operation_id.clone(),
            GitOperationKind::ValidationFailure,
            None,
        ))
        .repair(RepairRecord {
            attempt: 4,
            created_unix_ms: unix_millis(),
            ..test_repair_record(&operation_id, &base_oid, RepairModel::CodexSol)
        })
        .build_with(|paths, persistent| {
            fs::create_dir_all(&paths.state_directory).unwrap();
            paths.scratch_worktree = paths.state_directory.join("x".repeat(300));
            persistent.integration.scratch_worktree = paths.scratch_worktree.clone();
        });

    recover_startup_scratch(&fixture.shared).unwrap();
    let state = fixture.state();
    assert!(matches!(
        state.persistent.phase,
        ManagerPhase::RepairingInChat { .. }
    ));
    assert_eq!(state.persistent.repairs[0].attempt, 4);
    assert!(!matches!(
        state.persistent.phase,
        ManagerPhase::Blocked { .. }
    ));
    assert!(has_waiting_event_containing(
        &state,
        &["could not be inspected"]
    ));
}

#[test]
fn shutdown_does_not_clear_a_durable_safety_block() {
    let fixture = TestManagerFixture::builder()
        .git_state("shutdown-block-state")
        .phase(ManagerPhase::Blocked {
            reason: "unsafe identity".to_owned(),
            recovery: "inspect manually".to_owned(),
        })
        .build();
    fixture.shared.request_shutdown().unwrap();
    assert!(matches!(
        fixture.state().persistent.phase,
        ManagerPhase::Blocked { .. }
    ));
}

#[test]
fn awaiting_approval_reconstructs_without_advancing_the_ref_early() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let repaired_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"awaiting reconstruction\"); }\n",
        "awaiting reconstruction",
    );
    let fixture = builder
        .git_state("awaiting-reconstruction-state")
        .integration_ref(&base_oid)
        .awaiting_repair_approval(
            "awaiting-reconstruction",
            &base_oid,
            &repaired_oid,
            RepairStatus::AwaitingApproval,
            6,
        )
        .build();

    recover_startup_scratch(&fixture.shared).unwrap();
    assert_eq!(fixture.integration_ref_oid(), fixture.base_oid);
    assert_eq!(fixture.scratch_head(), repaired_oid);
    assert!(reconcile_once(&fixture.shared).unwrap());
    assert_eq!(fixture.integration_ref_oid(), repaired_oid);
    assert_eq!(fixture.state().persistent.phase, ManagerPhase::Idle);
}

#[test]
fn exact_repair_reconstruction_refuses_a_foreign_nonempty_directory() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let repaired_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"foreign scratch\"); }\n",
        "foreign scratch repair",
    );
    let fixture = builder
        .git_state("foreign-repair-scratch-state")
        .awaiting_repair_approval(
            "foreign-repair-scratch",
            &base_oid,
            &repaired_oid,
            RepairStatus::Approved,
            3,
        )
        .build();
    let sentinel =
        write_foreign_scratch_sentinel(fixture.scratch(), "foreign-sentinel", "preserve me\n");

    recover_startup_scratch(&fixture.shared).unwrap();
    assert!(sentinel.is_file());
    {
        let state = fixture.state();
        assert!(matches!(
            state.persistent.phase,
            ManagerPhase::AwaitingRepairApproval { .. }
        ));
        assert!(has_waiting_event_containing(
            &state,
            &["foreign or nonempty scratch path"]
        ));
    }
    fs::remove_file(&sentinel).unwrap();
    fs::remove_dir(fixture.scratch()).unwrap();
    assert!(reconcile_once(&fixture.shared).unwrap());
    assert_eq!(fixture.state().persistent.phase, ManagerPhase::Idle);
}

#[test]
fn pending_editable_repair_recreates_on_the_next_iteration_after_a_ref_lock() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let proposal_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"retry scratch reconstruction\"); }\n",
        "retry scratch reconstruction",
    );
    let operation_id = "editable-recreation".to_owned();
    let proposal_id = "editable-recreation-proposal".to_owned();
    let fixture = builder
        .git_state("editable-recreation-state")
        .integration_ref(&base_oid)
        .phase(test_repair_chat_phase(
            operation_id.clone(),
            GitOperationKind::RebaseProposal,
            Some(proposal_id.clone()),
        ))
        .with_proposal(|repo, base_oid| {
            test_approved_proposal(
                &proposal_id,
                repo,
                base_oid,
                &proposal_oid,
                ProposalStatus::AwaitingConflictRepair {
                    operation_id: operation_id.clone(),
                },
            )
        })
        .repair(RepairRecord {
            operation: GitOperationKind::RebaseProposal,
            proposal_id: Some(proposal_id),
            target_oid: proposal_oid,
            attempt: 7,
            created_unix_ms: unix_millis(),
            ..test_repair_record(&operation_id, &base_oid, RepairModel::CodexSol)
        })
        .build();
    enable_repair_providers(&fixture.shared, &["codex"]);
    let reference_lock = hold_integration_ref_lock(fixture.repo());

    assert!(!reconcile_once(&fixture.shared).unwrap());
    assert!(!fixture.scratch().exists());
    {
        let state = fixture.state();
        assert!(matches!(
            state.persistent.phase,
            ManagerPhase::RepairingInChat { .. }
        ));
        assert_eq!(state.persistent.repairs[0].attempt, 7);
    }

    fs::remove_file(reference_lock).unwrap();
    // Rebuilding the checkout and publishing the repair's instruction are
    // separate passes; each one reports that it made progress.
    for _ in 0..4 {
        let progressed = reconcile_once(&fixture.shared).unwrap();
        let published = fixture.state().persistent.repairs[0]
            .instruction_id
            .is_some();
        if published || !progressed {
            break;
        }
    }
    assert!(scratch_is_same_repository(&fixture.shared).unwrap());
    assert_eq!(fixture.scratch_head(), fixture.base_oid);
    // The repair's work is its chat's, so rebuilding the checkout under it
    // costs nothing: the repair stays with its chat.
    let state = fixture.state();
    assert_eq!(
        state.persistent.repairs[0].status,
        RepairStatus::AwaitingEdits
    );
    assert!(matches!(
        state.persistent.proposals[0].status,
        ProposalStatus::AwaitingConflictRepair { .. }
    ));
    assert!(matches!(
        state.persistent.phase,
        ManagerPhase::RepairingInChat {
            instruction_id: Some(_),
            ..
        }
    ));
}

#[test]
fn dirty_landed_validation_repair_keeps_its_exact_operation_phase() {
    let (repository, shared, _base_oid, _pending_oid, operation_id) =
        landed_validation_repair_fixture(RepairStatus::AwaitingEdits);
    let original_phase = shared.lock_state().unwrap().persistent.phase.clone();
    let dirty_path = repository.path().join("manual-uncommitted-input");
    seeddesk_atomic_file::write(&dirty_path, "manual work\n").unwrap();

    assert!(!pending_validation_repair_source_is_current(&shared, &operation_id).unwrap());
    let state = shared.lock_state().unwrap();
    assert_eq!(state.persistent.phase, original_phase);
    assert_eq!(
        state
            .persistent
            .repairs
            .iter()
            .filter(|repair| repair.status == RepairStatus::AwaitingEdits)
            .count(),
        1
    );
    drop(state);

    fs::remove_file(dirty_path).unwrap();
    assert!(pending_validation_repair_source_is_current(&shared, &operation_id).unwrap());
    assert_eq!(
        shared.lock_state().unwrap().persistent.phase,
        original_phase
    );
}

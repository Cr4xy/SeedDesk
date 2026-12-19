use super::*;

#[track_caller]
fn exact_ref(repository: &Path, reference: &str) -> Option<String> {
    exact_reference_oid(repository, reference).unwrap()
}

#[test]
fn proposal_ref_cleanup_parses_every_row_beyond_the_diagnostic_output_bound() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    ensure_proposal_reference(builder.repo(), &base_oid).unwrap();
    let tree = ref_oid(builder.repo(), "HEAD^{tree}");
    for index in 0..139 {
        let message = format!("orphaned retention {index}");
        let oid = git_stdout(
            builder.repo(),
            ["commit-tree", &tree, "-p", &base_oid, "-m", &message],
        )
        .unwrap();
        ensure_proposal_reference(builder.repo(), &oid).unwrap();
    }
    let proposal = test_proposal(
        "live-retention",
        builder.repo(),
        &base_oid,
        &base_oid,
        ProposalStatus::AwaitingApproval,
    );
    let fixture = builder
        .integration_ref(&base_oid)
        .proposal(proposal)
        .build();
    let prefix = format!("{PROPOSAL_REFERENCE_PREFIX}/");
    let enumerate = [
        "for-each-ref",
        "--format=%(objectname)\t%(refname)\t%(symref)",
        prefix.as_str(),
    ];
    let before = run_git_raw(fixture.repo(), enumerate, MAX_GIT_OUTPUT_BYTES).unwrap();
    assert!(before.status.success());
    assert!(before.stdout.len() > MAX_DIAGNOSTIC_BYTES);
    assert_eq!(
        String::from_utf8(before.stdout).unwrap().lines().count(),
        140
    );

    synchronize_proposal_references(&fixture.shared).unwrap();
    let after = run_git_raw(fixture.repo(), enumerate, MAX_GIT_OUTPUT_BYTES).unwrap();
    assert!(after.status.success());
    assert_eq!(
        String::from_utf8(after.stdout).unwrap(),
        format!("{base_oid}\t{}\t\n", proposal_reference(&base_oid).unwrap())
    );
    assert_eq!(
        exact_ref(fixture.repo(), INTEGRATION_REFERENCE).as_deref(),
        Some(base_oid.as_str())
    );
}

#[test]
fn exact_git_commands_bypass_repository_hooks() {
    let (repository, _base_oid) = initialize_repository();
    let sentinel = repository.path().join("hook-ran");
    write_executable_script(
        &repository.path().join(".git/hooks/pre-commit"),
        format!("#!/bin/sh\ntouch '{}'\n", sentinel.display()),
        0o755,
    );
    commit_path(
        repository.path(),
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"safe\"); }\n",
        "hook bypass",
    );
    assert!(!sentinel.exists());
}

#[test]
fn proposal_ref_roots_a_submitted_commit_after_its_worktree_is_removed_and_pruned() {
    let fixture = TestManagerFixture::builder()
        .git_state("proposal-retention-state")
        .with_scratch()
        .build();
    let source_directory = TempDir::new().unwrap();
    let source_worktree = source_directory.path().join("proposal");
    add_worktree(fixture.repo(), &source_worktree, &fixture.base_oid);
    let commit_oid = commit_path(
        &source_worktree,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"retained proposal\"); }\n",
        "retained proposal",
    );

    let submitted = submit_proposal(
        &fixture.shared,
        test_submission(
            "retained-chat",
            "retained proposal",
            &source_worktree,
            &fixture.base_oid,
            &commit_oid,
        ),
    )
    .unwrap();
    let proposal_id = submitted.0.unwrap();
    assert_eq!(
        exact_ref(fixture.repo(), &proposal_reference(&commit_oid).unwrap()).as_deref(),
        Some(commit_oid.as_str())
    );

    remove_worktree(fixture.repo(), &source_worktree);
    git_success(
        fixture.repo(),
        ["reflog", "expire", "--expire=now", "--all"],
        "expire proposal fixture reflogs",
    )
    .unwrap();
    git_success(
        fixture.repo(),
        ["gc", "--prune=now"],
        "prune unreferenced proposal objects",
    )
    .unwrap();
    assert_eq!(
        normalize_commit_oid(fixture.repo(), &commit_oid).unwrap(),
        commit_oid
    );

    approve_proposal_with_confirmation(
        &fixture.shared,
        &proposal_id,
        &commit_oid,
        TEST_CANDIDATE_ID,
        TEST_ACTIVATION_TOKEN,
        |_, _, _| Ok(()),
    )
    .unwrap();
    assert!(matches!(
        integrate_next_proposal(&fixture.shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));
    assert!(matches!(
        fixture.proposal_status(&proposal_id),
        ProposalStatus::Integrated { .. }
    ));
}

#[test]
fn submission_does_not_wait_for_unrelated_proposal_reference_cleanup() {
    let fixture = TestManagerFixture::new();
    let commit_oid = fixture.commit("docs/SUBMISSION.txt", "new proposal\n", "new proposal");

    // This reference belongs to no proposal. Its lock makes the complete
    // maintenance sweep fail, while leaving the new proposal's own
    // retention reference available for the submission transaction.
    let orphaned_reference = proposal_reference(&fixture.base_oid).unwrap();
    ensure_proposal_reference(fixture.repo(), &fixture.base_oid).unwrap();
    let lock_path = write_git_ref_lock(fixture.repo(), &orphaned_reference);

    let submitted = submit_proposal(
        &fixture.shared,
        fixture.submission(
            "cleanup-independent-chat",
            "cleanup-independent proposal",
            &commit_oid,
        ),
    )
    .unwrap();
    let state = fixture.state();
    assert!(state.persistent.proposals.iter().any(|proposal| {
        Some(proposal.proposal_id.as_str()) == submitted.0.as_deref()
            && proposal.commit_oid == commit_oid
            && proposal.status == ProposalStatus::AwaitingApproval
    }));
    drop(state);
    assert_eq!(
        exact_ref(fixture.repo(), &proposal_reference(&commit_oid).unwrap()).as_deref(),
        Some(commit_oid.as_str())
    );
    assert_eq!(
        exact_ref(fixture.repo(), &orphaned_reference).as_deref(),
        Some(fixture.base_oid.as_str())
    );

    fs::remove_file(lock_path).unwrap();
    synchronize_proposal_references(&fixture.shared).unwrap();
    assert_eq!(exact_ref(fixture.repo(), &orphaned_reference), None);
}

#[test]
fn symbolic_manager_refs_never_mutate_their_target_branch() {
    let builder = TestManagerFixture::builder();
    let retained_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"alternate\"); }\n",
        "alternate commit",
    );
    let branch_reference = format!("refs/heads/{}", builder.branch);

    git_success(
        builder.repo(),
        ["symbolic-ref", INTEGRATION_REFERENCE, &branch_reference],
        "create symbolic integration ref",
    )
    .unwrap();
    assert!(update_ref(builder.repo(), INTEGRATION_REFERENCE, &retained_oid).is_err());
    assert_eq!(ref_oid(builder.repo(), &branch_reference), builder.base_oid);

    let proposal_ref = proposal_reference(&builder.base_oid).unwrap();
    git_success(
        builder.repo(),
        ["symbolic-ref", &proposal_ref, &branch_reference],
        "create symbolic proposal ref",
    )
    .unwrap();
    let fixture = builder.git_state("symbolic-proposal-ref-state").build();
    assert!(synchronize_proposal_references(&fixture.shared).is_err());
    assert_eq!(ref_oid(fixture.repo(), &branch_reference), fixture.base_oid);
    assert_eq!(
        git_stdout(fixture.repo(), ["symbolic-ref", &proposal_ref]).unwrap(),
        branch_reference
    );
}

#[test]
fn proposal_ref_lock_is_retryable_and_preserves_durable_state() {
    let builder = TestManagerFixture::builder();
    let commit_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"locked ref\"); }\n",
        "locked proposal ref",
    );
    let proposal = test_proposal(
        "locked-ref-proposal",
        builder.repo(),
        &builder.base_oid,
        &commit_oid,
        ProposalStatus::AwaitingApproval,
    );
    let fixture = builder
        .git_state("locked-proposal-ref-state")
        .proposal(proposal)
        .build();
    let reference = proposal_reference(&commit_oid).unwrap();
    let lock_path = write_git_ref_lock(fixture.repo(), &reference);

    assert!(!reconcile_once(&fixture.shared).unwrap());
    {
        let state = fixture.state();
        assert_eq!(state.persistent.phase, ManagerPhase::Idle);
        assert_eq!(
            state.persistent.proposals[0].status,
            ProposalStatus::AwaitingApproval
        );
        assert!(has_waiting_event_containing(
            &state,
            &["proposal retention references"]
        ));
    }
    fs::remove_file(lock_path).unwrap();
    synchronize_proposal_references(&fixture.shared).unwrap();
    assert_eq!(
        exact_ref(fixture.repo(), &reference).as_deref(),
        Some(commit_oid.as_str())
    );
}

#[test]
fn proposal_ref_cleanup_keeps_shared_live_commits_and_ignores_landed_missing_history() {
    let fixture = TestManagerFixture::builder()
        .git_state("proposal-cleanup-state")
        .build_with(|_, persistent| {
            let repo = persistent.repository_root.clone();
            let base_oid = persistent.canonical.observed_oid.clone().unwrap();
            persistent.proposals.extend([
                test_proposal(
                    "shared-a",
                    &repo,
                    &base_oid,
                    &base_oid,
                    ProposalStatus::AwaitingApproval,
                ),
                test_proposal(
                    "shared-b",
                    &repo,
                    &base_oid,
                    &base_oid,
                    ProposalStatus::AwaitingApproval,
                ),
                test_proposal(
                    "landed-missing",
                    &repo,
                    &base_oid,
                    &"0".repeat(40),
                    ProposalStatus::Landed {
                        canonical_oid: base_oid.clone(),
                    },
                ),
            ]);
        });
    synchronize_proposal_references(&fixture.shared).unwrap();
    let reference = proposal_reference(&fixture.base_oid).unwrap();
    assert_eq!(
        exact_ref(fixture.repo(), &reference).as_deref(),
        Some(fixture.base_oid.as_str())
    );
    {
        let mut state = fixture.state();
        state.persistent.proposals[0].status = ProposalStatus::Withdrawn;
        fixture.shared.persist_locked(&state).unwrap();
    }
    synchronize_proposal_references(&fixture.shared).unwrap();
    assert!(exact_ref(fixture.repo(), &reference).is_some());
    {
        let mut state = fixture.state();
        state.persistent.proposals[1].status = ProposalStatus::Withdrawn;
        fixture.shared.persist_locked(&state).unwrap();
    }
    synchronize_proposal_references(&fixture.shared).unwrap();
    assert_eq!(exact_ref(fixture.repo(), &reference), None);
    assert!(matches!(
        fixture.state().persistent.proposals[2].status,
        ProposalStatus::Landed { .. }
    ));
}

#[test]
fn missing_active_proposal_commit_waits_without_erasing_its_transaction() {
    let builder = TestManagerFixture::builder();
    let missing_oid = "0".repeat(40);
    let phase = ManagerPhase::PreparingProposal {
        proposal_id: "missing-active".to_owned(),
    };
    let proposal = test_proposal(
        "missing-active",
        builder.repo(),
        &builder.base_oid,
        &missing_oid,
        ProposalStatus::Integrating,
    );
    let fixture = builder
        .git_state("missing-active-proposal-state")
        .phase(phase.clone())
        .proposal(proposal)
        .build();
    assert!(!reconcile_once(&fixture.shared).unwrap());
    let state = fixture.state();
    assert_eq!(state.persistent.phase, phase);
    assert_eq!(
        state.persistent.proposals[0].status,
        ProposalStatus::Integrating
    );
    assert!(has_waiting_event_containing(
        &state,
        &["missing retained commit"]
    ));
}

#[test]
fn exact_scratch_reset_keeps_the_cargo_build_cache_and_removes_every_other_output() {
    let builder = TestManagerFixture::builder();
    builder.commit(
        ".gitignore",
        "/target/\n/.artifacts/\n__pycache__/\n",
        "ignore generated outputs",
    );
    let older_oid = builder.commit(
        "src/built.rs",
        "pub const BUILT: u32 = 1;\n",
        "older source",
    );
    let newer_oid = builder.commit(
        "src/built.rs",
        "pub const BUILT: u32 = 2;\n",
        "newer source",
    );
    let fixture = builder
        .scratch_at(&newer_oid)
        .integration_ref(&newer_oid)
        .build();
    let scratch = fixture.scratch().to_path_buf();

    // A build of the newer commit, begun before anything below (dated to the
    // epoch, a fixed time), as Cargo dates an output's freshness from when
    // its build started.
    let built = std::time::UNIX_EPOCH + Duration::from_secs(1);
    let cache = scratch.join("target/release/deps/libbuilt.rlib");
    let fault_cache = scratch.join(".artifacts/fault-target/release/deps/libbuilt.rlib");
    for output in [&cache, &fault_cache] {
        fs::create_dir_all(output.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(output, "retained build output\n").unwrap();
        File::options()
            .write(true)
            .open(output)
            .unwrap()
            .set_modified(built)
            .unwrap();
    }
    let abandoned = [
        scratch.join(".artifacts/gate-progress/attempt/progress.json"),
        scratch.join("src/__pycache__/generated.pyc"),
        scratch.join("abandoned-untracked.txt"),
        scratch.join("deep/target/debug/nested-output"),
    ];
    for output in &abandoned {
        fs::create_dir_all(output.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(output, "abandoned\n").unwrap();
    }

    reset_scratch_to(&fixture.shared, &older_oid).unwrap();
    assert_eq!(
        fs::read_to_string(&cache).unwrap(),
        "retained build output\n"
    );
    assert_eq!(
        fs::read_to_string(&fault_cache).unwrap(),
        "retained build output\n"
    );
    for output in &abandoned {
        assert!(!output.exists(), "{} survived the reset", output.display());
    }
    assert!(!scratch.join(".artifacts/gate-progress").exists());
    assert!(worktree_is_clean(&scratch).unwrap());
    let source = scratch.join("src/built.rs");
    assert_eq!(
        fs::read_to_string(&source).unwrap(),
        "pub const BUILT: u32 = 1;\n"
    );
    // What makes the retained output safe to offer Cargo: the file the reset
    // rewrote is newer than the build, so its unit is rebuilt.
    let rewritten = fs::metadata(&source).unwrap().modified().unwrap();
    assert!(rewritten > built);

    // The same commit again rewrites nothing, and the untouched file holds
    // exactly the bytes whatever was built from it saw.
    reset_scratch_to(&fixture.shared, &older_oid).unwrap();
    assert_eq!(
        fs::metadata(&source).unwrap().modified().unwrap(),
        rewritten
    );
    assert!(cache.is_file());

    // An exact rollback to a commit tracking a file where the cache stands
    // still arrives exactly: Git deletes ignored output in the way. `/target/`
    // ignores only a directory, so a file of that name is ordinary source.
    let tracked_oid = fixture.commit(
        "target",
        "a tracked file named target\n",
        "track a target file",
    );
    reset_scratch_to(&fixture.shared, &tracked_oid).unwrap();
    assert_eq!(
        fs::read_to_string(scratch.join("target")).unwrap(),
        "a tracked file named target\n"
    );
    assert!(worktree_is_clean(&scratch).unwrap());
    reset_scratch_to(&fixture.shared, &newer_oid).unwrap();
    assert!(!scratch.join("target").exists());
    assert!(fault_cache.is_file());

    // A link standing where the cache belongs is abandoned output, and the
    // directory it names is never entered.
    let outside = TempDir::new().unwrap();
    seeddesk_atomic_file::write(outside.path().join("foreign"), "outside\n").unwrap();
    std::os::unix::fs::symlink(outside.path(), scratch.join("target")).unwrap();
    reset_scratch_to(&fixture.shared, &newer_oid).unwrap();
    assert!(fs::symlink_metadata(scratch.join("target")).is_err());
    assert_eq!(
        fs::read_to_string(outside.path().join("foreign")).unwrap(),
        "outside\n"
    );
    assert!(fault_cache.is_file());
    assert!(worktree_is_clean(&scratch).unwrap());
}

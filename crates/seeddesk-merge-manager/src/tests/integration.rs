use super::*;

#[test]
fn idle_integration_storage_moves_warm_output_and_keeps_its_recorded_location() {
    // The repository's parent is its default storage base. A host's /tmp is
    // deliberately untrusted; own this base just as a real checkout does,
    // regardless of whether the test runs inside a private sandbox.
    let storage_base = TempDir::new().unwrap();
    let (repository, base, _, mut paths, mut persistent) =
        TestManagerFixture::builder_at(TempDir::new_in(storage_base.path()).unwrap())
            .scratch()
            .build_parts(|_, _| {});
    let legacy = paths.scratch_worktree.clone();
    fs::create_dir_all(legacy.join("target/debug")).unwrap();
    seeddesk_atomic_file::write(legacy.join("target/debug/warm"), b"reusable build").unwrap();
    let timestamp = fs::metadata(legacy.join("target/debug/warm"))
        .unwrap()
        .modified()
        .unwrap();
    let _singleton = lock_instance(&paths.lock_path, &paths.socket_path).unwrap();
    // A completed landing retains validation evidence; that must not defer
    // migration forever after the manager first accepts a revision.
    persistent.integration.validated_oid = Some(base.clone());
    persistent.canonical.observed_oid = Some(base);
    prepare_integration_storage(&mut paths, &mut persistent).unwrap();
    assert_ne!(paths.scratch_worktree, legacy);
    assert!(paths.scratch_worktree.starts_with(storage_base.path()));
    assert!(!legacy.exists());
    assert!(scratch_matches_manager_topology(&paths).unwrap());
    assert_eq!(
        fs::read(paths.scratch_worktree.join("target/debug/warm")).unwrap(),
        b"reusable build"
    );
    assert_eq!(
        fs::metadata(paths.scratch_worktree.join("target/debug/warm"))
            .unwrap()
            .modified()
            .unwrap(),
        timestamp
    );
    let restored = resolve_paths(Some(repository.path()), None, None).unwrap();
    assert_eq!(restored.scratch_worktree, paths.scratch_worktree);
    assert_eq!(
        seeddesk_workflow::worktree_storage::artifacts::integration_worktree(
            &paths.git_common_directory
        )
        .unwrap(),
        paths.scratch_worktree
    );
}

#[test]
fn a_new_manager_creates_its_scratch_where_its_integration_storage_was_placed() {
    // With no checkout yet there is nothing to move, so placement only
    // chooses where the first one goes: outside the state directory, where
    // the manager must still be allowed to create it.
    let storage_base = TempDir::new().unwrap();
    let (_repository, base, _, mut paths, mut persistent) =
        TestManagerFixture::builder_at(TempDir::new_in(storage_base.path()).unwrap())
            .build_parts(|_, _| {});
    let _singleton = lock_instance(&paths.lock_path, &paths.socket_path).unwrap();
    prepare_integration_storage(&mut paths, &mut persistent).unwrap();
    assert!(!paths.scratch_worktree.starts_with(&paths.state_directory));
    assert!(!paths.scratch_worktree.exists());
    let shared = test_shared(paths, persistent);
    recreate_scratch_worktree(&shared, &base).unwrap();
    assert!(scratch_matches_manager_topology(&shared.paths).unwrap());
    assert_eq!(head_oid(&shared.paths.scratch_worktree), base);
}

#[test]
fn a_recorded_integration_below_a_base_others_can_write_to_is_not_taken_up() {
    let storage_base = TempDir::new().unwrap();
    let (_repository, _, _, mut paths, mut persistent) =
        TestManagerFixture::builder_at(TempDir::new_in(storage_base.path()).unwrap())
            .build_parts(|_, _| {});
    let _singleton = lock_instance(&paths.lock_path, &paths.socket_path).unwrap();
    prepare_integration_storage(&mut paths, &mut persistent).unwrap();

    fs::set_permissions(storage_base.path(), fs::Permissions::from_mode(0o777)).unwrap();
    let error = prepare_integration_storage(&mut paths, &mut persistent).unwrap_err();
    assert!(format!("{error:#}").contains("chmod o-w"), "{error:#}");

    fs::set_permissions(storage_base.path(), fs::Permissions::from_mode(0o755)).unwrap();
    prepare_integration_storage(&mut paths, &mut persistent).unwrap();
}

#[test]
fn pending_integration_retains_its_existing_checkout_and_warm_outputs() {
    let (_repository, base, _, mut paths, mut persistent) = TestManagerFixture::builder()
        .scratch()
        .build_parts(|_, _| {});
    let legacy = paths.scratch_worktree.clone();
    fs::create_dir(legacy.join("target")).unwrap();
    seeddesk_atomic_file::write(legacy.join("target/warm"), b"in use").unwrap();
    persistent.integration.validated_oid = Some(base.clone());
    persistent.pending_landing = Some(PendingLanding {
        observed_build_oid: base.clone(),
        ..test_pending_landing(&base, &base)
    });
    let _singleton = lock_instance(&paths.lock_path, &paths.socket_path).unwrap();
    prepare_integration_storage(&mut paths, &mut persistent).unwrap();
    assert_eq!(paths.scratch_worktree, legacy);
    assert_eq!(fs::read(legacy.join("target/warm")).unwrap(), b"in use");
    assert!(!paths
        .state_directory
        .join("integration-storage.json")
        .exists());
}

#[test]
fn proposal_preparation_records_its_phase_transition() {
    let builder = TestManagerFixture::builder();
    let proposal_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"phase event\"); }\n",
        "proposal phase event",
    );
    let proposal = test_approved_proposal(
        "phase-event-proposal",
        builder.repo(),
        &builder.base_oid,
        &proposal_oid,
        ProposalStatus::Queued,
    );
    let fixture = builder
        .git_state("proposal-phase-event-state")
        .with_scratch()
        .proposal(proposal)
        .build();

    assert!(matches!(
        integrate_next_proposal(&fixture.shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));

    let state = fixture.state();
    assert!(matches!(
        &state.events.get(0).unwrap().kind,
        ManagerEventKind::PhaseChanged { from, to }
            if matches!(from.as_ref(), ManagerPhase::Idle)
                && matches!(to.as_ref(), ManagerPhase::PreparingProposal { proposal_id }
                    if proposal_id == "phase-event-proposal")
    ));
    assert!(matches!(
        &state.events.get(1).unwrap().kind,
        ManagerEventKind::ProposalStatusChanged {
            proposal_id,
            status: ProposalStatus::Integrating,
        } if proposal_id == "phase-event-proposal"
    ));
}

/// A chat worktree can only satisfy one exact two-parent merge delegation, so a delegated conflict
/// holds that chat's queued siblings (avoiding an unresolvable second conflict) while other chats
/// proceed.
#[test]
fn a_delegated_conflict_holds_the_same_chats_queued_siblings() {
    let builder = TestManagerFixture::builder();
    let proposal_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"held sibling\"); }\n",
        "held sibling",
    );
    let queued = test_approved_proposal(
        "held-sibling-queued",
        builder.repo(),
        &builder.base_oid,
        &proposal_oid,
        ProposalStatus::Queued,
    );
    let conflicted = test_proposal(
        "held-sibling-conflict",
        builder.repo(),
        &builder.base_oid,
        &proposal_oid,
        ProposalStatus::Conflict {
            repositories: Vec::new(),
            operation_id: "11111111-2222-4333-8444-555555555555".to_owned(),
            integration_oid: builder.base_oid.clone(),
            notice: None,
        },
    );
    let fixture = builder
        .git_state("held-sibling-state")
        .with_scratch()
        .proposal(queued)
        .proposal(conflicted)
        .build();

    assert!(matches!(
        integrate_next_proposal(&fixture.shared).unwrap(),
        ProposalIntegrationProgress::NotNeeded
    ));
    {
        let mut state = fixture.state();
        assert!(
            matches!(state.persistent.proposals[0].status, ProposalStatus::Queued),
            "the sibling waits in the queue instead of integrating"
        );
        state.persistent.proposals[1].chat_id = "chat-elsewhere".to_owned();
    }
    assert!(matches!(
        integrate_next_proposal(&fixture.shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));
    let state = fixture.state();
    assert!(
        proposal_status_events(&state, "held-sibling-queued")
            .contains(&ProposalStatus::Integrating),
        "the sibling integrates once no conflict of its chat stands"
    );
}

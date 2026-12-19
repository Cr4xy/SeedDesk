use super::*;

#[test]
fn conflict_registration_records_its_proposal_status_transition() {
    let builder = TestManagerFixture::builder();
    let proposal = test_proposal(
        "conflict-owner",
        builder.repo(),
        &builder.base_oid,
        &builder.base_oid,
        ProposalStatus::Integrating,
    );
    let fixture = builder
        .git_state("conflict-status-event-state")
        .with_scratch()
        .proposal(proposal)
        .build();

    register_conflict(
        &fixture.shared,
        "conflict-status-event",
        GitOperationKind::RebaseProposal,
        Some("conflict-owner"),
        &fixture.base_oid,
        &fixture.base_oid,
    )
    .unwrap();

    let state = fixture.state();
    let expected_status = ProposalStatus::AwaitingConflictRepair {
        operation_id: "conflict-status-event".to_owned(),
    };
    assert_eq!(state.persistent.proposals[0].status, expected_status);
    assert!(matches!(
        &state.events.get(0).unwrap().kind,
        ManagerEventKind::PhaseChanged { from, to }
            if matches!(from.as_ref(), ManagerPhase::Idle)
                && matches!(to.as_ref(), ManagerPhase::RepairingInChat { operation_id, .. }
                    if operation_id == "conflict-status-event")
    ));
    assert!(matches!(
        &state.events.get(1).unwrap().kind,
        ManagerEventKind::ProposalStatusChanged { proposal_id, status }
            if proposal_id == "conflict-owner" && status == &expected_status
    ));
    assert_eq!(state.events.len(), 2);
}

#[test]
fn proposal_merge_conflicts_return_to_the_chat_and_requeue_its_merge_commit() {
    let fixture = delegated_chat_conflict("merge-conflict");
    let delegated_proposal = {
        let state = fixture.state();
        assert_eq!(state.persistent.phase, ManagerPhase::Idle);
        let ProposalStatus::Conflict {
            operation_id,
            integration_oid: delegated_integration,
            ..
        } = &state.persistent.proposals[0].status
        else {
            panic!(
                "proposal conflict was not returned to its chat: {:?}",
                state.persistent.proposals[0].status
            );
        };
        assert_eq!(operation_id, &fixture.operation_id);
        assert_eq!(delegated_integration, &fixture.integration_oid);
        assert!(state.persistent.repairs.is_empty());
        assert!(
            diagnostic_messages(&state).contains(&format!(
                "Proposal merge-conflict merges into canonical {} cleanly: it conflicts only with unlanded work the integration carries",
                fixture.base_oid
            )),
            "{:?}",
            diagnostic_messages(&state)
        );
        state.persistent.proposals[0].clone()
    };
    assert!(Uuid::parse_str(&fixture.operation_id).is_ok());
    assert!(!canonical_git_operation(fixture.scratch())
        .unwrap()
        .is_some());
    assert!(worktree_is_clean(fixture.scratch()).unwrap());
    assert_eq!(
        fixture.scratch_head(),
        fixture.integration_oid,
        "the manager abandons its own stopped merge before publishing Conflict"
    );

    fixture.state().persistent.integration.oid = Some(fixture.base_oid.clone());
    assert!(
        matches!(
            observe_chat_conflict_resolution(
                &fixture.shared,
                &delegated_proposal,
                &fixture.integration_oid,
                &[]
            )
            .unwrap(),
            ChatConflictObservation::Pending
        ),
        "a chat which has committed nothing yet is judged on nothing, however the queue moves"
    );
    fixture.state().persistent.integration.oid = Some(fixture.integration_oid.clone());

    let result_oid = resolve_delegated_merge(&fixture);

    // A committed resolution is still its chat's own: the chat builds and
    // tests it next, and only hands it back once its gate accepted it.
    assert!(!reconcile_chat_owned_conflicts(&fixture.shared).unwrap());
    assert!(matches!(
        fixture.state().persistent.proposals[0].status,
        ProposalStatus::Conflict { .. }
    ));

    let result_reference = proposal_reference(&result_oid).unwrap();
    let lock_path = write_git_ref_lock(fixture.repo(), &result_reference);
    assert!(
        fixture.hand_back_current(&result_oid).is_err(),
        "a resolution the manager cannot root yet is refused, for its window to hand back again"
    );
    assert!(matches!(
        fixture.state().persistent.proposals[0].status,
        ProposalStatus::Conflict { .. }
    ));
    fs::remove_file(lock_path).unwrap();

    fixture.hand_back_current(&result_oid).unwrap();
    {
        let state = fixture.state();
        let proposal = &state.persistent.proposals[0];
        assert_eq!(proposal.status, ProposalStatus::Queued);
        assert_eq!(proposal.base_oid, fixture.integration_oid);
        assert_eq!(proposal.commit_oid, result_oid);
        assert!(state.persistent.repairs.is_empty());
        assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    }

    assert!(matches!(
        integrate_next_proposal(&fixture.shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));

    let state = fixture.state();
    assert!(matches!(
        state.persistent.proposals[0].status,
        ProposalStatus::Integrated { .. }
    ));
    assert!(state.persistent.repairs.is_empty());
    drop(state);
    assert_eq!(
        commit_parents(fixture.repo(), &result_oid),
        vec![fixture.proposal_oid, fixture.integration_oid],
        "the source chat resolves the merge without rewriting either immutable input"
    );
}

/// A conflict canonical alone already causes is recorded as one, with the
/// files it collides in: the chat could have merged canonical itself.
#[test]
fn a_proposal_conflict_records_whether_canonical_alone_collides() {
    let mut builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let proposal_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { proposal(); }\n",
        "proposal side",
    );
    let canonical_oid = builder.advance_base(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { landed(); }\n",
        "canonical side",
    );
    let proposal_worktree = builder.repo().join(".git/landed-conflict-chat");
    add_worktree(builder.repo(), &proposal_worktree, &proposal_oid);
    let proposal = test_approved_proposal(
        "landed-conflict",
        &proposal_worktree,
        &base_oid,
        &proposal_oid,
        ProposalStatus::Queued,
    );
    let fixture = builder
        .git_state("landed-conflict-state")
        .with_scratch()
        .proposal(proposal)
        .build();

    assert!(matches!(
        integrate_next_proposal(&fixture.shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));
    let state = fixture.state();
    assert!(matches!(
        state.persistent.proposals[0].status,
        ProposalStatus::Conflict { .. }
    ));
    assert!(
        diagnostic_messages(&state).contains(&format!(
            "Proposal landed-conflict conflicts with canonical {canonical_oid} by itself, in 1 file: crates/seeddesk-desktop/src/main.rs"
        )),
        "{:?}",
        diagnostic_messages(&state)
    );
}

#[test]
fn resolved_chat_conflict_leaves_its_chat_while_a_dirty_checkout_delays_landing() {
    let builder = TestManagerFixture::builder();
    let proposal_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { proposal(); }\n",
        "proposal side",
    );
    let integration_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { integration(); }\n",
        "validated integration side",
    );
    // Somebody's own unfinished work in the canonical checkout. Landing
    // waits for it, and that wait has nothing to do with the chat below.
    seeddesk_atomic_file::write(builder.repo().join("unfinished.txt"), "in progress\n").unwrap();
    let proposal_worktree = builder.repo().join(".git/landing-conflict-chat");
    add_worktree(builder.repo(), &proposal_worktree, &proposal_oid);
    let base_oid = builder.base_oid.clone();
    let validated_batch = test_integrated_proposal(
        "validated-batch",
        builder.repo(),
        &base_oid,
        &integration_oid,
        &integration_oid,
    );
    let landing_conflict = test_approved_proposal(
        "landing-conflict",
        &proposal_worktree,
        &base_oid,
        &proposal_oid,
        ProposalStatus::Conflict {
            repositories: Vec::new(),
            operation_id: "9f8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d".to_owned(),
            integration_oid: integration_oid.clone(),
            notice: None,
        },
    );
    let fixture = builder
        .git_state("conflict-during-landing-state")
        .validation_dir()
        .validated_at(&integration_oid)
        .proposal(validated_batch)
        .proposal(landing_conflict)
        .build_with(|paths, _| write_test_complete_release(&paths.scratch_worktree));

    let resolved_oid = resolve_merge_conflict(&proposal_worktree, &integration_oid);

    // Landing waits for the person's checkout, and the resolution waits for
    // its chat's gate: reconciling takes nothing back.
    assert!(!reconcile_once(&fixture.shared).unwrap());
    assert!(matches!(
        fixture.proposal_status("landing-conflict"),
        ProposalStatus::Conflict { .. }
    ));

    hand_back_conflict_resolution(
        &fixture.shared,
        "landing-conflict",
        "9f8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d",
        "chat-test",
        Some(&resolved_oid),
        &[],
    )
    .expect("a gated chat resolution must be taken back even while landing waits");
    {
        let state = fixture.state();
        let resolved = state
            .persistent
            .proposals
            .iter()
            .find(|proposal| proposal.proposal_id == "landing-conflict")
            .unwrap();
        assert_eq!(resolved.status, ProposalStatus::Queued);
        assert_eq!(resolved.commit_oid, resolved_oid);
        assert_eq!(resolved.base_oid, integration_oid);
    }

    // The delayed landing is still exactly that: nothing was published or
    // merged early to make the adoption possible.
    assert!(!reconcile_once(&fixture.shared).unwrap());
    let state = fixture.state();
    assert_eq!(
        state.persistent.phase,
        ManagerPhase::WaitingForCleanCheckout {
            integration_oid: integration_oid.clone(),
        }
    );
    assert_eq!(fixture.head(), base_oid);
    assert_eq!(fixture.integration_ref_oid(), integration_oid);
}

#[test]
fn independently_conflicting_proposals_leave_the_manager_idle_together() {
    let builder = TestManagerFixture::builder();
    let first_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { first(); }\n",
        "first proposal side",
    );
    let second_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { second(); }\n",
        "second proposal side",
    );
    let integration_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { integration(); }\n",
        "integration side",
    );
    let first_worktree = builder.repo().join(".git/parallel-conflict-chat-one");
    let second_worktree = builder.repo().join(".git/parallel-conflict-chat-two");
    add_worktree(builder.repo(), &first_worktree, &first_oid);
    add_worktree(builder.repo(), &second_worktree, &second_oid);
    let base_oid = builder.base_oid.clone();
    let fixture = builder
        .git_state("parallel-conflict-state")
        .integrated_at(&integration_oid)
        .build_with(|_, persistent| {
            for (id, chat_id, worktree, oid) in [
                (
                    "parallel-conflict-one",
                    "parallel-conflict-chat-one",
                    first_worktree.as_path(),
                    first_oid.as_str(),
                ),
                (
                    "parallel-conflict-two",
                    "parallel-conflict-chat-two",
                    second_worktree.as_path(),
                    second_oid.as_str(),
                ),
            ] {
                let mut proposal =
                    test_approved_proposal(id, worktree, &base_oid, oid, ProposalStatus::Queued);
                // Two chats, not two revisions of one: a chat already resolving a
                // delegated conflict holds its own queued siblings back, and what
                // this test proves is independence *across* chats.
                proposal.chat_id = chat_id.to_owned();
                persistent.proposals.push(proposal);
            }
        });

    for _ in 0..2 {
        assert!(matches!(
            integrate_next_proposal(&fixture.shared).unwrap(),
            ProposalIntegrationProgress::Progressed
        ));
    }

    let state = fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert!(state.persistent.repairs.is_empty());
    let operations = state
        .persistent
        .proposals
        .iter()
        .map(|proposal| match &proposal.status {
            ProposalStatus::Conflict {
                operation_id,
                integration_oid: delegated,
                ..
            } => {
                assert_eq!(delegated, &integration_oid);
                operation_id.clone()
            }
            status => panic!("proposal did not remain independently conflicted: {status:?}"),
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(operations.len(), 2);
    assert!(worktree_is_clean(fixture.scratch()).unwrap());
    assert_eq!(fixture.scratch_head(), integration_oid);
}

#[test]
fn initially_empty_blank_message_proposal_integrates_without_llm_repair() {
    let builder = TestManagerFixture::builder();
    git_success(
        builder.repo(),
        ["commit", "--allow-empty", "--allow-empty-message", "-m", ""],
        "create empty blank-message proposal",
    )
    .unwrap();
    let proposal_oid = head_oid(builder.repo());
    builder.reset_to_base();
    ensure_proposal_reference(builder.repo(), &proposal_oid).unwrap();
    let proposal = test_approved_proposal(
        "initially-empty",
        builder.repo(),
        &builder.base_oid,
        &proposal_oid,
        ProposalStatus::Queued,
    );
    let fixture = builder
        .git_state("initially-empty-proposal-state")
        .with_scratch()
        .proposal(proposal)
        .build();

    assert!(matches!(
        integrate_next_proposal(&fixture.shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));
    let state = fixture.state();
    let integrated_oid = state.persistent.integration.oid.clone().unwrap();
    assert_eq!(
        integrated_oid, proposal_oid,
        "an immediately-descending proposal must fast-forward to its exact tip"
    );
    assert!(matches!(
        state.persistent.proposals[0].status,
        ProposalStatus::Integrated { .. }
    ));
    drop(state);
    assert_eq!(
        git_stdout(
            fixture.scratch(),
            ["show", "-s", "--format=%B", &integrated_oid]
        )
        .unwrap(),
        ""
    );
}

/// One delegated chat-owned conflict: manager integrated to `integration_oid`, chat branch at
/// `proposal_oid` colliding on one file, turned into a delegation by `integrate_next_proposal`.
struct DelegatedConflict {
    repository: TempDir,
    shared: Shared,
    proposal_id: String,
    worktree: PathBuf,
    base_oid: String,
    proposal_oid: String,
    integration_oid: String,
    operation_id: String,
}

impl DelegatedConflict {
    fn repo(&self) -> &Path {
        self.repository.path()
    }

    fn scratch(&self) -> &Path {
        &self.shared.paths.scratch_worktree
    }

    #[track_caller]
    fn scratch_head(&self) -> String {
        head_oid(self.scratch())
    }

    #[track_caller]
    fn state(&self) -> std::sync::MutexGuard<'_, RuntimeState> {
        self.shared.lock_state().unwrap()
    }

    /// Hand `commit` back for the delegation `operation_id`, as the chat's
    /// window does once the chat's own gate accepted it and its agent is at
    /// rest.
    fn hand_back(&self, operation_id: &str, commit: &str) -> Result<ActionResult> {
        hand_back_conflict_resolution(
            &self.shared,
            &self.proposal_id,
            operation_id,
            "chat-test",
            Some(commit),
            &[],
        )
    }

    fn hand_back_current(&self, commit: &str) -> Result<ActionResult> {
        self.hand_back(&self.operation_id, commit)
    }
}

#[track_caller]
fn assert_blocked_for_fresh_approval<'a>(proposal: &'a ProposalRecord, expected: &str) -> &'a str {
    let ProposalStatus::Blocked { reason } = &proposal.status else {
        panic!("expected Blocked proposal, got {:?}", proposal.status);
    };
    assert!(
        reason.contains(expected) && reason.contains("fresh human approval"),
        "{reason}"
    );
    reason.as_str()
}

#[track_caller]
fn read_single_json<T: serde::de::DeserializeOwned>(directory: &Path) -> T {
    let entries = fs::read_dir(directory).unwrap().collect::<Vec<_>>();
    assert_eq!(entries.len(), 1);
    serde_json::from_slice(&fs::read(entries[0].as_ref().unwrap().path()).unwrap()).unwrap()
}

#[track_caller]
fn delegated_chat_conflict(name: &str) -> DelegatedConflict {
    delegated_chat_conflict_with(name, &[])
}

#[track_caller]
fn delegated_chat_conflict_with(name: &str, also: &[(&str, &str)]) -> DelegatedConflict {
    delegated_chat_conflict_over(name, &[], also, &[])
}

#[track_caller]
fn delegated_chat_conflict_over(
    name: &str,
    base: &[(&str, &str)],
    also: &[(&str, &str)],
    integration: &[(&str, &str)],
) -> DelegatedConflict {
    let mut builder = TestManagerFixture::builder();
    for (path, contents) in base {
        builder.advance_base(path, contents, "more of the base");
    }
    let mut proposal_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { proposal(); }\n",
        "proposal side",
    );
    for (path, contents) in also {
        proposal_oid = builder.commit(path, contents, "more of the proposal");
    }
    builder.reset_to_base();
    let mut integration_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { integration(); }\n",
        "integration side",
    );
    for (path, contents) in integration {
        integration_oid = builder.commit(path, contents, "more of the integration");
    }
    let worktree = builder.repo().join(format!(".git/{name}-chat"));
    add_worktree(builder.repo(), &worktree, &proposal_oid);
    let proposal = test_approved_proposal(
        name,
        &worktree,
        &builder.base_oid,
        &proposal_oid,
        ProposalStatus::Queued,
    );
    let fixture = builder
        .git_state(&format!("{name}-state"))
        .integrated_at(&integration_oid)
        .proposal(proposal)
        .build();
    assert!(matches!(
        integrate_next_proposal(&fixture.shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));
    let operation_id = conflict_operation_id(&fixture.shared);
    DelegatedConflict {
        repository: fixture.repository,
        shared: fixture.shared,
        proposal_id: name.to_owned(),
        worktree,
        base_oid: fixture.base_oid,
        proposal_oid,
        integration_oid,
        operation_id,
    }
}

/// The operation identity the standing delegation names, which is also the
/// durable instruction identity the chat's host records it under.
#[track_caller]
fn conflict_operation_id(shared: &Shared) -> String {
    let state = shared.lock_state().unwrap();
    match &state.persistent.proposals[0].status {
        ProposalStatus::Conflict { operation_id, .. } => operation_id.clone(),
        other => panic!("proposal is not delegated to its chat: {other:?}"),
    }
}

#[track_caller]
fn conflict_notice(shared: &Shared) -> Option<String> {
    let state = shared.lock_state().unwrap();
    match &state.persistent.proposals[0].status {
        ProposalStatus::Conflict { notice, .. } => notice.clone(),
        other => panic!("proposal is not delegated to its chat: {other:?}"),
    }
}

#[track_caller]
fn resolve_merge_conflict(worktree: &Path, integration_oid: &str) -> String {
    let stopped = run_git(
        worktree,
        [
            "merge",
            "--ff",
            "--no-autostash",
            "--no-progress",
            "--no-edit",
            integration_oid,
        ],
    )
    .unwrap();
    assert!(!stopped.status.success());
    assert!(merge_has_unmerged_entries(worktree).unwrap());
    seeddesk_atomic_file::write(
        worktree.join("crates/seeddesk-desktop/src/main.rs"),
        "fn main() { integration(); proposal(); }\n",
    )
    .unwrap();
    git_success(
        worktree,
        ["add", "--all", "--"],
        "stage chat-owned conflict resolution",
    )
    .unwrap();
    git_success(
        worktree,
        [
            "commit",
            "--quiet",
            "--no-gpg-sign",
            "-m",
            "Resolve the delegated conflict",
        ],
        "commit chat-owned conflict resolution",
    )
    .unwrap();
    head_oid(worktree)
}

#[track_caller]
fn resolve_delegated_merge(fixture: &DelegatedConflict) -> String {
    resolve_merge_conflict(&fixture.worktree, &fixture.integration_oid)
}

/// Chats routinely commit `make check` edits past the merge commit, so hand-back must accept
/// descendant follow-up commits rather than rejecting them.
#[test]
fn a_resolution_the_chat_committed_on_top_of_is_still_taken_back() {
    let fixture = delegated_chat_conflict("resolution-with-followups");
    let merge_oid = resolve_delegated_merge(&fixture);
    let followup_oid = commit_path(
        &fixture.worktree,
        "docs/BUILD_FIXUP.md",
        "the build changed a tracked file\n",
        "Commit what the build changed",
    );
    assert_ne!(followup_oid, merge_oid);

    assert!(!reconcile_chat_owned_conflicts(&fixture.shared).unwrap());
    fixture.hand_back_current(&followup_oid).unwrap();
    let state = fixture.state();
    let proposal = &state.persistent.proposals[0];
    assert_eq!(proposal.status, ProposalStatus::Queued);
    assert_eq!(
        proposal.commit_oid, followup_oid,
        "the whole resolution is taken back, not the merge the chat has since built on"
    );
    assert_eq!(proposal.base_oid, fixture.integration_oid);
}

#[test]
fn merge_history_keeps_conflict_paths_before_delegation_aborts_the_index() {
    let fixture = delegated_chat_conflict("permanent-merge-history");
    let history = fixture
        .shared
        .paths
        .shared_state_directory
        .join(seeddesk_workflow::merge_history::DIRECTORY_NAME);
    let attempt: seeddesk_workflow::merge_history::AttemptRecord =
        read_single_json(&history.join("attempts"));
    assert_eq!(
        attempt.outcome,
        seeddesk_workflow::merge_history::Outcome::Conflicted
    );
    assert_eq!(attempt.conflict_paths.unwrap().len(), 1);
    assert!(!merge_has_unmerged_entries(fixture.scratch()).unwrap());
    let resolved = resolve_delegated_merge(&fixture);
    fixture.hand_back_current(&resolved).unwrap();
    let resolution: seeddesk_workflow::merge_history::Resolution =
        read_single_json(&history.join("resolutions"));
    assert_eq!(resolution.incident, attempt.incident);
    assert_eq!(
        resolution.containing_commit.as_deref(),
        Some(resolved.as_str())
    );
}

/// An unacceptable chat state keeps the conflict and re-delegates under a new `operation_id` so the
/// host records a fresh instruction, without repeating every minute or dropping the badge.
#[test]
fn a_chat_which_committed_without_merging_is_told_and_keeps_its_conflict() {
    let fixture = delegated_chat_conflict("committed-without-merging");
    let unmerged_oid = commit_path(
        &fixture.worktree,
        "docs/ELSEWHERE.md",
        "work that did not merge the delegated integration\n",
        "Commit without merging",
    );

    assert!(reconcile_chat_owned_conflicts(&fixture.shared).unwrap());
    let renewed = conflict_operation_id(&fixture.shared);
    assert_ne!(
        renewed, fixture.operation_id,
        "a renewed delegation needs its own identity to reach the chat's agent again"
    );
    let notice = conflict_notice(&fixture.shared).expect("a renewed delegation carries its reason");
    assert!(
        notice.contains(&unmerged_oid) && notice.contains(&fixture.integration_oid),
        "the reason names both what the chat committed and what it did not merge: {notice}"
    );

    assert!(
        !reconcile_chat_owned_conflicts(&fixture.shared).unwrap(),
        "the same disagreement is not repeated while the chat has not moved"
    );
    assert_eq!(conflict_operation_id(&fixture.shared), renewed);

    let resolved = resolve_delegated_merge(&fixture);
    assert!(!reconcile_chat_owned_conflicts(&fixture.shared).unwrap());
    assert!(
        fixture.hand_back(&fixture.operation_id, &resolved).is_err(),
        "a hand-back answering the delegation the chat was handed first is refused"
    );
    fixture.hand_back(&renewed, &resolved).unwrap();
    assert_eq!(
        fixture.shared.lock_state().unwrap().persistent.proposals[0].status,
        ProposalStatus::Queued
    );
}

/// Hand-back is never taken on trust: moved-on worktree revisions, uncommitted changes, or another
/// chat's hand-back must leave the conflict unchanged.
#[test]
fn a_hand_back_is_taken_only_where_the_chat_stands() {
    let fixture = delegated_chat_conflict("hand-back-where-it-stands");
    let merge_oid = resolve_delegated_merge(&fixture);
    let followup_oid = commit_path(
        &fixture.worktree,
        "docs/FOLLOWUP.md",
        "a commit after the one the gate accepted\n",
        "Commit after the gate",
    );
    let still_delegated = |fixture: &DelegatedConflict| {
        assert_eq!(conflict_operation_id(&fixture.shared), fixture.operation_id);
    };

    assert!(fixture.hand_back_current(&merge_oid).is_err());
    still_delegated(&fixture);

    seeddesk_atomic_file::write(fixture.worktree.join("docs/FOLLOWUP.md"), "edited\n").unwrap();
    assert!(fixture.hand_back_current(&followup_oid).is_err());
    still_delegated(&fixture);
    git_success(
        &fixture.worktree,
        ["checkout", "--", "docs/FOLLOWUP.md"],
        "discard the uncommitted edit",
    )
    .unwrap();

    assert!(hand_back_conflict_resolution(
        &fixture.shared,
        &fixture.proposal_id,
        &fixture.operation_id,
        "another-chat",
        Some(&followup_oid),
        &[],
    )
    .is_err());
    still_delegated(&fixture);

    fixture.hand_back_current(&followup_oid).unwrap();
    assert_eq!(
        fixture.state().persistent.proposals[0].status,
        ProposalStatus::Queued
    );
    assert!(
        fixture.hand_back_current(&followup_oid).is_err(),
        "a proposal back in the queue is no longer waiting for its chat"
    );
}

/// A gated revision the manager cannot accept goes back to its chat with
/// the reason, exactly once: handing the same revision back again against
/// the delegation that told it so changes nothing.
#[test]
fn an_unusable_hand_back_is_returned_to_its_chat_once() {
    let fixture = delegated_chat_conflict("unusable-hand-back");
    let unmerged_oid = commit_path(
        &fixture.worktree,
        "docs/ELSEWHERE.md",
        "gated work that did not merge the delegated integration\n",
        "Commit without merging",
    );

    fixture.hand_back_current(&unmerged_oid).unwrap();
    let renewed = conflict_operation_id(&fixture.shared);
    assert_ne!(renewed, fixture.operation_id);
    assert!(conflict_notice(&fixture.shared)
        .is_some_and(|notice| notice.contains(&fixture.integration_oid)));

    fixture.hand_back(&renewed, &unmerged_oid).unwrap();
    assert_eq!(
        conflict_operation_id(&fixture.shared),
        renewed,
        "the same disagreement is not published again"
    );
}

/// When the queue abandons the integration commit a chat was merging, the chat's work is superseded
/// rather than wrong, so re-delegate against current integration instead of stopping the proposal.
#[test]
fn a_superseded_delegation_is_renewed_against_the_current_integration() {
    let fixture = delegated_chat_conflict("superseded-delegation");
    resolve_delegated_merge(&fixture);
    {
        let mut state = fixture.shared.lock_state().unwrap();
        state.persistent.integration.oid = Some(fixture.base_oid.clone());
    }

    assert!(reconcile_chat_owned_conflicts(&fixture.shared).unwrap());
    let state = fixture.shared.lock_state().unwrap();
    let ProposalStatus::Conflict {
        operation_id,
        integration_oid,
        notice,
        ..
    } = &state.persistent.proposals[0].status
    else {
        panic!(
            "a superseded delegation must stay with its chat: {:?}",
            state.persistent.proposals[0].status
        );
    };
    assert_ne!(operation_id, &fixture.operation_id);
    assert_eq!(
        integration_oid, &fixture.base_oid,
        "the chat is asked for what the queue holds now"
    );
    assert!(notice
        .as_ref()
        .is_some_and(|notice| notice.contains(&fixture.integration_oid)));
}

#[test]
fn delegated_conflict_audit_changes_always_require_fresh_person_approval() {
    for with_license_policy in [false, true] {
        let fixture = delegated_chat_conflict("audit-conflict");
        resolve_delegated_merge(&fixture);
        let mut commit = commit_path(
            &fixture.worktree,
            "supply-chain/audits.toml",
            "[[audits.fixture]]\nversion = '1.0.0'\ncriteria = 'safe-to-run'\n",
            "Audit dependency during resolution",
        );
        if with_license_policy {
            commit = commit_path(
                &fixture.worktree,
                THIRD_PARTY_LICENSE_POLICY,
                "{}\n",
                "Change licence policy during resolution",
            );
        }
        fixture.state().persistent.proposals[0].model = RepairModel::CodexAstra63;
        fixture.hand_back_current(&commit).unwrap();
        let state = fixture.state();
        let reason =
            assert_blocked_for_fresh_approval(&state.persistent.proposals[0], "dependency audits");
        assert_eq!(
            reason.contains("the third-party license policy"),
            with_license_policy,
            "{reason}"
        );
        assert_eq!(
            state.persistent.integration.oid.as_deref(),
            Some(fixture.integration_oid.as_str())
        );
    }
}

/// Prior approval covers only the approved proposal revision, not resolution additions; while the
/// root-code stop is on, added root code needs fresh approval regardless of model.
#[test]
fn a_resolution_adding_root_code_needs_a_fresh_approval_while_the_stop_is_on() {
    for stops in [true, false] {
        let fixture = delegated_chat_conflict("root-conflict");
        resolve_delegated_merge(&fixture);
        let commit = commit_path(
            &fixture.worktree,
            "Makefile",
            "run-fast:\n\t@:\n",
            "Change the sudo entry during resolution",
        );
        fixture.state().persistent.proposals[0].model = RepairModel::CodexAstra63;
        write_root_code_stop(&fixture.shared, stops);
        fixture.hand_back_current(&commit).unwrap();
        let state = fixture.state();
        let proposal = &state.persistent.proposals[0];
        if stops {
            assert_blocked_for_fresh_approval(proposal, "runs as root (Makefile)");
            assert_ne!(proposal.commit_oid, commit);
        } else {
            assert_eq!(proposal.status, ProposalStatus::Queued);
            assert_eq!(proposal.commit_oid, commit);
        }
        assert_eq!(
            state.persistent.integration.oid.as_deref(),
            Some(fixture.integration_oid.as_str())
        );
    }
}

/// Restoring a root file to the proposal base undoes integration changes the original approval
/// never saw, so it still requires fresh approval.
#[test]
fn a_resolution_restoring_root_code_the_approval_left_alone_needs_a_fresh_approval() {
    let fixture = delegated_chat_conflict_over(
        "restored-root-conflict",
        &[("Makefile", "run-fast:\n\t@:\n")],
        &[],
        &[("Makefile", "run-fast:\n\t@echo integrated\n")],
    );
    resolve_delegated_merge(&fixture);
    let commit = commit_path(
        &fixture.worktree,
        "Makefile",
        "run-fast:\n\t@:\n",
        "Put the sudo entry back as the base had it",
    );
    fixture.state().persistent.proposals[0].model = RepairModel::CodexAstra63;
    write_root_code_stop(&fixture.shared, true);
    fixture.hand_back_current(&commit).unwrap();
    let state = fixture.state();
    assert_blocked_for_fresh_approval(&state.persistent.proposals[0], "runs as root (Makefile)");
}

/// Root code the person approved in the proposal itself is not the
/// resolution's, so the resolution still returns by itself.
#[test]
fn a_resolution_keeping_the_approved_root_code_returns_to_the_queue() {
    let fixture = delegated_chat_conflict_with(
        "approved-root-conflict",
        &[("Makefile", "run-fast:\n\t@:\n")],
    );
    let resolved = resolve_delegated_merge(&fixture);
    fixture.hand_back_current(&resolved).unwrap();
    let state = fixture.state();
    let proposal = &state.persistent.proposals[0];
    assert_eq!(proposal.status, ProposalStatus::Queued);
    assert_eq!(proposal.commit_oid, resolved);
}

#[test]
fn a_resolution_is_not_excused_for_root_code_held_only_through_a_subtracted_side() {
    let fixture = TestManagerFixture::new();
    let root = fixture.repo();
    let base = fixture.base_oid.clone();
    write_root_code_stop(&fixture.shared, true);

    let side_root = commit_path(root, "Makefile", "run-fast:\n\t@:\n", "published root side");
    update_ref(
        root,
        &seeddesk_workflow::chat_range::accounted_reference(&side_root).unwrap(),
        &side_root,
    )
    .unwrap();
    reset_hard(root, &base);

    // The approved revision merged `side_root` and changed only Markdown of
    // its own, so its own range did not list `Makefile`.
    commit_path(root, "docs/note.md", "doc\n", "doc commit");
    let approved_oid = merge_no_ff(root, &side_root, "merge published root");
    assert_eq!(
        classify_chat_range_class(root, &base, &approved_oid, "approved revision").unwrap(),
        Eligibility::Eligible(RangeClass::DocumentationOnly)
    );

    // An integration at `base` (not containing `side_root`) meets a resolution
    // holding `side_root`'s `Makefile` content.
    let added = root_code_the_resolution_adds(
        &fixture.shared,
        &base,
        &approved_oid,
        &base,
        &approved_oid,
        &["Makefile".to_owned(), "docs/note.md".to_owned()],
    )
    .unwrap();
    assert_eq!(
        added,
        Some(RootCodeChanges::Known {
            paths: vec!["Makefile".to_owned()]
        })
    );
}

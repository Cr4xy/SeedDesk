use super::*;

const LONG_PROPOSAL_EMPTY_COMMIT_COUNT: usize = 520;

const RETIRED_PROPOSAL_HISTORY_LIMIT: usize = 512;

const LONG_PROPOSAL_HISTORY_REFERENCE: &str = "refs/seeddesk/tests/long-proposal-history";

fn fast_import_long_proposal_history(repository: &Path, parent_oid: &str) -> Result<()> {
    let mut stream = tempfile::tempfile().context("create long-history fast-import stream")?;
    (|| -> io::Result<()> {
        writeln!(stream, "feature done")?;
        for index in 0..LONG_PROPOSAL_EMPTY_COMMIT_COUNT {
            let mark = index + 1;
            let timestamp = 1_700_000_000 + index;
            let message = format!("proposal history {index}");
            writeln!(stream, "commit {LONG_PROPOSAL_HISTORY_REFERENCE}")?;
            writeln!(stream, "mark :{mark}")?;
            writeln!(
                stream,
                "committer SeedDesk Test <seeddesk-test@example.invalid> {timestamp} +0000"
            )?;
            writeln!(stream, "data {}", message.len())?;
            writeln!(stream, "{message}")?;
            if index == 0 {
                writeln!(stream, "from {parent_oid}")?;
            } else {
                writeln!(stream, "from :{}", mark - 1)?;
            }
            writeln!(stream)?;
        }
        writeln!(stream, "done")?;
        Ok(())
    })()
    .context("write long-history fast-import stream")?;
    stream
        .rewind()
        .context("rewind long-history fast-import stream")?;

    let mut command = sanitized_git_command();
    command
        .args(["fast-import", "--quiet", "--done"])
        .current_dir(repository)
        .stdin(Stdio::from(stream));
    let RawCommandOutput {
        status,
        stdout,
        stderr,
    } = run_bounded_command(
        &mut command,
        GIT_TIMEOUT,
        MAX_GIT_OUTPUT_BYTES,
        "Git fast-import for long proposal history",
    )?;
    let output = GitOutput {
        status,
        stdout: bounded_output(&stdout),
        stderr: bounded_output(&stderr),
    };
    require_git_success(&output, "create long proposal history in one Git process")?;
    git_success(
        repository,
        ["reset", "--hard", LONG_PROPOSAL_HISTORY_REFERENCE],
        "move test worktree to imported proposal history",
    )
}

#[track_caller]
fn approval_fixture_named(proposal_id: &str) -> (TestManagerFixture, String) {
    let builder = TestManagerFixture::builder();
    let commit_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"approval fixture\"); }\n",
        "approval fixture",
    );
    let fixture = builder
        .with_proposal(|repo, base_oid| {
            test_proposal(
                proposal_id,
                repo,
                base_oid,
                &commit_oid,
                ProposalStatus::AwaitingApproval,
            )
        })
        .build();
    (fixture, commit_oid)
}

#[track_caller]
fn approval_fixture() -> (TestManagerFixture, String) {
    approval_fixture_named("approval-proposal")
}

#[track_caller]
fn approve_preview_with(
    shared: &Shared,
    proposal_id: &str,
    commit_oid: &str,
    confirm: impl FnOnce(&str, &str, &[String]) -> Result<()>,
) -> Result<ActionResult> {
    approve_proposal_with_confirmation(
        shared,
        proposal_id,
        commit_oid,
        TEST_CANDIDATE_ID,
        TEST_ACTIVATION_TOKEN,
        confirm,
    )
}

#[track_caller]
fn approve_preview_ok(
    shared: &Shared,
    proposal_id: &str,
    commit_oid: &str,
) -> Result<ActionResult> {
    approve_preview_with(shared, proposal_id, commit_oid, |_, _, _| Ok(()))
}

#[track_caller]
fn approve_preview_forbidding_confirmation(
    shared: &Shared,
    proposal_id: &str,
    commit_oid: &str,
    panic_message: &str,
) -> Result<ActionResult> {
    approve_preview_with(shared, proposal_id, commit_oid, |_, _, _| {
        panic!("{panic_message}")
    })
}

#[track_caller]
fn checkout_new_branch(repository: &Path, branch: &str, start_point: Option<&str>) {
    match start_point {
        Some(start) => git_success(
            repository,
            ["checkout", "--quiet", "-b", branch, start],
            "create test branch",
        ),
        None => git_success(
            repository,
            ["checkout", "--quiet", "-b", branch],
            "create test branch",
        ),
    }
    .unwrap();
}

#[track_caller]
fn checkout_branch(repository: &Path, branch: &str) {
    git_success(
        repository,
        ["checkout", "--quiet", branch],
        "checkout test branch",
    )
    .unwrap();
}

#[track_caller]
fn proposal_by_id<'a>(state: &'a RuntimeState, proposal_id: &str) -> &'a ProposalRecord {
    state
        .persistent
        .proposals
        .iter()
        .find(|proposal| proposal.proposal_id == proposal_id)
        .unwrap()
}

#[test]
fn cli_exposes_durable_proposal_withdrawal() {
    let cli = Cli::try_parse_from([
        "seeddesk-merge-manager",
        "--repo",
        "/tmp/repository",
        "withdraw-proposal",
        "--proposal-id",
        "proposal-orphan",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(CliCommand::WithdrawProposal { proposal_id })
            if proposal_id == "proposal-orphan"
    ));
}

#[test]
fn withdrawing_orphaned_approval_allows_its_record_to_be_archived() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let fixture = builder.build_with(|_, persistent| {
        persistent.proposals = (0..PROPOSAL_HISTORY_TARGET)
            .map(|index| {
                test_proposal(
                    &format!("orphan-{index}"),
                    &persistent.repository_root,
                    &base_oid,
                    &base_oid,
                    ProposalStatus::AwaitingApproval,
                )
            })
            .collect();
    });

    withdraw_proposal(&fixture.shared, "orphan-0").unwrap();
    let mut state = fixture.state();
    archive_finished_proposals(
        &fixture.paths().archive_path,
        &mut state.persistent.proposals,
    )
    .unwrap();
    assert_eq!(
        state.persistent.proposals.len(),
        PROPOSAL_HISTORY_TARGET - 1
    );
    assert!(state
        .persistent
        .proposals
        .iter()
        .all(|proposal| proposal.proposal_id != "orphan-0"));
}

#[test]
fn proposal_history_length_is_not_an_integration_policy() {
    let fixture = TestManagerFixture::new();
    let first_proposal_oid = fixture.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"long history\"); }\n",
        "generation change",
    );
    fast_import_long_proposal_history(fixture.repo(), &first_proposal_oid).unwrap();
    let proposal_oid = fixture.head();
    let range = format!("{}..{proposal_oid}", fixture.base_oid);
    let first_parent_count = git_stdout(
        fixture.repo(),
        ["rev-list", "--first-parent", "--count", &range],
    )
    .unwrap()
    .parse::<usize>()
    .unwrap();
    assert_eq!(
        first_parent_count,
        LONG_PROPOSAL_EMPTY_COMMIT_COUNT + 1,
        "the imported empty commits must extend the generation change as one first-parent chain"
    );
    assert!(
        first_parent_count > RETIRED_PROPOSAL_HISTORY_LIMIT,
        "the proposal fixture has only {first_parent_count} first-parent commits"
    );
    assert_eq!(
        current_branch(fixture.repo()),
        fixture.branch,
        "the imported history must leave the proposal worktree on its branch"
    );

    let (proposal_id, _, _) = submit_proposal(
        &fixture.shared,
        fixture.submission("long-history-chat", "long history proposal", &proposal_oid),
    )
    .unwrap();
    let state = fixture.state();
    let proposal = proposal_by_id(&state, proposal_id.as_deref().unwrap());
    assert_eq!(proposal.commit_oid, proposal_oid);
    assert_eq!(proposal.status, ProposalStatus::AwaitingApproval);
}

#[test]
fn documentation_proposal_is_independently_classified_and_approved() {
    let fixture = TestManagerFixture::new();
    let commit_oid = fixture.commit("docs/EXACT.md", "documentation\n", "documentation only");

    assert!(submit_proposal(
        &fixture.shared,
        ProposalSubmission {
            hot_reloadable: false,
            ..fixture.submission("documentation-chat", "documentation", &commit_oid)
        },
    )
    .is_err());
    let (proposal_id, _, _) = submit_proposal(
        &fixture.shared,
        ProposalSubmission {
            hot_reloadable: false,
            documentation_only: true,
            ..fixture.submission("documentation-chat", "documentation", &commit_oid)
        },
    )
    .unwrap();
    let proposal_id = proposal_id.unwrap();
    approve_documentation_proposal(&fixture.shared, &proposal_id, &commit_oid).unwrap();

    let state = fixture.state();
    let proposal = proposal_by_id(&state, &proposal_id);
    assert!(proposal.documentation_only);
    assert!(!proposal.hot_reloadable);
    assert_eq!(proposal.status, ProposalStatus::Queued);
    assert!(proposal.approved_unix_ms.is_some());
    assert!(proposal.approval_candidate_id.is_none());
    assert!(proposal.approval_activation_token.is_none());
    drop(state);

    let mixed_oid = fixture.commit(
        "src/notepad.rs",
        "// runtime change\n",
        "runtime beside documentation",
    );
    assert!(submit_proposal(
        &fixture.shared,
        ProposalSubmission {
            hot_reloadable: false,
            documentation_only: true,
            ..fixture.submission("mixed-chat", "mixed", &mixed_oid)
        },
    )
    .is_err());
}

#[test]
fn submit_accepts_generation_only_merge_history_and_roots_the_exact_tip() {
    let fixture = TestManagerFixture::new();
    fixture.commit(
        "docs/MAIN.md",
        "main-side documentation\n",
        "main documentation change",
    );
    // Both lines are this proposal's own, so the side parts from its own
    // commit. A side that parted at the base would be work the chat merged
    // in, which its range subtracts instead.
    checkout_new_branch(fixture.repo(), "proposal-side", None);
    fixture.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"side\"); }\n",
        "side generation change",
    );
    checkout_branch(fixture.repo(), &fixture.branch);
    let merge_oid = merge_no_ff(fixture.repo(), "proposal-side", "merge proposal history");

    let (proposal_id, _, _) = submit_proposal(
        &fixture.shared,
        fixture.submission("merge-chat", "merge proposal", &merge_oid),
    )
    .unwrap();
    let state = fixture.state();
    let proposal = proposal_by_id(&state, proposal_id.as_deref().unwrap());
    assert_eq!(proposal.commit_oid, merge_oid);
    assert_eq!(proposal.status, ProposalStatus::AwaitingApproval);
    let reference = proposal_reference(&merge_oid).unwrap();
    assert_eq!(
        git_stdout(fixture.repo(), ["rev-parse", "--verify", &reference]).unwrap(),
        merge_oid
    );
}

#[test]
fn integrating_a_merge_commit_preserves_both_complete_graphs() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    checkout_new_branch(builder.repo(), "proposal-primary", Some(&base_oid));
    builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"proposal primary\"); }\n",
        "proposal primary change",
    );
    checkout_new_branch(builder.repo(), "proposal-side", Some(&base_oid));
    builder.commit(
        "docs/PROPOSAL-SIDE.md",
        "proposal side\n",
        "proposal side change",
    );
    checkout_branch(builder.repo(), "proposal-primary");
    let proposal_oid = merge_no_ff(builder.repo(), "proposal-side", "join proposal branches");
    assert_eq!(
        commit_parents(builder.repo(), &proposal_oid).len(),
        2,
        "the submitted proposal itself is a merge"
    );

    checkout_branch(builder.repo(), &builder.branch);
    let integration_oid = builder.commit_and_reset(
        "docs/INTEGRATION.md",
        "already integrated\n",
        "existing integration change",
    );

    let fixture = builder
        .git_state("merge-dag-state")
        .integrated_at(&integration_oid)
        .with_proposal(|repo, base_oid| {
            let mut proposal = test_approved_proposal(
                "merge-dag",
                repo,
                base_oid,
                &proposal_oid,
                ProposalStatus::Queued,
            );
            proposal.title = "a chat title which must not name the Git merge".to_owned();
            proposal
        })
        .build();

    assert!(matches!(
        integrate_next_proposal(&fixture.shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));
    let state = fixture.state();
    let result_oid = state.persistent.integration.oid.clone().unwrap();
    assert!(matches!(
        &state.persistent.proposals[0].status,
        ProposalStatus::Integrated { integration_oid } if integration_oid == &result_oid
    ));
    drop(state);
    assert_eq!(
        commit_parents(fixture.repo(), &result_oid),
        vec![integration_oid, proposal_oid],
        "integration creates one ordinary merge whose second parent is the exact proposal tip"
    );
    assert_eq!(
        commit_subject(fixture.repo(), &result_oid),
        "Merge proposal: proposal primary change",
        "the title comes from the oldest incoming first-parent commit, not chat metadata or the proposal tip's merge title"
    );
}

#[test]
fn blank_incoming_subject_has_a_static_oid_merge_title() {
    let (repository, base_oid) = initialize_repository();
    git_success(
        repository.path(),
        ["commit", "--allow-empty", "--allow-empty-message", "-m", ""],
        "create blank-message proposal commit",
    )
    .unwrap();
    let proposal_oid = head_oid(repository.path());

    assert_eq!(
        synthesized_merge_commit_message(
            repository.path(),
            &base_oid,
            &proposal_oid,
            MergeCommitSource::Proposal,
        ),
        format!("Merge proposal: commit {}", &proposal_oid[..12])
    );
}

#[test]
fn merge_commit_subjects_are_single_line_and_bounded() {
    let subject = format!("  Keep\tmerge titles\nreadable\u{7}{}", "x".repeat(200));
    let normalized = normalize_merge_commit_subject(&subject).unwrap();

    assert_eq!(normalized.chars().count(), MAX_MERGE_COMMIT_SUBJECT_CHARS);
    assert!(normalized.starts_with("Keep merge titles readable"));
    assert!(normalized.ends_with('…'));
    assert!(!normalized.chars().any(char::is_control));
}

#[test]
fn a_large_queue_snapshot_crosses_the_old_frame_limit_intact() {
    let (fixture, commit_oid) = approval_fixture();
    {
        let mut state = fixture.state();
        state.persistent.proposals = (0..96)
            .map(|index| {
                test_proposal(
                    &format!("proposal-{index}"),
                    fixture.repo(),
                    &commit_oid,
                    &commit_oid,
                    ProposalStatus::Blocked {
                        reason: "x".repeat(MAX_DIAGNOSTIC_BYTES),
                    },
                )
            })
            .collect();
    }
    let response = ManagerResponse::Snapshot {
        snapshot: Box::new(fixture.shared.snapshot().unwrap()),
    };
    assert!(serde_json::to_vec(&response).unwrap().len() > MAX_MERGE_MANAGER_MESSAGE_BYTES);
    let expected = response.clone();
    let (mut writer, reader) = UnixStream::pair().unwrap();
    let sender = thread::spawn(move || write_response(&mut writer, &response));
    let mut line = String::new();
    let read = BufReader::new(reader).read_line(&mut line);
    let sent = sender.join().unwrap();
    sent.unwrap();
    read.unwrap();
    assert!(line.ends_with('\n'));
    assert_eq!(
        serde_json::from_str::<ManagerResponse>(&line).unwrap(),
        expected
    );
}

#[test]
fn proposals_can_be_submitted_approved_and_reloaded_beyond_the_old_cap() {
    let (fixture, commit_oid) = approval_fixture();
    {
        let mut state = fixture.state();
        state.persistent.proposals = (0..64)
            .map(|index| {
                test_integrated_proposal(
                    &format!("integrated-{index}"),
                    fixture.repo(),
                    &fixture.base_oid,
                    &commit_oid,
                    &commit_oid,
                )
            })
            .collect();
    }
    let submitted = submit_proposal(
        &fixture.shared,
        fixture.submission("new-chat", "another proposal", &commit_oid),
    )
    .unwrap();
    let proposal_id = submitted.0.unwrap();
    approve_preview_ok(&fixture.shared, &proposal_id, &commit_oid).unwrap();
    let reloaded = load_or_initialize_state(fixture.paths()).unwrap();
    assert_eq!(reloaded.proposals.len(), 65);
    assert!(reloaded.proposals[..64]
        .iter()
        .all(|p| matches!(p.status, ProposalStatus::Integrated { .. })));
    assert_eq!(reloaded.proposals[64].proposal_id, proposal_id);
    assert_eq!(reloaded.proposals[64].status, ProposalStatus::Queued);
}

#[test]
fn submit_and_approval_retries_are_idempotent() {
    let (fixture, commit_oid) = approval_fixture_named("durable-proposal");

    let retried = submit_proposal(
        &fixture.shared,
        test_submission(
            "chat-test",
            "retry",
            Path::new("/definitely/no/longer/present"),
            &fixture.base_oid,
            &commit_oid,
        ),
    )
    .unwrap();
    assert_eq!(retried.0.as_deref(), Some("durable-proposal"));
    let mismatched_retry = submit_proposal(
        &fixture.shared,
        ProposalSubmission {
            backend: RecordedRepairBackend::Claude,
            model: RepairModel::ClaudeOpus,
            ..test_submission(
                "chat-test",
                "retry with altered durable identity",
                Path::new("/definitely/no/longer/present"),
                &fixture.base_oid,
                &commit_oid,
            )
        },
    )
    .unwrap_err();
    assert!(
        format!("{mismatched_retry:#}").contains("different base, model, backend, or eligibility")
    );

    approve_preview_with(
        &fixture.shared,
        "durable-proposal",
        &commit_oid,
        |confirmed_candidate, confirmed_token, builds| {
            assert_eq!(confirmed_candidate, TEST_CANDIDATE_ID);
            assert_eq!(confirmed_token, TEST_ACTIVATION_TOKEN);
            assert_eq!(builds, std::slice::from_ref(&commit_oid));
            Ok(())
        },
    )
    .unwrap();
    let event_count = fixture.state().events.len();
    approve_preview_forbidding_confirmation(
        &fixture.shared,
        "durable-proposal",
        &commit_oid,
        "durable retry must not reconfirm a no-longer-active preview",
    )
    .unwrap();
    assert_eq!(fixture.state().events.len(), event_count);
    let state = fixture.state();
    assert_eq!(state.persistent.proposals[0].status, ProposalStatus::Queued);
    assert_eq!(
        state.persistent.proposals[0]
            .approval_candidate_id
            .as_deref(),
        Some(TEST_CANDIDATE_ID)
    );
    assert_eq!(
        state.persistent.proposals[0]
            .approval_activation_token
            .as_deref(),
        Some(TEST_ACTIVATION_TOKEN)
    );
}

#[test]
fn stable_boundary_submission_and_unreviewed_approval_queue_for_integration() {
    let fixture = TestManagerFixture::new();
    let stable_oid = fixture.commit(
        "src/compositor.rs",
        "// stable broker change\n",
        "stable broker change",
    );
    let submit_stable = |hot_reloadable| {
        submit_proposal(
            &fixture.shared,
            ProposalSubmission {
                backend: RecordedRepairBackend::Claude,
                model: RepairModel::ClaudeOpus,
                hot_reloadable,
                ..fixture.submission("stable-chat", "stable proposal", &stable_oid)
            },
        )
    };

    // The manager classifies the range itself: a stable range submitted
    // with a generation-only claim is a contradiction, not a proposal.
    let claimed_generation = submit_stable(true).unwrap_err();
    assert!(format!("{claimed_generation:#}")
        .contains("manager's stable/broker-owned path classification"));
    assert!(fixture.state().persistent.proposals.is_empty());

    let (proposal_id, _, message) = submit_stable(false).unwrap();
    let proposal_id = proposal_id.unwrap();
    assert!(message.contains("stable-boundary proposal recorded"));
    {
        let state = fixture.state();
        let proposal = &state.persistent.proposals[0];
        assert!(!proposal.hot_reloadable);
        assert_eq!(proposal.status, ProposalStatus::AwaitingApproval);
        assert_eq!(proposal.approved_unix_ms, None);
    }

    let error = approve_preview_forbidding_confirmation(
        &fixture.shared,
        &proposal_id,
        &stable_oid,
        "a stable proposal must never confirm a preview",
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("no preview evidence"));

    approve_stable_proposal(&fixture.shared, &proposal_id, &stable_oid).unwrap();
    {
        let state = fixture.state();
        let proposal = &state.persistent.proposals[0];
        assert_eq!(proposal.status, ProposalStatus::Queued);
        assert!(proposal.approved_unix_ms.is_some());
        assert_eq!(proposal.approval_candidate_id, None);
        assert_eq!(proposal.approval_activation_token, None);
        assert_eq!(
            proposal.person_approved_range,
            Some(ApprovedRange {
                base_oid: proposal.base_oid.clone(),
                commit_oid: stable_oid.clone(),
            }),
            "the person's press records exactly the range it approved"
        );
    }

    let event_count = fixture.state().events.len();
    approve_stable_proposal(&fixture.shared, &proposal_id, &stable_oid).unwrap();
    assert_eq!(fixture.state().events.len(), event_count);
}

/// Held-Shift merge counterpart: a previewable proposal whose chat could not preview (desktop
/// handshake mismatch) is approved unreviewed and flagged for later audit. Ordinary approval still
/// demands its exact tested preview, and the manager still classifies the range itself.
#[test]
fn a_previewable_proposal_can_be_approved_without_its_preview_when_asked_explicitly() {
    let fixture = TestManagerFixture::new();
    let generation_oid = fixture.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"unpreviewable generation\"); }\n",
        "generation change",
    );

    // The submission is the ordinary previewable one. Which preview a
    // particular session can run is not a property of the range, and the
    // manager goes on classifying the range for itself.
    let (proposal_id, _, message) = submit_proposal(
        &fixture.shared,
        ProposalSubmission {
            backend: RecordedRepairBackend::Claude,
            model: RepairModel::ClaudeOpus,
            ..fixture.submission("unpreviewable-chat", "generation proposal", &generation_oid)
        },
    )
    .unwrap();
    let proposal_id = proposal_id.unwrap();
    assert!(message.contains("awaiting explicit approval"));

    let wrong_commit =
        approve_unreviewed_proposal(&fixture.shared, &proposal_id, &"e".repeat(40)).unwrap_err();
    assert!(
        format!("{wrong_commit:#}").contains("but proposal is exactly"),
        "{wrong_commit:#}"
    );
    let documentation =
        approve_documentation_proposal(&fixture.shared, &proposal_id, &generation_oid).unwrap_err();
    assert!(
        format!("{documentation:#}").contains("not recorded as Markdown-only"),
        "{documentation:#}"
    );

    approve_unreviewed_proposal(&fixture.shared, &proposal_id, &generation_oid).unwrap();
    {
        let state = fixture.state();
        let proposal = &state.persistent.proposals[0];
        assert_eq!(proposal.status, ProposalStatus::Queued);
        assert!(proposal.approved_unix_ms.is_some());
        assert!(proposal.approved_unreviewed);
        assert!(
            proposal.hot_reloadable,
            "the range is previewable; only this session's ability to show it was not"
        );
        assert_eq!(proposal.approval_candidate_id, None);
        assert_eq!(proposal.approval_activation_token, None);
        assert_eq!(
            durable_approval_error(proposal),
            None,
            "the explicit commit-bound approval is the whole evidence for this class"
        );
    }

    let event_count = fixture.state().events.len();
    approve_unreviewed_proposal(&fixture.shared, &proposal_id, &generation_oid).unwrap();
    assert_eq!(fixture.state().events.len(), event_count);
    let queued = approve_preview_forbidding_confirmation(
        &fixture.shared,
        &proposal_id,
        &generation_oid,
        "an approved proposal must never confirm a preview",
    )
    .unwrap_err();
    assert!(
        format!("{queued:#}").contains("already approved and waiting for the Merge Manager"),
        "{queued:#}"
    );
}

/// Which proposals this approval may name, decided without any repository.
/// Each of the other two classes keeps its own action, and preview evidence
/// already on the record means the ordinary approval wrote it.
#[test]
fn approving_without_a_preview_names_only_a_previewable_proposal_with_no_evidence() {
    let root = Path::new("/tmp/worktree");
    let commit = "b".repeat(40);
    let previewable = test_proposal(
        "previewable",
        root,
        &"a".repeat(40),
        &commit,
        ProposalStatus::AwaitingApproval,
    );
    validate_unreviewed_proposal_approval_identity(&previewable, &commit).unwrap();

    let mut stable = previewable.clone();
    stable.hot_reloadable = false;
    let error = validate_unreviewed_proposal_approval_identity(&stable, &commit).unwrap_err();
    assert!(
        format!("{error:#}").contains("stable-boundary proposal requires its own"),
        "{error:#}"
    );

    let documentation = test_documentation_proposal(
        "previewable",
        root,
        &"a".repeat(40),
        &commit,
        ProposalStatus::AwaitingApproval,
    );
    let error =
        validate_unreviewed_proposal_approval_identity(&documentation, &commit).unwrap_err();
    assert!(
        format!("{error:#}").contains("documentation approval action"),
        "{error:#}"
    );

    let mut previewed = previewable.clone();
    attach_test_approval(&mut previewed);
    let error = validate_unreviewed_proposal_approval_identity(&previewed, &commit).unwrap_err();
    assert!(
        format!("{error:#}").contains("already carries preview approval evidence"),
        "{error:#}"
    );

    // The durable audit reads the same shape: the flag answers for the
    // missing preview evidence, and only for a proposal really approved.
    let mut unreviewed = previewable;
    unreviewed.approved_unreviewed = true;
    unreviewed.status = ProposalStatus::Queued;
    assert_eq!(durable_approval_error(&unreviewed), None);
    unreviewed.approved_unix_ms = None;
    assert!(
        durable_approval_error(&unreviewed).is_some(),
        "a flag without an approval time is not a durable approval"
    );
    unreviewed.approved_unix_ms = Some(unix_millis());
    attach_test_approval(&mut unreviewed);
    assert!(
        durable_approval_error(&unreviewed).is_some(),
        "two different approvals must never both have written one record"
    );
}

#[test]
fn stable_approval_rejects_generation_only_proposals_and_claims() {
    let (fixture, generation_oid) = approval_fixture_named("generation-proposal");
    fixture.state().persistent.proposals[0].approved_unix_ms = None;

    let error = approve_stable_proposal(&fixture.shared, "generation-proposal", &generation_oid)
        .unwrap_err();
    assert!(format!("{error:#}").contains("exact tested preview"));

    let error = submit_proposal(
        &fixture.shared,
        ProposalSubmission {
            hot_reloadable: false,
            ..fixture.submission(
                "generation-chat",
                "generation claimed stable",
                &generation_oid,
            )
        },
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("manager's generation-only classification"));
}

#[test]
fn integration_batch_permits_stable_paths_only_while_a_stable_proposal_is_unlanded() {
    let root = Path::new("/tmp/worktree");
    let mut stable = test_stable_proposal(
        "stable",
        root,
        &"a".repeat(40),
        &"b".repeat(40),
        ProposalStatus::Queued,
    );
    assert!(
        !integration_batch_allows_stable(std::slice::from_ref(&stable)),
        "a queued proposal is not part of the integration range yet"
    );
    stable.status = ProposalStatus::Integrating;
    assert!(integration_batch_allows_stable(std::slice::from_ref(
        &stable
    )));
    stable.status = ProposalStatus::AwaitingConflictRepair {
        operation_id: "operation-1".to_owned(),
    };
    assert!(
        integration_batch_allows_stable(std::slice::from_ref(&stable)),
        "a stable proposal awaiting conflict repair is still part of the batch"
    );
    stable.status = ProposalStatus::AwaitingRepairApproval {
        operation_id: "operation-1".to_owned(),
        repaired_oid: "f".repeat(40),
    };
    assert!(
        integration_batch_allows_stable(std::slice::from_ref(&stable)),
        "a stable proposal awaiting repair approval is still part of the batch"
    );
    stable.status = ProposalStatus::Integrated {
        integration_oid: "c".repeat(40),
    };
    assert!(integration_batch_allows_stable(std::slice::from_ref(
        &stable
    )));
    stable.status = ProposalStatus::Landed {
        canonical_oid: "c".repeat(40),
    };
    assert!(
        !integration_batch_allows_stable(std::slice::from_ref(&stable)),
        "a landed stable proposal no longer widens the batch"
    );
    let generation = test_integrated_proposal(
        "generation",
        root,
        &"a".repeat(40),
        &"d".repeat(40),
        &"e".repeat(40),
    );
    assert!(!integration_batch_allows_stable(std::slice::from_ref(
        &generation
    )));
}

#[test]
fn chat_owned_conflict_prevents_rewritten_canonical_adoption() {
    let (_repository, _, _, _, persistent) = TestManagerFixture::builder()
        .with_proposal(|repo, base_oid| {
            test_proposal(
                "delegated-conflict",
                repo,
                base_oid,
                base_oid,
                ProposalStatus::Conflict {
                    repositories: Vec::new(),
                    operation_id: "11111111-2222-4333-8444-555555555555".to_owned(),
                    integration_oid: base_oid.to_owned(),
                    notice: None,
                },
            )
        })
        .build_parts(|_, _| {});

    assert!(canonical_adoption_has_pending_work(&persistent));
}

#[test]
fn approved_stable_proposal_integrates_end_to_end_without_losing_approval() {
    let builder = TestManagerFixture::builder();
    // The stable commit lives only in the submitted Mutator worktree, as
    // it would for a real chat; canonical stays at the base.
    let stable_oid = builder.commit_and_reset(
        "src/compositor.rs",
        "// stable broker change\n",
        "stable broker change",
    );
    let mutator_directory = TempDir::new().unwrap();
    let mutator_worktree = mutator_directory.path().join("worktree");
    add_worktree(builder.repo(), &mutator_worktree, &stable_oid);
    let fixture = builder.git_state("stable-e2e-state").with_scratch().build();

    let (proposal_id, _, _) = submit_proposal(
        &fixture.shared,
        ProposalSubmission {
            backend: RecordedRepairBackend::Claude,
            model: RepairModel::ClaudeOpus,
            hot_reloadable: false,
            ..test_submission(
                "stable-chat",
                "stable proposal",
                &mutator_worktree,
                &fixture.base_oid,
                &stable_oid,
            )
        },
    )
    .unwrap();
    let proposal_id = proposal_id.unwrap();
    approve_stable_proposal(&fixture.shared, &proposal_id, &stable_oid).unwrap();

    // The very next worker pass must carry the durably approved stable
    // proposal into integration, not silently un-approve it.
    assert!(matches!(
        integrate_next_proposal(&fixture.shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));
    let integration_oid = {
        let state = fixture.state();
        let proposal = &state.persistent.proposals[0];
        assert!(
            proposal.approved_unix_ms.is_some(),
            "integration must not clear the durable stable approval"
        );
        match &proposal.status {
            ProposalStatus::Integrated { integration_oid } => integration_oid.clone(),
            status => panic!("approved stable proposal must integrate, but is {status:?}"),
        }
    };
    assert_eq!(
        integration_oid, stable_oid,
        "a proposal directly ahead of integration must fast-forward to its exact tip"
    );

    // The integrated batch now contains stable paths, and the identical
    // whole-range check that validation and landing run must accept it.
    assert!(batch_allows_stable(&fixture.shared).unwrap());
    require_range_within_class(
        fixture.repo(),
        &fixture.base_oid,
        &integration_oid,
        "validated landing candidate",
        batch_allows_stable(&fixture.shared).unwrap(),
    )
    .unwrap();
}

#[test]
fn interrupted_legacy_stable_replay_recovers_without_losing_approval() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let stable_oid = builder.commit_and_reset(
        "src/compositor.rs",
        "// stable broker change\n",
        "stable broker change",
    );
    let fixture = builder
        .git_state("stable-recovery-state")
        .with_scratch()
        .phase(ManagerPhase::RebasingProposal {
            proposal_id: "stable-recovery".to_owned(),
            onto_oid: base_oid.clone(),
        })
        .build_with(|paths, persistent| {
            git_success(
                &paths.scratch_worktree,
                ["cherry-pick", &stable_oid],
                "simulate completed stable replay before state persistence",
            )
            .unwrap();
            persistent.proposals.push(test_stable_proposal(
                "stable-recovery",
                &persistent.repository_root,
                &base_oid,
                &stable_oid,
                ProposalStatus::Integrating,
            ));
        });
    let recovered_head = fixture.scratch_head();

    // Startup recovery must finalize the interrupted pre-v8 stable replay, not
    // treat the evidence-less durable approval as invalid and un-approve
    // the proposal.
    recover_interrupted_git_transaction(&fixture.shared).unwrap();
    let state = fixture.state();
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(recovered_head.as_str())
    );
    let proposal = &state.persistent.proposals[0];
    assert!(matches!(
        proposal.status,
        ProposalStatus::Integrated { ref integration_oid } if integration_oid == &recovered_head
    ));
    assert!(proposal.approved_unix_ms.is_some());
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
}

#[test]
fn durable_approval_error_accepts_only_the_evidence_shape_of_each_class() {
    let root = Path::new("/tmp/worktree");
    let mut generation = test_proposal(
        "generation",
        root,
        &"a".repeat(40),
        &"b".repeat(40),
        ProposalStatus::Queued,
    );
    assert!(
        durable_approval_error(&generation).is_some(),
        "a generation approval without preview evidence is not durable"
    );
    attach_test_approval(&mut generation);
    assert_eq!(durable_approval_error(&generation), None);

    let mut stable = test_stable_proposal(
        "stable",
        root,
        &"a".repeat(40),
        &"b".repeat(40),
        ProposalStatus::Queued,
    );
    assert_eq!(
        durable_approval_error(&stable),
        None,
        "a stable approval binds to the exact commit alone"
    );
    stable.approved_unix_ms = None;
    assert!(
        durable_approval_error(&stable).is_some(),
        "an unapproved stable proposal has no durable approval"
    );
    stable.approved_unix_ms = Some(unix_millis());
    attach_test_approval(&mut stable);
    assert!(
        durable_approval_error(&stable).is_some(),
        "a stable proposal must not carry preview approval evidence"
    );
}

#[test]
fn approval_rejection_does_not_persist_evidence_or_queue() {
    let (fixture, commit_oid) = approval_fixture();
    let error = approve_preview_with(
        &fixture.shared,
        "approval-proposal",
        &commit_oid,
        |_, _, _| bail!("preview was replaced before approval"),
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("preview was replaced"));
    let state = fixture.state();
    let proposal = &state.persistent.proposals[0];
    assert_eq!(proposal.status, ProposalStatus::AwaitingApproval);
    assert!(proposal.approval_candidate_id.is_none());
    assert!(proposal.approval_activation_token.is_none());
}

#[test]
fn approval_retry_rejects_mismatched_durable_evidence() {
    let (fixture, commit_oid) = approval_fixture();
    approve_preview_ok(&fixture.shared, "approval-proposal", &commit_oid).unwrap();
    let error = approve_proposal_with_confirmation(
        &fixture.shared,
        "approval-proposal",
        &commit_oid,
        &"d".repeat(64),
        TEST_ACTIVATION_TOKEN,
        |_, _, _| panic!("mismatched durable retry must not call the broker"),
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("does not match durable evidence"));
}

#[test]
fn concurrent_proposal_change_after_confirmation_is_not_overwritten() {
    let (fixture, commit_oid) = approval_fixture();
    let result = approve_preview_with(
        &fixture.shared,
        "approval-proposal",
        &commit_oid,
        |_, _, _| {
            let mut state = fixture.shared.lock_state()?;
            state.persistent.proposals[0].status = ProposalStatus::Withdrawn;
            fixture.shared.persist_locked(&state)
        },
    );
    assert!(format!("{:#}", result.unwrap_err()).contains("changed while"));
    let state = fixture.state();
    let proposal = &state.persistent.proposals[0];
    assert_eq!(proposal.status, ProposalStatus::Withdrawn);
    assert!(proposal.approval_candidate_id.is_none());
}

#[test]
fn proposal_approval_cannot_enter_or_race_durable_canonical_adoption() {
    let (fixture, commit_oid) = approval_fixture();
    let adoption = ManagerPhase::AdoptingCanonical {
        branch: fixture.branch.clone(),
        oid: fixture.head(),
    };
    {
        let mut state = fixture.state();
        state.persistent.phase = adoption.clone();
        fixture.shared.persist_locked(&state).unwrap();
    }
    let assert_adoption_unchanged = |state: &RuntimeState| {
        assert_eq!(state.persistent.phase, adoption);
        assert_eq!(
            state.persistent.proposals[0].status,
            ProposalStatus::AwaitingApproval
        );
        assert!(state.persistent.proposals[0]
            .approval_candidate_id
            .is_none());
    };
    let error = approve_preview_forbidding_confirmation(
        &fixture.shared,
        "approval-proposal",
        &commit_oid,
        "adoption-phase approval must not confirm a preview",
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("canonical adoption recovery"));
    {
        let mut state = fixture.state();
        assert_adoption_unchanged(&state);
        state.persistent.phase = ManagerPhase::Idle;
        fixture.shared.persist_locked(&state).unwrap();
    }

    let error = approve_preview_with(
        &fixture.shared,
        "approval-proposal",
        &commit_oid,
        |_, _, _| {
            let mut state = fixture.shared.lock_state()?;
            state.persistent.phase = adoption.clone();
            fixture.shared.persist_locked(&state)
        },
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("canonical adoption recovery"));
    assert_adoption_unchanged(&fixture.state());
}

#[test]
fn proposal_status_event_cannot_be_reordered_after_a_concurrent_withdrawal() {
    let (fixture, commit_oid) = approval_fixture();
    approve_proposal_with_confirmation_and_hook(
        &fixture.shared,
        "approval-proposal",
        &commit_oid,
        TEST_CANDIDATE_ID,
        TEST_ACTIVATION_TOKEN,
        Approver::Person,
        |_, _, _| Ok(()),
        || {
            assert!(matches!(
                fixture.shared.state.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            Ok(())
        },
    )
    .unwrap();
    withdraw_proposal(&fixture.shared, "approval-proposal").unwrap();

    let state = fixture.state();
    assert_eq!(
        state.persistent.proposals[0].status,
        ProposalStatus::Withdrawn
    );
    assert_eq!(
        proposal_status_events(&state, "approval-proposal"),
        vec![ProposalStatus::Queued, ProposalStatus::Withdrawn]
    );
}

/// Cancelling a merge gives the revision back rather than retiring it. The
/// same chat commit submitted again reopens the record the withdrawal wrote,
/// keeps its durable identity, and can be approved exactly as it first was.
#[test]
fn a_cancelled_merge_is_offered_again_under_its_original_proposal() {
    let fixture = TestManagerFixture::new();
    let commit_oid = fixture.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"cancelled and offered again\"); }\n",
        "cancelled proposal",
    );
    let submission = || fixture.submission("cancelling-chat", "cancelled merge", &commit_oid);
    let (proposal_id, _, _) = submit_proposal(&fixture.shared, submission()).unwrap();
    let proposal_id = proposal_id.unwrap();
    approve_preview_ok(&fixture.shared, &proposal_id, &commit_oid).unwrap();
    withdraw_proposal(&fixture.shared, &proposal_id).unwrap();

    let (reopened_id, _, message) = submit_proposal(&fixture.shared, submission()).unwrap();
    assert_eq!(
        reopened_id.as_deref(),
        Some(proposal_id.as_str()),
        "the reopened merge keeps the durable identity a chat may still hold"
    );
    assert!(message.contains("offered again"), "{message}");
    {
        let state = fixture.state();
        assert_eq!(
            state.persistent.proposals.len(),
            1,
            "reopening reuses the record instead of recording a second proposal"
        );
        let proposal = &state.persistent.proposals[0];
        assert_eq!(proposal.status, ProposalStatus::AwaitingApproval);
        // The approval that was cancelled is not evidence for the next one,
        // and every approval action reads exactly these fields to decide it
        // has already accepted this proposal.
        assert_eq!(proposal.approved_unix_ms, None);
        assert!(!proposal.approved_unreviewed);
        assert_eq!(proposal.approval_candidate_id, None);
        assert_eq!(proposal.approval_activation_token, None);
    }

    approve_preview_ok(&fixture.shared, &proposal_id, &commit_oid).unwrap();
    let state = fixture.state();
    let proposal = &state.persistent.proposals[0];
    assert_eq!(proposal.status, ProposalStatus::Queued);
    assert_eq!(
        proposal.approval_candidate_id.as_deref(),
        Some(TEST_CANDIDATE_ID)
    );
    assert_eq!(
        proposal_status_events(&state, &proposal_id),
        vec![
            ProposalStatus::Queued,
            ProposalStatus::Withdrawn,
            ProposalStatus::AwaitingApproval,
            ProposalStatus::Queued,
        ],
        "reopening publishes the return to awaiting approval exactly as withdrawal published its own change"
    );
}

/// Reopening only reverses a withdrawal: taken or finished work stays taken, and a manager-stopped
/// proposal stays stopped with its reason rather than quietly re-queuing to be stopped again.
#[test]
fn resubmitting_a_taken_finished_or_stopped_proposal_never_reopens_it() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let integrated_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"integrated\"); }\n",
        "integrated proposal",
    );
    let landed_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"landed\"); }\n",
        "landed proposal",
    );
    let blocked_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"blocked\"); }\n",
        "blocked proposal",
    );
    let fixture = builder.build_with(|_, persistent| {
        for (proposal_id, commit_oid, status) in [
            (
                "integrated-proposal",
                &integrated_oid,
                ProposalStatus::Integrated {
                    integration_oid: "b".repeat(40),
                },
            ),
            (
                "landed-proposal",
                &landed_oid,
                ProposalStatus::Landed {
                    canonical_oid: "c".repeat(40),
                },
            ),
            (
                "blocked-proposal",
                &blocked_oid,
                ProposalStatus::Blocked {
                    reason: "proposal base is no longer an ancestor of its exact commit".to_owned(),
                },
            ),
        ] {
            persistent.proposals.push(test_proposal(
                proposal_id,
                &persistent.repository_root,
                &base_oid,
                commit_oid,
                status,
            ));
        }
    });
    let resubmit = |commit_oid: &str| {
        submit_proposal(
            &fixture.shared,
            fixture.submission("chat-test", "resubmission", commit_oid),
        )
    };

    for (proposal_id, commit_oid, status, refusal) in [
        (
            "integrated-proposal",
            &integrated_oid,
            ProposalStatus::Integrated {
                integration_oid: "b".repeat(40),
            },
            "already merged",
        ),
        (
            "landed-proposal",
            &landed_oid,
            ProposalStatus::Landed {
                canonical_oid: "c".repeat(40),
            },
            "already landed in the canonical checkout",
        ),
    ] {
        let (returned, _, message) = resubmit(commit_oid).unwrap();
        assert_eq!(returned.as_deref(), Some(proposal_id));
        assert!(message.contains("already recorded"), "{message}");
        assert_eq!(
            fixture.proposal_status(proposal_id),
            status,
            "resubmission must never move finished work back to awaiting approval"
        );
        let error = approve_preview_forbidding_confirmation(
            &fixture.shared,
            proposal_id,
            commit_oid,
            "finished work must never confirm another preview",
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains(refusal), "{error:#}");
    }

    // A block is the manager's own judgement, and pressing the button again
    // is not evidence that what it judged has changed. The refusal carries
    // its reason so the person has something they can act on.
    let blocked = resubmit(&blocked_oid).unwrap_err();
    assert!(
        format!("{blocked:#}").contains("stopped this merge and will not queue it again"),
        "{blocked:#}"
    );
    assert!(
        format!("{blocked:#}").contains("no longer an ancestor"),
        "{blocked:#}"
    );
    assert_eq!(
        fixture.proposal_status("blocked-proposal"),
        ProposalStatus::Blocked {
            reason: "proposal base is no longer an ancestor of its exact commit".to_owned(),
        }
    );
}

/// The account-mode broker and the daemon are not root code, so a broker
/// change merges by itself like any other while the root-code stop is on.
#[test]
fn automatic_proposals_keep_their_preview_class_and_provenance() {
    for (path, body, previewable) in [
        (
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { /* previewed */ }\n",
            true,
        ),
        ("src/compositor.rs", "// changed broker input\n", false),
        (
            "src/bin/seeddesk-merge-manager.rs",
            "fn main() { /* daemon only */ }\n",
            false,
        ),
    ] {
        let fixture = TestManagerFixture::new();
        let head = fixture.commit(path, body, "automatic change");
        let (id, _, _) = submit_proposal(
            &fixture.shared,
            ProposalSubmission {
                automatic: true,
                hot_reloadable: previewable,
                ..fixture.submission("automatic-chat", "automatic change", &head)
            },
        )
        .unwrap();
        approve_automatic_proposal(&fixture.shared, &id.unwrap(), &head, None, None).unwrap();
        let state = fixture.state();
        let proposal = &state.persistent.proposals[0];
        assert!(proposal.submitted_automatically);
        assert_eq!(proposal.hot_reloadable, previewable);
        assert_eq!(proposal.status, ProposalStatus::Queued);
        assert_eq!(
            proposal.person_approved_range, None,
            "an automatic approval is no press of the person's"
        );
    }
}

/// The manager reads the person's root-code stop from their settings file
/// itself: on until they switch it off, and never taken from the client.
#[test]
fn the_root_code_stop_holds_automatic_proposals_until_the_person_switches_it_off() {
    let fixture = TestManagerFixture::new();
    let head = fixture.commit("Makefile", "run-fast:\n\t@:\n", "change the sudo entry");
    let submit = |automatic| {
        submit_proposal(
            &fixture.shared,
            ProposalSubmission {
                automatic,
                // The account Makefile runs in no standing process.
                hot_reloadable: true,
                ..fixture.submission("automatic-chat", "change the sudo entry", &head)
            },
        )
    };
    let refusal = submit(true).unwrap_err().to_string();
    assert!(refusal.contains("runs as root"), "{refusal}");
    write_root_code_stop(&fixture.shared, true);
    assert!(submit(true).is_err(), "the explicit choice holds it too");

    write_root_code_stop(&fixture.shared, false);
    let (id, _, _) = submit(true).unwrap();
    approve_automatic_proposal(&fixture.shared, &id.unwrap(), &head, None, None).unwrap();
    let state = fixture.state();
    assert!(state.persistent.proposals[0].submitted_automatically);
    assert_eq!(state.persistent.proposals[0].status, ProposalStatus::Queued);
}

/// Submitted worktrees containing a nested repo configured to invoke programs via every Git
/// hook/mechanism are opened as a worktree of the main repo and checked cleanly without executing
/// any nested-repo program.
#[test]
fn a_submitted_worktree_is_checked_without_starting_a_program_it_names() {
    let fixture = seeddesk_agent_git::fixture::Fixture::new();
    let tree = open_chat_worktree(&fixture.common, &fixture.worktree).unwrap();
    assert_eq!(agent_head(&tree).unwrap(), fixture.head);
    assert_eq!(
        agent_optional_head(&tree).unwrap(),
        Some(fixture.head.clone())
    );
    assert!(agent_worktree_is_clean(&tree).unwrap());
    require_agent_worktree_clean(&tree, "submitted Mutator worktree").unwrap();
    assert_eq!(agent_git_operation(&tree).unwrap(), None);
    fixture.assert_no_marker("checking a submitted worktree");
    // A worktree of another repository is refused before Git runs in it.
    let other = tempfile::tempdir().unwrap();
    seeddesk_agent_git::fixture::setup_git(other.path(), &["init", "--quiet"]);
    let other_common = fs::canonicalize(other.path().join(".git")).unwrap();
    let refused = open_chat_worktree(&other_common, &fixture.worktree).unwrap_err();
    assert!(
        format!("{refused:#}").contains("is not a worktree of the repository"),
        "{refused:#}"
    );
}

#[test]
fn submitting_a_remerged_dropped_side_as_documentation_only_is_refused() {
    let fixture = TestManagerFixture::new();
    let root = fixture.repo();
    let base = fixture.base_oid.clone();

    let a1 = commit_path(root, "docs/note.md", "a1\n", "A1");
    let a1_tree = git_stdout(root, ["rev-parse", &format!("{a1}^{{tree}}")]).unwrap();
    reset_hard(root, &base);
    commit_path(
        root,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { /* side x */ }\n",
        "X code",
    );
    let side_x = commit_path(root, "root/setup.sh", "#!/bin/sh\necho x\n", "X root");

    let m1 = git_stdout(
        root,
        [
            "commit-tree",
            &a1_tree,
            "-p",
            &a1,
            "-p",
            &side_x,
            "-m",
            "M1",
        ],
    )
    .unwrap();
    let i1 = git_stdout(root, ["commit-tree", &a1_tree, "-p", &m1, "-m", "I1"]).unwrap();
    update_ref(
        root,
        &seeddesk_workflow::chat_range::accounted_reference(&i1).unwrap(),
        &i1,
    )
    .unwrap();
    update_ref(root, INTEGRATION_REFERENCE, &i1).unwrap();

    reset_hard(root, &side_x);
    let m2_contents = commit_path(root, "docs/note.md", "m2\n", "M2 contents");
    let m2_tree = git_stdout(root, ["rev-parse", &format!("{m2_contents}^{{tree}}")]).unwrap();
    let m2 = git_stdout(
        root,
        [
            "commit-tree",
            &m2_tree,
            "-p",
            &m1,
            "-p",
            &side_x,
            "-m",
            "M2",
        ],
    )
    .unwrap();
    reset_hard(root, &base);

    let error = submit_proposal(
        &fixture.shared,
        ProposalSubmission {
            hot_reloadable: false,
            documentation_only: true,
            ..fixture.submission("doc-claim-chat", "claimed documentation", &m2)
        },
    )
    .unwrap_err();
    let text = format!("{error:#}");
    assert!(
        text.contains("does not match the manager's") && text.contains("classification"),
        "{text}"
    );
}

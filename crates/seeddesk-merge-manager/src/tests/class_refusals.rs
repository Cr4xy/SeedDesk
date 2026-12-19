//! Merges that are each allowed and whose combined result nobody approved.

use super::*;

/// A program of the fixture's that a preview leaves running embeds this.
const GUIDE: &str = "GUIDE.md";
const EMBEDS_THE_GUIDE: &str = "pub fn run() { let _ = include_str!(\"../GUIDE.md\"); }\n";
const REPLACEABLE: &str = "crates/seeddesk-desktop/src/main.rs";

/// A Markdown change and a code change, both written before canonical gained
/// `broker`, which canonical stands at now.
struct Lines {
    repository: TempDir,
    start: String,
    documentation: String,
    code: String,
    canonical: String,
}

#[track_caller]
fn lines(broker_at_start: &str, broker: &str) -> Lines {
    let (repository, _) = initialize_repository();
    let root = repository.path();
    commit_path(root, "src/compositor.rs", broker_at_start, "broker");
    let start = commit_path(root, GUIDE, "first\n", "guide");
    let documentation = commit_path(root, GUIDE, "second\n", "reword the guide");
    reset_hard(root, &start);
    let code = commit_path(
        root,
        REPLACEABLE,
        "fn main() { println!(\"code\"); }\n",
        "code",
    );
    reset_hard(root, &start);
    let canonical = if broker == broker_at_start {
        start.clone()
    } else {
        commit_path(root, "src/compositor.rs", broker, "change the broker")
    };
    Lines {
        repository,
        start,
        documentation,
        code,
        canonical,
    }
}

impl Lines {
    /// The documentation change is approved as documentation, the code change
    /// without its preview, and both wait in that order.
    #[track_caller]
    fn manager(&self) -> Shared {
        let root = self.repository.path();
        test_manager_for(
            root,
            Some(&root.join(".git/class-refusal-state")),
            &self.canonical,
            ManagerPhase::Idle,
            |paths, persistent| {
                add_worktree(root, &paths.scratch_worktree, &self.canonical);
                update_ref(root, INTEGRATION_REFERENCE, &self.canonical).unwrap();
                let documentation = test_documentation_proposal(
                    "documentation",
                    root,
                    &self.start,
                    &self.documentation,
                    ProposalStatus::Queued,
                );
                let mut code = test_proposal(
                    "code",
                    root,
                    &self.start,
                    &self.code,
                    ProposalStatus::Queued,
                );
                code.approved_unreviewed = true;
                persistent.proposals.extend([documentation, code]);
            },
        )
    }
}

#[track_caller]
fn scratch_head(shared: &Shared) -> String {
    head_oid(&shared.paths.scratch_worktree)
}

/// The documentation proposal stopped with a reason, nothing of it is left,
/// and the code proposal behind it integrates.
#[track_caller]
fn assert_stopped_and_the_queue_continues(shared: &Shared, canonical: &str) {
    let ProposalStatus::Blocked { reason } = proposal_status(shared, "documentation") else {
        panic!("{:?}", proposal_status(shared, "documentation"));
    };
    assert!(reason.contains(GUIDE), "{reason}");
    assert!(reason.contains("run make check"), "{reason}");
    assert_eq!(scratch_head(shared), canonical);
    assert_eq!(
        ref_oid(&shared.paths.repository_root, INTEGRATION_REFERENCE),
        canonical
    );
    {
        let state = shared.lock_state().unwrap();
        assert_eq!(state.persistent.phase, ManagerPhase::Idle);
        assert_eq!(state.persistent.integration.oid.as_deref(), Some(canonical));
    }
    assert!(matches!(
        integrate_next_proposal(shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));
    assert!(
        matches!(
            proposal_status(shared, "code"),
            ProposalStatus::Integrated { .. }
        ),
        "{:?}",
        proposal_status(shared, "code")
    );
    assert!(matches!(
        proposal_status(shared, "documentation"),
        ProposalStatus::Blocked { .. }
    ));
}

#[test]
fn embedded_markdown_is_a_stable_change_and_other_markdown_is_documentation() {
    let lines = lines(EMBEDS_THE_GUIDE, EMBEDS_THE_GUIDE);
    let root = lines.repository.path();
    let class = |head: &str| {
        classify_chat_range_class(root, &lines.start, head, "submitted proposal").unwrap()
    };
    assert_eq!(
        class(&lines.documentation),
        Eligibility::Eligible(RangeClass::StableBoundary {
            stable_paths: vec![GUIDE.to_owned()]
        })
    );
    for path in ["README.md", "docs/NOTES.md", "crates/example/README.md"] {
        reset_hard(root, &lines.start);
        let head = commit_path(root, path, "words\n", "documentation");
        assert_eq!(
            class(&head),
            Eligibility::Eligible(RangeClass::DocumentationOnly),
            "{path} is compiled into nothing"
        );
    }
    // Which runtime a landing keeps follows the class, not the suffix.
    let scope = repository_apps::classify_preview(root, &[GUIDE.to_owned()]).unwrap();
    assert_eq!(scope, PreviewScope::Documentation);
    assert_eq!(
        scope
            .clone()
            .unless_standing_programs_change(true)
            .landing_hand_over(),
        "runtime"
    );
    assert_eq!(
        scope
            .unless_standing_programs_change(false)
            .landing_hand_over(),
        "none"
    );
}

#[test]
fn an_embedded_markdown_proposal_and_a_code_proposal_both_integrate() {
    let lines = lines(EMBEDS_THE_GUIDE, EMBEDS_THE_GUIDE);
    let root = lines.repository.path();
    let shared = lines.manager();
    {
        let mut state = shared.lock_state().unwrap();
        state
            .persistent
            .proposals
            .retain(|proposal| proposal.proposal_id == "code");
    }
    let directory = TempDir::new().unwrap();
    let worktree = directory.path().join("worktree");
    add_worktree(root, &worktree, &lines.documentation);
    let submit = |documentation_only: bool| {
        submit_proposal(
            &shared,
            ProposalSubmission {
                backend: RecordedRepairBackend::Claude,
                model: RepairModel::ClaudeOpus,
                hot_reloadable: false,
                documentation_only,
                ..test_submission(
                    "documentation-chat",
                    "reword the guide",
                    &worktree,
                    &lines.start,
                    &lines.documentation,
                )
            },
        )
    };
    let error = format!("{:#}", submit(true).unwrap_err());
    assert!(error.contains(GUIDE), "{error}");
    let proposal_id = submit(false).unwrap().0.unwrap();
    approve_stable_proposal(&shared, &proposal_id, &lines.documentation).unwrap();
    {
        // The order it happened in: the Markdown first.
        let mut state = shared.lock_state().unwrap();
        state.persistent.proposals.reverse();
    }
    for _ in 0..2 {
        assert!(matches!(
            integrate_next_proposal(&shared).unwrap(),
            ProposalIntegrationProgress::Progressed
        ));
    }
    for proposal in [proposal_id.as_str(), "code"] {
        assert!(
            matches!(
                proposal_status(&shared, proposal),
                ProposalStatus::Integrated { .. }
            ),
            "{proposal}: {:?}",
            proposal_status(&shared, proposal)
        );
    }
    let range = require_range_within_class(
        root,
        &lines.canonical,
        &scratch_head(&shared),
        "combined integration candidate",
        batch_allowance(&shared).unwrap(),
    )
    .unwrap();
    assert!(range.class.is_stable());
}

/// The state the live manager stood in: an older manager integrated the
/// embedded Markdown as documentation, and the code proposal's finished merge
/// was refused for it each time it was looked at.
#[test]
fn a_merge_stuck_behind_integrated_embedded_markdown_recovers() {
    let lines = lines(EMBEDS_THE_GUIDE, EMBEDS_THE_GUIDE);
    let root = lines.repository.path();
    let shared = lines.manager();
    reset_hard(&shared.paths.scratch_worktree, &lines.documentation);
    update_ref(root, INTEGRATION_REFERENCE, &lines.documentation).unwrap();
    let merged = merge_no_ff(
        &shared.paths.scratch_worktree,
        &lines.code,
        "merge a proposal",
    );
    {
        let mut state = shared.lock_state().unwrap();
        state.persistent.integration.oid = Some(lines.documentation.clone());
        state.persistent.proposals[0].status = ProposalStatus::Integrated {
            integration_oid: lines.documentation.clone(),
        };
        state.persistent.proposals[1].status = ProposalStatus::Integrating;
        state.persistent.phase = ManagerPhase::MergingProposal {
            proposal_id: "code".to_owned(),
            into_oid: lines.documentation.clone(),
        };
        assert!(!integration_batch_allows_stable(
            &state.persistent.proposals
        ));
    }

    assert!(reconcile_once(&shared).unwrap());

    assert!(matches!(
        proposal_status(&shared, "code"),
        ProposalStatus::Integrated { .. }
    ));
    let state = shared.lock_state().unwrap();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(merged.as_str())
    );
}

/// That approval named the file's contents, so it covers no others and no
/// other file.
#[test]
fn integrated_documentation_covers_only_the_markdown_it_changed() {
    let lines = lines(EMBEDS_THE_GUIDE, EMBEDS_THE_GUIDE);
    let root = lines.repository.path();
    let shared = lines.manager();
    shared.lock_state().unwrap().persistent.proposals[0].status = ProposalStatus::Integrated {
        integration_oid: lines.documentation.clone(),
    };
    let refused = |head: &str| {
        class_refusal(
            require_range_within_class(
                root,
                &lines.start,
                head,
                "combined integration candidate",
                batch_allowance(&shared).unwrap(),
            )
            .unwrap_err(),
        )
        .unwrap()
        .to_string()
    };
    reset_hard(root, &lines.documentation);
    let broker = commit_path(root, "src/compositor.rs", "pub fn run() {}\n", "broker");
    let reason = refused(&broker);
    assert!(reason.contains("src/compositor.rs"), "{reason}");
    assert!(!reason.contains(GUIDE), "{reason}");
    reset_hard(root, &lines.documentation);
    let reworded = commit_path(root, GUIDE, "third\n", "reword it again");
    assert!(refused(&reworded).contains(GUIDE));

    // A documentation range whose head merged another published proposal's
    // stable Markdown while changing only another Markdown file does not cover
    // that stable Markdown.
    update_ref(
        root,
        &seeddesk_workflow::chat_range::accounted_reference(&lines.documentation).unwrap(),
        &lines.documentation,
    )
    .unwrap();
    reset_hard(root, &lines.start);
    commit_path(root, "docs/other.md", "unrelated docs\n", "other doc");
    let merged_doc = merge_no_ff(root, &lines.documentation, "merge guide integration");
    assert_eq!(
        classify_chat_range_class(root, &lines.start, &merged_doc, "merged doc").unwrap(),
        Eligibility::Eligible(RangeClass::DocumentationOnly)
    );
    {
        let mut state = shared.lock_state().unwrap();
        state.persistent.proposals[0].commit_oid = merged_doc.clone();
        state.persistent.proposals[0].status = ProposalStatus::Integrated {
            integration_oid: merged_doc.clone(),
        };
    }
    assert!(
        refused(&merged_doc).contains(GUIDE),
        "merged stable Markdown not in the documentation proposal's own range must stay uncovered"
    );
}

#[test]
fn a_merged_result_nobody_approved_stops_its_proposal_alone() {
    let lines = lines("pub fn run() {}\n", EMBEDS_THE_GUIDE);
    let shared = lines.manager();
    assert!(matches!(
        integrate_next_proposal(&shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));
    assert_stopped_and_the_queue_continues(&shared, &lines.canonical);
}

#[test]
fn recovery_stops_a_finished_merge_nobody_approved() {
    let lines = lines("pub fn run() {}\n", EMBEDS_THE_GUIDE);
    let shared = lines.manager();
    merge_no_ff(
        &shared.paths.scratch_worktree,
        &lines.documentation,
        "merge a proposal",
    );
    {
        let mut state = shared.lock_state().unwrap();
        state.persistent.proposals[0].status = ProposalStatus::Integrating;
        state.persistent.phase = ManagerPhase::MergingProposal {
            proposal_id: "documentation".to_owned(),
            into_oid: lines.canonical.clone(),
        };
    }

    // What startup calls, too.
    recover_interrupted_git_transaction(&shared).unwrap();
    assert_stopped_and_the_queue_continues(&shared, &lines.canonical);
}

/// An undo that something interrupts decides nothing: the proposal is merged
/// again, and the same answer stops it.
#[test]
fn an_interrupted_undo_is_retried_and_then_stops_the_proposal() {
    let lines = lines("pub fn run() {}\n", EMBEDS_THE_GUIDE);
    let shared = lines.manager();
    let lock = write_git_ref_lock(&shared.paths.repository_root, INTEGRATION_REFERENCE);

    assert!(integrate_next_proposal(&shared).is_err());
    assert!(normalize_failed_reconciliation(&shared).unwrap());
    assert_eq!(
        proposal_status(&shared, "documentation"),
        ProposalStatus::Queued
    );

    fs::remove_file(lock).unwrap();
    assert!(matches!(
        integrate_next_proposal(&shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));
    assert_stopped_and_the_queue_continues(&shared, &lines.canonical);
}

/// A merge into an integration that is refused itself is not what crossed the
/// boundary, so it does not answer for it.
#[test]
fn a_refused_integration_stops_the_manager_and_not_the_next_proposal() {
    let lines = lines("pub fn run() {}\n", EMBEDS_THE_GUIDE);
    let root = lines.repository.path();
    let shared = lines.manager();
    let integration = merge_no_ff(
        &shared.paths.scratch_worktree,
        &lines.documentation,
        "merge a proposal",
    );
    update_ref(root, INTEGRATION_REFERENCE, &integration).unwrap();
    {
        let mut state = shared.lock_state().unwrap();
        state.persistent.integration.oid = Some(integration.clone());
        let earlier = &mut state.persistent.proposals[0];
        earlier.hot_reloadable = true;
        earlier.documentation_only = false;
        earlier.approved_unreviewed = true;
        earlier.status = ProposalStatus::Integrated {
            integration_oid: integration.clone(),
        };
    }
    assert!(matches!(
        integrate_next_proposal(&shared).unwrap(),
        ProposalIntegrationProgress::Halted
    ));
    assert_eq!(proposal_status(&shared, "code"), ProposalStatus::Queued);
    assert_eq!(scratch_head(&shared), integration);
    assert!(!reconcile_once(&shared).unwrap());
    let state = shared.lock_state().unwrap();
    assert!(
        matches!(&state.persistent.phase, ManagerPhase::Blocked { reason, .. } if reason.contains(GUIDE)),
        "{:?}",
        state.persistent.phase
    );
}

#[test]
fn an_accepted_repair_nobody_approved_the_class_of_stops_for_a_person() {
    for status in [RepairStatus::Approved, RepairStatus::AwaitingApproval] {
        let builder = TestManagerFixture::builder();
        let base = builder.base_oid.clone();
        let repaired = builder.commit_and_reset(
            "src/compositor.rs",
            "// repaired broker\n",
            "repair the broker",
        );
        let fixture = builder
            .git_state("refused-repair-state")
            .scratch_at(&repaired)
            .integration_ref(&base)
            .awaiting_repair_approval("refused-repair", &base, &repaired, status, 1)
            .build();

        assert!(reconcile_once(&fixture.shared).unwrap());
        assert!(
            !reconcile_once(&fixture.shared).unwrap(),
            "nothing is retried"
        );
        assert_eq!(fixture.scratch_head(), fixture.base_oid);
        let state = fixture.state();
        assert!(
            matches!(&state.persistent.phase, ManagerPhase::Blocked { reason, .. } if reason.contains("src/compositor.rs")),
            "{:?}",
            state.persistent.phase
        );
        assert_eq!(state.persistent.repairs[0].status, RepairStatus::Superseded);
    }
}

/// Queue states I1 and I2 both touch a code file; a documentation proposal
/// whose commit puts back I1's version or its own start's version is blocked
/// at integration and on recovery, while an honest documentation proposal
/// that merged I1 still integrates onto I2.
#[test]
fn documentation_merge_cannot_restore_an_older_code_file() {
    let make_scenario = |restore_start: bool| {
        let (repository, start) = initialize_repository();
        let root = repository.path();
        let i1 = commit_path(root, REPLACEABLE, "fn main() { /* i1 */ }\n", "I1");
        update_ref(
            root,
            &seeddesk_workflow::chat_range::accounted_reference(&i1).unwrap(),
            &i1,
        )
        .unwrap();
        let i2 = commit_path(root, REPLACEABLE, "fn main() { /* i2 */ }\n", "I2");
        update_ref(
            root,
            &seeddesk_workflow::chat_range::accounted_reference(&i2).unwrap(),
            &i2,
        )
        .unwrap();

        reset_hard(root, &start);
        let next_code = commit_path(
            root,
            "crates/seeddesk-desktop/src/other.rs",
            "pub fn ok() {}\n",
            "next proposal",
        );

        reset_hard(root, &start);
        let target = if restore_start { &start } else { &i1 };
        reset_hard(root, target);
        let contents = commit_path(root, "docs/note.md", "doc edit\n", "doc contents");
        let tree = git_stdout(root, ["rev-parse", &format!("{contents}^{{tree}}")]).unwrap();
        let doc_commit = if restore_start {
            git_stdout(
                root,
                [
                    "commit-tree",
                    &tree,
                    "-p",
                    &start,
                    "-p",
                    &i2,
                    "-m",
                    "doc restoring start",
                ],
            )
            .unwrap()
        } else {
            let merged_i2 = git_stdout(
                root,
                [
                    "commit-tree",
                    &git_stdout(root, ["rev-parse", &format!("{i2}^{{tree}}")]).unwrap(),
                    "-p",
                    &start,
                    "-p",
                    &i2,
                    "-m",
                    "merge I2",
                ],
            )
            .unwrap();
            git_stdout(
                root,
                [
                    "commit-tree",
                    &tree,
                    "-p",
                    &merged_i2,
                    "-p",
                    &i1,
                    "-m",
                    "merge I1 keeping I1 code",
                ],
            )
            .unwrap()
        };
        assert_eq!(
            classify_chat_range_class(root, &start, &doc_commit, "doc proposal").unwrap(),
            Eligibility::Eligible(RangeClass::DocumentationOnly)
        );
        reset_hard(root, &start);

        let shared = test_manager_for(
            root,
            Some(&root.join(".git/doc-putback-state")),
            &start,
            ManagerPhase::Idle,
            |paths, persistent| {
                add_worktree(root, &paths.scratch_worktree, &i2);
                update_ref(root, INTEGRATION_REFERENCE, &i2).unwrap();
                persistent.integration.oid = Some(i2.clone());
                let doc = test_documentation_proposal(
                    "documentation",
                    root,
                    &start,
                    &doc_commit,
                    ProposalStatus::Queued,
                );
                let mut code =
                    test_proposal("code", root, &start, &next_code, ProposalStatus::Queued);
                code.approved_unreviewed = true;
                persistent.proposals.extend([doc, code]);
            },
        );
        (repository, shared, start, i1, i2, doc_commit)
    };

    for restore_start in [false, true] {
        let (_repository, shared, _start, _i1, i2, _doc_commit) = make_scenario(restore_start);
        assert!(matches!(
            integrate_next_proposal(&shared).unwrap(),
            ProposalIntegrationProgress::Progressed
        ));
        let ProposalStatus::Blocked { reason } = proposal_status(&shared, "documentation") else {
            panic!(
                "restore_start={restore_start}: {:?}",
                proposal_status(&shared, "documentation")
            );
        };
        assert!(reason.contains(REPLACEABLE), "{reason}");
        assert!(reason.contains("documentation change"), "{reason}");
        assert_eq!(scratch_head(&shared), i2);
        assert_eq!(
            ref_oid(&shared.paths.repository_root, INTEGRATION_REFERENCE),
            i2
        );
        assert!(matches!(
            integrate_next_proposal(&shared).unwrap(),
            ProposalIntegrationProgress::Progressed
        ));
        assert!(matches!(
            proposal_status(&shared, "code"),
            ProposalStatus::Integrated { .. }
        ));

        // The same refusal applies when recovering an interrupted merge.
        let (_repository, shared, _start, _i1, i2, doc_commit) = make_scenario(restore_start);
        merge_no_ff(
            &shared.paths.scratch_worktree,
            &doc_commit,
            "interrupted doc merge",
        );
        {
            let mut state = shared.lock_state().unwrap();
            state.persistent.proposals[0].status = ProposalStatus::Integrating;
            state.persistent.phase = ManagerPhase::MergingProposal {
                proposal_id: "documentation".to_owned(),
                into_oid: i2.clone(),
            };
        }
        recover_interrupted_git_transaction(&shared).unwrap();
        let ProposalStatus::Blocked { reason } = proposal_status(&shared, "documentation") else {
            panic!("{:?}", proposal_status(&shared, "documentation"));
        };
        assert!(reason.contains(REPLACEABLE), "{reason}");
        assert_eq!(scratch_head(&shared), i2);
    }

    // Positive direction: an honest documentation proposal that merged I1 and
    // changed only Markdown still integrates onto I2.
    let (repository, start) = initialize_repository();
    let root = repository.path();
    let i1 = commit_path(root, REPLACEABLE, "fn main() { /* i1 */ }\n", "I1");
    update_ref(
        root,
        &seeddesk_workflow::chat_range::accounted_reference(&i1).unwrap(),
        &i1,
    )
    .unwrap();
    let i2 = commit_path(root, REPLACEABLE, "fn main() { /* i2 */ }\n", "I2");
    update_ref(
        root,
        &seeddesk_workflow::chat_range::accounted_reference(&i2).unwrap(),
        &i2,
    )
    .unwrap();
    reset_hard(root, &start);
    commit_path(root, "docs/honest.md", "honest doc\n", "honest doc");
    let honest_doc = merge_no_ff(root, &i1, "merge I1");
    assert_eq!(
        classify_chat_range_class(root, &start, &honest_doc, "honest doc").unwrap(),
        Eligibility::Eligible(RangeClass::DocumentationOnly)
    );
    reset_hard(root, &start);

    let shared = test_manager_for(
        root,
        Some(&root.join(".git/doc-honest-state")),
        &start,
        ManagerPhase::Idle,
        |paths, persistent| {
            add_worktree(root, &paths.scratch_worktree, &i2);
            update_ref(root, INTEGRATION_REFERENCE, &i2).unwrap();
            persistent.integration.oid = Some(i2.clone());
            persistent.proposals.push(test_documentation_proposal(
                "honest-doc",
                root,
                &start,
                &honest_doc,
                ProposalStatus::Queued,
            ));
        },
    );
    assert!(matches!(
        integrate_next_proposal(&shared).unwrap(),
        ProposalIntegrationProgress::Progressed
    ));
    assert!(
        matches!(
            proposal_status(&shared, "honest-doc"),
            ProposalStatus::Integrated { .. }
        ),
        "{:?}",
        proposal_status(&shared, "honest-doc")
    );
}

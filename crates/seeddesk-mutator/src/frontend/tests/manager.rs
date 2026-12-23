use super::*;
use crate::frontend::chat_state::AppWorktreeView;
use crate::frontend::headless::HeadlessMutator;
use seeddesk_workflow::merge_manager_protocol::{
    DependencyApprovalKind, DependencyApprovalQuestion, DependencyApprovalRelease,
    ProposalRepository,
};

fn validating_phase(
    oid_digit: &str,
    attempt: u32,
    started_unix_ms: u64,
    output_path: &str,
    failures_since_merge: u32,
) -> ManagerPhase {
    ManagerPhase::Validating {
        oid: oid_digit.repeat(40),
        attempt,
        started_unix_ms,
        output_path: PathBuf::from(output_path),
        failures_since_merge,
    }
}

fn unexpected_repair_phase(
    operation_id: &str,
    repaired_digit: &str,
    diff_digit: &str,
    broker_paths: &[&str],
    acceptance_paths: &[&str],
    patch_path: &str,
    validation_output_path: Option<&str>,
) -> ManagerPhase {
    ManagerPhase::AwaitingUnexpectedRepairDecision {
        operation_id: operation_id.to_owned(),
        before_oid: "a".repeat(40),
        repaired_oid: repaired_digit.repeat(40),
        diff_sha256: diff_digit.repeat(64),
        broker_paths: broker_paths.iter().map(|p| (*p).to_owned()).collect(),
        acceptance_paths: acceptance_paths.iter().map(|p| (*p).to_owned()).collect(),
        patch_path: PathBuf::from(patch_path),
        validation_output_path: validation_output_path.map(PathBuf::from),
    }
}

fn proposal_repositories_for(
    worktrees: &[AppWorktreeView],
    heads: &[(String, String)],
) -> Vec<ProposalRepository> {
    worktrees
        .iter()
        .zip(heads)
        .map(|(worktree, (name, head))| ProposalRepository {
            name: name.clone(),
            worktree: worktree.path.clone(),
            base_oid: Some(worktree.base_oid.clone()),
            commit_oid: head.clone(),
        })
        .collect()
}

fn young_pin_project_release(sha256: &str) -> DependencyApprovalRelease {
    DependencyApprovalRelease {
        kind: DependencyApprovalKind::YoungRelease,
        ecosystem: "crates.io".to_owned(),
        name: "pin-project-lite".to_owned(),
        version: "0.2.19".to_owned(),
        sha256: sha256.to_owned(),
        reason: "Fixes withdrawn release.".to_owned(),
        eligible_date: Some("2027-01-01".to_owned()),
        listed: true,
        criteria: Vec::new(),
    }
}

fn dependency_question(
    commit: &str,
    releases: Vec<DependencyApprovalRelease>,
) -> DependencyApprovalQuestion {
    DependencyApprovalQuestion {
        commit_oid: commit.to_owned(),
        repositories: Vec::new(),
        holding: true,
        releases,
        refusals: Vec::new(),
        decline_operation_id: None,
    }
}

fn apply_and_open_manager(window: &mut HeadlessMutator, snapshot: &ManagerSnapshot) {
    window.mutator.merge_manager_model.apply_snapshot(snapshot);
    window.mutator.manager_open = true;
    window.draw();
}

#[test]
fn manager_logs_list_detail_selection_and_scroll() {
    assert_eq!(
        manager_activity_episode_title(&ActivitySource::Validation {
            oid: "a".repeat(40),
            attempt: 1,
            stage: "validation gate".to_owned(),
        }),
        manager_episode_title(&validating_phase("a", 1, 0, "/logs/validation.log", 0))
    );

    let directory = TempDir::new().unwrap();
    let output_path = directory.path().join("validation.log");
    let whole_run: String = (0..MANAGER_CHILD_LINE_LIMIT + 500)
        .map(|line| format!("gate line {line}\n"))
        .collect();
    seeddesk_atomic_file::write(&output_path, &whole_run).unwrap();
    let entry = ManagerEntry {
        key: 1,
        kind: ManagerEntryKind::Episode,
        title: "Building and testing".to_owned(),
        title_source: None,
        proposal: None,
        timestamp_unix_ms: 1_725_000_000_000,
        timestamp: "05.08.26 14:32:07".to_owned(),
        outcome: ManagerOutcome::Failed,
        running: false,
        lines: MANAGER_CHILD_LINE_LIMIT,
        body: vec![
            ManagerSegment::Note(ManagerNote {
                timestamp: "05.08.26 14:32:07".to_owned(),
                text: "Validation of aaaaaaaaaa started (attempt 1)".to_owned(),
            }),
            ManagerSegment::Child(ManagerChild {
                stream_id: "stream-1".to_owned(),
                label: "validation gate, attempt 1".to_owned(),
                label_source: None,
                output_path: output_path.clone(),
                finished: true,
                lines: VecDeque::from(vec![(1, "gate line 500".to_owned())]),
                highest_sequence: 1,
            }),
        ],
    };
    let text = manager_entry_text(&entry).unwrap();
    assert!(text[0].starts_with("05.08.26 14:32:07  Validation of aaaaaaaaaa started"));
    assert!(text.iter().any(|l| l.contains("validation gate, attempt 1")
        && l.contains(&output_path.display().to_string())));
    assert_eq!(text.last().map(String::as_str), Some("gate line 1099"));
    assert!(text.iter().any(|l| l == "gate line 0"));

    let huge_path = directory.path().join("huge.log");
    let mut huge = String::from("first line left behind\n");
    while u64::try_from(huge.len()).unwrap() < MANAGER_LOG_READ_BYTES + 4096 {
        huge.push_str("a line of the run that goes on and on and on and on\n");
    }
    huge.push_str("the very last line\n");
    seeddesk_atomic_file::write(&huge_path, &huge).unwrap();
    let tail_lines = read_manager_log(&huge_path).unwrap();
    assert!(
        tail_lines[0].contains("earlier byte(s)")
            && tail_lines.last().map(String::as_str) == Some("the very last line")
    );
    assert!(!tail_lines.iter().any(|l| l == "first line left behind"));
    let short_path = directory.path().join("short.log");
    seeddesk_atomic_file::write(&short_path, "one\ntwo\n").unwrap();
    assert_eq!(read_manager_log(&short_path).unwrap(), vec!["one", "two"]);

    let missing_child = ManagerChild {
        stream_id: "stream-1".to_owned(),
        label: "validation gate, attempt 1".to_owned(),
        label_source: None,
        output_path: PathBuf::from("/nonexistent/seeddesk/validation.log"),
        finished: false,
        lines: VecDeque::from(vec![(1, "Bash: cargo test".to_owned())]),
        highest_sequence: 1,
    };
    let fallback = manager_child_text(&missing_child).unwrap();
    assert!(
        fallback[0].contains("could not be read")
            && fallback.last().map(String::as_str) == Some("Bash: cargo test")
    );

    let content_top = content_top();
    let list = manager_list_layout(DEFAULT_SIDEBAR_WIDTH, 980, 720, content_top, None);
    assert!(
        list.capacity >= 8
            && list.row_top(list.capacity - 1) + manager_event_row_height()
                <= 720 - MANAGER_BODY_BOTTOM_GAP
    );
    let list_top = f64::from(content_top + MANAGER_BODY_TOP_GAP);
    assert_eq!(list.row_at((400.0, list_top)), Some(0));
    assert_eq!(
        list.row_at((
            400.0,
            list_top + f64::from(manager_event_row_height()) - 1.0
        )),
        Some(0)
    );
    assert_eq!(
        list.row_at((400.0, list_top + f64::from(manager_event_row_height()))),
        None
    );
    assert_eq!(
        list.row_at((
            400.0,
            list_top + f64::from(manager_event_row_height() + MANAGER_EVENT_ROW_GAP)
        )),
        Some(1)
    );
    assert_eq!(list.row_at((400.0, list_top - 1.0)), None);
    assert_eq!(
        list.row_at((f64::from(DEFAULT_SIDEBAR_WIDTH) + 4.0, list_top)),
        None
    );
    assert_eq!(list.row_at((400.0, f64::NAN)), None);
    assert_eq!(
        list.row_at((400.0, f64::from(list.row_top(list.capacity)))),
        None
    );

    let font = test_font();
    let detail = test_manager_detail_layout();
    let wrapped = vec![format!("    {}", "failure ".repeat(60))];
    let rows = detail.rendered(&font, &wrapped, 0);
    assert!(
        rows.len() > 1
            && rows[0].range.start == 0
            && rows.last().unwrap().range.end == wrapped[0].len()
    );
    assert!(rows.windows(2).all(|p| p[0].range.end == p[1].range.start));
    assert_eq!(
        detail.position_at(
            &font,
            &wrapped,
            0,
            f64::from(detail.text_left()),
            f64::from(detail.row_top(1))
        ),
        Some(TextPosition {
            line: 0,
            byte: rows[1].range.start
        })
    );

    let indented = vec![
        "10:31:02  validation failed".to_owned(),
        "          cargo test: 3 failed".to_owned(),
        "          the whole of the third line".to_owned(),
    ];
    let start = detail
        .position_at(
            &font,
            &indented,
            0,
            f64::from(detail.text_left())
                + f64::from(text_width(&font, "10:31:02  ", manager_detail_text_size())),
            f64::from(detail.row_top(0)),
        )
        .unwrap();
    let mut sel = LineSelection::begin(start);
    sel.drag_to(TextPosition {
        line: 2,
        byte: indented[2].len(),
    });
    assert_eq!(
        try_selected_lines_text(sel, indented.iter().map(String::as_str), usize::MAX).unwrap(),
        "validation failed\n          cargo test: 3 failed\n          the whole of the third line"
    );

    let long_line = vec![format!("    {}", "a long wrapped failure ".repeat(300))];
    let last = detail.last_start(&font, &long_line);
    assert!(last > detail.rows);
    let tail = detail.rendered(
        &font,
        &long_line,
        detail.clamped(&font, &long_line, ManagerDetailScroll::Tail),
    );
    assert_eq!(tail.last().unwrap().range.end, long_line[0].len());
    let anchor = detail.source_position(&font, &long_line, last - 1);
    assert!(anchor.line == 0 && anchor.byte > 0);
    assert_eq!(
        detail.clamped(&font, &long_line, ManagerDetailScroll::At(anchor)),
        last - 1
    );
    assert!(
        detail
            .scrollbar(&font, &long_line, ManagerDetailScroll::Tail)
            .total
            > 1
    );

    let (_tmp, store) = test_chat_store();
    let id = "28282828282828282828282828282828";
    let mut core = ConversationCore::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
    core.recorder = Some(store.create_recorder(&test_created_record(id, 28)).unwrap());
    core.apply_and_record(test_user_record(
        Some("user:failure-test"),
        "do the thing",
        None,
    ));
    core.apply_and_record(TranscriptRecord::Failure {
        text: "This chat refused the candidate action.".to_owned(),
        at_unix_ms: None,
    });
    let last_msg = core.messages.last().unwrap().clone();
    assert!(
        last_msg.speaker == Speaker::Failure
            && !last_msg.speaker.addresses_the_agent()
            && last_msg.at_unix_ms.is_some()
    );
    drop(core);
    let reopened = open_chat_log(&store.log_path(id)).unwrap().unwrap();
    assert_eq!(reopened.messages.last().unwrap().speaker, Speaker::Failure);
    let handed = mixed_handover_prompt(&reopened.messages, 0, AgentModel::CodexSol, 0);
    assert!(!handed.contains("refused the candidate action") && handed.contains("do the thing"));

    let mut repeat_core = ConversationCore::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
    repeat_core.apply_and_record(TranscriptRecord::Failure {
        text: "same refusal".to_owned(),
        at_unix_ms: None,
    });
    repeat_core.apply_and_record(TranscriptRecord::Failure {
        text: "same refusal".to_owned(),
        at_unix_ms: None,
    });
    assert_eq!(repeat_core.messages.len(), 1);
    assert_eq!(
        repeat_core.messages[0].text,
        "same refusal (repeated 2 times)"
    );

    let mut history = EditHistory::default();
    let mut editor = Editor::default();
    for _ in 0..UNDO_DEPTH + 50 {
        assert!(history.try_paste(&mut editor, "x").unwrap());
    }
    let mut undone = 0;
    while history.try_undo(&mut editor).unwrap() {
        undone += 1;
    }
    assert_eq!(undone, UNDO_DEPTH);
    assert_eq!(editor.text(), "x".repeat(50));

    use crate::manager::{short_proposal_number, shortened_proposal_name};
    assert_eq!(
        shortened_proposal_name("  World clock\nin the bar  "),
        "World clock in the bar"
    );
    let shortened =
        shortened_proposal_name("Make the clock in the bar show every city the person has added");
    assert_eq!(shortened, "Make the clock in the bar show every city the…");
    assert!(shortened.chars().count() <= crate::manager::PROPOSAL_NAME_CHARACTERS);
    let cut = shortened_proposal_name(&"x".repeat(80));
    assert!(cut.chars().count() == crate::manager::PROPOSAL_NAME_CHARACTERS && cut.ends_with('…'));
    assert_eq!(
        short_proposal_number("f007a11c-0000-4000-8000-000000000003"),
        "f007a11c"
    );
    assert_eq!(short_proposal_number("proposal-9"), "proposal");
}

#[test]
fn manager_phase_status_proposals_and_repair_decisions() {
    let started = 1_725_000_000_123_u64;
    let finish = started + 1_800_000;
    let validating = validating_phase("a", 1, started, "/logs/validation.log", 2);
    assert_eq!(manager_phase_title(&validating), "Building and testing");
    assert_eq!(manager_phase_name(&validating), "Building and testing");

    let showing = |model: &MergeManagerModel, mut record: serde_json::Value| {
        record["attempt_id"] = serde_json::json!(model.validation_attempt().unwrap());
        serde_json::from_value::<seeddesk_workflow::sdscheduler_ipc::OverallStatus>(
            serde_json::json!({ "attempts": [record] }),
        )
        .unwrap()
    };
    let mut snap = test_manager_snapshot(validating.clone());
    snap.proposals = vec![test_proposal("chat-queued", ProposalStatus::Queued)];
    let mut model = MergeManagerModel::default();
    model.apply_snapshot(&snap);
    let status = showing(
        &model,
        serde_json::json!({"jobs": {"pending": 2, "running": 1, "passed": 3}}),
    );
    model.observe_scheduler(&status);
    assert!(
        model.sidebar_status(started).contains("3 of 6 jobs passed")
            && model.sidebar_status(started).contains("1 merge left")
    );
    assert_eq!(
        model.detail(),
        "Testing aaaaaaaaaa (attempt 1); 1 merge left"
    );

    let eta_snap =
        test_manager_snapshot(validating_phase("a", 1, started, "/logs/validation.log", 0));
    let mut eta_model = MergeManagerModel::default();
    eta_model.apply_snapshot(&eta_snap);
    let status = showing(&eta_model, serde_json::json!({ "eta_unix_ms": finish }));
    eta_model.observe_scheduler(&status);
    assert!(eta_model
        .phase_line(started + 60_000)
        .contains(&clock_of(finish)));
    assert!(eta_model
        .phase_line(finish + 60_000)
        .contains(&format!("past {}", clock_of(finish))));
    let mut ev_model = MergeManagerModel::default();
    ev_model.apply_event(&test_phase_change(7, started, validating));
    ev_model.apply_activity(&test_activity_stream("stream-1", 1, &["cargo test"]));
    assert_eq!(ev_model.entries().len(), 1);
    assert_eq!(ev_model.entries()[0].title, "Building and testing");
    assert!(!ev_model.phase_line(started + 60_000).contains("ETA:"));
    ev_model.apply_event(&test_phase_change(8, finish, ManagerPhase::Idle));
    assert_eq!(ev_model.phase_line(finish + 1_000), "Idle");

    let identity = "00000000000000000000000000000011";
    let other_id = "00000000000000000000000000000012";
    let chat_id = format!("mutator/{identity}/chat-2");
    let submitted = "c".repeat(40);
    let later = "d".repeat(40);
    let mut snap = test_manager_snapshot(ManagerPhase::Idle);
    assert!(!chat_revision_was_accepted(
        &snap,
        identity,
        &submitted,
        &[]
    ));
    for (status, accepted) in [
        (ProposalStatus::Queued, true),
        (ProposalStatus::Integrating, true),
        (
            ProposalStatus::Conflict {
                repositories: Vec::new(),
                operation_id: "op".to_owned(),
                integration_oid: "f".repeat(40),
                notice: None,
            },
            true,
        ),
        (
            ProposalStatus::AwaitingConflictRepair {
                operation_id: "c".to_owned(),
            },
            true,
        ),
        (
            ProposalStatus::AwaitingRepairApproval {
                operation_id: "r".to_owned(),
                repaired_oid: "a".repeat(40),
            },
            true,
        ),
        (
            ProposalStatus::Integrated {
                integration_oid: "b".repeat(40),
            },
            true,
        ),
        (
            ProposalStatus::Landed {
                canonical_oid: "e".repeat(40),
            },
            true,
        ),
        (ProposalStatus::AwaitingApproval, false),
        (ProposalStatus::Withdrawn, false),
        (
            ProposalStatus::Blocked {
                reason: "terminal".to_owned(),
            },
            false,
        ),
    ] {
        snap.proposals = vec![test_proposal(&chat_id, status)];
        assert_eq!(
            chat_revision_was_accepted(&snap, identity, &submitted, &[]),
            accepted
        );
        assert!(!chat_revision_was_accepted(&snap, identity, &later, &[]));
        assert!(!chat_revision_was_accepted(
            &snap,
            other_id,
            &submitted,
            &[]
        ));
        assert!(!chat_revision_was_accepted(&snap, identity, "", &[]));
    }
    let mut repo_prop = test_proposal(&chat_id, ProposalStatus::Queued);
    repo_prop.repositories = vec![ProposalRepository {
        name: "our-apps".to_owned(),
        worktree: PathBuf::from("/workspace/our-apps"),
        base_oid: None,
        commit_oid: "1".repeat(40),
    }];
    snap.proposals = vec![repo_prop];
    assert!(chat_revision_was_accepted(
        &snap,
        identity,
        &submitted,
        &[("our-apps".to_owned(), "1".repeat(40))]
    ));
    assert!(!chat_revision_was_accepted(
        &snap,
        identity,
        &submitted,
        &[("our-apps".to_owned(), "2".repeat(40))]
    ));
    assert!(!chat_revision_was_accepted(
        &snap,
        identity,
        &submitted,
        &[]
    ));

    let (_tmp, store) = test_chat_store();
    let run_id = "0000000000000000000000000000001a";
    store
        .create_recorder(&test_created_record(run_id, 1_000))
        .unwrap();
    let mut entry = restore_stored_chats(&store).unwrap().0.remove(0);
    let landed = "a".repeat(40);
    let mut merges = BTreeSet::new();
    let unmoved = BTreeSet::from([run_id.to_owned()]);
    let moved = BTreeSet::new();
    assert!(!chat_change_is_running(
        &entry,
        RunningGeneration {
            merges: &merges,
            unmoved: &unmoved
        }
    ));
    entry.chat.merged = Some(landed.clone());
    assert!(!chat_change_is_running(
        &entry,
        RunningGeneration {
            merges: &merges,
            unmoved: &unmoved
        }
    ));
    merges.insert(landed);
    assert!(chat_change_is_running(
        &entry,
        RunningGeneration {
            merges: &merges,
            unmoved: &unmoved
        }
    ));
    assert!(!chat_change_is_running(
        &entry,
        RunningGeneration {
            merges: &merges,
            unmoved: &moved
        }
    ));
    entry.chat.merged = Some("b".repeat(40));
    entry.shared.preview_active = true;
    assert!(!chat_change_is_running(
        &entry,
        RunningGeneration {
            merges: &merges,
            unmoved: &unmoved
        }
    ));
    entry.shared.host = Some(test_host_descriptor(run_id, ".host-slot-1", 4321));
    assert!(chat_change_is_running(
        &entry,
        RunningGeneration {
            merges: &merges,
            unmoved: &unmoved
        }
    ));
    entry.shared.preview_revision_oid = Some("c".repeat(40));
    entry.shared.workspace_head_oid = "c".repeat(40);
    entry.shared.workspace_dirty = false;
    assert!(chat_change_is_running(
        &entry,
        RunningGeneration {
            merges: &merges,
            unmoved: &moved
        }
    ));
    entry.shared.workspace_dirty = true;
    assert!(!chat_change_is_running(
        &entry,
        RunningGeneration {
            merges: &merges,
            unmoved: &unmoved
        }
    ));

    let broker_phase = unexpected_repair_phase(
        "r-1",
        "c",
        "b",
        &["src/compositor.rs"],
        &[],
        "/state/p.patch",
        Some("/state/v.log"),
    );
    let mut repair_model = MergeManagerModel::default();
    repair_model.apply_snapshot(&test_manager_snapshot(broker_phase));
    assert!(
        repair_model.unexpected_repair_decision().is_some()
            && repair_model.phase.contains("Unexpected broker changes")
    );
    let acc_snap = test_manager_snapshot(unexpected_repair_phase(
        "r-2",
        "c",
        "d",
        &[],
        &["tests/vm/vm_test.py"],
        "/state/vm.patch",
        None,
    ));
    assert_eq!(
        manager_phase_name(&acc_snap.phase),
        "Acceptance-harness changes need your decision"
    );
    assert!(
        manager_phase_detail(&acc_snap).contains("1 acceptance-harness path")
            && !manager_phase_detail(&acc_snap).contains("broker")
    );
    let hdr = header_height(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
    let ordinary = manager_list_layout(DEFAULT_SIDEBAR_WIDTH, 980, 720, hdr, None);
    let stopped_l = manager_list_layout(
        DEFAULT_SIDEBAR_WIDTH,
        980,
        720,
        hdr,
        Some(ManagerBanner::RepairDecision),
    );
    assert!(stopped_l.body.y > ordinary.body.y);
    let dec = manager_decision_layout(DEFAULT_SIDEBAR_WIDTH, 980, hdr);
    assert!(dec.changes.x < dec.accept.x && dec.accept.x < dec.solve.x);
    for btn in [dec.changes, dec.accept, dec.solve] {
        assert!(dec.card.contains(f64::from(btn.x), f64::from(btn.y)));
        assert!(dec.card.contains(
            f64::from(btn.x + btn.width - 1),
            f64::from(btn.y + btn.height - 1)
        ));
    }

    let running = validating_phase("b", 3, 1_000, "/state/validation/gate.log", 0);
    let offer = |s: &ManagerSnapshot| {
        let mut m = MergeManagerModel::default();
        m.apply_snapshot(s);
        (m.stoppable_validation(), manager_banner(&m))
    };
    let mut queued = test_manager_snapshot(running.clone());
    queued.proposals = vec![
        test_proposal("chat-a", ProposalStatus::Queued),
        test_proposal(
            "chat-b",
            ProposalStatus::Integrated {
                integration_oid: "c".repeat(40),
            },
        ),
    ];
    assert_eq!(
        offer(&queued),
        (
            Some(StoppableValidation {
                oid: "b".repeat(40),
                attempt: 3,
                queued: 1
            }),
            Some(ManagerBanner::StopValidation)
        )
    );
    assert_eq!(
        offer(&test_manager_snapshot(ManagerPhase::Idle)),
        (None, None)
    );
    let stop = manager_stop_layout(DEFAULT_SIDEBAR_WIDTH, 980, hdr);
    let shifted = manager_list_layout(
        DEFAULT_SIDEBAR_WIDTH,
        980,
        720,
        hdr,
        Some(ManagerBanner::StopValidation),
    );
    assert!(shifted.body.y >= stop.card.y + stop.card.height);
    assert_ne!(manager_stop_label(0), manager_stop_label(1));
    assert_ne!(manager_stop_detail(0), manager_stop_detail(1));

    // Blocked conflict reports only report blocked proposals owned by a mutator chat.
    let cid = "0123456789abcdef0123456789abcdef";
    let mut stopped_p = test_proposal(
        &format!("mutator/{cid}/chat-3"),
        ProposalStatus::Blocked {
            reason: "replaced commit".to_owned(),
        },
    );
    stopped_p.proposal_id = "proposal-stopped".to_owned();
    let mut queued_p = test_proposal(&format!("mutator/{cid}/chat-3"), ProposalStatus::Queued);
    queued_p.proposal_id = "proposal-queued".to_owned();
    let mut foreign_p = test_proposal(
        "not-a-mutator-branch",
        ProposalStatus::Blocked {
            reason: "other".to_owned(),
        },
    );
    foreign_p.proposal_id = "proposal-foreign".to_owned();
    let mut blk_snap = test_manager_snapshot(ManagerPhase::Idle);
    blk_snap.proposals = vec![stopped_p, queued_p, foreign_p];
    let reports = blocked_conflict_reports(
        &blk_snap,
        &[
            "proposal-stopped".to_owned(),
            "proposal-queued".to_owned(),
            "proposal-foreign".to_owned(),
            "proposal-unknown".to_owned(),
        ],
    );
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].0, cid);
    assert!(reports[0].1.contains("proposal-stopped") && reports[0].1.contains("replaced commit"));
    assert!(blocked_conflict_reports(&blk_snap, &[]).is_empty());
}

#[test]
fn a_sandbox_can_be_built_from_inside_another_sandbox() {
    const INNER_ENV: &str = "SEEDDESK_TEST_NESTED_SANDBOX_TRUST";
    const TEST_NAME: &str =
        "frontend::tests::manager::a_sandbox_can_be_built_from_inside_another_sandbox";

    for program in std::iter::once("/usr/bin/bwrap").chain(CONTAINMENT_PROGRAMS) {
        require_trusted_sandbox_executable(Path::new(program))
            .unwrap_or_else(|error| panic!("installed {program} must be trusted: {error:#}"));
    }
    let mut innermost = Command::new("/usr/bin/true");
    innermost.stdin(Stdio::null()).stdout(Stdio::null());
    assert!(isolated_auxiliary_command(&innermost)
        .unwrap()
        .status()
        .unwrap()
        .success());
    if std::env::var_os(INNER_ENV).is_some() {
        return;
    }

    let mut nested = Command::new(std::env::current_exe().unwrap());
    nested
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(INNER_ENV, "1");
    let output = isolated_auxiliary_command(&nested)
        .unwrap()
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "nested sandbox failed with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_sandboxed_helper_reaches_the_pinned_artifacts_by_its_own_name_for_them() {
    let protected = ProtectedArtifactDirectory::new().unwrap();
    let name = "future-output";
    seeddesk_atomic_file::write(protected.path.join(name), b"frozen").unwrap();
    let inside = protected.inherited_publication_path(name);
    let (_, slot) = protected.inherited();
    assert_eq!(
        inside,
        Path::new(&seeddesk_core::spawner::ChildValue::path(slot).render()).join(name)
    );
    let mut probe = Command::new("/usr/bin/test");
    probe.arg("-f").arg(&inside);
    let launch = isolated_auxiliary_launch(&probe, &[protected.inherited()]).unwrap();
    let mut prepared = launch.prepare().unwrap();
    prepared
        .command()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    assert!(prepared.spawn().unwrap().wait().unwrap().success());
}

#[test]
fn headless_manager_detail_status_and_proposal_naming() {
    use seeddesk_locale::{presentation, Language, Preferences};
    seeddesk_test_seal::seal_test!();

    let mut window = HeadlessMutator::open();
    let child = ManagerChild {
        stream_id: "held-stream".to_owned(),
        label: "gate".to_owned(),
        label_source: None,
        output_path: window.mutator.project_root.join("missing-live-log"),
        finished: false,
        lines: (1..=100).map(|s| (s, format!("line {s}"))).collect(),
        highest_sequence: 100,
    };
    window
        .mutator
        .merge_manager_model
        .entries
        .push_back(ManagerEntry {
            key: 99,
            kind: ManagerEntryKind::Episode,
            title: "Gate".to_owned(),
            title_source: None,
            proposal: None,
            timestamp_unix_ms: 0,
            timestamp: "now".to_owned(),
            outcome: ManagerOutcome::Unreported,
            running: true,
            lines: 100,
            body: vec![ManagerSegment::Child(child)],
        });
    window.mutator.manager_open = true;
    window.mutator.open_manager_event(0);
    window.mutator.scroll_manager_detail(-1);
    let held = window
        .mutator
        .manager_detail
        .as_ref()
        .unwrap()
        .lines
        .clone();
    assert_eq!(
        window.mutator.manager_detail.as_ref().unwrap().mode,
        ManagerDetailMode::Held
    );
    window.mutator.select_all_manager_entry();
    let sel = window.mutator.manager_detail.as_ref().unwrap().selection;
    let ManagerSegment::Child(c) = &mut window.mutator.merge_manager_model.entries[0].body[0]
    else {
        unreachable!()
    };
    c.lines = VecDeque::from([(101, "latest retained line".to_owned())]);
    c.highest_sequence = 101;
    window.mutator.follow_open_manager_entry();
    let detail = window.mutator.manager_detail.as_ref().unwrap();
    assert!(detail.lines == held && detail.selection == sel && detail.newer_output);
    window.mutator.scroll_manager_detail(i32::MAX);
    let detail = window.mutator.manager_detail.as_ref().unwrap();
    assert_eq!(detail.mode, ManagerDetailMode::Live);
    assert!(detail.selection.is_none() && !detail.newer_output);
    assert_eq!(
        detail.lines.last().map(String::as_str),
        Some("latest retained line")
    );

    let layout = window.mutator.manager_detail_layout().unwrap();
    layout.last_start(&window.mutator.font, detail);
    let first_key = detail.wrapped_rows.borrow().key;
    let mut narrow = layout;
    narrow.text_width /= 2;
    narrow.last_start(&window.mutator.font, detail);
    assert_ne!(detail.wrapped_rows.borrow().key, first_key);
    let mut changed = detail.clone();
    changed.lines.push("wrapped new output ".repeat(300));
    changed.content_revision += 1;
    layout.last_start(&window.mutator.font, &changed);
    assert_eq!(
        changed.wrapped_rows.borrow().counts.len(),
        changed.lines.len()
    );
    changed.lines.drain(..changed.lines.len() - 1);
    changed.content_revision += 1;
    assert_eq!(
        layout.clamped(
            &window.mutator.font,
            &changed,
            ManagerDetailScroll::At(TextPosition { line: 999, byte: 0 })
        ),
        0
    );
    window.mutator.manager_detail = None;

    let mut idle_snap = test_manager_snapshot(ManagerPhase::Idle);
    idle_snap.canonical.clean = true;
    idle_snap.proposals = vec![
        test_proposal(
            "mutator/landed/chat-1",
            ProposalStatus::Landed {
                canonical_oid: "a".repeat(40),
            },
        ),
        test_proposal(
            "mutator/conflict/chat-2",
            ProposalStatus::Conflict {
                operation_id: "c2".to_owned(),
                integration_oid: "b".repeat(40),
                notice: None,
                repositories: Vec::new(),
            },
        ),
    ];
    apply_and_open_manager(&mut window, &idle_snap);
    let status_line = |w: &HeadlessMutator| {
        w.mutator
            .window_inventory()
            .nodes
            .into_iter()
            .find(|n| n.role == "text" && n.label.contains("canonical checkout is"))
            .map(|n| n.label)
    };
    assert_eq!(
        status_line(&window).as_deref(),
        Some("1 merge left; canonical checkout is clean")
    );
    let mut queued = idle_snap;
    queued.proposals.push(test_proposal(
        "mutator/queued/chat-3",
        ProposalStatus::Queued,
    ));
    window.mutator.merge_manager_model.snapshot = Some(Arc::new(queued));
    window.mutator.frames.invalidate();
    window.draw();
    assert_eq!(
        window.mutator.merge_manager_model.remaining_merges(),
        Some(2)
    );
    assert_eq!(
        status_line(&window).as_deref(),
        Some("2 merges left; canonical checkout is clean")
    );

    let output_path = "/tmp/seeddesk-manager/validation/run-1.log";
    let mut val_snap =
        test_manager_snapshot(validating_phase("a", 1, 1_725_000_000_000, output_path, 0));
    val_snap.proposals = vec![test_proposal(
        "mutator/queued/chat-1",
        ProposalStatus::Queued,
    )];
    apply_and_open_manager(&mut window, &val_snap);
    let inv = window.mutator.window_inventory();
    assert!(inv
        .nodes
        .iter()
        .any(|n| n.role == "text" && n.label == "Testing aaaaaaaaaa (attempt 1); 1 merge left"));
    assert!(!inv.nodes.iter().any(|n| n.label.contains(output_path)));
    let stop = manager_stop_layout(
        window.mutator.sidebar_width,
        window.mutator.width as i32,
        window.mutator.content_top(),
    );
    let frame = window.window_frame();
    assert_eq!(
        frame.count_color(Some(stop.card), themed(|p| p.header.notice), 0),
        0
    );

    const HELD: &str = "0123456789abcdef0123456789abcdef";
    const GONE: &str = "fedcba9876543210fedcba9876543210";
    const UNNAMED: &str = "00112233445566778899aabbccddeeff";
    const LANDED: &str = "a1b2c3d4-0000-4000-8000-000000000001";
    const CONFLICTED: &str = "b2c3d4e5-0000-4000-8000-000000000002";
    const QUEUED: &str = "c3d4e5f6-0000-4000-8000-000000000003";
    const SHORTENED: &str = "Make the clock in the bar show every city the…";

    window.mutator.merge_manager_model = MergeManagerModel::default();
    let held_idx = window.store_chat(HELD);
    window.mutator.chats[held_idx].chat.custom_name = Some("Weltuhr in der Leiste".to_owned());
    let conflict = ProposalStatus::Conflict {
        operation_id: "conflict-2".to_owned(),
        integration_oid: "b".repeat(40),
        notice: None,
        repositories: Vec::new(),
    };
    let ev = |id, ts, kind| ManagerEvent {
        event_id: id,
        timestamp_unix_ms: ts,
        kind,
    };
    window
        .mutator
        .merge_manager_model
        .apply_feed(ManagerFeedMessage::Events(vec![
            ev(
                1,
                1_000,
                ManagerEventKind::ProposalSubmitted {
                    proposal_id: LANDED.to_owned(),
                    commit_oid: "c".repeat(40),
                },
            ),
            ev(
                2,
                2_000,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id: LANDED.to_owned(),
                    status: ProposalStatus::Landed {
                        canonical_oid: "d".repeat(40),
                    },
                },
            ),
            ev(
                3,
                3_000,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id: CONFLICTED.to_owned(),
                    status: conflict.clone(),
                },
            ),
            ev(
                4,
                3_000,
                ManagerEventKind::Diagnostic {
                    message: format!("Proposal {CONFLICTED} conflicted"),
                },
            ),
            ev(
                5,
                4_000,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id: QUEUED.to_owned(),
                    status: ProposalStatus::Queued,
                },
            ),
        ]));
    let rows = |w: &mut HeadlessMutator| {
        w.mutator.frames.invalidate();
        w.draw();
        let mut r: Vec<_> = w
            .mutator
            .window_inventory()
            .nodes
            .into_iter()
            .filter(|n| n.role == "list_item")
            .map(|n| n.label)
            .collect();
        r.sort();
        r
    };
    let early = rows(&mut window);
    assert!(
        early.iter().any(|r| r == "Proposal a1b2c3d4: landed")
            && early.iter().any(|r| r == "Proposal c3d4e5f6: queued")
    );

    let prop = |id: &str, pid: &str, title: &str, status: ProposalStatus| {
        let mut p = test_proposal(&format!("mutator/{id}/chat-7"), status);
        p.proposal_id = pid.to_owned();
        p.title = title.to_owned();
        p
    };
    let mut name_snap = test_manager_snapshot(ManagerPhase::MergingProposal {
        proposal_id: CONFLICTED.to_owned(),
        into_oid: "e".repeat(40),
    });
    name_snap.newest_event_id = 5;
    name_snap.proposals = vec![
        prop(
            HELD,
            LANDED,
            "World clock in the bar",
            ProposalStatus::Landed {
                canonical_oid: "d".repeat(40),
            },
        ),
        prop(
            GONE,
            CONFLICTED,
            "Make the clock in the bar show every city the person has added, with daylight saving",
            conflict,
        ),
        prop(
            UNNAMED,
            QUEUED,
            crate::manager::UNNAMED_PROPOSAL_TITLE,
            ProposalStatus::Queued,
        ),
    ];
    window
        .mutator
        .merge_manager_model
        .apply_snapshot(&name_snap);
    let named = rows(&mut window);
    let shortened_row = format!("{SHORTENED}: resolving conflict in its chat");
    for expected in [
        "Weltuhr in der Leiste: submitted",
        "Weltuhr in der Leiste: landed",
        shortened_row.as_str(),
        "Proposal c3d4e5f6: queued",
    ] {
        assert!(
            named.iter().any(|r| r == expected),
            "missing {expected}: {named:#?}"
        );
    }
    assert!(!named.iter().any(|r| r.contains("-0000-4000-")));

    let conflicted_row = window
        .mutator
        .merge_manager_model
        .entries()
        .iter()
        .position(|e| {
            e.proposal
                .as_ref()
                .is_some_and(|s| s.proposal_id == CONFLICTED)
        })
        .unwrap();
    window.mutator.open_manager_event(conflicted_row);
    {
        let chat_title = |id: &str| window.mutator.chat_title(id);
        let names = window
            .mutator
            .merge_manager_model
            .proposal_names(&chat_title);
        assert_eq!(
            window.mutator.merge_manager_model.named_detail(&names),
            format!("Working on proposal “{SHORTENED}”; 2 merges left")
        );
        let open_detail = window.mutator.manager_detail.as_ref().unwrap();
        assert_eq!(open_detail.display_title(&names), shortened_row);
        assert!(open_detail
            .lines
            .iter()
            .any(|l| l.contains(&format!("Proposal {CONFLICTED}"))));
    }
    window.mutator.manager_detail = None;

    window.mutator.chats[held_idx].chat.custom_name = Some("Weltuhr".to_owned());
    window.mutator.chats[held_idx].chat.archived = true;
    assert!(rows(&mut window).iter().any(|r| r == "Weltuhr: landed"));
    presentation::with_preferences(
        &Preferences {
            language: Language::German,
            ..Preferences::default()
        },
        || {
            window.mutator.locale_changed();
            let german = rows(&mut window);
            assert!(
                german.iter().any(|r| r == "Weltuhr: gelandet")
                    && german.iter().any(|r| r == "Vorschlag c3d4e5f6: eingereiht")
            );
        },
    );
}

#[test]
fn headless_dependency_audit_and_approval_security() {
    use crate::frontend::accessibility::grants;
    use seeddesk_locale::{presentation, Language, Preferences};
    use seeddesk_ui::accessibility as engine;
    use smithay_client_toolkit::seat::keyboard::Keysym;

    seeddesk_test_seal::seal_test!();
    assert!(grants(ClickTarget::ApproveDependencyRelease(0)));
    assert!(grants(ClickTarget::DeclineDependencyLanding));

    let mut window = HeadlessMutator::open();
    window.focus();

    let audit_snap = test_manager_snapshot(unexpected_repair_phase(
        "audit-repair",
        "b",
        "c",
        &[],
        &["app-repositories/our-apps/supply-chain/audits.toml"],
        "/state/audit.patch",
        None,
    ));
    apply_and_open_manager(&mut window, &audit_snap);
    assert_eq!(
        window.mutator.merge_manager_model.phase,
        "Dependency audit changes need your approval"
    );
    let text = manager_phase_detail(&audit_snap);
    assert!(text.contains("Review the named crates' code") && !text.contains("model"));
    assert!(window
        .mutator
        .manager_action(ClickTarget::AcceptUnexpectedRepair)
        .is_some());

    let mut mixed = audit_snap;
    let ManagerPhase::AwaitingUnexpectedRepairDecision {
        broker_paths,
        acceptance_paths,
        ..
    } = &mut mixed.phase
    else {
        unreachable!()
    };
    broker_paths.push("src/runtime.rs".to_owned());
    acceptance_paths.push("scripts/crate_standing.py".to_owned());
    window.mutator.merge_manager_model.apply_snapshot(&mixed);
    window.draw();
    assert_eq!(
        window.mutator.merge_manager_model.phase,
        "Broker and acceptance changes need your decision"
    );
    let mixed_text = manager_phase_detail(&mixed);
    assert!(
        mixed_text.contains("1 broker and 2 acceptance-harness paths")
            && mixed_text.contains("dependency audits")
    );

    let commit = "d".repeat(40);
    let sha1 = "a".repeat(64);
    let question = dependency_question(
        &commit,
        vec![
            young_pin_project_release(&sha1),
            DependencyApprovalRelease {
                kind: DependencyApprovalKind::UnestablishedCrate,
                ecosystem: "crates.io".to_owned(),
                name: "unlisted-crate".to_owned(),
                version: "0.1.0".to_owned(),
                sha256: "b".repeat(64),
                reason: "Not declared in audits.toml.".to_owned(),
                eligible_date: None,
                listed: false,
                criteria: Vec::new(),
            },
        ],
    );
    let mut dep_snap = test_manager_snapshot(ManagerPhase::ReadyToLand {
        integration_oid: commit,
    });
    dep_snap.dependency_approval = Some(question.clone());
    apply_and_open_manager(&mut window, &dep_snap);

    assert_eq!(
        manager_banner(&window.mutator.merge_manager_model),
        Some(ManagerBanner::DependencyApproval {
            releases: 2,
            refusals: 0,
            declined: false
        })
    );
    let layout = manager_dependency_layout(
        window.mutator.sidebar_width,
        window.mutator.width as i32,
        window.mutator.content_page_height() as i32,
        window.mutator.content_top(),
        &question,
    );
    assert!(
        layout.rows[0].approve.is_some()
            && layout.rows[1].approve.is_none()
            && layout.decline.is_some()
    );
    assert!(window
        .mutator
        .manager_action(ClickTarget::ApproveDependencyRelease(0))
        .is_some());
    assert!(window
        .mutator
        .manager_action(ClickTarget::ApproveDependencyRelease(1))
        .is_none());
    assert!(window
        .mutator
        .manager_action(ClickTarget::DeclineDependencyLanding)
        .is_some());

    let mut twenty = question.clone();
    twenty.releases = (0..20)
        .map(|i| DependencyApprovalRelease {
            kind: DependencyApprovalKind::UnestablishedCrate,
            ecosystem: "crates.io".to_owned(),
            name: format!("crate-{i}"),
            version: "0.1.0".to_owned(),
            sha256: sha1.clone(),
            reason: "Reviewed.".to_owned(),
            eligible_date: None,
            listed: true,
            criteria: vec!["safe-to-run".to_owned()],
        })
        .collect();
    let capped = manager_dependency_layout(
        window.mutator.sidebar_width,
        980,
        720,
        window.mutator.content_top(),
        &twenty,
    );
    let decline_area = capped.decline.unwrap();
    assert!(capped.hidden_releases > 0 && capped.card.y + capped.card.height <= 720);
    assert!(capped
        .card
        .contains(f64::from(decline_area.x), f64::from(decline_area.y)));

    presentation::with_preferences(
        &Preferences {
            language: Language::German,
            ..Preferences::default()
        },
        || {
            assert!(manager_phase_detail(&dep_snap).contains("Abhängigkeiten"));
            assert!(manager_dependency_approve_label(&question.releases[0]).contains("freigeben"));
            assert!(manager_dependency_decline_label().contains("ablehnen"));
            let draft = manager_dependency_draft_text(&question);
            assert!(draft.contains("pin-project-lite 0.2.19") && draft.contains(&sha1));
        },
    );

    let controls = window.mutator.ring_controls();
    let approve = controls
        .iter()
        .find(|c| c.target == ClickTarget::ApproveDependencyRelease(0))
        .unwrap()
        .clone();
    let decline = controls
        .iter()
        .find(|c| c.target == ClickTarget::DeclineDependencyLanding)
        .unwrap()
        .clone();
    for area in [approve.area, decline.area] {
        let target = reader_target_at(&window, middle(area));
        assert!(!window.mutator.reader_press(&target, &engine::Action::Press));
    }
    window.press_key(Keysym::F6, None);
    walk_ring_to(&mut window, ClickTarget::ApproveDependencyRelease(0));
    let nodes = window.mutator.reader_description()["nodes"]
        .as_array()
        .unwrap()
        .clone();
    assert!(nodes.iter().any(|n| {
        n["label"].as_str().is_some_and(|l| {
            l.contains("pin-project-lite 0.2.19") && l.ends_with("hold Enter for one second")
        })
    }));
    window.press_key(Keysym::Return, None);
    window.press_key(Keysym::space, Some(" "));
    assert!(window.mutator.notice.is_none());
    let turn = Duration::from_millis(20);
    window.hold_key(Keysym::Return, None);
    window.hold_for(Duration::from_millis(900), turn);
    window.release_key();
    assert!(window.mutator.notice.is_none());
    window.hold_key(Keysym::Return, None);
    window.hold_for(Duration::from_millis(1100), turn);
    window.release_key();
    assert!(window.mutator.notice.is_some());
}

#[test]
fn landed_app_activity_and_evidence_freshness() {
    seeddesk_test_seal::seal_test!();
    use crate::frontend::polling::landed_app_work_is_current;
    use crate::workspace::app_worktrees_tests::AssetRepositoryFixture;

    fn deliver(headless: &mut HeadlessMutator, identity: &str, landed: &str) {
        headless.mutator.workers.active_generation.next_check =
            seeddesk_core::clock::behaviour() + Duration::from_secs(60);
        headless
            .mutator
            .workers
            .active_generation_sender
            .send(crate::gate::ActiveGenerationProbeResult {
                response: Ok(crate::gate::ActiveGenerationCalculation {
                    contained: BTreeSet::from([landed.to_owned()]),
                    unmoved: BTreeSet::from([identity.to_owned()]),
                    retained: crate::gate::ActiveGenerationRetained::default(),
                }),
            })
            .unwrap();
        headless.run(crate::frontend::headless::Lane::GenerationProbe);
        headless.deliver(crate::frontend::headless::Lane::GenerationProbe);
        headless.mutator.refresh_active_generation();
    }

    fn projections(headless: &mut HeadlessMutator, index: usize, expected: ChatMergeIndicator) {
        let mutator = &headless.mutator;
        let mut view = crate::frontend::tests::render_performance::synthetic_mutator_view(
            &mutator.chats,
            &mutator.settings,
            &mutator.merge_manager_model,
            mutator.running_generation().merges,
        );
        view.running_generation = mutator.running_generation();
        assert_eq!(
            crate::chat_row_merge_indicator(&view, &mutator.chats[index]),
            Some(expected)
        );
        assert_eq!(mutator.chat_attention_states()[index].merge, Some(expected));
        if mutator.chats[index].shared.host.is_none() {
            return;
        }
        let shared = &mut headless.mutator.chats[index].shared;
        shared.pending_host_snapshot = false;
        shared.probe_requested = true;
        headless.mutator.probe_shared_chat_at(index);
        let ChatHostWireCommand::Snapshot {
            merge_manager_hold: Some(hold),
            ..
        } = headless.host_request().unwrap().command
        else {
            panic!("missing merge hold in snapshot request");
        };
        assert_eq!(hold.merge_indicator, Some(expected));
    }

    let mut headless = HeadlessMutator::open();
    let fixture = AssetRepositoryFixture::new();
    let identity = "0000000000000000000000000000b047";
    let index = headless.store_chat(identity);
    let root = headless.mutator.project_root.clone();
    let landed = head_of(&root);
    let mut workspace =
        ChatWorkspace::create_workspace_with_identity(&root, 6247, identity, "main", &landed, None)
            .unwrap();
    for name in ["fixture-one", "fixture-two"] {
        let repo = fixture.add(name, &[("README.md", "fixture asset repository\n")]);
        let record = workspace.app_worktree_request(&repo).unwrap();
        let opened = workspace
            .materialize_app_worktree(&fixture.locations, &repo, &record)
            .unwrap();
        workspace.app_worktrees.push(opened);
    }
    let heads: Vec<_> = workspace
        .app_worktrees
        .iter()
        .map(|w| (w.repository.clone(), w.work().unwrap().head_oid.unwrap()))
        .collect();
    let descriptor = headless.attach_host(index);
    {
        let entry = &mut headless.mutator.chats[index];
        entry.chat.status = ChatStatus::Ready;
        entry.chat.merged = Some(landed.clone());
        entry.shared.owner_active = true;
        entry.shared.host_retirement_safe = true;
        entry.shared.workspace_head_oid = landed.clone();
        entry.shared.workspace_app_heads = heads.clone();
        entry.shared.app_worktrees = workspace
            .app_worktrees
            .iter()
            .map(|w| AppWorktreeView {
                repository: w.repository.clone(),
                path: w.path.clone(),
                base_branch: w.base_branch.clone(),
                base_oid: w.base_oid.clone(),
            })
            .collect();
    }
    let mut proposal = test_proposal(
        &headless.mutator.chats[index].shared.branch,
        ProposalStatus::Landed {
            canonical_oid: landed.clone(),
        },
    );
    proposal.repositories =
        proposal_repositories_for(&headless.mutator.chats[index].shared.app_worktrees, &heads);
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot.proposals = vec![proposal];
    headless.mutator.merge_manager_model.snapshot = Some(Arc::new(snapshot.clone()));

    assert!(landed_app_work_is_current(
        &headless.mutator.chats[index],
        Some(&snapshot)
    ));
    assert!(!landed_app_work_is_current(
        &headless.mutator.chats[index],
        None
    ));
    let mut empty_repos = snapshot;
    empty_repos.proposals[0].repositories.clear();
    assert!(!landed_app_work_is_current(
        &headless.mutator.chats[index],
        Some(&empty_repos)
    ));

    deliver(&mut headless, identity, &landed);
    assert!(headless
        .mutator
        .running_generation()
        .unmoved
        .contains(identity));
    projections(&mut headless, index, ChatMergeIndicator::Active);

    let second = &workspace.app_worktrees[1];
    seeddesk_atomic_file::write(second.path.join("next.md"), "new app work\n").unwrap();
    test_git_stdout(&second.path, &["add", "next.md"]).unwrap();
    test_git_stdout(
        &second.path,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "-m",
            "Move",
        ],
    )
    .unwrap();
    headless.mutator.chats[index].shared.workspace_app_heads[1].1 =
        second.work().unwrap().head_oid.unwrap();
    deliver(&mut headless, identity, &landed);
    assert!(!headless
        .mutator
        .running_generation()
        .unmoved
        .contains(identity));
    projections(&mut headless, index, ChatMergeIndicator::Canon);
    test_git_stdout(&second.path, &["reset", "--hard", &heads[1].1]).unwrap();
    headless.mutator.chats[index].shared.workspace_app_heads = heads;

    seeddesk_atomic_file::write(second.path.join("draft.md"), "uncommitted\n").unwrap();
    headless.mutator.chats[index].shared.workspace_dirty =
        workspace.inspect().unwrap().uncommitted();
    deliver(&mut headless, identity, &landed);
    projections(&mut headless, index, ChatMergeIndicator::Canon);
    fs::remove_file(second.path.join("draft.md")).unwrap();
    headless.mutator.chats[index].shared.workspace_dirty = false;

    headless.mutator.chats[index].chat.status = ChatStatus::Streaming;
    headless.mutator.chats[index].shared.host_retirement_safe = false;
    deliver(&mut headless, identity, &landed);
    projections(&mut headless, index, ChatMergeIndicator::Canon);

    headless.mutator.chats[index].chat.status = ChatStatus::Ready;
    headless.mutator.chats[index].shared.host_retirement_safe = true;
    headless.mutator.chats[index].shared.host = None;
    deliver(&mut headless, identity, &landed);
    projections(&mut headless, index, ChatMergeIndicator::Canon);

    let entry = &mut headless.mutator.chats[index];
    entry.shared.host = Some(descriptor);
    entry.shared.workspace_app_heads[1].1 = "e".repeat(40);
    entry.shared.preview_active = true;
    entry.shared.preview_revision_oid = Some(entry.shared.workspace_head_oid.clone());
    deliver(&mut headless, identity, &landed);
    projections(&mut headless, index, ChatMergeIndicator::Active);
    headless.mutator.chats[index].shared.preview_active = false;
    projections(&mut headless, index, ChatMergeIndicator::Canon);
}

#[test]
fn the_manager_marks_its_decision_cards_as_host_cards_and_not_its_stop_offer() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();

    let mut dependency = test_manager_snapshot(ManagerPhase::ReadyToLand {
        integration_oid: "d".repeat(40),
    });
    dependency.dependency_approval = Some(dependency_question(
        &"d".repeat(40),
        vec![young_pin_project_release(&"a".repeat(64))],
    ));
    apply_and_open_manager(&mut window, &dependency);
    window.mutator.frames.invalidate();
    assert!(window.mutator.shows_manager_decision_card());
    assert_eq!(window.host_card_commits().last(), Some(&true));

    window.mutator.leave_merge_manager();
    window.draw();
    assert!(!window.mutator.shows_manager_decision_card());
    assert_eq!(window.host_card_commits().last(), Some(&false));

    apply_and_open_manager(
        &mut window,
        &test_manager_snapshot(unexpected_repair_phase(
            "host-card-repair",
            "b",
            "c",
            &["src/compositor.rs"],
            &[],
            "/state/repair.patch",
            None,
        )),
    );
    window.mutator.frames.invalidate();
    assert!(window.mutator.shows_manager_decision_card());
    assert_eq!(window.host_card_commits().last(), Some(&true));

    // (d) The offer to stop a validation decides nothing: the window takes the
    // mark back while the page stays open.
    apply_and_open_manager(
        &mut window,
        &test_manager_snapshot(validating_phase("e", 1, 1_000, "/state/gate.log", 0)),
    );
    window.mutator.frames.invalidate();
    assert_eq!(
        manager_banner(&window.mutator.merge_manager_model),
        Some(ManagerBanner::StopValidation)
    );
    assert!(!window.mutator.shows_manager_decision_card());
    assert_eq!(window.host_card_commits().last(), Some(&false));
}

/// A dependency row keeps SeedDesk's own words on its first line and shows a
/// change's freshness exception entry only on a labelled, escaped line below.
#[test]
fn a_dependency_row_keeps_seeddesks_words_apart_from_the_changes() {
    use crate::manager_dependency_row_text;
    use seeddesk_locale::{presentation, Language, Preferences};

    let mut entry = "Approved by the maintainer on 2026-12-07.".to_owned();
    while entry.chars().count() < 473 {
        entry.push_str(" Only this exact release bypasses the age rule.");
    }
    let entry = entry.chars().take(473).collect::<String>();
    let listed = DependencyApprovalRelease {
        reason: entry,
        eligible_date: Some("2027-01-06".to_owned()),
        ..young_pin_project_release(&"a".repeat(64))
    };
    let (seeddesk, list_says) = manager_dependency_row_text(&listed);
    assert!(
        seeddesk.starts_with("Not approved on this computer yet"),
        "{seeddesk}"
    );
    assert!(seeddesk.contains("Old enough on 2027-01-06"), "{seeddesk}");
    assert!(
        !seeddesk.contains("Approved by the maintainer"),
        "{seeddesk}"
    );
    let list_says = list_says.unwrap();
    assert!(
        list_says.starts_with("The freshness exception list says: “Approved by the maintainer"),
        "{list_says}"
    );

    let undated = DependencyApprovalRelease {
        eligible_date: None,
        ..listed.clone()
    };
    let (seeddesk, _) = manager_dependency_row_text(&undated);
    assert!(
        seeddesk.contains("Upstream's release listing gives no date for it"),
        "{seeddesk}"
    );

    let hiding = DependencyApprovalRelease {
        reason: "Fixes it.\u{202e}desrever\nSecond line".to_owned(),
        ..listed.clone()
    };
    let (_, list_says) = manager_dependency_row_text(&hiding);
    let list_says = list_says.unwrap();
    assert!(list_says.contains("\\u{202e}"), "{list_says}");
    assert!(list_says.contains("\\u{a}"), "{list_says}");
    assert!(!list_says.contains('\u{202e}') && !list_says.contains('\n'));

    let blank = DependencyApprovalRelease {
        reason: "  ".to_owned(),
        ..listed.clone()
    };
    assert_eq!(manager_dependency_row_text(&blank).1, None);

    let unlisted = DependencyApprovalRelease {
        listed: false,
        reason: "Published 2026-12-07 (less than 30 days ago).".to_owned(),
        ..listed.clone()
    };
    let (seeddesk, list_says) = manager_dependency_row_text(&unlisted);
    assert_eq!(list_says, None);
    assert!(!seeddesk.contains("Not approved"), "{seeddesk}");
    assert_eq!(
        seeddesk,
        "Old enough on 2027-01-06 · Published 2026-12-07 (less than 30 days ago)."
    );

    let shortfall = "Not established on crates.io: 40 downloads (requires 10,000).";
    let declared = DependencyApprovalRelease {
        kind: DependencyApprovalKind::UnestablishedCrate,
        reason: shortfall.to_owned(),
        eligible_date: None,
        criteria: vec!["safe-to-run".to_owned()],
        ..listed.clone()
    };
    let (seeddesk, list_says) = manager_dependency_row_text(&declared);
    assert_eq!(
        seeddesk,
        format!("Not approved on this computer yet · {shortfall}")
    );
    assert_eq!(list_says, None);

    presentation::with_preferences(
        &Preferences {
            language: Language::German,
            ..Preferences::default()
        },
        || {
            let (seeddesk, list_says) = manager_dependency_row_text(&undated);
            assert!(
                seeddesk.starts_with("Auf diesem Computer noch nicht freigegeben"),
                "{seeddesk}"
            );
            assert!(
                seeddesk.contains("Die Versionsliste von Upstream nennt kein Datum dafür"),
                "{seeddesk}"
            );
            assert!(list_says
                .unwrap()
                .starts_with("Die Ausnahmeliste für neue Versionen sagt: „"),);
        },
    );
}

#[test]
fn a_long_dependency_card_scrolls_its_releases_under_a_fixed_header() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    window.focus();
    let commit = "e".repeat(40);
    let mut question = dependency_question(
        &commit,
        (0..20)
            .map(|index| DependencyApprovalRelease {
                name: format!("crate-{index}"),
                ..young_pin_project_release(&"a".repeat(64))
            })
            .collect(),
    );
    // The last one is told about and not offered for approval.
    question.releases[19].listed = false;
    let mut snapshot = test_manager_snapshot(ManagerPhase::ReadyToLand {
        integration_oid: commit,
    });
    snapshot.dependency_approval = Some(question);
    apply_and_open_manager(&mut window, &snapshot);

    let card = window.mutator.dependency_card().expect("the card");
    let shown = card.rows.len();
    assert!(card.first == 0 && shown < 20 && card.furthest() == 20 - shown);
    let bar = card.scrollbar();
    assert!(bar.thumb().is_some(), "a card that overflows draws its bar");
    assert!(
        bar.x >= card.rows[0].row.x + card.rows[0].row.width
            && bar.x + crate::scrollbar_width() <= card.card.x + card.card.width,
        "the bar stands in the card's margin, over no release"
    );
    let decline = card.decline.expect("decline");
    let place = middle(card.rows[0].approve.expect("approve"));
    assert_eq!(
        window.mutator.click_target(place),
        Some(ClickTarget::ApproveDependencyRelease(0))
    );

    // The wheel moves the releases and nothing else.
    window.wheel(place, 1);
    let scrolled = window.mutator.dependency_card().unwrap();
    assert!(scrolled.first > 0);
    assert_eq!(
        (scrolled.card, scrolled.decline),
        (card.card, Some(decline))
    );
    assert_eq!(scrolled.rows[0].row, card.rows[0].row);
    assert_eq!(
        window.mutator.click_target(place),
        Some(ClickTarget::ApproveDependencyRelease(scrolled.first)),
        "a press acts on the release it is drawn on"
    );
    assert_eq!(window.mutator.manager_scroll, 0);

    // The keys reach the end, the release that has no button with it.
    window.press_key(Keysym::Page_Up, None);
    assert_eq!(window.mutator.dependency_card().unwrap().first, 0);
    for _ in 0..4 {
        window.press_key(Keysym::Page_Down, None);
    }
    let end = window.mutator.dependency_card().unwrap();
    assert_eq!(end.first + end.rows.len(), 20);
    assert!(end.rows.last().unwrap().approve.is_none());

    // The bar is taken by the pointer like any other.
    let top = (f64::from(bar.x) + 1.0, f64::from(bar.track_top) + 2.0);
    assert_eq!(
        window.mutator.click_target(top),
        Some(ClickTarget::Scrollbar(
            crate::ScrollBand::DependencyApproval
        ))
    );
    window.click(top);
    assert!(window.mutator.dependency_card().unwrap().first < end.first);

    // The ring walks every release in order and brings each into the card
    // before a held Enter could approve it.
    window.press_key(Keysym::F6, None);
    for index in 0..19 {
        let target = ClickTarget::ApproveDependencyRelease(index);
        walk_ring_to(&mut window, target);
        let card = window.mutator.dependency_card().unwrap();
        let approve = card.row(index).and_then(|row| row.approve);
        let ring = window.mutator.key_ring.as_ref().unwrap();
        assert_eq!(
            Some(ring.control.as_ref().unwrap().area),
            approve,
            "release {index} is out of sight under the ring"
        );
    }

    // Another commit's question starts at its first release.
    let mut next = snapshot.clone();
    next.phase = ManagerPhase::ReadyToLand {
        integration_oid: "f".repeat(40),
    };
    next.dependency_approval.as_mut().unwrap().commit_oid = "f".repeat(40);
    window.mutator.merge_manager_model.apply_snapshot(&next);
    assert_eq!(window.mutator.dependency_first(), 0);
}

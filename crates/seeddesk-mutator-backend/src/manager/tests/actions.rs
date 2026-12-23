use super::*;

#[test]
fn candidate_approval_keeps_a_submitted_id_when_approval_fails() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 82).unwrap();
    let candidate = test_candidate(&workspace, None, None);
    let socket_path = temporary.path().join("manager.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let manager = thread::spawn(move || {
        for request_number in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request = serde_json::from_str::<ManagerRequest>(&line).unwrap();
            let response = match request_number {
                0 => {
                    let ManagerRequest::Act {
                        action: ManagerAction::SubmitProposal { backend, model, .. },
                    } = request
                    else {
                        panic!("first request was not a proposal submission");
                    };
                    assert_eq!(backend, RepairBackend::Claude.into());
                    assert_eq!(model, RepairModel::ClaudeOpus);
                    ManagerResponse::ActionAccepted {
                        proposal_id: Some("proposal-82".to_owned()),
                        operation_id: None,
                        message: "submitted".to_owned(),
                    }
                }
                _ => {
                    assert!(matches!(
                        request,
                        ManagerRequest::Act {
                            action: ManagerAction::ApproveStableProposal { .. }
                        }
                    ));
                    ManagerResponse::Error {
                        message: "approval unavailable".to_owned(),
                    }
                }
            };
            serde_json::to_writer(&mut stream, &response).unwrap();
            stream.write_all(b"\n").unwrap();
        }
    });
    let request = CandidateApprovalRequest {
        automatic: false,
        socket_path,
        workspace,
        model: RepairModel::ClaudeOpus,
        title: "test".to_owned(),
        candidate,
        authorization: CandidateApprovalAuthorization::BuildAttestation,
    };

    let result = complete_candidate_approval(request);

    assert_eq!(result.proposal_id.as_deref(), Some("proposal-82"));
    assert!(matches!(
        result.outcome,
        Err(CandidateApprovalFailure::Approval(ref error))
            if error.contains("approval unavailable")
    ));
    manager.join().unwrap();
}

#[test]
fn manager_repair_status_recovers_a_concluded_repair_chat() {
    let identity = "00000000000000000000000000000006";
    let base_oid = "1".repeat(40);
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot
        .repairs
        .push(seeddesk_workflow::merge_manager_protocol::RepairRecord {
            repositories: Vec::new(),
            operation_id: "repair-1".to_owned(),
            operation:
                seeddesk_workflow::merge_manager_protocol::GitOperationKind::ValidationFailure,
            proposal_id: None,
            backend: RepairBackend::Codex.into(),
            model: RepairModel::CodexSol,
            exhausted_terminal_models: Vec::new(),
            unknown_usage_terminal_failures: Vec::new(),
            clean_validation_retry: false,
            returned_results: 0,
            failure: None,
            before_oid: base_oid.clone(),
            target_oid: base_oid.clone(),
            resulting_oid: None,
            status: RepairStatus::AwaitingDecision,
            attempt: 1,
            created_unix_ms: 1,
            repair_chat: Some(
                seeddesk_workflow::merge_manager_protocol::RepairChatBinding {
                    repositories: Vec::new(),
                    chat_id: format!("mutator/{identity}/chat-7"),
                    worktree: PathBuf::from("/worktrees/chat-7"),
                    base_oid,
                },
            ),
            instruction_id: None,
            notice: None,
        });
    assert!(!merge_repair_concluded(&snapshot, identity));
    assert!(
        merge_repair_concluded(&snapshot, "ffffffffffffffffffffffffffffffff"),
        "another chat's open repair concludes nothing here"
    );

    snapshot.repairs[0].status = RepairStatus::Approved;
    snapshot.repairs[0].resulting_oid = Some("3".repeat(40));
    assert!(
        merge_repair_concluded(&snapshot, identity),
        "the manager's durable terminal status keeps the action hidden after a restart"
    );
}

#[test]
fn the_chat_identity_is_recovered_from_exactly_a_chat_branch() {
    assert_eq!(
        chat_identity_in_proposal("mutator/00000000000000000000000000000006/chat-7"),
        Some("00000000000000000000000000000006")
    );
    for foreign in [
        "main",
        "mutator/00000000000000000000000000000006",
        "mutator/0000000000000000000000000000000A/chat-7",
        "mutator/0000000000000000000000000000006/chat-7",
        "mutator/00000000000000000000000000000006/branch-7",
        "mutator/00000000000000000000000000000006/chat-",
        "mutator/00000000000000000000000000000006/chat-x",
    ] {
        assert_eq!(chat_identity_in_proposal(foreign), None, "{foreign}");
    }
}

#[test]
fn withdrawing_a_queued_proposal_names_the_exact_record() {
    let temporary = TempDir::new().unwrap();
    let socket_path = temporary.path().join("manager.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let manager = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        let request = serde_json::from_str::<ManagerRequest>(&line).unwrap();
        assert!(matches!(
            request,
            ManagerRequest::Act {
                action: ManagerAction::WithdrawProposal { proposal_id }
            } if proposal_id == "proposal-queued"
        ));
        serde_json::to_writer(
            &mut stream,
            &ManagerResponse::ActionAccepted {
                proposal_id: Some("proposal-queued".to_owned()),
                operation_id: None,
                message: "proposal withdrawn".to_owned(),
            },
        )
        .unwrap();
        stream.write_all(b"\n").unwrap();
    });

    withdraw_proposal(&socket_path, "proposal-queued").unwrap();
    manager.join().unwrap();
}

#[test]
fn automatic_candidate_approval_labels_both_submission_and_approval() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 83).unwrap();
    let candidate = test_candidate(&workspace, None, None);
    let socket_path = temporary.path().join("automatic-manager.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let manager = thread::spawn(move || {
        for step in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request = serde_json::from_str::<ManagerRequest>(&line).unwrap();
            if step == 0 {
                assert!(matches!(
                    request,
                    ManagerRequest::Act {
                        action: ManagerAction::SubmitProposal {
                            automatic: true,
                            ..
                        }
                    }
                ));
            } else {
                assert!(matches!(
                    request,
                    ManagerRequest::Act {
                        action: ManagerAction::ApproveAutomaticProposal {
                            expected_candidate_id: None,
                            activation_token: None,
                            ..
                        }
                    }
                ));
            }
            serde_json::to_writer(
                &mut stream,
                &ManagerResponse::ActionAccepted {
                    proposal_id: Some("automatic-83".to_owned()),
                    operation_id: None,
                    message: "accepted".to_owned(),
                },
            )
            .unwrap();
            stream.write_all(b"\n").unwrap();
        }
    });
    let result = complete_candidate_approval(CandidateApprovalRequest {
        automatic: true,
        socket_path,
        workspace,
        model: RepairModel::ClaudeOpus,
        title: "automatic test".to_owned(),
        candidate,
        authorization: CandidateApprovalAuthorization::BuildAttestation,
    });
    assert!(result.outcome.is_ok(), "{:?}", result.outcome);
    manager.join().unwrap();
}

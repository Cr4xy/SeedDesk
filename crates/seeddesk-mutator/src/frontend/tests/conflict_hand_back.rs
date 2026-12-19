use super::*;
use crate::frontend::conflict_hand_back::{
    conflict_hand_back, ConflictChatView, ConflictHandBackDriver, HandBackOutcome,
    CONFLICT_HAND_BACK_HOLD,
};
use crate::RepositoryConflictMerge;
use seeddesk_workflow::merge_manager_protocol::{RepairModel, RepositoryCommit};

const PROPOSAL: &str = "1111111111111111111111111111111111111111";
const RESOLUTION: &str = "2222222222222222222222222222222222222222";
const LATER: &str = "3333333333333333333333333333333333333333";

fn conflict(changes_seeddesk: bool, repositories: &[(&str, &str)]) -> ProposalConflictDispatch {
    ProposalConflictDispatch {
        chat_id: "mutator/0123456789abcdef0123456789abcdef/chat-7".to_owned(),
        proposal_model: RepairModel::CodexSol,
        operation_id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
        proposal_id: "proposal-1".to_owned(),
        proposal_oid: PROPOSAL.to_owned(),
        changes_seeddesk,
        integration_oid: "4".repeat(40),
        notice: None,
        repositories: repositories
            .iter()
            .map(|(name, proposal_oid)| RepositoryConflictMerge {
                name: (*name).to_owned(),
                proposal_oid: (*proposal_oid).to_owned(),
                integration_oid: "5".repeat(40),
            })
            .collect(),
    }
}

fn resting_on(head: &str) -> ConflictChatView {
    ConflictChatView {
        host_running: true,
        at_rest: true,
        build_ready: true,
        dirty: false,
        head_oid: head.to_owned(),
        app_heads: Vec::new(),
    }
}

/// The whole rule: a resolution goes back once the chat's own gate accepted
/// exactly what it stands on and nothing runs in it, and not a moment
/// sooner, so the manager's gate never runs beside the chat's.
#[test]
fn a_resolution_goes_back_only_once_its_chat_gated_it_and_came_to_rest() {
    let conflict = conflict(true, &[]);
    let handed = conflict_hand_back(&conflict, &resting_on(RESOLUTION))
        .expect("a gated resolution at rest is handed back");
    assert_eq!(handed.commit_oid.as_deref(), Some(RESOLUTION));
    assert_eq!(handed.operation_id, conflict.operation_id);
    assert_eq!(handed.proposal_id, conflict.proposal_id);
    assert_eq!(handed.chat_id, conflict.chat_id);
    assert!(handed.repositories.is_empty());

    for (why, chat) in [
        (
            "its gate has not accepted it",
            ConflictChatView {
                build_ready: false,
                ..resting_on(RESOLUTION)
            },
        ),
        (
            "something still runs in it",
            ConflictChatView {
                at_rest: false,
                ..resting_on(RESOLUTION)
            },
        ),
        (
            "it has uncommitted changes",
            ConflictChatView {
                dirty: true,
                ..resting_on(RESOLUTION)
            },
        ),
        (
            "its host is not running",
            ConflictChatView {
                host_running: false,
                ..resting_on(RESOLUTION)
            },
        ),
        ("it has resolved nothing yet", resting_on(PROPOSAL)),
    ] {
        assert_eq!(conflict_hand_back(&conflict, &chat), None, "{why}");
    }
}

/// A proposal with asset repository work hands back the chat's commit in each
/// repository the conflict reaches, and one with work there alone names no
/// SeedDesk commit at all.
#[test]
fn asset_repository_work_is_handed_back_beside_seeddesk_or_alone() {
    let conflict = conflict(false, &[("sketches", PROPOSAL)]);
    let mut chat = resting_on(PROPOSAL);
    chat.app_heads = vec![
        ("sketches".to_owned(), RESOLUTION.to_owned()),
        ("elsewhere".to_owned(), LATER.to_owned()),
    ];
    let handed = conflict_hand_back(&conflict, &chat).unwrap();
    assert_eq!(handed.commit_oid, None);
    assert_eq!(
        handed.repositories,
        vec![RepositoryCommit {
            name: "sketches".to_owned(),
            oid: RESOLUTION.to_owned(),
        }]
    );

    chat.app_heads = vec![("sketches".to_owned(), PROPOSAL.to_owned())];
    assert_eq!(
        conflict_hand_back(&conflict, &chat),
        None,
        "nothing in the repository the conflict reaches has moved"
    );
    chat.app_heads.clear();
    assert_eq!(
        conflict_hand_back(&conflict, &chat),
        None,
        "a chat without a worktree where the conflict is has nothing to hand back"
    );
}

/// An answered revision is never sent again for its delegation, a refused
/// one waits out its hold, and a newer revision goes at once.
#[test]
fn the_driver_hands_each_revision_back_once_and_retries_a_refusal_after_its_hold() {
    let start = seeddesk_core::clock::behaviour();
    let conflict = conflict(true, &[]);
    let first = conflict_hand_back(&conflict, &resting_on(RESOLUTION)).unwrap();
    let later = conflict_hand_back(&conflict, &resting_on(LATER)).unwrap();
    let mut driver = ConflictHandBackDriver::default();
    assert!(driver.due(&first, start));

    let (sender, receiver) = mpsc::sync_channel(1);
    driver.sent(first.clone(), HandBackOutcome::Sent(receiver));
    assert!(!driver.due(&first, start), "one hand-back is on its way");
    assert!(
        !driver.due(&later, start),
        "one hand-back per delegation at a time"
    );
    assert!(driver.receive(start).is_empty(), "nothing has answered yet");

    sender
        .send(Err(anyhow::anyhow!("not settled yet")))
        .unwrap();
    let answers = driver.receive(start);
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].0, first);
    assert!(!driver.due(&first, start));
    assert!(driver.due(&first, start + CONFLICT_HAND_BACK_HOLD));
    assert!(driver.due(&later, start), "a newer revision does not wait");

    let (sender, receiver) = mpsc::sync_channel(1);
    driver.sent(first.clone(), HandBackOutcome::Sent(receiver));
    sender.send(Ok("returned to the queue".to_owned())).unwrap();
    assert_eq!(driver.receive(start).len(), 1);
    assert!(!driver.due(&first, start + CONFLICT_HAND_BACK_HOLD * 10));
    assert!(driver.due(&later, start));

    driver.retain(&[]);
    assert!(
        driver.due(&first, start),
        "a delegation the manager no longer names is forgotten"
    );
}

/// The window running the manager hands back a conflicted chat's exact delegation, chat, and
/// revision only after its own gate accepts it and its agent rests, never re-sending an answered
/// revision.
#[test]
fn the_window_hands_a_gated_resolution_back_once_its_chat_is_at_rest() {
    use crate::frontend::headless::HeadlessMutator;
    use seeddesk_workflow::merge_manager_protocol::{
        ManagerAction, ManagerRequest, ManagerResponse,
    };
    use std::io::{BufRead as _, Write as _};

    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let sockets = tempfile::tempdir().unwrap();
    let socket_path = sockets.path().join("merge-manager.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
    headless.mutator.merge_manager.socket_path = Some(socket_path);
    let identity = "0000000000000000000000000000c0f1";
    let index = headless.store_chat(identity);
    let chat_id = headless.mutator.chats[index].shared.branch.clone();
    let operation_id = "550e8400-e29b-41d4-a716-446655440000";
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot.proposals.push(test_proposal(
        &chat_id,
        ProposalStatus::Conflict {
            operation_id: operation_id.to_owned(),
            integration_oid: "d".repeat(40),
            notice: None,
            repositories: Vec::new(),
        },
    ));
    let conflicts = proposal_conflict_dispatches(&snapshot);
    assert_eq!(conflicts.len(), 1);
    // The window has handed the delegation to its chat, whose agent has
    // committed a resolution and come to rest with its gate still owed.
    headless
        .mutator
        .dispatched_proposal_conflicts
        .insert(operation_id.to_owned(), "proposal-1".to_owned());
    {
        let shared = &mut headless.mutator.chats[index].shared;
        shared.host = Some(test_host_descriptor(identity, "i-1-conflict.sock", 4343));
        shared.host_retirement_safe = true;
        shared.workspace_head_oid = RESOLUTION.to_owned();
        shared.build_ready = false;
    }
    let expected = conflict_hand_back(
        &conflicts[0],
        &ConflictChatView {
            host_running: true,
            at_rest: true,
            build_ready: true,
            dirty: false,
            head_oid: RESOLUTION.to_owned(),
            app_heads: Vec::new(),
        },
    )
    .unwrap();

    headless.mutator.hand_back_resolved_conflicts(&conflicts);
    let now = seeddesk_core::clock::behaviour();
    assert!(
        headless
            .mutator
            .conflict_hand_back_driver
            .due(&expected, now),
        "nothing goes back while the chat's gate has not accepted the resolution"
    );

    let manager = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        std::io::BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        serde_json::to_writer(
            &mut stream,
            &ManagerResponse::ActionAccepted {
                proposal_id: Some("proposal-1".to_owned()),
                operation_id: Some(operation_id.to_owned()),
                message: "returned to the queue".to_owned(),
            },
        )
        .unwrap();
        stream.write_all(b"\n").unwrap();
        serde_json::from_str::<ManagerRequest>(&line).unwrap()
    });
    headless.mutator.chats[index].shared.build_ready = true;
    headless.mutator.hand_back_resolved_conflicts(&conflicts);
    let ManagerRequest::Act {
        action:
            ManagerAction::HandBackConflictResolution {
                proposal_id,
                operation_id: answered,
                chat_id: handed_by,
                expected_commit_oid,
                expected_repositories,
            },
    } = manager.join().unwrap()
    else {
        panic!("the window asked the manager something other than a hand-back");
    };
    assert_eq!(proposal_id, "proposal-1");
    assert_eq!(answered, operation_id);
    assert_eq!(handed_by, chat_id);
    assert_eq!(expected_commit_oid.as_deref(), Some(RESOLUTION));
    assert!(expected_repositories.is_empty());

    let answers = headless
        .mutator
        .conflict_hand_back_driver
        .settle_answers(now);
    assert_eq!(answers.len(), 1);
    assert!(answers[0].1.is_ok(), "{:?}", answers[0].1);
    // Answered: the same revision is never handed back for the delegation
    // again, so the window opens no further connection to the manager.
    headless.mutator.hand_back_resolved_conflicts(&conflicts);
    assert!(!headless
        .mutator
        .conflict_hand_back_driver
        .due(&expected, now + CONFLICT_HAND_BACK_HOLD * 10));
}

#[test]
fn conflict_and_duplicate_failures_name_no_proposal_or_chat_identity() {
    use crate::frontend::polling::{duplicate_open_failure, ProposalConflictHandoffFailure};
    let error = "the chat host did not answer";
    let mut texts = [
        ProposalConflictHandoffFailure::UnknownAuthor,
        ProposalConflictHandoffFailure::HostNotStarted(error.to_owned()),
        ProposalConflictHandoffFailure::NotQueued(error.to_owned()),
    ]
    .iter()
    .map(ProposalConflictHandoffFailure::message)
    .collect::<Vec<_>>();
    for text in &texts {
        assert!(text.starts_with("This chat's submitted changes have a merge conflict"));
    }
    texts.push(duplicate_open_failure(&anyhow::anyhow!(error)));
    assert!(texts.last().unwrap().contains("chat list"));
    for text in texts {
        assert!(
            !text.contains("Proposal ") && !text.contains("manager record"),
            "{text}"
        );
        assert!(
            !text
                .split(|c: char| !c.is_ascii_hexdigit())
                .any(|word| word.len() >= 16),
            "{text}"
        );
    }
}

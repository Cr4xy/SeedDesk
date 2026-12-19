//! Trusted person decision retry, queue priority, host startup, and token
//! supersession invariants (`frontend/decisions.rs`).

use super::headless::window_awaiting_confirmation;
use super::*;
use crate::frontend::headless::{accepted_host_command, HeadlessMutator};
use crate::questions::{Question, QuestionCard, QuestionOption, QuestionOrigin, QuestionState};
use seeddesk_core::window_access::WindowSessionCommand;

const CHAT: &str = "000000000000000000000000000de715";

/// What a chat host answers while it is restoring its history, updating
/// itself or looking at its files after a turn: nothing was applied, and the
/// same request may come again.
pub(super) fn busy(request: &FrontendHostOperationRequest) -> ChatHostWireResponse {
    let mut response = chat_host_error_response(
        Some(request.request_id.clone()),
        &request.host.guardian_epoch,
        1,
        "this chat is busy looking at its files after the last turn",
    );
    response.retryable = true;
    response
}

fn refused(request: &FrontendHostOperationRequest, why: &str) -> ChatHostWireResponse {
    chat_host_error_response(
        Some(request.request_id.clone()),
        &request.host.guardian_epoch,
        1,
        why,
    )
}

fn window_with_a_running_chat() -> (HeadlessMutator, usize) {
    let mut headless = HeadlessMutator::open_with_providers();
    let index = headless.store_chat(CHAT);
    headless.attach_host(index);
    headless.mutator.chats[index].shared.owner_active = true;
    headless.mutator.select_chat(index);
    headless.focus();
    headless.draw();
    while headless.host_request().is_some() {}
    (headless, index)
}

fn decision_request(headless: &mut HeadlessMutator) -> Option<FrontendHostOperationRequest> {
    std::iter::from_fn(|| headless.host_request())
        .find(|request| !matches!(request.command, ChatHostWireCommand::Snapshot { .. }))
}

fn question_card(key: &str) -> QuestionCard {
    QuestionCard {
        key: key.to_owned(),
        connection: "connection".into(),
        thread: "root".into(),
        turn: "turn".into(),
        item: key.to_owned(),
        delegated: false,
        origin: QuestionOrigin::AsyncMessage,
        state: QuestionState::Pending,
        reply: None,
        replied_at_unix_ms: None,
        routing: Default::default(),
        wishlist: None,
        dependency_approval: None,
        questions: vec![Question {
            id: "q".into(),
            header: "Direction".into(),
            text: "Which direction?".into(),
            options: vec![QuestionOption {
                label: "Left".into(),
                description: "Keep it beside the list".into(),
            }],
        }],
    }
}

fn press_question(headless: &mut HeadlessMutator, control: QuestionControl) {
    headless.mutator.prepare_question_frame();
    headless.mutator.frames.invalidate();
    headless.draw();
    headless.advance(Duration::from_millis(500));
    headless.mutator.advance_question_presentation();
    let (_, _, area) = headless.mutator.question_geometry(control);
    assert_eq!(
        headless.mutator.question_target(middle(area)),
        Some(ClickTarget::Question(control))
    );
    headless.click_area(area);
}

fn send_question(
    headless: &mut HeadlessMutator,
    card: usize,
    text: &str,
) -> FrontendHostOperationRequest {
    press_question(headless, QuestionControl::Open(card, 0));
    headless.press_key(Keysym::a, Some(text));
    press_question(headless, QuestionControl::Send);
    assert!(headless.mutator.active_question_panel().is_none());
    decision_request(headless).expect("the card's answer reaches the host")
}

fn panel<'a>(
    headless: &'a HeadlessMutator,
    key: &str,
) -> &'a super::super::questions::QuestionPanel {
    headless
        .mutator
        .question_panels
        .iter()
        .find(|panel| panel.card.key == key)
        .expect("the pending card keeps its answer")
}

fn status_check() -> ChatHostWireCommand {
    ChatHostWireCommand::Snapshot {
        since_revision: None,
        after_transcript_ordinal: None,
        merge_manager_hold: None,
        question_routing: None,
        merge_manager_socket: None,
    }
}

fn fill_host_queue(headless: &mut HeadlessMutator, index: usize) {
    for _ in 0..MAX_FRONTEND_HOST_OPERATIONS {
        if headless
            .mutator
            .request_private_chat_host(index, status_check())
            .is_err()
        {
            break;
        }
    }
    for _ in 0..MAX_FRONTEND_HOST_OPERATIONS {
        if headless
            .mutator
            .request_private_chat_host(index, ChatHostWireCommand::StopBackgroundTasks)
            .is_err()
        {
            break;
        }
    }
}

fn answer_to(request: &FrontendHostOperationRequest) -> Option<(&str, &[String])> {
    match &request.command {
        ChatHostWireCommand::QuestionReply {
            key,
            answers: Some(answers),
        } => Some((key, answers)),
        _ => None,
    }
}

fn allow_is_offered(headless: &mut HeadlessMutator, index: usize) -> Area {
    headless.mutator.chats[index].shared.window_control = Some(window_awaiting_confirmation(
        "0000000000000000000000000000bbbb",
        9,
        3,
    ));
    headless.mutator.frames.invalidate();
    headless.draw();
    headless.advance(Duration::from_millis(500));
    crate::takeover_buttons(
        headless.mutator.width,
        headless.mutator.height,
        headless.mutator.chats[index]
            .shared
            .window_control
            .as_ref()
            .expect("a window awaits confirmation"),
    )
    .into_iter()
    .find(|(action, _)| *action == TakeoverAction::Allow)
    .map(|(_, area)| area)
    .expect("the panel offers Allow")
}

fn vm_control(headless: &HeadlessMutator) -> (String, Area) {
    let (width, height) = (
        i32::try_from(headless.mutator.width).unwrap(),
        i32::try_from(headless.mutator.height).unwrap(),
    );
    let (label, _, area) =
        headless
            .mutator
            .widget_target_geometry(ClickTarget::VmControl, (0.0, 0.0), width, height);
    (label, area)
}

fn window_with_a_chat_that_has_no_host() -> (HeadlessMutator, usize) {
    let mut headless = HeadlessMutator::open_with_guardian_and_providers();
    let index = headless.store_chat(CHAT);
    headless.mutator.select_chat(index);
    headless.focus();
    headless.draw();
    assert!(headless.mutator.chats[index].shared.host.is_none());
    (headless, index)
}

fn window_with_a_chat_whose_host_is_gone(
    owner_active: bool,
    liveness: SharedLiveness,
) -> (HeadlessMutator, usize) {
    let mut headless = HeadlessMutator::open_with_guardian_and_providers();
    let index = headless.store_started_chat(CHAT, "Earlier conversation");
    headless.attach_host(index);
    headless.mutator.chats[index].shared.owner_active = owner_active;
    headless.mutator.chats[index].shared.liveness = liveness;
    headless.mutator.select_chat(index);
    headless.focus();
    headless.draw();
    while headless.host_request().is_some() {}
    (headless, index)
}

fn finish_vm_grant_start(
    headless: &mut HeadlessMutator,
    index: usize,
    start: FrontendGuardianOperationRequest,
) {
    assert_eq!(
        start.operation,
        FrontendGuardianOperation::Start {
            purpose: FrontendHostStartPurpose::VmControl,
            prior_incarnation_inactive: true,
        }
    );
    assert!(headless.guardian_request().is_none());
    assert!(decision_request(headless).is_none());
    assert_eq!(vm_control(headless).0, "Granting VM");
    headless.answer_guardian(
        start,
        test_host_descriptor(CHAT, "i-replacement.sock", std::process::id()),
    );
    let grant = decision_request(headless).expect("the held grant reached the new host");
    assert_eq!(grant.host.ipc_socket_name, "i-replacement.sock");
    assert!(matches!(
        &grant.command,
        ChatHostWireCommand::VmControl {
            action: VmControlActionWire::Grant,
        }
    ));
    assert!(headless.mutator.chats[index]
        .shared
        .vm_decision_awaiting_host
        .is_none());
    let accepted = accepted_host_command(&grant, "The VM lab was granted.");
    headless.answer_host(grant, accepted);
    headless.mutator.poll_frontend_host_operations();
    assert!(decision_request(headless).is_none());
    assert_eq!(headless.mutator.notice, None);
}

#[test]
fn swapping_the_candidate_between_press_and_release_never_merges_the_new_head() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_a_running_chat();
    let control = header_action_area(window.mutator.sidebar_width, window.mutator.width);
    let shared = &mut window.mutator.chats[index].shared;
    shared.workspace_head_oid = "a".repeat(40);
    shared.candidate_action = Some(CandidateAction::MergeUnreviewed);
    window.mutator.frames.invalidate();
    window.draw();
    window.press_and_hold(middle(control));
    window.mutator.chats[index].shared.workspace_head_oid = "b".repeat(40);
    window.mutator.frames.invalidate();
    window.draw();
    window.let_go(middle(control));
    assert!(decision_request(&mut window).is_none());
    window.click_area(control);
    assert!(matches!(
        decision_request(&mut window).unwrap().command,
        ChatHostWireCommand::Candidate { .. }
    ));
}

#[test]
fn granting_a_vm_requires_deliberate_input_on_the_presented_control() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = window_with_a_running_chat();
    let target = reader_target_at(&window, middle(vm_control(&window).1));
    assert!(!window
        .mutator
        .reader_press(&target, &seeddesk_ui::accessibility::Action::Press));
    window.press_key(Keysym::F6, None);
    walk_ring_to(&mut window, ClickTarget::VmControl);
    window.press_key(Keysym::space, Some(" "));
    window.press_key(Keysym::Return, None);
    assert!(decision_request(&mut window).is_none());
    window.hold_key(Keysym::Return, None);
    window.hold_for(Duration::from_millis(1100), Duration::from_millis(20));
    window.release_key();
    assert!(matches!(
        decision_request(&mut window).unwrap().command,
        ChatHostWireCommand::VmControl {
            action: VmControlActionWire::Grant
        }
    ));
    assert!(decision_request(&mut window).is_none());
}

#[test]
fn candidate_refusal_retry_and_auto_merge_wait() {
    seeddesk_test_seal::seal_test!();
    // 1. Busy refusal with mark_not_executed() frees a subsequent Shift override press;
    //    busy refusal without execution certainty replays the exact request_id and command.
    let (mut window, index) = window_with_a_running_chat();
    let control = header_action_area(window.mutator.sidebar_width, window.mutator.width);
    window.mutator.chats[index].shared.candidate_action = Some(CandidateAction::MergeUnreviewed);
    window.mutator.frames.invalidate();
    window.draw();
    window.click_area(control);
    window.settle();
    let first = decision_request(&mut window).expect("ordinary Merge press");
    assert!(matches!(
        first.command,
        ChatHostWireCommand::Candidate {
            action: CandidateAction::MergeUnreviewed,
            request: CandidateRequest::Ordinary,
            ..
        }
    ));
    let first_id = first.request_id.clone();
    let mut response = busy(&first);
    response.mark_not_executed();
    window.answer_host(first, response);
    window.mutator.poll_frontend_host_operations();
    assert!(window.mutator.notice.is_some());
    assert!(!window.mutator.chats[index]
        .shared
        .pending_host_operations
        .contains_key(&FrontendHostOperationKind::Candidate));

    {
        let shared = &mut window.mutator.chats[index].shared;
        shared.candidate_action = None;
        shared.unreviewed_candidate_action = Some(CandidateAction::MergeUnreviewed);
        shared.blocked_try_reason = Some("This session runs an older desktop.".to_owned());
    }
    window.hold_modifiers(Modifiers {
        shift: true,
        ..Modifiers::default()
    });
    window.draw();
    window.advance(seeddesk_ui::appearance::TARGET_SETTLE);
    window.click_area(control);
    window.settle();
    let second = decision_request(&mut window).expect("Shift Merge press");
    assert!(matches!(
        second.command,
        ChatHostWireCommand::Candidate {
            action: CandidateAction::MergeUnreviewed,
            request: CandidateRequest::UnreviewedMerge,
            ..
        }
    ));
    assert_ne!(second.request_id, first_id);
    let accepted = accepted_host_command(&second, "queued");
    window.answer_host(second, accepted);
    window.mutator.poll_frontend_host_operations();
    assert!(!window.mutator.chats[index]
        .shared
        .pending_host_operations
        .contains_key(&FrontendHostOperationKind::Candidate));

    window.hold_modifiers(Modifiers::default());
    window.mutator.notice = None;
    {
        let shared = &mut window.mutator.chats[index].shared;
        shared.candidate_action = Some(CandidateAction::MergeUnreviewed);
        shared.unreviewed_candidate_action = None;
        shared.blocked_try_reason = None;
    }
    window.draw();
    window.advance(seeddesk_ui::appearance::TARGET_SETTLE);
    window.click_area(control);
    window.settle();
    let first = decision_request(&mut window).expect("Merge press");
    let first_id = first.request_id.clone();
    let first_command = first.command.clone();
    let refusal = busy(&first);
    window.answer_host(first, refusal);
    window.mutator.poll_frontend_host_operations();
    assert!(window.mutator.chats[index]
        .shared
        .pending_host_operations
        .contains_key(&FrontendHostOperationKind::Candidate));
    window.draw();
    window.advance(seeddesk_ui::appearance::TARGET_SETTLE);
    window.click_area(control);
    window.settle();
    let retry = decision_request(&mut window).expect("replayed Merge press");
    assert_eq!(retry.request_id, first_id);
    assert_eq!(retry.command, first_command);
    let accepted = accepted_host_command(&retry, "queued");
    window.answer_host(retry, accepted);
    window.mutator.poll_frontend_host_operations();
    assert!(!window.mutator.chats[index]
        .shared
        .pending_host_operations
        .contains_key(&FrontendHostOperationKind::Candidate));

    // 2. Automatic merge waits quietly for a busy host's new offer across all 3 actions.
    for action in [
        CandidateAction::MergeUnreviewed,
        CandidateAction::MergeDocumentation,
        CandidateAction::Approve,
    ] {
        let mut window = HeadlessMutator::open();
        let index = window.store_started_chat(CHAT, "merge it when its gate passes");
        window.attach_host(index);
        window.mutator.chats[index].shared.owner_active = true;
        let other = window.store_chat("000000000000000000000000000de716");
        window.mutator.select_chat(other);
        window.mutator.set_chat_auto_merge(index, true);
        window.settle_filesystem();
        window.mutator.merge_manager.socket_path = Some(PathBuf::from("/manager.sock"));
        {
            let entry = &mut window.mutator.chats[index];
            entry.chat.status = ChatStatus::Ready;
            entry.shared.workspace_head_oid = "a".repeat(40);
            entry.shared.root_code_changes =
                seeddesk_workflow::preview_closure::RootCodeChanges::Known { paths: Vec::new() };
            entry.shared.candidate_action = Some(action);
        }
        window.mutator.dispatch_due_auto_merges();
        let first = decision_request(&mut window).expect("background merge");
        assert!(matches!(
            first.command,
            ChatHostWireCommand::Candidate {
                request: CandidateRequest::AutomaticMerge,
                ..
            }
        ));
        let first_id = first.request_id.clone();
        let host = first.host.clone();
        let mut response = busy(&first);
        response.error =
            Some("this chat is busy bringing in the latest project changes.".to_owned());
        response.mark_not_executed();
        window.mutator.notice = Some(Notice::raw("An unrelated notice.".to_owned()));
        window.answer_host(first, response);
        window.mutator.poll_frontend_host_operations();
        assert_eq!(window.mutator.active_chat, Some(other));
        assert_eq!(
            window.mutator.notice.as_ref().and_then(Notice::raw_text),
            Some("An unrelated notice.")
        );
        assert!(window.mutator.chats[index]
            .shared
            .reported_failure
            .is_none());
        assert!(!window.mutator.attention_chats().contains(&index));
        assert!(window.mutator.chats[index]
            .shared
            .auto_merge_requested
            .is_none());
        window.mutator.dispatch_due_auto_merges();
        let requests = std::iter::from_fn(|| window.host_request()).collect::<Vec<_>>();
        assert!(requests
            .iter()
            .all(|r| matches!(r.command, ChatHostWireCommand::Snapshot { .. })));
        let mut pending_account = requests.into_iter().find(|r| r.identity == CHAT);

        let mut account = |window: &mut HeadlessMutator, fenced: bool, head: &str| {
            let request = pending_account.take().unwrap_or_else(|| {
                window.mutator.chats[index].shared.probe_requested = true;
                window.mutator.probe_shared_chat_at(index);
                window.host_request().expect("snapshot probe")
            });
            let mut response = test_snapshot_response(String::new());
            response.request_id = Some(request.request_id.clone());
            response.guardian_epoch = host.guardian_epoch.clone();
            response.revision = if fenced { 2 } else { 3 };
            let Some(ChatHostWirePayload::Snapshot { snapshot }) = response.payload.as_mut() else {
                unreachable!()
            };
            snapshot.identity = CHAT.to_owned();
            snapshot.host_pid = host.host_pid;
            snapshot.revision = response.revision;
            snapshot.status = "ready".to_owned();
            snapshot.submission_fenced = fenced;
            snapshot.workspace_head_oid = head.to_owned();
            snapshot.root_code_changes =
                seeddesk_workflow::preview_closure::RootCodeChanges::Known { paths: Vec::new() };
            snapshot.build_ready = !fenced;
            snapshot.candidate_action = (!fenced).then_some(CandidateAction::MergeDocumentation);
            window.answer_host(request, response);
            window.mutator.poll_frontend_host_operations();
        };
        account(&mut window, true, &"a".repeat(40));
        assert!(decision_request(&mut window).is_none());
        assert!(!window.mutator.attention_chats().contains(&index));
        let head = if action == CandidateAction::MergeUnreviewed {
            'a'
        } else {
            'b'
        };
        account(&mut window, false, &head.to_string().repeat(40));
        let retry = decision_request(&mut window).expect("fresh offer auto-merges");
        assert_ne!(retry.request_id, first_id);
        assert!(matches!(
            retry.command,
            ChatHostWireCommand::Candidate {
                action: CandidateAction::MergeDocumentation,
                request: CandidateRequest::AutomaticMerge,
                ..
            }
        ));
        let accepted = accepted_host_command(&retry, "queued");
        window.answer_host(retry, accepted);
        window.mutator.poll_frontend_host_operations();
        assert!(
            window.mutator.chats[index]
                .shared
                .auto_merge_requested
                .as_ref()
                .unwrap()
                .accepted
        );
        assert!(decision_request(&mut window).is_none());
        assert_eq!(
            window.mutator.notice.as_ref().and_then(Notice::raw_text),
            Some("An unrelated notice.")
        );
    }
}

#[test]
fn question_reply_retry_and_card_retirement() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, index) = window_with_a_running_chat();

    // 1. Recovered question video preview failure is reported only when the card is opened.
    let card = question_card("recovered-video");
    headless.mutator.chats[index].shared.questions = vec![card.clone()];
    let mark = char::from_u32(PICTURE_MARK_FIRST).unwrap();
    let text = mark.to_string();
    let saved = crate::DurableQuestionDraft {
        recovery_id: uuid::Uuid::new_v4().hyphenated().to_string(),
        chat: CHAT.to_owned(),
        card,
        agent: headless.mutator.chats[index].chat.agent,
        page: 0,
        unconfirmed: false,
        answers: vec![crate::DurableQuestionAnswer {
            choice: None,
            editor: crate::DurableEditorDraft {
                text: text.clone(),
                caret: text.len(),
                anchor: text.len(),
                stages: Vec::new(),
                pictures: vec![crate::DurableDraftPicture {
                    mark,
                    attachment_chat: Some(CHAT.to_owned()),
                    leaf: Some("broken.mp4".to_owned()),
                    stage: None,
                    widget: None,
                    chat: None,
                    wishlist: None,
                }],
            },
        }],
    };
    let recovered = crate::frontend::questions::QuestionPanel::from_recovery(
        &headless.mutator.chat_store,
        &saved,
        &test_font(),
        &mut |_| anyhow::bail!("invalid video"),
    )
    .unwrap();
    assert!(recovered.answers[0].recovery_notice.is_some());
    headless.mutator.question_panels.push(recovered);
    headless.mutator.notice = None;
    headless.mutator.poll_frontend_drafts();
    assert!(headless.mutator.notice.is_none());
    press_question(&mut headless, QuestionControl::Open(0, 0));
    headless.mutator.poll_frontend_drafts();
    assert!(headless.mutator.notice.is_some());
    assert!(headless.mutator.question_panels[0].answers[0]
        .recovery_notice
        .is_none());
    headless.mutator.notice = None;
    headless.mutator.poll_frontend_drafts();
    assert!(headless.mutator.notice.is_none());
    headless.mutator.question_panels.clear();

    // 2. Two busy replies retry independently; terminal refusal re-arms only its card.
    headless.mutator.chats[index].shared.questions = vec![question_card("a"), question_card("b")];
    let a = send_question(&mut headless, 0, "A's answer");
    let b = send_question(&mut headless, 1, "B's answer");
    let expected = [a.command.clone(), b.command.clone()];
    for request in [a, b] {
        let refusal = busy(&request);
        headless.answer_host(request, refusal);
    }
    headless.mutator.poll_frontend_host_operations();
    assert_eq!(headless.mutator.chats[index].shared.busy_decisions.len(), 2);
    assert!(panel(&headless, "a").submitted && panel(&headless, "b").submitted);
    headless.advance(Duration::from_millis(250));
    headless.mutator.poll_frontend_host_operations();
    let a = decision_request(&mut headless).unwrap();
    let b = decision_request(&mut headless).unwrap();
    assert_eq!([a.command.clone(), b.command.clone()], expected);
    assert!(decision_request(&mut headless).is_none());
    let accepted = accepted_host_command(&b, "question_reply");
    headless.answer_host(b, accepted);
    let refusal = refused(&a, "the reply could not be taken");
    headless.answer_host(a, refusal);
    headless.mutator.poll_frontend_host_operations();
    assert!(headless.mutator.chats[index]
        .shared
        .busy_decisions
        .is_empty());
    assert!(!panel(&headless, "a").submitted && panel(&headless, "a").error.is_some());
    assert_eq!(panel(&headless, "a").replies().unwrap(), ["A's answer"]);
    assert!(panel(&headless, "b").submitted && panel(&headless, "b").error.is_none());

    press_question(&mut headless, QuestionControl::Open(0, 0));
    press_question(&mut headless, QuestionControl::Send);
    let retry = decision_request(&mut headless).expect("A can be sent again");
    assert_eq!(retry.command, expected[0]);
    let accepted = accepted_host_command(&retry, "question_reply");
    headless.answer_host(retry, accepted);
    headless.mutator.poll_frontend_host_operations();
    for card in &mut headless.mutator.chats[index].shared.questions {
        card.state = QuestionState::Answered;
        card.reply = Some(vec![format!("{}'s answer", card.key.to_uppercase())]);
    }
    headless.mutator.reconcile_question_panel();
    assert!(headless.mutator.question_panels.is_empty());
    headless.advance(Duration::from_secs(5));
    headless.mutator.poll_frontend_host_operations();
    assert!(decision_request(&mut headless).is_none());

    // 3. Busy question replies stay submitted past the ordinary control budget.
    headless.mutator.chats[index].shared.questions = vec![question_card("c"), question_card("d")];
    let c = send_question(&mut headless, 0, "C's answer");
    let d = send_question(&mut headless, 1, "D's answer");
    let command = c.command.clone();
    let refusal = busy(&c);
    headless.answer_host(c, refusal);
    headless.mutator.poll_frontend_host_operations();
    headless.advance(BUSY_DECISION_RETRY_BUDGET * 2);
    headless.mutator.poll_frontend_host_operations();
    let again = decision_request(&mut headless).unwrap();
    assert_eq!(again.command, command);
    let r1 = busy(&again);
    headless.answer_host(again, r1);
    let r2 = busy(&d);
    headless.answer_host(d, r2);
    headless.mutator.poll_frontend_host_operations();
    assert!(panel(&headless, "c").submitted && panel(&headless, "c").error.is_none());
    assert_eq!(panel(&headless, "c").replies().unwrap(), ["C's answer"]);
    assert!(panel(&headless, "d").submitted && panel(&headless, "d").error.is_none());
    assert_eq!(headless.mutator.chats[index].shared.busy_decisions.len(), 2);
    headless.advance(BUSY_DECISION_RETRY_MAX_DELAY);
    headless.mutator.poll_frontend_host_operations();
    let c = decision_request(&mut headless).unwrap();
    let d = decision_request(&mut headless).unwrap();
    assert_eq!(c.command, command);
    for request in [c, d] {
        let accepted = accepted_host_command(&request, "question_reply");
        headless.answer_host(request, accepted);
    }
    headless.mutator.poll_frontend_host_operations();
    assert!(headless.mutator.chats[index]
        .shared
        .busy_decisions
        .is_empty());
    headless.mutator.question_panels.clear();

    // 4. Retries for answered or missing cards are retired with inactive recovery retained.
    headless.mutator.chats[index].shared.questions = vec![question_card("e"), question_card("f")];
    let e = send_question(&mut headless, 0, "E's answer");
    let f = send_question(&mut headless, 1, "F's answer");
    for request in [e, f] {
        let refusal = busy(&request);
        headless.answer_host(request, refusal);
    }
    headless.mutator.poll_frontend_host_operations();
    assert_eq!(headless.mutator.chats[index].shared.busy_decisions.len(), 2);
    headless.mutator.chats[index].shared.questions[0].state = QuestionState::Answered;
    headless.mutator.chats[index].shared.questions.remove(1);
    headless.advance(Duration::from_millis(250));
    headless.mutator.poll_frontend_host_operations();
    assert!(headless.mutator.chats[index]
        .shared
        .busy_decisions
        .is_empty());
    assert!(decision_request(&mut headless).is_none());
    headless.mutator.reconcile_question_panel();
    assert_eq!(headless.mutator.question_panels.len(), 2);
    assert!(headless
        .mutator
        .question_panels
        .iter()
        .all(|panel| panel.inactive_recovery));
    assert_eq!(panel(&headless, "e").replies().unwrap(), ["E's answer"]);
    assert_eq!(panel(&headless, "f").replies().unwrap(), ["F's answer"]);
}

#[test]
fn question_queue_priority_and_full_queue_waiting() {
    seeddesk_test_seal::seal_test!();
    // 1. A person's answer jumps ahead of a queued Snapshot status check.
    let (mut headless, index) = window_with_a_running_chat();
    headless.mutator.chats[index].shared.questions = vec![question_card("a")];
    assert!(headless
        .mutator
        .request_private_chat_host(index, status_check())
        .is_ok());
    assert!(headless
        .mutator
        .request_private_chat_host(index, status_check())
        .is_err());
    press_question(&mut headless, QuestionControl::Open(0, 0));
    headless.press_key(Keysym::a, Some("A's answer"));
    press_question(&mut headless, QuestionControl::Send);
    let answer = headless.host_request().expect("answer goes first");
    assert_eq!(answer.personal_takeover.as_deref(), Some(CHAT));
    assert_eq!(
        answer_to(&answer),
        Some(("a", &["A's answer".to_owned()][..]))
    );
    assert!(matches!(
        headless.host_request().map(|r| r.command),
        Some(ChatHostWireCommand::Snapshot { .. })
    ));
    assert!(headless.mutator.chats[index]
        .shared
        .busy_decisions
        .is_empty());
    assert!(panel(&headless, "a").submitted && panel(&headless, "a").error.is_none());
    assert!(headless
        .mutator
        .request_private_chat_host(index, status_check())
        .is_ok());
    while headless.host_request().is_some() {}
    headless.mutator.question_panels.clear();

    // 2. Answering into a full queue waits for room — both on the initial retry and past
    //    the ordinary control budget — without dropping or faulting the card.
    for wait_past_budget in [false, true] {
        let key = if wait_past_budget { "b2" } else { "b1" };
        headless.mutator.chats[index].shared.questions = vec![question_card(key)];
        fill_host_queue(&mut headless, index);
        press_question(&mut headless, QuestionControl::Open(0, 0));
        headless.press_key(Keysym::a, Some("Held answer"));
        press_question(&mut headless, QuestionControl::Send);
        assert!(headless.mutator.active_question_panel().is_none());
        assert!(panel(&headless, key).submitted && panel(&headless, key).error.is_none());
        assert_eq!(headless.mutator.chats[index].shared.busy_decisions.len(), 1);
        if wait_past_budget {
            let mut waited = Duration::ZERO;
            while waited <= BUSY_DECISION_RETRY_BUDGET {
                headless.advance(BUSY_DECISION_RETRY_MAX_DELAY);
                headless.mutator.poll_frontend_host_operations();
                waited += BUSY_DECISION_RETRY_MAX_DELAY;
            }
            assert!(panel(&headless, key).submitted && panel(&headless, key).error.is_none());
            assert_eq!(panel(&headless, key).replies().unwrap(), ["Held answer"]);
        }
        while headless.host_request().is_some() {}
        headless.advance(if wait_past_budget {
            BUSY_DECISION_RETRY_MAX_DELAY
        } else {
            SHARED_SUBMISSION_RETRY_INITIAL
        });
        headless.mutator.poll_frontend_host_operations();
        let answer = decision_request(&mut headless).expect("held answer goes out");
        assert_eq!(
            answer_to(&answer),
            Some((key, &["Held answer".to_owned()][..]))
        );
        let accepted = accepted_host_command(&answer, "question_reply");
        headless.answer_host(answer, accepted);
        headless.mutator.poll_frontend_host_operations();
        assert!(headless.mutator.chats[index]
            .shared
            .busy_decisions
            .is_empty());
        headless.mutator.question_panels.clear();
    }

    // 3. A busy question retry hitting a full host queue waits alongside another busy reply.
    headless.mutator.chats[index].shared.questions = vec![question_card("a"), question_card("b")];
    let a = send_question(&mut headless, 0, "A's answer");
    let b = send_question(&mut headless, 1, "B's answer");
    for request in [a, b] {
        let refusal = busy(&request);
        headless.answer_host(request, refusal);
    }
    headless.mutator.poll_frontend_host_operations();
    headless.advance(SHARED_SUBMISSION_RETRY_INITIAL);
    headless.mutator.poll_frontend_host_operations();
    let a = decision_request(&mut headless).unwrap();
    let b = decision_request(&mut headless).unwrap();
    let r1 = busy(&a);
    headless.answer_host(a, r1);
    headless.mutator.poll_frontend_host_operations();
    fill_host_queue(&mut headless, index);
    headless.advance(BUSY_DECISION_RETRY_MAX_DELAY);
    let r2 = busy(&b);
    headless.answer_host(b, r2);
    headless.mutator.poll_frontend_host_operations();
    for key in ["a", "b"] {
        assert!(panel(&headless, key).submitted && panel(&headless, key).error.is_none());
    }
    assert_eq!(headless.mutator.chats[index].shared.busy_decisions.len(), 2);
    while headless.host_request().is_some() {}
    headless.advance(BUSY_DECISION_RETRY_MAX_DELAY);
    headless.mutator.poll_frontend_host_operations();
    let mut sent = Vec::new();
    while let Some(retry) = decision_request(&mut headless) {
        let (key, answers) = answer_to(&retry).expect("only held answers");
        sent.push((key.to_owned(), answers.to_vec()));
        let accepted = accepted_host_command(&retry, "question_reply");
        headless.answer_host(retry, accepted);
    }
    sent.sort();
    assert_eq!(
        sent,
        [
            ("a".to_owned(), vec!["A's answer".to_owned()]),
            ("b".to_owned(), vec!["B's answer".to_owned()]),
        ]
    );
    headless.mutator.poll_frontend_host_operations();
    assert!(headless.mutator.chats[index]
        .shared
        .busy_decisions
        .is_empty());
}

#[test]
fn busy_decision_rules_and_window_allow_retries() {
    seeddesk_test_seal::seal_test!();
    let now = seeddesk_core::clock::behaviour();
    let reply = |ok: bool, retryable: bool| {
        Ok(ChatHostWireResponse {
            version: crate::CHAT_HOST_PROTOCOL_VERSION,
            request_id: Some("r".to_owned()),
            guardian_epoch: "e".to_owned(),
            revision: 1,
            ok,
            retryable,
            error: (!ok).then(|| "this chat is busy".to_owned()),
            payload: None,
        })
    };
    let question = |key: &str| ChatHostWireCommand::QuestionReply {
        key: key.to_owned(),
        answers: Some(vec!["yes".to_owned()]),
    };
    let mut retries = Vec::new();
    assert_eq!(
        step_busy_decision(
            &mut retries,
            &ChatHostWireCommand::Stop,
            &reply(false, true),
            now
        ),
        BusyDecisionStep::Settled
    );
    assert_eq!(
        step_busy_decision(&mut retries, &question("a"), &reply(false, false), now),
        BusyDecisionStep::Settled
    );
    assert!(retries.is_empty());
    assert_eq!(
        step_busy_decision(&mut retries, &question("a"), &reply(false, true), now),
        BusyDecisionStep::RetryAt(now + Duration::from_millis(250))
    );
    assert!(matches!(
        step_busy_decision(&mut retries, &question("b"), &reply(false, true), now),
        BusyDecisionStep::RetryAt(_)
    ));
    assert_eq!(retries.len(), 2);
    let replacement = ChatHostWireCommand::QuestionReply {
        key: "a".into(),
        answers: Some(vec!["changed answer".into()]),
    };
    assert!(matches!(
        step_busy_decision(&mut retries, &replacement, &reply(false, true), now),
        BusyDecisionStep::RetryAt(_)
    ));
    assert_eq!(retries[0].command, question("b"));
    assert_eq!(retries[1].command, replacement);
    assert!(matches!(
        step_busy_decision(
            &mut retries,
            &question("b"),
            &reply(false, true),
            now + BUSY_DECISION_RETRY_BUDGET
        ),
        BusyDecisionStep::RetryAt(_)
    ));
    step_busy_decision(&mut retries, &question("b"), &reply(true, false), now);
    assert_eq!(retries.len(), 1);
    assert_eq!(
        step_busy_decision(&mut retries, &replacement, &reply(true, false), now),
        BusyDecisionStep::Settled
    );
    assert!(retries.is_empty());
    for (first, latest) in [
        (
            ChatHostWireCommand::VmControl {
                action: VmControlActionWire::Grant,
            },
            ChatHostWireCommand::VmControl {
                action: VmControlActionWire::Release,
            },
        ),
        (
            ChatHostWireCommand::WindowControl {
                request: WindowSessionCommand::Confirm {
                    window: 9,
                    label: "Scene".to_owned(),
                    tint: 0,
                },
            },
            ChatHostWireCommand::WindowControl {
                request: WindowSessionCommand::Dismiss { window: 9 },
            },
        ),
    ] {
        assert!(matches!(
            step_busy_decision(&mut retries, &first, &reply(false, true), now),
            BusyDecisionStep::RetryAt(_)
        ));
        assert!(matches!(
            step_busy_decision(&mut retries, &latest, &reply(false, true), now),
            BusyDecisionStep::RetryAt(_)
        ));
        assert_eq!(retries.len(), 1);
        assert_eq!(retries[0].command, latest);
        step_busy_decision(&mut retries, &first, &reply(true, false), now);
        assert_eq!(retries.len(), 1);
        step_busy_decision(&mut retries, &latest, &reply(true, false), now);
        assert!(retries.is_empty());
    }

    // Window Allow press: accepted directly, and retried silently when busy.
    let (mut headless, index) = window_with_a_running_chat();
    let allow = allow_is_offered(&mut headless, index);
    headless.click_area(allow);
    headless.settle();
    let confirm = decision_request(&mut headless).expect("Allow sent");
    assert!(matches!(
        &confirm.command,
        ChatHostWireCommand::WindowControl {
            request: WindowSessionCommand::Confirm { window: 9, .. },
        }
    ));
    let accepted = accepted_host_command(&confirm, "window_control");
    headless.answer_host(confirm, accepted);
    headless.mutator.poll_frontend_host_operations();
    assert_eq!(headless.mutator.notice, None);

    let allow = allow_is_offered(&mut headless, index);
    headless.click_area(allow);
    headless.settle();
    let first = decision_request(&mut headless).expect("Allow sent");
    let command = first.command.clone();
    let refusal = busy(&first);
    headless.answer_host(first, refusal);
    headless.mutator.poll_frontend_host_operations();
    assert_eq!(headless.mutator.notice, None);
    assert!(decision_request(&mut headless).is_none());
    headless.advance(Duration::from_millis(250));
    headless.mutator.poll_frontend_host_operations();
    let again = decision_request(&mut headless).expect("busy Allow retried");
    assert_eq!(again.command, command);
    let accepted = accepted_host_command(&again, "window_control");
    headless.answer_host(again, accepted);
    headless.mutator.poll_frontend_host_operations();
    assert_eq!(headless.mutator.notice, None);
    assert!(headless.mutator.chats[index]
        .shared
        .busy_decisions
        .is_empty());
    headless.advance(Duration::from_secs(5));
    headless.mutator.poll_frontend_host_operations();
    assert!(decision_request(&mut headless).is_none());
}

#[test]
fn vm_grant_busy_retries_dormant_startup_and_refusals() {
    seeddesk_test_seal::seal_test!();
    // 1. Busy VM grant retries for full budget, surfaces busy notice, then handles outright refusal.
    let (mut headless, _) = window_with_a_running_chat();
    let (label, area) = vm_control(&headless);
    assert_eq!(label, "Grant VM");
    headless.click_area(area);
    headless.settle();
    let step = Duration::from_millis(250);
    let mut waited = Duration::ZERO;
    let mut sent = 0;
    let mut command = None;
    while headless.mutator.notice.is_none() {
        if let Some(request) = decision_request(&mut headless) {
            assert!(matches!(
                request.command,
                ChatHostWireCommand::VmControl { .. }
            ));
            if let Some(expected) = &command {
                assert_eq!(&request.command, expected);
            }
            command = Some(request.command.clone());
            sent += 1;
            let refusal = busy(&request);
            headless.answer_host(request, refusal);
            headless.mutator.poll_frontend_host_operations();
            continue;
        }
        assert_eq!(vm_control(&headless).0, "Granting VM");
        assert!(waited <= BUSY_DECISION_RETRY_BUDGET + Duration::from_secs(3));
        headless.advance(step);
        waited += step;
        headless.mutator.poll_frontend_host_operations();
    }
    assert!(waited >= BUSY_DECISION_RETRY_BUDGET && sent > 2);
    assert_eq!(
        headless.mutator.notice.as_deref(),
        Some(busy_press_notice(PressedControl::Vm).as_str())
    );
    assert_eq!(vm_control(&headless).0, "Grant VM");
    headless.advance(Duration::from_secs(5));
    headless.mutator.poll_frontend_host_operations();
    assert!(decision_request(&mut headless).is_none());

    let (_, area) = vm_control(&headless);
    headless.click_area(area);
    headless.settle();
    let request = decision_request(&mut headless).expect("second press");
    let refusal = refused(&request, "this chat is archived");
    headless.answer_host(request, refusal);
    headless.mutator.poll_frontend_host_operations();
    let notice = headless
        .mutator
        .notice
        .as_deref()
        .unwrap_or_default()
        .to_owned();
    assert!(notice.ends_with("this chat is archived"), "{notice}");
    assert_eq!(vm_control(&headless).0, "Grant VM");

    // 2. VM grant for a chat with no host starts it (deferring provider) and delivers grant.
    let (mut headless, index) = window_with_a_chat_that_has_no_host();
    let (_, area) = vm_control(&headless);
    headless.click_area(area);
    headless.settle();
    let start = headless.guardian_request().expect("host start");
    match &start.operation {
        FrontendGuardianOperation::Start { purpose, .. } => {
            assert_eq!(*purpose, FrontendHostStartPurpose::VmControl);
            assert!(purpose.defers_the_provider());
        }
        other => panic!("unexpected guardian op {other:?}"),
    }
    assert_eq!(headless.mutator.notice, None);
    assert!(decision_request(&mut headless).is_none());
    headless.advance(VM_CONTROL_DECISION_HOLD + Duration::from_secs(1));
    headless.mutator.poll_shared_chats();
    assert_eq!(vm_control(&headless).0, "Granting VM");
    let identity = headless.mutator.chats[index].identity().to_owned();
    headless.answer_guardian(
        start,
        test_host_descriptor(&identity, "headless-host", std::process::id()),
    );
    let grant = decision_request(&mut headless).expect("grant delivered");
    assert!(matches!(
        &grant.command,
        ChatHostWireCommand::VmControl {
            action: VmControlActionWire::Grant,
        }
    ));
    assert!(headless.mutator.chats[index]
        .shared
        .vm_decision_awaiting_host
        .is_none());
    let accepted = accepted_host_command(&grant, "The VM lab was granted.");
    headless.answer_host(grant, accepted);
    headless.mutator.poll_frontend_host_operations();
    assert_eq!(headless.mutator.notice, None);

    // 3. Guardian startup refusal clears pending grant, hides internals, and re-offers button.
    let (mut headless, index) = window_with_a_chat_that_has_no_host();
    let (_, area) = vm_control(&headless);
    headless.click_area(area);
    headless.settle();
    let start = headless.guardian_request().expect("host start");
    headless.refuse_guardian(start);
    let notice = headless
        .mutator
        .notice
        .as_deref()
        .unwrap_or_default()
        .to_owned();
    assert!(
        !notice.is_empty() && !notice.contains("host descriptor"),
        "{notice}"
    );
    assert!(headless.mutator.chats[index]
        .shared
        .vm_decision_awaiting_host
        .is_none());
    assert_eq!(vm_control(&headless).0, "Grant VM");
    assert!(decision_request(&mut headless).is_none());

    // 4. Dormant/Unknown chats start replacement host directly; live gone socket fails over cleanly.
    for (owner_active, liveness) in [
        (true, SharedLiveness::Dormant),
        (false, SharedLiveness::Unknown),
    ] {
        let (mut headless, index) = window_with_a_chat_whose_host_is_gone(owner_active, liveness);
        let (_, area) = vm_control(&headless);
        headless.click_area(area);
        headless.settle();
        let start = headless.guardian_request().expect("replacement start");
        finish_vm_grant_start(&mut headless, index, start);
    }

    let (mut headless, index) = window_with_a_chat_whose_host_is_gone(true, live_ready_liveness());
    let (_, area) = vm_control(&headless);
    headless.click_area(area);
    headless.settle();
    let request = decision_request(&mut headless).expect("try recorded host");
    assert!(headless.guardian_request().is_none());
    headless.execute_host_operation(request);
    headless.mutator.poll_frontend_host_operations();
    assert_eq!(
        headless.mutator.chats[index].shared.liveness,
        SharedLiveness::Dormant
    );
    let start = headless.guardian_request().expect("replacement host start");
    assert_eq!(headless.mutator.notice, None);
    finish_vm_grant_start(&mut headless, index, start);
}

#[test]
fn window_control_pick_release_supersession_and_token_fencing() {
    seeddesk_test_seal::seal_test!();
    // 1. Newer release supersedes busy pick and ignores both late busy and late failure replies.
    for late_busy in [false, true] {
        let (mut h, index) = window_with_a_running_chat();
        h.mutator.press_takeover_action(TakeoverAction::Pick);
        let pick = decision_request(&mut h).unwrap();
        let old = pick.clone();
        h.answer_host(pick.clone(), busy(&pick));
        h.mutator.poll_frontend_host_operations();
        for _ in 0..3 {
            h.advance(Duration::from_secs(2));
            h.mutator.dispatch_due_busy_decisions();
            let retry = decision_request(&mut h).unwrap();
            assert_eq!(retry.window_control_token, old.window_control_token);
            h.answer_host(retry.clone(), busy(&retry));
            h.mutator.poll_frontend_host_operations();
        }
        h.mutator.press_takeover_action(TakeoverAction::Stop);
        let release = decision_request(&mut h).unwrap();
        assert!(release.window_control_token > old.window_control_token);
        h.answer_host(release.clone(), accepted_host_command(&release, "released"));
        h.mutator.poll_frontend_host_operations();
        assert!(h.mutator.chats[index].shared.busy_decisions.is_empty());
        let response = if late_busy {
            busy(&old)
        } else {
            refused(&old, "obsolete failure")
        };
        h.answer_host(old, response);
        h.mutator.poll_frontend_host_operations();
        assert!(h.mutator.chats[index].shared.busy_decisions.is_empty());
        assert!(h.mutator.notice.is_none());
        h.advance(Duration::from_secs(30));
        h.mutator.dispatch_due_busy_decisions();
        assert!(decision_request(&mut h).is_none());
    }

    // 2. Old pick success cannot clear a newer same-command retry; budget is not renewed.
    let (mut h, index) = window_with_a_running_chat();
    h.mutator.press_takeover_action(TakeoverAction::Pick);
    let first = decision_request(&mut h).unwrap();
    h.mutator.press_takeover_action(TakeoverAction::Pick);
    let newer = decision_request(&mut h).unwrap();
    h.answer_host(newer.clone(), busy(&newer));
    h.mutator.poll_frontend_host_operations();
    h.answer_host(first.clone(), accepted_host_command(&first, "old picker"));
    h.mutator.poll_frontend_host_operations();
    assert_eq!(h.mutator.chats[index].shared.busy_decisions.len(), 1);
    h.advance(Duration::from_millis(250));
    h.mutator.dispatch_due_busy_decisions();
    let retry = decision_request(&mut h).unwrap();
    assert_eq!(retry.window_control_token, newer.window_control_token);
    h.advance(BUSY_DECISION_RETRY_BUDGET);
    h.answer_host(retry.clone(), busy(&retry));
    h.mutator.poll_frontend_host_operations();
    assert!(h.mutator.chats[index].shared.busy_decisions.is_empty());
    assert!(h.mutator.notice.is_some());

    // 3. Full-queue pick is superseded by release before it can retry.
    fill_host_queue(&mut h, index);
    h.mutator.press_takeover_action(TakeoverAction::Pick);
    assert_eq!(h.mutator.chats[index].shared.busy_decisions.len(), 1);
    while h.host_request().is_some() {}
    h.mutator.press_takeover_action(TakeoverAction::Stop);
    let release = decision_request(&mut h).unwrap();
    h.answer_host(release.clone(), accepted_host_command(&release, "released"));
    h.mutator.poll_frontend_host_operations();
    h.advance(Duration::from_secs(30));
    h.mutator.dispatch_due_busy_decisions();
    assert!(decision_request(&mut h).is_none());

    // 4. Release supersedes a pick still awaiting host startup.
    let (mut h, index) = window_with_a_chat_that_has_no_host();
    h.mutator.press_takeover_action(TakeoverAction::Pick);
    let start = h.guardian_request().unwrap();
    let pick_token = h.mutator.chats[index]
        .shared
        .window_control_pick_pending
        .unwrap();
    h.mutator.press_takeover_action(TakeoverAction::Stop);
    assert!(
        h.mutator.chats[index]
            .shared
            .latest_window_control_token
            .unwrap()
            > pick_token
    );
    assert!(h.mutator.chats[index]
        .shared
        .window_control_pick_pending
        .is_none());
    h.answer_guardian(
        start,
        test_host_descriptor(CHAT, "headless-host", std::process::id()),
    );
    assert!(
        !std::iter::from_fn(|| h.host_request()).any(|request| matches!(
            request.command,
            ChatHostWireCommand::WindowControl {
                request: WindowSessionCommand::Pick
            }
        ))
    );
}

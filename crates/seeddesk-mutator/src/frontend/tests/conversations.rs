//! Conversation paths formerly asserted by the full-mode VM conversation.
//! The real window, workers, hosts and sandboxed provider run against the
//! headless desk; the VM keeps actual scanout and controller integration.

use super::hosted::{
    chat_after_a_first_turn, chat_with_an_open_worktree, codex_answer, provider_pid, send_and_await,
};
use super::*;
use crate::frontend::chat_catalog::execute_frontend_host_operation;
use crate::frontend::headless::{HeadlessMutator, RestoreAppearance};

#[test]
fn a_pasted_picture_reaches_the_already_running_provider_as_its_private_attachment() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open_hosted_with_providers();
    let (index, identity) = chat_after_a_first_turn(&mut window);
    let provider = provider_pid(&window, &identity);
    let picture = seeddesk_core::png::encode_rgba(
        2,
        2,
        &[
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
        ],
    )
    .unwrap();
    window.offer_selection(&[
        ("image/png", &picture),
        ("text/plain;charset=utf-8", b"a text decoy"),
    ]);
    window.ctrl_key(Keysym::v);
    window.run_until(
        "the pasted picture's private stage and durable draft to be saved",
        |window| {
            !window.mutator.chats[index].chat.pictures.is_empty()
                && window.mutator.pending_attachment_chats.is_empty()
                && window.mutator.workers.filesystem.is_idle()
                && window
                    .mutator
                    .draft_checkpoint
                    .chats
                    .get(&identity)
                    .is_some_and(|draft| !draft.pictures.is_empty())
        },
    );
    assert_eq!(window.selection_reads(), ["image/png"]);
    let path = window.mutator.chats[index].chat.pictures[0].path.clone();
    let attachments = window
        .mutator
        .chat_store
        .attachment_directory(&identity)
        .unwrap();
    assert_eq!(path.parent(), Some(attachments.as_path()));
    assert!(!path.exists(), "the unsent picture stays private");
    assert_eq!(
        fs::read(crate::attachments::draft_attachment_source(&path).unwrap()).unwrap(),
        picture
    );
    let inside =
        PathBuf::from(format!("/proc/{provider}/root")).join(path.strip_prefix("/").unwrap());
    assert!(!inside.exists(), "the agent cannot read the unsent picture");
    send_and_await(
        &mut window,
        index,
        &codex_answer(&path.display().to_string()),
    );
    assert_eq!(fs::read(&path).unwrap(), picture);
    let visible = fs::read(&inside).expect("the existing agent reads the new picture");
    assert_eq!(visible, picture);
    let decoded = decode_png(&visible, CHAT_PICTURE_DECODE_LIMITS)
        .expect("the provider-visible attachment is PNG");
    assert_eq!((decoded.width, decoded.height), (2, 2));
    assert_eq!(decoded.rgb, [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]);
    assert_eq!(
        window.hosted().provider_inputs(),
        ["Smoke".to_owned(), path.display().to_string()]
    );
    assert_eq!(provider_pid(&window, &identity), provider);
}

#[test]
fn changes_reads_the_active_chats_worktree_and_escape_removes_its_drawn_card() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut window = HeadlessMutator::open_hosted(temporary, repository.clone());
    let (index, identity) = chat_with_an_open_worktree(&mut window);
    let worktree = window.mutator.chats[index].worktree().to_path_buf();
    seeddesk_atomic_file::write(worktree.join("chat-change.txt"), "one\ntwo\n").unwrap();
    seeddesk_atomic_file::write(
        repository.join("canonical-only.txt"),
        "not the chat's change\n",
    )
    .unwrap();
    window.draw();
    let card = changed_files_layout(
        window.mutator.sidebar_width,
        window.mutator.width,
        window.mutator.height,
    )
    .card;
    let fill = themed(|palette| palette.card.fill);
    let before = window.window_frame().count_color(Some(card), fill, 0);
    let (_, _, button) = window.mutator.widget_target_geometry(
        ClickTarget::OpenChangedFiles,
        (0.0, 0.0),
        window.mutator.width as i32,
        window.mutator.height as i32,
    );
    window.click_area(button);
    window.run_until(
        "the Changes card to finish reading this chat's private checkout",
        |window| {
            window
                .mutator
                .changed_files
                .as_ref()
                .is_some_and(|panel| !panel.loading)
                && window
                    .mutator
                    .workers
                    .changed_files_operation_pending
                    .is_none()
        },
    );
    let panel = window.mutator.changed_files.as_ref().unwrap();
    assert_eq!(panel.chat, identity);
    assert_eq!(panel.files.len(), 1, "{:?}", panel.files);
    assert_eq!(panel.files[0].path, "chat-change.txt");
    assert_eq!(panel.files[0].status, FileChange::Untracked);
    assert_eq!(
        panel.files[0].lines,
        Some(ChangedLines {
            added: 2,
            removed: 0
        })
    );
    window.draw();
    let raised = window.window_frame().count_color(Some(card), fill, 0);
    assert!(
        raised > before + 10_000,
        "Changes listed a file but did not draw its card"
    );
    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.changed_files.is_none());
    window.draw();
    let cleared = window.window_frame().count_color(Some(card), fill, 0);
    assert!(
        cleared < before + (raised - before) / 4,
        "Escape left {cleared} card-coloured pixels, from {raised} over the baseline {before}"
    );
    assert_eq!(window.mutator.active_chat, Some(index));
}

const PRIVATE_BUILD_LOG: &str = "frozen private build evidence\nsecond line\n";
const DIAGNOSTIC_TRIGGER: &str = "BuildDiagnostics consent-fixture.log";

struct DiagnosticRequest {
    index: usize,
    identity: String,
    provider: u32,
    request: DiagnosticConsentWire,
    result: PathBuf,
    log: PathBuf,
}

fn ask_for_build_log(window: &mut HeadlessMutator) -> DiagnosticRequest {
    let directory = window
        .mutator
        .chat_store
        .shared_state_directory
        .join("merge-manager/validation");
    fs::create_dir_all(&directory).unwrap();
    // The manager's public records directory exists when an agent starts.
    // Add the log afterwards to prove the read-only directory mount is live.
    let (index, identity) = chat_after_a_first_turn(window);
    let provider = provider_pid(window, &identity);
    let log = directory.join("consent-fixture.log");
    seeddesk_atomic_file::write(&log, PRIVATE_BUILD_LOG).unwrap();
    let result = PathBuf::from(format!(
        "/proc/{provider}/root/tmp/seeddesk-mutator-diagnostics"
    ));
    assert!(!result.exists());
    let inside =
        PathBuf::from(format!("/proc/{provider}/root")).join(log.strip_prefix("/").unwrap());
    assert_eq!(
        fs::read_to_string(inside).unwrap(),
        PRIVATE_BUILD_LOG,
        "Mutator build logs are explicitly readable in the filesystem whitelist"
    );
    window.type_text(DIAGNOSTIC_TRIGGER);
    window.press_key(Keysym::Return, None);
    window.await_submission(
        &identity,
        "the real host's frozen build-log card to be presented",
        |window| {
            assert!(
                !result.is_file(),
                "the diagnostic client returned before presenting its card: {}",
                fs::read_to_string(&result).unwrap_or_default()
            );
            window.mutator.active_pending_diagnostic().is_some()
                && window.mutator.active_diagnostic_consent_is_presented()
        },
    );
    let request = window.mutator.active_pending_diagnostic().unwrap().clone();
    assert_eq!(request.backend, RecordedBackend::Codex);
    assert_eq!(request.model, AgentModel::first_offered(Backend::Codex));
    assert_eq!(request.bytes, PRIVATE_BUILD_LOG.len());
    assert!(window.mutator.chats[index].awaits_trusted_decision());
    window.settle_attention();
    assert_eq!(
        window.mutator.attention_chats(),
        [index],
        "the requesting chat did not call for attention"
    );
    window.draw();
    let (_, row_y) = super::hosted::chat_row(window, index);
    let marker = Area {
        x: 0,
        y: row_y as i32 - 24,
        width: 46,
        height: 48,
    };
    assert!(
        window
            .window_frame()
            .count_color(Some(marker), Color(30, 26, 17), 0)
            > 0,
        "the diagnostic card's shade hid the pending sidebar exclamation"
    );
    assert!(
        window
            .window_frame()
            .count_color(None, attention_badge_color(), 0)
            > 0,
        "the window drew no attention badge for its diagnostic request"
    );
    assert!(window.mutator.chats[index].agent_is_running());
    assert!(!result.exists(), "the unanswered request released bytes");
    DiagnosticRequest {
        index,
        identity,
        provider,
        request,
        result,
        log,
    }
}

fn host_command(
    window: &HeadlessMutator,
    asked: &DiagnosticRequest,
    command: ChatHostWireCommand,
) -> ChatHostWireResponse {
    execute_frontend_host_operation(
        &window.mutator.chat_store,
        test_host_op_request(
            &asked.identity,
            window.mutator.chats[asked.index]
                .shared
                .host
                .clone()
                .unwrap(),
            uuid::Uuid::new_v4().hyphenated().to_string(),
            command,
        ),
    )
    .response
    .expect("the real host answered")
}

fn diagnostic_decision(
    window: &HeadlessMutator,
    asked: &DiagnosticRequest,
    request: &str,
    digest: &str,
) -> ChatHostWireResponse {
    host_command(
        window,
        asked,
        ChatHostWireCommand::DiagnosticDecision {
            diagnostic_request_id: request.to_owned(),
            digest: digest.to_owned(),
            decision: DiagnosticDecisionWire::ShareOnce,
        },
    )
}

fn read_diagnostic_outcome(asked: &DiagnosticRequest) -> Option<serde_json::Value> {
    serde_json::from_slice(&fs::read(&asked.result).ok()?).ok()
}

fn await_diagnostic_answer(
    window: &mut HeadlessMutator,
    asked: &DiagnosticRequest,
) -> serde_json::Value {
    window.run_until(
        "the diagnostic call's reply, original turn and durable transaction to finish",
        |window| {
            read_diagnostic_outcome(asked).is_some()
                && !window.mutator.chats[asked.index].agent_is_running()
                && window.mutator.active_pending_diagnostic().is_none()
                // The card disappears when its decision is recorded. The
                // host retires the transaction only after delivery is proved;
                // until then a replay may acknowledge that recorded decision.
                && window
                    .mutator
                    .chat_store
                    .read_diagnostic_request(&asked.identity)
                    .unwrap()
                    .is_none()
        },
    );
    assert_eq!(
        provider_pid(window, &asked.identity),
        asked.provider,
        "answering a live diagnostic call replaced its provider"
    );
    assert_eq!(
        window.hosted().provider_inputs(),
        ["Smoke", DIAGNOSTIC_TRIGGER],
        "the diagnostic reply was re-delivered as a new turn"
    );
    assert!(!window.mutator.chats[asked.index].awaits_trusted_decision());
    // Control the measurement result and exercise the real sidebar draw. Its
    // unshaded warning colour also proves the answered card left no veil.
    window.mutator.workers.workspace_space.stop();
    window.mutator.workspace_space = Some(WorkspaceSpaceWarning::Critical);
    window.mutator.frames.invalidate();
    window.draw();
    let (_, row_y) = super::hosted::chat_row(window, asked.index);
    let marker = Area {
        x: 0,
        y: row_y as i32 - 24,
        width: 46,
        height: 48,
    };
    assert_eq!(
        window
            .window_frame()
            .count_color(Some(marker), pending_confirmation_color(), 0),
        0,
        "the answered diagnostic card left its pending marker behind"
    );
    for (label, button) in [
        (
            "New Chat",
            new_chat_button_area(window.mutator.sidebar_width),
        ),
        ("New App", new_app_button_area(window.mutator.sidebar_width)),
    ] {
        assert!(
            window.window_frame().count_color(
                Some(button),
                WorkspaceSpaceWarning::Critical.color(),
                0,
            ) > 0,
            "{label} did not draw its unshaded space warning after consent cleared"
        );
    }
    read_diagnostic_outcome(asked).unwrap()
}

#[test]
fn diagnostic_consent_requires_the_exact_card_and_its_press_before_releasing_frozen_bytes() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open_hosted_with_providers();
    let asked = ask_for_build_log(&mut window);
    let card = diagnostic_consent_layout(window.mutator.width, window.mutator.height);
    for (key, text) in [
        (Keysym::s, Some("s")),
        (Keysym::S, Some("S")),
        (Keysym::Return, None),
    ] {
        window.press_key(key, text);
    }
    window.turn();
    assert!(
        !asked.result.exists(),
        "typing answered the permission card"
    );
    assert!(window.mutator.active_diagnostic_consent_is_presented());

    // A decision about any other request, or about other bytes than the card
    // froze, releases nothing.
    for (request, digest, reason) in [
        (
            uuid::Uuid::new_v4().to_string(),
            asked.request.digest.clone(),
            "exact pending snapshot",
        ),
        (
            asked.request.request_id.clone(),
            "a".repeat(64),
            "exact pending snapshot",
        ),
    ] {
        let refused = diagnostic_decision(&window, &asked, &request, &digest);
        assert!(
            !refused.ok,
            "a decision about another card released bytes: {refused:?}"
        );
        assert!(
            refused
                .error
                .as_deref()
                .is_some_and(|error| error.contains(reason)),
            "{refused:?}"
        );
    }
    assert!(
        !asked.result.exists(),
        "an unanswered request returned to the provider"
    );
    // Send >MAX_CHAT_HOST_REQUESTS_PER_TICK IPC reads so the host must run a new provider poll
    // after advancing the clock.
    window.advance(crate::AGENT_RESPONSE_STALL_TIMEOUT + Duration::from_secs(1));
    for _ in 0..=crate::host::runtime::MAX_CHAT_HOST_REQUESTS_PER_TICK {
        let response = host_command(
            &window,
            &asked,
            ChatHostWireCommand::Snapshot {
                since_revision: None,
                after_transcript_ordinal: None,
                merge_manager_hold: None,
                question_routing: None,
                merge_manager_socket: None,
            },
        );
        assert!(response.ok, "{response:?}");
    }
    assert!(
        !window
            .hosted()
            .host_diagnostics()
            .contains("mutator_agent_stalled"),
        "a displayed diagnostic card was reported as provider silence"
    );
    seeddesk_atomic_file::write(
        &asked.log,
        "later bytes must not replace the frozen snapshot\n",
    )
    .unwrap();
    window.click_area(card.share);
    let result = await_diagnostic_answer(&mut window, &asked);
    assert_eq!(result["returncode"], 0, "{result}");
    assert_eq!(
        result["stdout"], PRIVATE_BUILD_LOG,
        "the decision did not release the exact frozen bytes"
    );
    assert!(
        !window
            .hosted()
            .host_diagnostics()
            .contains("mutator_agent_stalled"),
        "a displayed diagnostic card was reported as provider silence"
    );
    let replay = diagnostic_decision(
        &window,
        &asked,
        &asked.request.request_id,
        &asked.request.digest,
    );
    assert!(
        !replay.ok,
        "a spent request released its bytes again: {replay:?}"
    );
}

#[test]
fn denying_a_diagnostic_card_returns_no_raw_bytes_to_its_waiting_call() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open_hosted_with_providers();
    let asked = ask_for_build_log(&mut window);
    let card = diagnostic_consent_layout(window.mutator.width, window.mutator.height);
    window.click_area(card.deny);
    let result = await_diagnostic_answer(&mut window, &asked);
    assert_ne!(result["returncode"], 0, "{result}");
    assert_eq!(result["stdout"], "");
    assert!(
        result["stderr"].as_str().unwrap().contains("denied"),
        "{result}"
    );
}

fn withdrawal_window() -> (HeadlessMutator, usize, QueuedMessage) {
    let mut window = HeadlessMutator::open();
    let index = window.store_started_chat(&"d".repeat(32), "An earlier message");
    window.attach_host(index);
    window.mutator.chats[index].shared.owner_active = true;
    window.mutator.select_chat(index);
    while window.host_request().is_some() {}
    let message = QueuedMessage {
        item: submitted_item_prefix("11111111-1111-1111-1111-111111111111"),
        text: "Keep my queued text".into(),
    };
    window.mutator.chats[index]
        .shared
        .accepted_submissions
        .push((3, message.clone()));
    window.mutator.refresh_queued_projection(index);
    assert_eq!(window.mutator.chats[index].chat.messages.len(), 1);
    (window, index, message)
}

fn withdrawal_request(window: &mut HeadlessMutator) -> FrontendHostOperationRequest {
    std::iter::from_fn(|| window.host_request())
        .find(|request| matches!(request.command, ChatHostWireCommand::WithdrawQueued { .. }))
        .unwrap()
}

fn withdrawal_snapshot(
    window: &mut HeadlessMutator,
    index: usize,
    message: Option<&QueuedMessage>,
) {
    window.mutator.chats[index].shared.pending_host_snapshot = false;
    window.mutator.probe_shared_chat_at(index);
    let request = std::iter::from_fn(|| window.host_request())
        .find(|request| matches!(request.command, ChatHostWireCommand::Snapshot { .. }))
        .unwrap();
    let mut response = test_snapshot_response(String::new());
    response.request_id = Some(request.request_id.clone());
    response.guardian_epoch = request.host.guardian_epoch.clone();
    response.revision = 42;
    if let Some(ChatHostWirePayload::Snapshot { snapshot }) = &mut response.payload {
        snapshot.revision = 42;
        snapshot.identity = request.identity.clone();
        snapshot.host_pid = request.host.host_pid;
        snapshot.queued_messages = message
            .into_iter()
            .map(|message| crate::ChatHostQueuedMessageWire {
                item: message.item.clone(),
                text: message.text.clone(),
                refused: None,
            })
            .collect();
    }
    window.answer_host(request, response);
    window.mutator.poll_frontend_host_operations();
}

#[test]
fn accepted_withdrawal_stays_hidden_until_a_complete_snapshot_confirms_absence() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, message) = withdrawal_window();
    window.mutator.delete_queued_message(1);
    let request = withdrawal_request(&mut window);
    assert!(window.mutator.chats[index].chat.queued.is_empty());
    let response = crate::frontend::headless::accepted_host_command(&request, "Deleted");
    window.answer_host(request, response);
    window.mutator.poll_frontend_host_operations();
    assert!(window.mutator.chats[index]
        .shared
        .withdrawn_origins
        .contains(&message.origin().to_owned()));
    withdrawal_snapshot(&mut window, index, Some(&message));
    assert!(window.mutator.chats[index].chat.queued.is_empty());
    assert!(!std::iter::from_fn(|| window.host_request())
        .any(|request| matches!(request.command, ChatHostWireCommand::WithdrawQueued { .. })));
    withdrawal_snapshot(&mut window, index, None);
    assert!(window.mutator.chats[index]
        .shared
        .withdrawn_origins
        .is_empty());
    assert!(window.mutator.chats[index].chat.queued.is_empty());
}

#[test]
fn refused_or_unconfirmed_withdrawal_restores_a_recently_accepted_display_copy() {
    seeddesk_test_seal::seal_test!();
    for reason in [
        Some("already being sent"),
        Some("outbox could not be saved"),
        Some("That message is already on its way to the agent."),
        None,
    ] {
        let (mut window, index, message) = withdrawal_window();
        window.mutator.delete_queued_message(1);
        let request = withdrawal_request(&mut window);
        assert!(window.mutator.chats[index].shared.host_queued.is_empty());
        if let Some(reason) = reason {
            let mut response = chat_host_error_response(
                Some(request.request_id.clone()),
                &request.host.guardian_epoch,
                3,
                reason,
            );
            if reason == "That message is already on its way to the agent." {
                response.ok = true;
                response.retryable = false;
                response.error = None;
                response.payload = Some(ChatHostWirePayload::Command {
                    accepted: false,
                    outcome: reason.into(),
                });
            }
            window.answer_host(request, response);
        } else {
            window.finish_host_operation(FrontendHostOperationResult {
                window_control_token: request.window_control_token,
                identity: request.identity,
                host: request.host,
                connect_unreachable: false,
                request_id: request.request_id,
                command: request.command,
                response: Err(anyhow::anyhow!("transport outcome unknown")),
            });
        }
        window.mutator.poll_frontend_host_operations();
        assert_eq!(
            window.mutator.chats[index].chat.queued,
            vec![message.clone()]
        );
        assert!(window.mutator.chats[index]
            .shared
            .pending_submission
            .is_none());
        assert!(window.mutator.chats[index]
            .shared
            .withdrawn_messages
            .is_empty());
        let failures = std::iter::from_fn(|| window.host_request())
            .filter_map(|request| match request.command {
                ChatHostWireCommand::Failure { text } => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains(reason.unwrap_or("could not tell whether")));
        if reason == Some("That message is already on its way to the agent.") {
            assert_eq!(failures[0], "The queued message could not be deleted: That message is already on its way to the agent.");
        }
        window.mutator.chats[index].shared.pending_host_snapshot = false;
        window.mutator.probe_shared_chat_at(index);
        let snapshot = std::iter::from_fn(|| window.host_request())
            .find(|request| matches!(request.command, ChatHostWireCommand::Snapshot { .. }))
            .unwrap();
        let mut response = crate::frontend::headless::accepted_host_command(&snapshot, "unchanged");
        response.revision = window.mutator.chats[index].shared.host_revision;
        response.payload = Some(ChatHostWirePayload::NotModified);
        window.answer_host(snapshot, response);
        window.mutator.poll_frontend_host_operations();
        assert_eq!(
            window.mutator.chats[index].chat.queued,
            vec![message.clone()]
        );
        assert!(!window.mutator.chats[index]
            .shared
            .withdrawn_origins
            .iter()
            .any(|origin| origin == message.origin()));
        withdrawal_snapshot(&mut window, index, Some(&message));
        assert_eq!(window.mutator.chats[index].chat.queued, vec![message]);
        withdrawal_snapshot(&mut window, index, None);
        assert!(window.mutator.chats[index].chat.queued.is_empty());
    }
}

#[test]
fn busy_withdrawals_retry_independently_and_give_back_only_the_unfinished_item() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, first) = withdrawal_window();
    let second = QueuedMessage {
        item: submitted_item_prefix("22222222-2222-2222-2222-222222222222"),
        text: "Second queued text".into(),
    };
    window.mutator.chats[index].shared.host_queued = vec![first.clone(), second.clone()];
    window.mutator.refresh_queued_projection(index);
    window.mutator.delete_queued_message(1);
    window.mutator.delete_queued_message(1);
    let a = withdrawal_request(&mut window);
    let b = withdrawal_request(&mut window);
    for request in [a, b] {
        let mut response = chat_host_error_response(
            Some(request.request_id.clone()),
            &request.host.guardian_epoch,
            3,
            "busy",
        );
        response.retryable = true;
        window.answer_host(request, response);
    }
    window.mutator.poll_frontend_host_operations();
    assert_eq!(window.mutator.chats[index].shared.busy_decisions.len(), 2);
    assert!(window.mutator.chats[index].chat.queued.is_empty());
    window.advance(Duration::from_millis(250));
    window.mutator.dispatch_due_busy_decisions();
    let a = withdrawal_request(&mut window);
    let b = withdrawal_request(&mut window);
    let accepted = crate::frontend::headless::accepted_host_command(&a, "deleted");
    window.answer_host(a, accepted);
    window.advance(BUSY_DECISION_RETRY_BUDGET);
    let mut busy = chat_host_error_response(
        Some(b.request_id.clone()),
        &b.host.guardian_epoch,
        3,
        "busy",
    );
    busy.retryable = true;
    window.answer_host(b, busy);
    window.mutator.poll_frontend_host_operations();
    assert!(window.mutator.chats[index].shared.busy_decisions.is_empty());
    assert_eq!(window.mutator.chats[index].chat.queued, vec![second]);
    // The accepted item requests a full snapshot before the other item's
    // give-up is settled. That read fence does not retire the live host.
    assert_eq!(window.mutator.chats[index].shared.host_revision, 0);
    assert!(matches!(
        window.mutator.chats[index].shared.liveness,
        SharedLiveness::Live { .. }
    ));
    let failures = std::iter::from_fn(|| window.host_request())
        .filter_map(|request| match request.command {
            ChatHostWireCommand::Failure { text } => Some(text),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(failures, ["The queued message could not be deleted because the chat stayed busy. It is still queued; press Delete to try again."]);
    assert_eq!(
        crate::frontend::decisions::decision_diagnostic_name(
            &ChatHostWireCommand::WithdrawQueued { item: first.item }
        ),
        "withdraw_queued"
    );
}

#[test]
fn chat_failures_stay_in_the_notice_for_unanswered_hosts_and_failed_delivery() {
    seeddesk_test_seal::seal_test!();
    for failed_send in [false, true] {
        let (mut window, index, _) = withdrawal_window();
        window.mutator.chats[index].shared.host_revision = 0;
        if failed_send {
            let (queue, intake) = crate::frontend::host_lanes::host_operation_queue();
            window.mutator.workers.host_operation_sender = queue;
            drop(intake); // No worker remains to accept the Failure.
        } else {
            let descriptor = window.mutator.chats[index].shared.host.clone().unwrap();
            window
                .mutator
                .attach_local_chat_host(index, descriptor, false)
                .unwrap();
            assert_eq!(window.mutator.chats[index].shared.host_revision, 0);
            assert!(!window.mutator.chats[index].shared.host_snapshot_answered);
            assert!(matches!(
                window.mutator.chats[index].shared.liveness,
                SharedLiveness::Live { .. }
            ));
        }
        let text = "The queued message could not be deleted: recording failed.";
        window.mutator.report_chat_failure(index, text.into());
        assert_eq!(window.mutator.notice.as_deref(), Some(text));
        assert!(!std::iter::from_fn(|| window.host_request())
            .any(|request| matches!(request.command, ChatHostWireCommand::Failure { .. })));
    }
}

#[test]
fn a_host_snapshot_answer_survives_a_reread_but_not_a_new_attachment() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, _) = withdrawal_window();
    let mut descriptor = window.mutator.chats[index].shared.host.clone().unwrap();
    window
        .mutator
        .attach_local_chat_host(index, descriptor.clone(), false)
        .unwrap();
    assert!(!window.mutator.chats[index].shared.host_snapshot_answered);
    withdrawal_snapshot(&mut window, index, None);
    assert!(window.mutator.chats[index].shared.host_snapshot_answered);
    reread_whole_host_account(&mut window.mutator.chats[index].shared);
    assert_eq!(window.mutator.chats[index].shared.host_revision, 0);
    assert!(window.mutator.chats[index].shared.host_snapshot_answered);
    window
        .mutator
        .report_chat_failure(index, "Failure during reread.".into());
    let failure = window.host_request().unwrap();
    assert!(
        matches!(failure.command, ChatHostWireCommand::Failure { ref text } if text == "Failure during reread.")
    );
    descriptor.host_pid += 1;
    window
        .mutator
        .attach_local_chat_host(index, descriptor, true)
        .unwrap();
    assert!(!window.mutator.chats[index].shared.host_snapshot_answered);
    window
        .mutator
        .report_chat_failure(index, "Failure before a new answer.".into());
    assert_eq!(
        window.mutator.notice.as_deref(),
        Some("Failure before a new answer.")
    );
    assert!(window.host_request().is_none());
}

#[test]
fn held_folder_opening_keeps_the_window_responsive_and_only_the_latest_result_projects() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let first = window.store_chat(&"a".repeat(32));
    let second = window.store_chat(&"b".repeat(32));
    window.mutator.select_chat(first);
    window.mutator.open_active_worktree();
    let active = window.directory_request().unwrap();
    let captured = window.mutator.chats[first].worktree_path().to_path_buf();
    assert!(
        matches!(&active.origin, directory_open::DirectoryOrigin::Worktree {chat,path}
        if chat == window.mutator.chats[first].identity() && path == &captured)
    );
    window.focus();
    window.type_text("typing during desktop exchange");
    assert_eq!(
        window.mutator.chats[first].chat.input.text(),
        "typing during desktop exchange"
    );
    window.mutator.select_chat(second);
    window.draw();
    for _ in 0..20 {
        window.mutator.open_active_worktree();
    }
    assert!(active.cancelled.load(Ordering::Acquire));
    let newest = window.directory_request().unwrap();
    assert!(window.directory_request().is_none());
    window.answer_directory(active, Err(anyhow::anyhow!("obsolete desktop error")));
    assert!(window.mutator.notice.is_none());
    assert!(window.mutator.workers.directory_open.worktree_busy(
        window.mutator.chats[second].identity(),
        window.mutator.chats[second].worktree_path()
    ));
    window.answer_directory(newest, Ok(()));
    assert!(!window.mutator.workers.directory_open.worktree_busy(
        window.mutator.chats[second].identity(),
        window.mutator.chats[second].worktree_path()
    ));
}

#[test]
fn backup_opening_errors_wrap_after_fixed_controls_and_every_piece_is_reachable() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    window.focus();
    window.resize(1500, 1800);
    window.mutator.settings_open = true;
    window.mutator.settings.page = SettingsPage::Backup;
    window.mutator.settings.recovery.rows = vec![
        crate::frontend::recovery::RecoveryRecord::raw(
            "a".repeat(32),
            "Saved yesterday: one chat draft".into(),
        ),
        crate::frontend::recovery::RecoveryRecord::raw(
            "b".repeat(32),
            "Saved today: one shared message".into(),
        ),
    ];
    window.mutator.settings.backup = BackupStatus::Saved {
        path: window.mutator.project_root.join("saved.zip"),
        bytes: 123,
        files: 7,
        opening: false,
        opening_error: None,
    };
    let top = crate::settings_page_content_top(
        window.mutator.sidebar_width,
        window.mutator.width as i32,
        window.mutator.content_top(),
    );
    let saved_baseline = crate::backup_layout(
        window.mutator.sidebar_width,
        window.mutator.width as i32,
        top,
    )
    .status_baseline;
    let controls = (0..2)
        .flat_map(|index| {
            [false, true].map(|discard| {
                (
                    crate::recovery_action_area(
                        &window.mutator.font,
                        window.mutator.sidebar_width,
                        window.mutator.width as i32,
                        top,
                        &window.mutator.settings.recovery.rows,
                        index,
                        discard,
                    ),
                    if discard {
                        ClickTarget::DiscardRecoveryRecord(index)
                    } else {
                        ClickTarget::OpenRecoveryRecord(index)
                    },
                )
            })
        })
        .collect::<Vec<_>>();
    for (area, target) in &controls {
        assert_eq!(window.mutator.click_target(middle(*area)), Some(*target));
    }
    let full_error = format!(
        "{}The complete ending is still here: café 東京.",
        "Could not open the saved backup because the desktop is unavailable. ".repeat(40)
    );
    let BackupStatus::Saved { opening_error, .. } = &mut window.mutator.settings.backup else {
        unreachable!()
    };
    *opening_error = Some(full_error.clone());
    let error = crate::backup_opening_error_layout(
        &window.mutator.font,
        window.mutator.sidebar_width,
        window.mutator.width as i32,
        top,
        &window.mutator.settings.recovery,
        &window.mutator.settings.backup,
    )
    .unwrap();
    assert!(error.lines.len() > 1);
    assert!(
        error.area.y
            > controls
                .iter()
                .map(|(area, _)| area.y + area.height)
                .max()
                .unwrap()
    );
    assert_eq!(
        crate::backup_layout(
            window.mutator.sidebar_width,
            window.mutator.width as i32,
            top
        )
        .status_baseline,
        saved_baseline
    );
    for (index, (area, target)) in controls.iter().enumerate() {
        assert_eq!(
            crate::recovery_action_area(
                &window.mutator.font,
                window.mutator.sidebar_width,
                window.mutator.width as i32,
                top,
                &window.mutator.settings.recovery.rows,
                index / 2,
                index % 2 == 1
            ),
            *area
        );
        assert_eq!(window.mutator.click_target(middle(*area)), Some(*target));
    }
    let pieces = error.pieces(&window.mutator.font);
    for (index, line) in error.lines.iter().enumerate() {
        let row = error.line_area(index);
        let labels = pieces
            .iter()
            .filter(|(area, _)| area.y == row.y)
            .map(|(_, piece)| piece.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            labels.join(" "),
            *line,
            "inspection preserves every word in its painted line"
        );
    }
    assert!(
        pieces.len() > error.lines.len(),
        "a wide line exercises the label bound"
    );
    assert_eq!(
        error
            .lines
            .iter()
            .flat_map(|line| line.chars())
            .filter(|character| !character.is_whitespace())
            .collect::<String>(),
        full_error
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect::<String>()
    );
    window.draw();
    for (area, piece) in &pieces {
        assert!(piece.chars().count() <= seeddesk_core::widget_inspection::MAX_WIDGET_LABEL_CHARS);
        assert!(!piece.contains('…'));
        let answer = window
            .inspect_widget(middle(*area))
            .payload
            .expect("the visible error piece is inspectable");
        assert!(answer.nodes.iter().any(|node| node.role == "text"
            && node.label == *piece
            && node.region == crate::widget_region(*area)));
    }
    let inventory = window.mutator.window_inventory();
    for (area, piece) in &pieces {
        assert!(
            inventory.nodes.iter().any(|node| node.role == "text"
                && node.label == *piece
                && node.region == crate::widget_region(*area)),
            "inventory omitted {piece}"
        );
    }
    // In a smaller window the complete final line remains reachable through
    // the actual page-scroll path, rather than a separate inspection layout.
    let _restore = RestoreAppearance::with_text_size(seeddesk_ui::appearance::TextSize::LARGEST);
    window.mutator.notice = Some(crate::frontend::notice::Notice::raw(
        "The desktop could not open the saved backup. ".repeat(3),
    ));
    window.resize(640, 480);
    assert!(window.mutator.content_viewport().is_some());
    window.mutator.scroll_content_surface(i32::MAX);
    window.mutator.scroll_settings_page(i32::MAX);
    window.mutator.pointer_position = Some((f64::from(window.mutator.sidebar_width + 30), 450.0));
    window.mutator.scroll_settings(i32::MAX);
    assert!(window.mutator.settings.recovery.scroll > 0);
    let top = window.mutator.settings_page_top();
    let scrolled = crate::backup_opening_error_layout(
        &window.mutator.font,
        window.mutator.sidebar_width,
        window.mutator.width as i32,
        top - window.mutator.settings.recovery.scroll,
        &window.mutator.settings.recovery,
        &window.mutator.settings.backup,
    )
    .unwrap();
    let last = scrolled.line_area(scrolled.lines.len() - 1);
    assert!(last.y >= top && last.y + last.height <= window.mutator.height as i32);
    let (area, label) = scrolled.pieces(&window.mutator.font).pop().unwrap();
    let answer = window.inspect_widget(middle(area)).payload.unwrap();
    assert!(answer
        .nodes
        .iter()
        .any(|node| node.role == "text" && node.label == label));
    assert!(scrolled.lines.last().unwrap().ends_with("東京."));
    let visible = window.mutator.backup_opening_error_pieces();
    assert!(visible.iter().any(|(_, text)| text.ends_with("東京.")));
    let viewport = window.mutator.content_viewport().unwrap().viewport;
    assert!(visible
        .iter()
        .all(|(area, _)| area.y >= viewport.y
            && area.y + area.height <= viewport.y + viewport.height));
    window.draw();
}

#[test]
fn backup_folder_failures_keep_the_saved_result_and_cannot_change_a_newer_backup() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let path = window.mutator.project_root.join("saved.zip");
    window.mutator.settings.backup = BackupStatus::Saved {
        path: path.clone(),
        bytes: 123,
        files: 7,
        opening: false,
        opening_error: None,
    };
    window.mutator.show_backup_in_file_explorer();
    let request = window.directory_request().unwrap();
    window.answer_directory(request, Err(anyhow::anyhow!("desktop unavailable")));
    assert!(matches!(&window.mutator.settings.backup,
        BackupStatus::Saved {path:saved,bytes:123,files:7,opening:false,opening_error:Some(reason)}
        if saved == &path && reason.contains("desktop unavailable")));
    let (saved, failed) = window.mutator.settings.backup.line().unwrap();
    assert!(!failed, "the saved result remains in the normal colour");
    assert_eq!(
        saved,
        format!(
            "Saved 7 files as saved.zip ({}) in {}.",
            crate::storage::storage_bytes_label(123),
            path.parent().unwrap().display()
        )
    );
    assert!(!saved.contains("desktop unavailable"));
    assert!(window
        .mutator
        .settings
        .backup
        .opening_error()
        .unwrap()
        .contains("desktop unavailable"));
    window.mutator.show_backup_in_file_explorer();
    let old = window.directory_request().unwrap();
    window.mutator.settings.backup = BackupStatus::Saved {
        path: path.clone(),
        bytes: 456,
        files: 8,
        opening: false,
        opening_error: None,
    };
    window.mutator.backup.sequence += 1;
    window.answer_directory(old, Err(anyhow::anyhow!("stale backup error")));
    assert!(matches!(
        window.mutator.settings.backup,
        BackupStatus::Saved {
            bytes: 456,
            files: 8,
            opening_error: None,
            ..
        }
    ));
    window.mutator.show_backup_in_file_explorer();
    let active = window.directory_request().unwrap();
    window.mutator.show_backup_in_file_explorer();
    window.mutator.workers.directory_open.cancel();
    assert!(active.cancelled.load(Ordering::Acquire));
    assert!(window.directory_request().is_none());
}

/// A press beside a conversation lands inside its source-inspector box: each rail mark owns its
/// strip up to press reach (halfway to adjacent marks), and the right gutter belongs to the
/// conversation.
#[test]
fn a_press_beside_the_conversation_lands_inside_its_inspected_box() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let index = window.store_chat("0000000000000000000000000000c201");
    window.mutator.select_chat(index);
    window.attach_host(index);
    for n in 0..6 {
        let speaker = if n % 2 == 0 {
            Speaker::User
        } else {
            Speaker::Agent
        };
        window.mutator.chats[index]
            .chat
            .messages
            .push(test_message(speaker, format!("Message {n}")));
    }
    for (width, height) in [(1280, 800), (640, 480)] {
        window.resize(width, height);
        window.draw();
        let (width, height) = (width as i32, height as i32);
        let marks = window.mutator.transcript_marks_of_open_chat();
        assert_eq!(marks.len(), 3);
        let sidebar = window.mutator.sidebar_width;
        let case = format!("beside the conversation at {width} by {height}");
        let found = assert_inspection_covers_every_press(
            &window,
            probe_grid(
                Area {
                    x: sidebar,
                    y: 0,
                    width: crate::TRANSCRIPT_MARK_RAIL_WIDTH,
                    height,
                },
                1,
            )
            .into_iter()
            .chain(probe_grid(
                Area {
                    x: width - crate::TRANSCRIPT_SURFACE_GUTTER,
                    y: 0,
                    width: crate::TRANSCRIPT_SURFACE_GUTTER,
                    height,
                },
                2,
            )),
            &case,
        );
        assert!(found.contains_key("Transcript"), "{case}: {found:?}");
        for mark in &marks {
            let target = ClickTarget::TranscriptMark(mark.block);
            assert!(found.contains_key(&format!("{target:?}")), "{case}");
            assert_eq!(
                window.mutator.painted_control_area(target),
                Some(crate::transcript_mark_area(sidebar, *mark, true)),
                "{case}: the hovered mark is drawn where it was"
            );
        }
    }
}

/// Marks drawn closer together than a press reaches share the rows between
/// them, and each inspected box holds exactly the rows its mark answers.
#[test]
fn crowded_rail_marks_are_inspected_over_the_rows_they_answer() {
    seeddesk_test_seal::seal_test!();
    let marks: Vec<crate::TranscriptMark> = [100, 105, 111, 150]
        .into_iter()
        .enumerate()
        .map(|(block, y)| crate::TranscriptMark {
            block,
            y,
            kind: TranscriptMarkKind::Written,
        })
        .collect();
    for row in 80..180 {
        for half in [0.0, 0.5] {
            let y = f64::from(row) + half;
            let Some(block) = crate::transcript_mark_at(&marks, 0, 1.5, y) else {
                continue;
            };
            let area = crate::transcript_mark_press_area(&marks, 0, block).unwrap();
            assert!(area.contains(1.5, y), "mark {block} at {y}: {area:?}");
        }
    }
    for mark in &marks {
        let area = crate::transcript_mark_press_area(&marks, 0, mark.block).unwrap();
        assert_eq!(
            crate::transcript_mark_at(&marks, 0, 1.5, f64::from(area.y + area.height / 2)),
            Some(mark.block),
            "a press at the middle of the box a mark is inspected by takes it"
        );
    }
}

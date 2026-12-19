//! Tests person takeover of coordinator children (frontend/children.rs; host side in
//! hosted_coordinators.rs): first personal message permanently removes coordinator start/archive
//! control; set SEEDDESK_APP_FRAME_DIR to save PNG frames.

use super::hosted::chat_row;
use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::{ChildGateMode, ChildSetting};

const PARENT: &str = "0000000000000000000000000000c0a0";

fn store_child(
    headless: &mut HeadlessMutator,
    identity: &str,
    setting: &ChildSetting,
    records: &[TranscriptRecord],
) -> usize {
    headless
        .mutator
        .chat_store
        .write_child_setting(identity, setting)
        .unwrap();
    let created = test_created_record(identity, now_unix_ms());
    let index = headless.store_recorded_chat(&created, records);
    assert_eq!(
        headless.mutator.chats[index].chat.child.as_ref(),
        Some(setting),
        "the window reads the child's record with the chat"
    );
    index
}

fn controlled() -> ChildSetting {
    ChildSetting::new(PARENT, ChildGateMode::NoGates, false)
}

fn taken_over() -> ChildSetting {
    ChildSetting {
        taken_over: Some(1),
        ..controlled()
    }
}

/// What a child's log holds once its coordinator has had its way with it:
/// the opening a window sent for the coordinator, which is recorded as a
/// message like any the person writes, and a message from the coordinator.
fn coordinated_conversation() -> Vec<TranscriptRecord> {
    let now = now_unix_ms();
    vec![
        test_user_record(
            Some("user:opening"),
            "[The coordinator chat started this chat.]\n\nBuild the parser.",
            Some(now),
        ),
        TranscriptRecord::Instruction {
            item: Some("parent-message:5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e".to_owned()),
            text: "Use the newer grammar.".to_owned(),
            at_unix_ms: Some(now),
            solo_catch_up: false,
        },
    ]
}

fn stored(headless: &HeadlessMutator, identity: &str) -> ChildSetting {
    headless
        .mutator
        .chat_store
        .read_child_setting(identity)
        .unwrap()
        .expect("the child keeps its record")
}

fn marked(headless: &mut HeadlessMutator, index: usize) -> bool {
    chat_row_has_color(headless, index, crate::chat_taken_over_color())
}

fn send(headless: &mut HeadlessMutator, index: usize, text: &str) {
    headless.mutator.select_chat(index);
    headless.focus();
    headless.type_text(text);
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
}

#[test]
fn the_row_menu_returns_a_child_and_a_later_message_takes_it_back() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let child = "0000000000000000000000000000c0a8";
    let index = store_child(
        &mut window,
        child,
        &controlled(),
        &coordinated_conversation(),
    );
    window.mutator.select_chat(index);
    window.focus();
    // Use the normal personal-message path so the test catches a stale
    // window-local takeover mark as well as the durable record.
    window.attach_host(index);
    window.mutator.chats[index].chat.status = ChatStatus::Ready;
    send(&mut window, index, "Let me steer this chat.");
    window.secondary_click(chat_row(&window, index));
    let menu = window.mutator.chat_menu.clone().unwrap();
    let item = crate::ChatMenuItem::ReturnToCoordinator;
    assert!(menu.offers(item));
    assert_eq!(item.label(), "Give back to Coordinator");
    let area = crate::chat_menu_layout(&menu, window.mutator.width, window.mutator.height)
        .area_of(item)
        .unwrap();
    window.click_area(area);
    window.settle_filesystem();
    let returned = stored(&window, child);
    assert!(!returned.is_taken_over());
    assert!(returned.returned.is_some());
    assert_eq!(returned.parent, PARENT);
    assert_eq!(returned.gate_mode, ChildGateMode::NoGates);
    assert!(returned.refuses_gates());
    assert!(!marked(&mut window, index));
    assert!(window.mutator.notice.is_none());
    window.secondary_click(chat_row(&window, index));
    assert!(!window.mutator.chat_menu.as_ref().unwrap().offers(item));
    window.mutator.chat_menu = None;

    let _ = window.host_request();
    window.mutator.chats[index].shared.pending_submission = None;
    window.mutator.chats[index].chat.status = ChatStatus::Ready;
    send(&mut window, index, "I am steering it again.");
    assert!(stored(&window, child).is_taken_over());
    assert!(!stored(&window, child).refuses_gates());
    assert!(marked(&mut window, index));
    let _ = window.host_request();
    window.mutator.chats[index].shared.pending_submission = None;
    window.mutator.chats[index].chat.status = ChatStatus::Ready;

    // Another window's return must also release this window's follower.
    let store = window.mutator.chat_store.clone();
    store.return_child_to_coordinator(child, 99).unwrap();
    store
        .change_child_setting(child, |setting| setting.archive_requested = true)
        .unwrap();
    window.observe_store();
    assert!(!marked(&mut window, index));
    window.mutator.active_chat = None;
    window.mutator.follow_children();
    window.settle_filesystem();
    assert!(store.read_chat_archived(child));

    let ordinary = window.store_chat("0000000000000000000000000000c0a9");
    window.secondary_click(chat_row(&window, ordinary));
    assert!(!window.mutator.chat_menu.as_ref().unwrap().offers(item));
}

#[test]
fn child_control_writes_follow_the_latest_action_and_a_failed_return_stays_yours() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let child = "0000000000000000000000000000c0aa";
    let index = store_child(
        &mut window,
        child,
        &controlled(),
        &coordinated_conversation(),
    );
    window.settle_filesystem();
    window.mutator.note_person_wrote_to_child(index);
    window.mutator.return_child_to_coordinator(index);
    step_filesystem(&mut window);
    assert!(
        !window.mutator.chats[index]
            .chat
            .child
            .as_ref()
            .unwrap()
            .is_taken_over(),
        "a late takeover completion cannot undo the later return"
    );
    window.mutator.note_person_wrote_to_child(index);
    step_filesystem(&mut window);
    assert!(
        window.mutator.chats[index]
            .chat
            .child
            .as_ref()
            .unwrap()
            .is_taken_over(),
        "a late return completion cannot undo the later message"
    );
    step_filesystem(&mut window);
    assert_eq!(
        window.mutator.chats[index].chat.child.as_ref(),
        Some(&stored(&window, child))
    );

    window.mutator.return_child_to_coordinator(index);
    std::fs::remove_file(
        window
            .mutator
            .chat_store
            .directory
            .join(format!("{child}.child-v1")),
    )
    .unwrap();
    step_filesystem(&mut window);
    assert!(window.mutator.chats[index]
        .chat
        .child
        .as_ref()
        .unwrap()
        .is_taken_over());
    assert!(window
        .mutator
        .notice
        .as_ref()
        .unwrap()
        .contains("saved state is uncertain"));
}

/// Coordinator-sent openings (stored as user records) and coordinator messages do not trigger
/// takeover; only the person's first message does (persisted globally, preserving its timestamp
/// across later messages), and non-child chats write no record.
#[test]
fn a_persons_message_takes_a_child_over_and_nothing_else_does() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let child = "0000000000000000000000000000c0a1";
    let index = store_child(
        &mut headless,
        child,
        &controlled(),
        &coordinated_conversation(),
    );
    assert!(
        headless.mutator.chats[index].chat.person_has_written(),
        "the conversation alone cannot tell the coordinator's opening from the person's \
         message, which is why the takeover has a record of its own"
    );
    headless.mutator.follow_children();
    headless.settle_filesystem();
    assert_eq!(stored(&headless, child).taken_over, None);
    assert!(!marked(&mut headless, index));

    headless.attach_host(index);
    headless.mutator.chats[index].chat.status = ChatStatus::Ready;
    send(&mut headless, index, "Leave the parser to me.");
    let taken = stored(&headless, child)
        .taken_over
        .expect("the person's message took the child over");
    assert_eq!(
        headless.mutator.chats[index].chat.child.as_ref(),
        Some(&stored(&headless, child)),
        "the window shows what it stored"
    );
    assert!(
        marked(&mut headless, index),
        "the row says it is the person's"
    );
    headless.keep_frame("child-taken-over-row");

    let _ = headless.host_request();
    headless.mutator.chats[index].shared.pending_submission = None;
    headless.mutator.chats[index].chat.status = ChatStatus::Ready;
    send(&mut headless, index, "And the lexer.");
    assert_eq!(
        stored(&headless, child).taken_over,
        Some(taken),
        "the first message's moment stays"
    );

    let ordinary = "0000000000000000000000000000c0a2";
    let other = headless.store_started_chat(ordinary, "Hello");
    headless.attach_host(other);
    headless.mutator.chats[other].chat.status = ChatStatus::Ready;
    send(&mut headless, other, "Carry on.");
    assert!(
        headless
            .mutator
            .chat_store
            .read_child_setting(ordinary)
            .unwrap()
            .is_none(),
        "a chat no coordinator started is nobody's to take over"
    );
    assert!(!marked(&mut headless, other));
}

/// A taken-over child ignores coordinator archive requests, post-integration archiving, and
/// coordinator-initiated starts, leaving all lifecycle control to the person.
#[test]
fn a_taken_over_child_is_neither_archived_nor_started_for_its_coordinator() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let integrated = |setting: ChildSetting| ChildSetting {
        integrated: Some("a".repeat(40)),
        ..setting
    };
    let asked = |setting: ChildSetting| ChildSetting {
        archive_requested: true,
        ..setting
    };
    let archived_for_it = [
        ("0000000000000000000000000000c0b1", asked(controlled())),
        ("0000000000000000000000000000c0b2", integrated(controlled())),
    ];
    let kept_for_the_person = [
        ("0000000000000000000000000000c0b3", asked(taken_over())),
        ("0000000000000000000000000000c0b4", integrated(taken_over())),
    ];
    for (identity, setting) in archived_for_it.iter().chain(&kept_for_the_person) {
        store_child(
            &mut headless,
            identity,
            setting,
            &coordinated_conversation(),
        );
    }
    let unstarted = "0000000000000000000000000000c0b5";
    let index = store_child(&mut headless, unstarted, &taken_over(), &[]);
    headless.mutator.chats[index].chat.prepared = vec!["Build the parser.".to_owned()];
    assert!(!headless.mutator.chats[index].chat.has_agent_input_ever);
    headless.mutator.active_chat = None;

    headless.mutator.follow_children();
    headless.settle_filesystem();
    let store = headless.mutator.chat_store.clone();
    for (identity, _) in &archived_for_it {
        assert!(store.read_chat_archived(identity), "{identity}");
    }
    for (identity, _) in &kept_for_the_person {
        assert!(
            !store.read_chat_archived(identity),
            "{identity} is the person's to archive"
        );
        let at = headless.chat_index_of(identity);
        assert!(!headless.mutator.chats[at].chat.archived, "{identity}");
    }
    assert!(
        store.read_child_start(unstarted).unwrap().is_none(),
        "no window started the child the person took over"
    );
}

/// The window disappears at each durable boundary. The replacement reads the
/// same opening obligation, even when it must replay from ordinal zero.
#[test]
fn child_opening_survives_window_replacement_at_every_admission_boundary() {
    seeddesk_test_seal::seal_test!();
    // harness_clock is process-global; keep its tempdir alive across loop iterations.
    let clock_directory = tempfile::tempdir().unwrap();
    crate::frontend::headless::harness_clock(clock_directory.path());
    for (agent, boundary) in [ChatAgent::chosen(AgentModel::CodexSol), ChatAgent::Mixed]
        .into_iter()
        .flat_map(|agent| {
            [
                "claim",
                "admission",
                "checkpoint",
                "accepted",
                "accepted_restart",
                "settled",
            ]
            .map(move |boundary| (agent, boundary))
        })
    {
        let (temporary, repository) = test_repository_with_providers();
        let mut window = HeadlessMutator::open_hosted_with(
            temporary,
            repository.clone(),
            &[Backend::Codex, Backend::Claude],
        );
        window.report_idle_merge_manager();
        let workspace = ChatWorkspace::create(&repository, 1411).unwrap();
        let identity = workspace.identity.clone();
        let mut created = created_record_for_workspace(&workspace, 1411, 1);
        if let TranscriptRecord::Created {
            agent: recorded_agent,
            ..
        } = &mut created
        {
            *recorded_agent = Some(agent);
        }
        let store = window.mutator.chat_store.clone();
        let messages = vec![
            "Smoke opening first".to_owned(),
            "Smoke opening second".to_owned(),
        ];
        let outgoing = opening_messages(&messages, agent.is_mixed());
        store.write_child_setting(&identity, &controlled()).unwrap();
        store.write_chat_prepared(&identity, &messages).unwrap();
        let index = window.store_recorded_chat(&created, &[]);
        window.settle_filesystem();
        let executor = window.take_disk_queue();
        window.mutator.follow_children();
        let claimed = executor
            .execute_next()
            .expect("the claim is published before its callback");
        let Some(crate::ChildStartClaim::Obligation(obligation)) =
            store.read_child_start(&identity).unwrap()
        else {
            panic!("versioned start");
        };
        assert_eq!(obligation.state, crate::ChildStartState::Pending);
        if boundary != "claim" {
            executor.deliver(claimed);
            window.mutator.poll_filesystem();
            assert_eq!(
                window.mutator.chats[index]
                    .shared
                    .pending_submission
                    .as_ref()
                    .unwrap()
                    .request_id,
                obligation.request_id
            );
            if boundary == "checkpoint" {
                window.run_until_time_passes(
                    "the exact opening checkpoint",
                    Duration::from_millis(250),
                    |window| {
                        let pending = window.mutator.chats[index]
                            .shared
                            .pending_submission
                            .as_ref()
                            .unwrap();
                        window
                            .mutator
                            .draft_checkpoint
                            .chats
                            .get(&identity)
                            .and_then(|draft| draft.pending_submit.as_ref())
                            == Some(pending)
                    },
                );
            } else if matches!(boundary, "accepted" | "accepted_restart" | "settled") {
                window.run_until_time_passes(
                    "the final opening acceptance",
                    Duration::from_millis(250),
                    |window| {
                        if window
                            .mutator
                            .workers
                            .filesystem
                            .pending(&format!("child-start-settle:{identity}"))
                        {
                            return true;
                        }
                        drain_disk_queue(window, &executor);
                        false
                    },
                );
                assert_eq!(
                    store.read_chat_prepared_state(&identity),
                    PreparedMessagesRead::Loaded(messages.clone())
                );
                if boundary == "settled" {
                    let settled = executor.execute_next().unwrap();
                    assert!(
                        matches!(store.read_child_start(&identity).unwrap(), Some(crate::ChildStartClaim::Obligation(record)) if record.state == crate::ChildStartState::Settled)
                    );
                    drop(settled); // die after settlement, before retiring the opening
                }
            }
        } else {
            drop(claimed);
        }
        drop(executor);
        window = if boundary == "accepted_restart" {
            window.restart_hosted("pending-child-host-restart")
        } else {
            window.replace_hosted_window()
        };
        window.run_until_time_passes(
            "the recovered child opening",
            Duration::from_millis(250),
            |window| {
                let Some(crate::ChildStartClaim::Obligation(record)) =
                    store.read_child_start(&identity).unwrap()
                else {
                    panic!("retained start obligation at {agent:?}/{boundary}")
                };
                if record.state == crate::ChildStartState::Pending {
                    if let Some(entry) = window
                        .mutator
                        .chats
                        .iter()
                        .find(|entry| entry.identity() == identity)
                    {
                        assert_eq!(
                            entry.chat.prepared, messages,
                            "the unsettled opening remains recoverable at {agent:?}/{boundary}"
                        );
                    }
                }
                record.state == crate::ChildStartState::Settled
                    && window
                        .mutator
                        .chats
                        .iter()
                        .find(|entry| entry.identity() == identity)
                        .is_some_and(|entry| entry.chat.prepared.is_empty())
                    && open_chat_log(&store.log_path(&identity))
                        .unwrap()
                        .is_some_and(|log| {
                            outgoing.iter().all(|text| {
                                log.messages
                                    .iter()
                                    .filter(|message| {
                                        message.speaker == Speaker::User && message.text == *text
                                    })
                                    .count()
                                    == 1
                            })
                        })
            },
        );
        let log = open_chat_log(&store.log_path(&identity)).unwrap().unwrap();
        for (ordinal, text) in outgoing.iter().enumerate() {
            assert_eq!(
                log.messages
                    .iter()
                    .filter(|message| message.speaker == Speaker::User && message.text == *text)
                    .count(),
                1,
                "{boundary}: {text}"
            );
            assert!(
                log.messages.iter().any(|message| message
                    .item_id
                    .as_deref()
                    .is_some_and(|item| item
                        .starts_with(&submitted_item_prefix(&obligation.submission_id(ordinal))))),
                "stable durable identity at {boundary}"
            );
        }
        window = window.restart_hosted("child-start-restart");
        window.run_until_time_passes(
            "the restarted child view",
            Duration::from_millis(250),
            |window| {
                window
                    .mutator
                    .chats
                    .iter()
                    .any(|entry| entry.identity() == identity)
            },
        );
        for text in &outgoing {
            assert_eq!(
                open_chat_log(&store.log_path(&identity))
                    .unwrap()
                    .unwrap()
                    .messages
                    .iter()
                    .filter(|message| message.speaker == Speaker::User && message.text == *text)
                    .count(),
                1
            );
        }
    }
}

#[test]
fn child_start_guards_cancel_the_original_obligation_and_legacy_stays_consumed() {
    seeddesk_test_seal::seal_test!();
    for guard in [
        "archive",
        "deleting",
        "takeover",
        "stop",
        "trusted",
        "preparing",
        "legacy",
    ] {
        let mut window = HeadlessMutator::open();
        let identity = "0000000000000000000000000000c0a7";
        let index = store_child(&mut window, identity, &controlled(), &[]);
        let store = window.mutator.chat_store.clone();
        let opening = vec!["Smoke original opening".to_owned()];
        store.write_chat_prepared(identity, &opening).unwrap();
        window.mutator.chats[index].chat.prepared = opening.clone();
        window.attach_host(index);
        if guard == "legacy" {
            seeddesk_atomic_file::write(
                store
                    .directory
                    .join(format!("{identity}.child-start-taken")),
                b"",
            )
            .unwrap();
        }
        window.settle_filesystem();
        let executor = window.take_disk_queue();
        window.mutator.follow_children();
        let claimed = executor.execute_next().unwrap();
        let saved = store.read_child_start(identity).unwrap().unwrap();
        match guard {
            "archive" => {
                store.write_chat_archived(identity, true).unwrap();
                window.mutator.chats[index].chat.archived = true;
            }
            "deleting" => {
                seeddesk_atomic_file::write(store.deleting_path(identity), b"pending\n").unwrap();
                window.mutator.chats[index].chat.deleting = true;
            }
            "takeover" => {
                window.mutator.chats[index].chat.child =
                    Some(store.take_over_child(identity, 7).unwrap());
            }
            "stop" => {
                let host = test_host_descriptor(identity, "i-child-guard.sock", std::process::id());
                store
                    .record_host_stop(
                        identity,
                        &host,
                        "11111111-2222-4333-8444-555555555555",
                        [0; 32],
                        true,
                    )
                    .unwrap();
                window.mutator.chats[index].shared.stop_after_start = true;
            }
            "trusted" => {
                window.mutator.chats[index].shared.pending_prepared_chat =
                    Some(prepared_chat_consent_projection(
                        "d0ffb3c2-5e6a-4b7c-8d9e-0f1a2b3c4d5e".into(),
                        ChatAgent::chosen(AgentModel::CodexSol),
                        "child asks for a decision",
                        2_000,
                    ));
                assert!(window.mutator.chats[index].awaits_trusted_decision());
            }
            "preparing" => {
                window.mutator.chats[index].shared.liveness = SharedLiveness::PreparedChatPending {
                    source_chat: PARENT.to_owned(),
                    request_id: "still being prepared".into(),
                };
            }
            _ => {}
        }
        executor.deliver(claimed);
        window.mutator.poll_filesystem();
        drain_disk_queue(&mut window, &executor);
        assert!(
            window.mutator.chats[index]
                .shared
                .pending_submission
                .is_none(),
            "{guard}"
        );
        if matches!(guard, "archive" | "deleting" | "takeover" | "stop") {
            assert!(
                matches!(store.read_child_start(identity).unwrap(), Some(crate::ChildStartClaim::Obligation(record)) if record.state == crate::ChildStartState::Cancelled)
            );
        } else if guard == "legacy" {
            assert_eq!(saved, crate::ChildStartClaim::Legacy);
        } else {
            assert!(
                matches!(store.read_child_start(identity).unwrap(), Some(crate::ChildStartClaim::Obligation(record)) if record.state == crate::ChildStartState::Pending)
            );
        }
        assert_eq!(
            store.read_chat_prepared_state(identity),
            PreparedMessagesRead::Loaded(opening)
        );
    }
}

#[test]
fn two_windows_recover_the_same_child_start_without_minting_another_uuid() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut first = HeadlessMutator::open_hosted(temporary, repository.clone());
    first.report_idle_merge_manager();
    let workspace = ChatWorkspace::create(&repository, 1441).unwrap();
    let identity = workspace.identity.clone();
    let created = created_record_for_workspace(&workspace, 1441, 1);
    let store = first.mutator.chat_store.clone();
    store.write_child_setting(&identity, &controlled()).unwrap();
    store
        .write_chat_prepared(&identity, &["Smoke two windows".to_owned()])
        .unwrap();
    let first_index = first.store_recorded_chat(&created, &[]);
    first.settle_filesystem();
    let first_disk = first.take_disk_queue();
    first.mutator.follow_children();
    let first_claim = first_disk.execute_next().unwrap();
    let mut second = first.open_second_hosted_window();
    second.settle_filesystem();
    let second_disk = second.take_disk_queue();
    second.run_until_time_passes(
        "the second window to discover the child",
        Duration::from_millis(250),
        |window| {
            window
                .mutator
                .chats
                .iter()
                .any(|entry| entry.identity() == identity)
        },
    );
    let second_index = second.chat_index_of(&identity);
    second.mutator.follow_children();
    let second_claim = loop {
        let completion = second_disk.execute_next().unwrap();
        if completion.0 == format!("child-start:{identity}") {
            break completion;
        }
        // Discovery also queues sidecar reads. Deliver those projections
        // before asserting on the explicit child-start transaction.
        second_disk.deliver(completion);
        second.mutator.poll_filesystem();
    };
    second_disk.deliver(second_claim);
    second.mutator.poll_filesystem();
    first_disk.deliver(first_claim);
    first.mutator.poll_filesystem();
    assert_eq!(
        first.mutator.chats[first_index].shared.pending_submission,
        second.mutator.chats[second_index].shared.pending_submission
    );
    first.run_until_time_passes("the shared child opening", Duration::from_millis(250), |first| {
        drain_disk_queue(first, &first_disk);
        drain_disk_queue(&mut second, &second_disk);
        second.turn();
        second.advance(Duration::from_millis(250));
        matches!(store.read_child_start(&identity).unwrap(), Some(crate::ChildStartClaim::Obligation(record)) if record.state == crate::ChildStartState::Settled)
            && open_chat_log(&store.log_path(&identity)).unwrap().is_some_and(|log| log.messages.iter().filter(|message| message.speaker == Speaker::User && message.text == "Smoke two windows").count() == 1)
    });
    assert_eq!(
        open_chat_log(&store.log_path(&identity))
            .unwrap()
            .unwrap()
            .messages
            .iter()
            .filter(
                |message| message.speaker == Speaker::User && message.text == "Smoke two windows"
            )
            .count(),
        1
    );
}

fn archive_obligation(window: &mut HeadlessMutator, identity: &str) -> usize {
    let setting = ChildSetting {
        archive_requested: true,
        ..controlled()
    };
    let index = store_child(window, identity, &setting, &coordinated_conversation());
    window.attach_host(index);
    window.mutator.chats[index].chat.status = ChatStatus::Ready;
    window.mutator.active_chat = None;
    window.settle_filesystem();
    while window.host_request().is_some() {}
    index
}

#[test]
fn automatic_archive_recovers_from_capacity_once_and_rechecks_takeover_and_active_chat() {
    seeddesk_test_seal::seal_test!();
    for suppress in [0, 1, 2] {
        let mut window = HeadlessMutator::open();
        let identity = "0000000000000000000000000000c0b0";
        let index = archive_obligation(&mut window, identity);
        window.settle_filesystem();
        fill_filesystem_queue(&mut window, "held");
        window.mutator.follow_children();
        assert!(!window.mutator.chats[index].chat.archived);
        assert!(!window.mutator.chats[index].chat.archive_unstored);
        assert!(!window.mutator.chat_store.read_chat_archived(identity));
        assert!(window
            .mutator
            .notice
            .as_deref()
            .unwrap()
            .contains("Could not store the chat's archive flag"));
        for _ in 0..128 {
            window.run(crate::frontend::headless::Lane::Filesystem);
            window.deliver(crate::frontend::headless::Lane::Filesystem);
        }
        window.mutator.poll_filesystem();
        window.advance(Duration::from_millis(999));
        window.mutator.follow_children();
        assert!(!window
            .mutator
            .workers
            .filesystem
            .pending(&format!("archive:{identity}")));
        if suppress == 1 {
            window.mutator.active_chat = Some(index);
        }
        if suppress == 2 {
            window.mutator.note_person_wrote_to_child(index);
        }
        window.advance(Duration::from_millis(1));
        window.mutator.follow_children();
        if suppress != 0 {
            assert!(!window
                .mutator
                .workers
                .filesystem
                .pending(&format!("archive:{identity}")));
            continue;
        }
        assert!(window.mutator.chats[index].chat.archive_unstored);
        step_filesystem(&mut window);
        assert!(window.mutator.chat_store.read_chat_archived(identity));
        let notes = std::iter::from_fn(|| window.host_request())
            .filter(|request| matches!(request.command, ChatHostWireCommand::SystemNote { .. }))
            .count();
        assert_eq!(notes, 1);
        window.mutator.set_chat_archived(index, false);
        step_filesystem(&mut window);
        window.advance(Duration::from_secs(60));
        window.mutator.follow_children();
        assert!(!window.mutator.chat_store.read_chat_archived(identity));
        assert!(!window
            .mutator
            .workers
            .filesystem
            .pending(&format!("archive:{identity}")));
    }
}

#[test]
fn automatic_archive_classifies_permanent_markers_and_caps_temporary_backoff() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let identity = "0000000000000000000000000000c0b1";
    let index = archive_obligation(&mut window, identity);
    let marker = window.mutator.chat_store.archived_path(identity);
    fs::create_dir(&marker).unwrap();
    window.settle_filesystem();
    window.mutator.follow_children();
    step_filesystem(&mut window);
    assert!(!window.mutator.chats[index].chat.archived);
    assert!(!window.mutator.chats[index].chat.archive_unstored);
    assert!(window
        .mutator
        .child_follower
        .archive_refused
        .contains(identity));
    assert!(window
        .mutator
        .notice
        .as_deref()
        .unwrap()
        .contains("Could not store the chat's archive flag"));
    assert_eq!(
        std::iter::from_fn(|| window.host_request())
            .filter(|request| matches!(request.command, ChatHostWireCommand::Failure { .. }))
            .count(),
        1
    );
    window.mutator.notice = None;
    fs::remove_dir(marker).unwrap();
    window.advance(Duration::from_secs(60));
    window.mutator.follow_children();
    assert!(!window
        .mutator
        .workers
        .filesystem
        .pending(&format!("archive:{identity}")));
    assert!(window.mutator.notice.is_none());
    assert_eq!(
        std::iter::from_fn(|| window.host_request())
            .filter(|request| matches!(request.command, ChatHostWireCommand::Failure { .. }))
            .count(),
        0
    );
    // Manual archive remains available after a permanent automatic refusal.
    window.mutator.set_chat_archived(index, true);
    step_filesystem(&mut window);
    assert!(window.mutator.chat_store.read_chat_archived(identity));

    let retry_identity = "0000000000000000000000000000c0b2";
    let error = anyhow::Error::from(std::io::Error::from_raw_os_error(libc::EIO));
    for (n, seconds) in [1, 2, 4, 8, 16, 30, 30].into_iter().enumerate() {
        assert_eq!(
            window
                .mutator
                .automatic_child_archive_failed(retry_identity, &error, false),
            n == 0
        );
        let (at, delay) = window.mutator.child_follower.archive_retries[retry_identity];
        assert_eq!(delay, Duration::from_secs(seconds));
        assert_eq!(at, seeddesk_core::clock::behaviour() + delay);
        window.advance(delay);
    }
    let changed = anyhow::Error::from(std::io::Error::from_raw_os_error(libc::ENOSPC));
    assert!(window
        .mutator
        .automatic_child_archive_failed(retry_identity, &changed, false));
    window
        .mutator
        .automatic_child_archive_succeeded(retry_identity);
    assert!(!window
        .mutator
        .child_follower
        .archive_retries
        .contains_key(retry_identity));
    for (identity, error, temporary) in [
        ("eio", std::io::Error::from_raw_os_error(libc::EIO), true),
        (
            "emfile",
            std::io::Error::from_raw_os_error(libc::EMFILE),
            true,
        ),
        (
            "enfile",
            std::io::Error::from_raw_os_error(libc::ENFILE),
            true,
        ),
        (
            "enolck",
            std::io::Error::from_raw_os_error(libc::ENOLCK),
            true,
        ),
        (
            "euclean",
            std::io::Error::from_raw_os_error(libc::EUCLEAN),
            true,
        ),
        (
            "permission",
            std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            false,
        ),
        (
            "other",
            std::io::Error::other("unclassified explicit error"),
            false,
        ),
    ] {
        window
            .mutator
            .automatic_child_archive_failed(identity, &anyhow::Error::from(error), false);
        assert_eq!(
            window
                .mutator
                .child_follower
                .archive_retries
                .contains_key(identity),
            temporary,
            "retry classification for {identity}"
        );
        assert_eq!(
            window
                .mutator
                .child_follower
                .archive_refused
                .contains(identity),
            !temporary,
            "permanent classification for {identity}"
        );
    }
}

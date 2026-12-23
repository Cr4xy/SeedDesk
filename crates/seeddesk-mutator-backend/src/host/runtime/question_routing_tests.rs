//! Deterministic routing at the host's durable handover boundary. No
//! provider timing or person's press is needed to inspect the queued turn.

use super::*;
use crate::host::runtime::test_support::*;
use crate::host::runtime::{PendingMessage, QueuedMessageRecord};
use crate::question_routing::HeldQuestionOffer;
use crate::questions::Question;
use crate::tests_prelude::*;
use crate::{AgentIdentity, AgentModel, ChatStatus};

const MODEL_A: AgentModel = AgentModel::CodexSol;
const MODEL_B: AgentModel = AgentModel::ClaudeOpus;
const CHILD: &str = "11111111111111111111111111111111";
const PARENT: &str = "22222222222222222222222222222222";
const HANDOVER_ALREADY_DURABLE: &str = "another mixed-chat handover is already durable";

fn store(runtime: &ChatHostRuntime) -> ChatStore {
    runtime.host.session.ownership.store.clone()
}

#[track_caller]
fn mixed_two_turns() -> (TempDir, ChatHostRuntime) {
    let (temporary, mut runtime) = fixture(true);
    two_turns(&mut runtime);
    (temporary, runtime)
}

#[track_caller]
fn link_to_parent(runtime: &ChatHostRuntime) {
    store(runtime)
        .write_chat_spawned_by(&runtime.own_identity(), PARENT)
        .unwrap();
}

#[track_caller]
fn reload_roster(runtime: &mut ChatHostRuntime) {
    runtime.core.voice = None;
    runtime.host.session.roster = Some(
        store(runtime)
            .read_mixed_roster(&runtime.own_identity())
            .unwrap(),
    );
}

#[track_caller]
fn reload_question_routing(runtime: &mut ChatHostRuntime) {
    runtime.question_routing = store(runtime)
        .read_question_routing(&runtime.own_identity())
        .unwrap()
        .unwrap();
}

#[track_caller]
fn open_questions(runtime: &mut ChatHostRuntime) {
    runtime.core.questions =
        crate::questions::QuestionBook::open(&store(runtime), &runtime.own_identity()).unwrap();
}

#[track_caller]
fn reopened_question_cards(runtime: &ChatHostRuntime) -> Vec<QuestionCard> {
    crate::questions::QuestionBook::open(&store(runtime), &runtime.own_identity())
        .unwrap()
        .cards
}

fn person_notice(key: &str) -> HeldQuestionOffer {
    HeldQuestionOffer {
        chat: CHILD.into(),
        key: key.into(),
        questions: vec![question()],
        needs_person: true,
        escalations: Vec::new(),
    }
}

fn receive_person_notice(runtime: &mut ChatHostRuntime, notice: &HeldQuestionOffer) {
    runtime.receive_question_routing(&QuestionRoutingHold {
        person_notices: vec![notice.clone()],
        ..Default::default()
    });
}

fn parent_msg(
    id: impl Into<String>,
    from: &str,
    text: impl Into<String>,
    delivery: crate::question_routing::MessageDelivery,
) -> ParentMessage {
    ParentMessage {
        id: id.into(),
        from: from.into(),
        text: text.into(),
        options: crate::question_routing::MessageOptions {
            delivery,
            progress_key: None,
        },
    }
}

fn interrupt_msg(id: impl Into<String>, from: &str, text: impl Into<String>) -> ParentMessage {
    parent_msg(
        id,
        from,
        text,
        crate::question_routing::MessageDelivery::Interrupt,
    )
}

fn receive_messages(runtime: &mut ChatHostRuntime, parent_messages: Vec<ParentMessage>) {
    runtime.receive_question_routing(&QuestionRoutingHold {
        parent_messages,
        ..Default::default()
    });
}

#[track_caller]
fn instruct_held_question(runtime: &mut ChatHostRuntime, offer: &HeldQuestionOffer) {
    runtime
        .instruct_own_agent(
            crate::host::wake::WakeCause::HeldQuestion,
            &held_question_item(offer),
            &held_question_text(offer, Some(&crate::chat_links::ChatLink::Child), None),
        )
        .unwrap();
}

#[track_caller]
fn only_queued_handover(runtime: &ChatHostRuntime) -> PendingMessage {
    let records = queued(runtime);
    let [QueuedMessageRecord::Handover {
        item,
        text,
        model,
        fed,
        dispatch_unknown,
    }] = records.as_slice()
    else {
        panic!("{records:?}")
    };
    PendingMessage::Handover {
        item: item.clone(),
        text: text.clone(),
        model: *model,
        fed: *fed,
        dispatch_unknown: *dispatch_unknown,
    }
}

#[test]
fn a_person_only_notice_is_durable_and_never_creates_a_held_question() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    let notice = person_notice("abababababababababababababababab");
    let hold = QuestionRoutingHold {
        person_notices: vec![notice.clone()],
        ..Default::default()
    };
    runtime.receive_question_routing(&hold);
    runtime.receive_question_routing(&hold);
    assert_eq!(
        runtime.question_routing.person_notices,
        std::slice::from_ref(&notice)
    );
    assert!(store(&runtime).has_question_routing_work(&runtime.own_identity()));
    runtime.advance_question_routing();
    handover(
        &runtime,
        &person_notice_item(&notice),
        MODEL_B,
        "who is deciding",
    );
    assert!(runtime.question_routing.held.is_empty());
    assert!(runtime.question_routing.person_notices.is_empty());
    // Another observer can learn this revision without asking for the
    // notice's receipt. Reoffering it must return that receipt even though
    // delivering it again changes no durable state or conversation revision.
    let revision = runtime.revision;
    let snapshot_with = |routing: Option<QuestionRoutingHold>| {
        let mut command = snapshot_command();
        if let ChatHostWireCommand::Snapshot {
            since_revision,
            question_routing,
            ..
        } = &mut command
        {
            *since_revision = Some(revision);
            *question_routing = routing;
        }
        command
    };
    let unrelated = answer_ipc_command(
        &mut runtime,
        "81818181-2323-4545-8787-818181818181",
        snapshot_with(None),
    );
    assert!(matches!(
        unrelated.payload,
        Some(crate::ChatHostWirePayload::NotModified)
    ));
    let reply = answer_ipc_command(
        &mut runtime,
        "91919191-2323-4545-8787-919191919191",
        snapshot_with(Some(hold.clone())),
    );
    let Some(crate::ChatHostWirePayload::Snapshot { snapshot }) = reply.payload else {
        panic!("the receipt must reach the window: {reply:?}");
    };
    assert_eq!(
        snapshot.received_parent_messages,
        std::slice::from_ref(&notice.key)
    );
    let before = queued(&runtime);
    runtime.receive_question_routing(&hold);
    runtime.advance_question_routing();
    assert_eq!(queued(&runtime), before);
    accept_handover(&mut runtime);
    // A restart reads the durable receipt. A stale snapshot whose receipt
    // aged out still cannot repeat the instruction already in history.
    reload_question_routing(&mut runtime);
    assert_eq!(
        runtime.question_routing.received,
        std::slice::from_ref(&notice.key)
    );
    runtime.question_routing.received.clear();
    runtime.receive_question_routing(&hold);
    runtime.advance_question_routing();
    assert!(queued(&runtime).is_empty());
    assert_eq!(runtime.question_routing.received, [notice.key]);
}

#[test]
fn manual_and_automatic_passes_stop_at_the_post_pass_boundary() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture(true);
    let store = store(&runtime);
    let own = runtime.own_identity();
    let top = "33333333333333333333333333333333";
    store.write_chat_spawned_by(PARENT, top).unwrap();
    let mut previous = top.to_owned();
    for n in 100..112 {
        let next = format!("{n:032x}");
        store.write_chat_spawned_by(&previous, &next).unwrap();
        previous = next;
    }
    open_questions(&mut runtime);
    for prior in [6, 7, 8] {
        for automatic in [false, true] {
            let mut card =
                QuestionCard::asked_with_tool(vec![question()], false, Some(PARENT.into()))
                    .unwrap();
            card.routing.addressed = Some("44444444444444444444444444444444".into());
            card.routing.escalations = (1..=prior)
                .map(|n| QuestionEscalation {
                    by: format!("{n:032x}"),
                    reason: format!("prior {n}"),
                    recommendations: vec![],
                    automatic: false,
                })
                .collect();
            let key = card.key.clone();
            runtime.core.questions.insert(card).unwrap();
            let update = QuestionRoutingUpdate::PassedUp {
                key: key.clone(),
                by: PARENT.into(),
                reason: "current reason".into(),
                recommendations: vec!["current recommendation".into()],
                automatic,
            };
            runtime
                .apply_question_update(&update, &own, &store)
                .unwrap();
            runtime
                .apply_question_update(&update, &own, &store)
                .unwrap();
            let card = runtime
                .core
                .questions
                .cards
                .iter()
                .find(|card| card.key == key)
                .unwrap();
            assert_eq!(card.routing.escalations.len(), prior + 1);
            assert_eq!(card.routing.holder, (prior == 6).then(|| top.to_owned()));
            let pass = card.routing.escalations.last().unwrap();
            assert_eq!(pass.reason, "current reason");
            assert_eq!(pass.automatic, automatic);
            assert_eq!(
                reopened_question_cards(&runtime),
                runtime.core.questions.cards
            );
        }
    }
}

#[test]
fn a_person_answer_leaves_ancestor_notices_pending_and_rejects_agent_replies() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture(true);
    let store = store(&runtime);
    open_questions(&mut runtime);
    let mut card = QuestionCard::asked_with_tool(vec![question()], true, None).unwrap();
    card.routing.person_notice_chats = vec![PARENT.into()];
    let key = card.key.clone();
    runtime.core.questions.insert(card).unwrap();
    for update in [
        QuestionRoutingUpdate::Answered {
            key: key.clone(),
            by: PARENT.into(),
            answers: vec!["Approved".into()],
        },
        QuestionRoutingUpdate::PassedUp {
            key: key.clone(),
            by: PARENT.into(),
            reason: "Pass it up".into(),
            recommendations: vec!["Approve".into()],
            automatic: false,
        },
    ] {
        runtime
            .apply_question_update(&update, &runtime.own_identity(), &store)
            .unwrap();
    }
    assert_eq!(
        runtime.core.questions.cards[0].state,
        QuestionState::Pending
    );
    assert!(runtime.core.questions.cards[0]
        .routing
        .escalations
        .is_empty());
    runtime
        .answer_own_question(&key, Some(vec!["Use it".into()]))
        .unwrap();
    runtime
        .core
        .questions
        .update(&key, |card| {
            card.routing.delivered = true;
            Ok(())
        })
        .unwrap();
    assert!(runtime.question_routing_holds_the_host());
    assert!(store.has_question_routing_work(&runtime.own_identity()));
    let taken = QuestionRoutingUpdate::PersonNoticeTaken {
        key: key.clone(),
        by: PARENT.into(),
    };
    runtime
        .apply_question_update(&taken, &runtime.own_identity(), &store)
        .unwrap();
    runtime
        .apply_question_update(&taken, &runtime.own_identity(), &store)
        .unwrap();
    assert!(runtime.core.questions.cards[0]
        .routing
        .person_notice_chats
        .is_empty());
    assert_eq!(runtime.core.questions.cards[0].routing.answered_by, None);
    assert!(!runtime.question_routing_holds_the_host());
    assert!(!store.has_question_routing_work(&runtime.own_identity()));
}

#[track_caller]
fn fixture(mixed: bool) -> (TempDir, ChatHostRuntime) {
    let mut rig = if mixed {
        HostTestRig::mixed_socket(941, "i-941-question.sock")
    } else {
        HostTestRig::single_for_socket(941, MODEL_A, "i-941-question.sock")
    };
    assert!(rig.runtime.core.push_user_message("Work on the question."));
    rig.runtime.core.status = ChatStatus::Ready;
    (rig.temporary, rig.runtime)
}

/// A question remains answerable while collaboration keeps the workspace
/// observation barrier raised. Saving or declining it is independent of the
/// candidate, and neither a retry nor a second UUID records it twice.
#[test]
fn question_replies_cross_the_workspace_barrier_while_subagents_are_working() {
    seeddesk_test_seal::seal_test!();
    for answers in [Some(vec!["Use it".to_owned()]), None] {
        let (_temporary, mut runtime) = fixture(false);
        let store = store(&runtime);
        let identity = runtime.own_identity();
        open_questions(&mut runtime);
        let card = QuestionCard::asked_with_tool(vec![question()], true, None).unwrap();
        let key = card.key.clone();
        runtime.core.questions.insert(card).unwrap();
        runtime.core.live_subordinate_agents = 1;
        runtime.refresh_before_dispatch = true;
        let mut request = wire_request_for(
            &runtime,
            "81818181-2323-4545-8787-818181818181",
            ChatHostWireCommand::QuestionReply {
                key,
                answers: answers.clone(),
            },
        );
        request.personal_takeover = Some(identity.clone());

        runtime.transcript_durability_frozen = true;
        let refused = runtime.answer_ipc(&request);
        assert!(
            refused.retryable && refused.refused_before_execution(),
            "{refused:?}"
        );
        assert_eq!(
            runtime.core.questions.cards[0].state,
            QuestionState::Pending
        );
        runtime.transcript_durability_frozen = false;

        let accepted = runtime.answer_ipc(&request);
        assert!(accepted.ok, "{accepted:?}");
        let saved = crate::questions::QuestionBook::open(&store, &identity).unwrap();
        assert_eq!(saved.cards[0].reply, answers);
        assert_eq!(
            saved.cards[0].state,
            if answers.is_some() {
                QuestionState::Answered
            } else {
                QuestionState::Cancelled
            }
        );
        assert!(!saved.cards[0].routing.delivered);
        assert!(runtime.refresh_before_dispatch);
        assert_eq!(runtime.core.live_subordinate_agents, 1);
        let history = std::fs::read(store.log_path(&identity)).unwrap();
        assert_eq!(runtime.answer_ipc(&request), accepted);
        request.request_id = "91919191-2323-4545-8787-919191919191".into();
        assert!(runtime.answer_ipc(&request).ok);
        assert_eq!(std::fs::read(store.log_path(&identity)).unwrap(), history);
        assert_eq!(reopened_question_cards(&runtime), saved.cards);
    }
}

fn turn(runtime: &mut ChatHostRuntime, model: AgentModel, item: &str) {
    runtime
        .host
        .session
        .note_fed(model, runtime.core.transcript_messages_total, item)
        .unwrap();
    assert!(runtime.core.apply_and_record(TranscriptRecord::Final {
        item: format!("{item}:answer"),
        text: format!("{} answered", model.context_key()),
        model: Some(model),
        at_unix_ms: Some(1),
    }));
}

fn two_turns(runtime: &mut ChatHostRuntime) {
    // Roster insertion order disagrees with turn order: B is first in the
    // roster, but was handed the latest turn after A.
    turn(runtime, MODEL_B, "b-first");
    turn(runtime, MODEL_A, "a-second");
    turn(runtime, MODEL_B, "b-last");
    reload_roster(runtime);
}

fn question() -> Question {
    Question {
        id: "choice".into(),
        header: "Scope".into(),
        text: "Use the existing helper?".into(),
        options: Vec::new(),
    }
}

fn held(runtime: &mut ChatHostRuntime, key: &str, needs_person: bool) -> HeldQuestionOffer {
    let offer = HeldQuestionOffer {
        chat: CHILD.into(),
        key: key.into(),
        questions: vec![question()],
        needs_person,
        escalations: Vec::new(),
    };
    store(runtime)
        .write_chat_spawned_by(CHILD, &runtime.own_identity())
        .unwrap();
    runtime.receive_question_routing(&QuestionRoutingHold {
        held: vec![offer.clone()],
        ..Default::default()
    });
    assert_eq!(runtime.question_routing.held.last().unwrap().offer, offer);
    offer
}

fn queued(runtime: &ChatHostRuntime) -> Vec<QueuedMessageRecord> {
    store(runtime)
        .read_chat_queued(&runtime.own_identity())
        .unwrap()
}

fn handover(runtime: &ChatHostRuntime, item: &str, model: AgentModel, fragment: &str) {
    let records = queued(runtime);
    assert!(
        matches!(records.as_slice(), [QueuedMessageRecord::Handover {
        item: actual, model: actual_model, text, fed, ..
    }] if actual == &format!("{item}:handover") && *actual_model == model
        && text.contains(fragment) && *fed <= runtime.core.transcript_messages_total),
        "{records:?}"
    );
    assert_eq!(
        crate::host::runtime::chat_host_queue_recovery(
            &store(runtime),
            &runtime.own_identity(),
            runtime.core.agent,
            runtime.core.transcript_messages_total,
        )
        .unwrap(),
        crate::host::runtime::ChatHostQueueRecovery::Mixed(model)
    );
}

/// Finish the queued delivery at exactly the same durable boundary as the
/// provider's acknowledgement. The tests drive subsequent ticks themselves.
fn accept_handover(runtime: &mut ChatHostRuntime) {
    let records = queued(runtime);
    let [QueuedMessageRecord::Handover {
        item, model, fed, ..
    }] = records.as_slice()
    else {
        panic!("{records:?}")
    };
    runtime.host.session.note_fed(*model, *fed, item).unwrap();
    store(runtime)
        .write_chat_queued(&runtime.own_identity(), &[])
        .unwrap();
    runtime.provider_queue_recovery_needed = false;
}

#[test]
fn a_mixed_parents_held_question_queues_the_last_models_turn() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    let offer = held(&mut runtime, "33333333333333333333333333333333", false);
    runtime.advance_question_routing();
    let item = held_question_item(&offer);
    handover(&runtime, &item, MODEL_B, "Use the existing helper?");
    assert!(runtime.question_routing.held[0].told);
    assert!(runtime.provider_queue_recovery_needed);
    let before = queued(&runtime);
    instruct_held_question(&mut runtime, &offer);
    assert_eq!(
        queued(&runtime),
        before,
        "the stable item replays unchanged"
    );
    accept_handover(&mut runtime);
    instruct_held_question(&mut runtime, &offer);
    assert!(
        queued(&runtime).is_empty(),
        "an accepted handover is not queued again"
    );
}

#[test]
fn an_answer_to_a_mixed_chats_own_card_queues_the_last_models_turn() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    let card = QuestionCard::asked_with_tool(vec![question()], false, None).unwrap();
    let key = card.key.clone();
    runtime.core.questions.insert(card).unwrap();
    runtime
        .answer_own_question(&key, Some(vec!["Use it".into()]))
        .unwrap();
    runtime.advance_question_routing();
    handover(&runtime, &answer_item(&key), MODEL_B, "Answer: Use it");
    assert!(
        runtime
            .core
            .questions
            .cards
            .iter()
            .find(|card| card.key == key)
            .unwrap()
            .routing
            .delivered
    );
    let before = queued(&runtime);
    runtime.advance_question_routing();
    assert_eq!(queued(&runtime), before);
}

#[test]
fn parent_messages_to_a_mixed_child_are_kept_and_handed_over_in_order() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    link_to_parent(&runtime);
    let messages: Vec<_> = (1..=3)
        .map(|index| interrupt_msg(format!("{index:032x}"), PARENT, format!("Message {index}")))
        .collect();
    receive_messages(&mut runtime, messages.clone());
    for (index, message) in messages.iter().enumerate() {
        runtime.advance_question_routing();
        handover(
            &runtime,
            &chat_message_item(&message.id),
            MODEL_B,
            &message.text,
        );
        assert_eq!(runtime.pending_parent_messages, messages[index + 1..]);
        assert!(runtime.question_routing.received.contains(&message.id));
        if index < messages.len() - 1 {
            assert_eq!(
                runtime.question_routing_problem.as_deref(),
                Some(HANDOVER_ALREADY_DURABLE)
            );
            let before = queued(&runtime);
            runtime.advance_question_routing();
            assert_eq!(queued(&runtime), before);
            assert_eq!(runtime.pending_parent_messages, messages[index + 1..]);
        }
        accept_handover(&mut runtime);
    }
    runtime.advance_question_routing();
    assert!(runtime.question_routing_problem.is_none());
    assert!(queued(&runtime).is_empty());
}

#[test]
fn a_mixed_chat_without_a_turn_only_records_the_delivery() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture(true);
    // A backend handshake may create a roster entry without taking a turn.
    runtime
        .host
        .session
        .roster
        .as_mut()
        .unwrap()
        .entry(MODEL_B)
        .session = Some("unused".into());
    let offer = held(&mut runtime, "44444444444444444444444444444444", false);
    runtime.advance_question_routing();
    assert!(queued(&runtime).is_empty());
    assert!(!runtime.provider_queue_recovery_needed);
    assert!(runtime.question_routing.held[0].told);
    assert_eq!(
        runtime.question_routing.held[0].state,
        HeldQuestionState::Waiting
    );
    assert!(runtime
        .core
        .messages
        .iter()
        .any(|message| message.item_id.as_deref() == Some(&held_question_item(&offer))));
}

#[test]
fn two_held_questions_are_retried_one_after_the_other() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    let first = held(&mut runtime, "55555555555555555555555555555555", false);
    let second = held(&mut runtime, "66666666666666666666666666666666", false);
    runtime.advance_question_routing();
    handover(
        &runtime,
        &held_question_item(&first),
        MODEL_B,
        "Use the existing helper?",
    );
    assert!(runtime.question_routing.held[0].told);
    assert!(!runtime.question_routing.held[1].told);
    let messages = runtime.core.transcript_messages_total;
    runtime.advance_question_routing();
    assert_eq!(
        runtime.core.transcript_messages_total, messages,
        "waiting never records the next delivery early"
    );
    accept_handover(&mut runtime);
    runtime.advance_question_routing();
    handover(
        &runtime,
        &held_question_item(&second),
        MODEL_B,
        "Use the existing helper?",
    );
    assert!(runtime.question_routing.held.iter().all(|held| held.told));
}

/// The Prepare-chat request a mixed chat's Claude model made, paused once
/// its wait ran out: the provider was reaped and no call is left to answer.
fn paused_prepare_chat_request(runtime: &mut ChatHostRuntime) -> DurablePreparedChatRequest {
    let (reply, _answer) = crate::events::mpsc::sync_channel(1);
    let durable = install_test_prepared_chat_request(
        runtime,
        "4e76e4f2-a8d6-4a2b-9c3d-4e5f60718293",
        ChatAgent::chosen(MODEL_A),
        "Review the queued handover boundary.",
        true,
        None,
        reply,
    );
    runtime.pending_prepared_chat.as_mut().unwrap().reply = None;
    assert_eq!(durable.source_model, MODEL_B);
    durable
}

/// Prevents a deadlock when a child's question takes the single mixed-chat handover slot while a
/// Prepare-chat card blocks the provider: the outcome must join the queued handover (question
/// first), with the second question on the next turn.
#[test]
fn a_prepare_chat_outcome_joins_the_question_queued_while_its_card_stood() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    let mut durable = paused_prepare_chat_request(&mut runtime);
    let first = held(&mut runtime, "88888888888888888888888888888888", false);
    let second = held(&mut runtime, "99999999999999999999999999999999", false);
    runtime.advance_question_routing();
    handover(
        &runtime,
        &held_question_item(&first),
        MODEL_B,
        "Use the existing helper?",
    );
    assert!(runtime.question_routing.held[0].told);
    assert!(!runtime.question_routing.held[1].told);

    let store = store(&runtime);
    let identity = runtime.own_identity();
    let (_, target_base_oid, target_base_branch) =
        ChatWorkspace::canonical_base(&runtime.host.session.workspace.canonical_root).unwrap();
    durable.state = DurablePreparedChatState::Create {
        chat_id: 16,
        target_identity: prepared_chat_target_identity(&identity, &durable.request_id),
        target_base_oid,
        target_base_branch,
    };
    store
        .write_prepared_chat_request(&identity, &durable)
        .unwrap();
    runtime.pending_prepared_chat.as_mut().unwrap().durable = durable.clone();
    runtime.advance_prepared_chat_transaction().unwrap();
    assert!(runtime.pending_prepared_chat.is_none());
    assert!(store
        .read_prepared_chat_request(&identity)
        .unwrap()
        .is_none());
    assert!(runtime.provider_queue_recovery_needed);

    handover(
        &runtime,
        &held_question_item(&first),
        MODEL_B,
        "Use the existing helper?",
    );
    let records = queued(&runtime);
    let [QueuedMessageRecord::Handover { text, .. }] = records.as_slice() else {
        panic!("{records:?}")
    };
    let question = text.find(&first.key).expect("the question is handed over");
    let outcome = text
        .find(&format!(
            "Trusted Mutator Prepare-chat outcome for request {}",
            durable.request_id
        ))
        .expect("the outcome is handed over");
    assert!(question < outcome, "{text}");

    runtime.advance_question_routing();
    assert!(!runtime.question_routing.held[1].told);
    assert_eq!(queued(&runtime), records);
    accept_handover(&mut runtime);
    runtime.advance_question_routing();
    handover(
        &runtime,
        &held_question_item(&second),
        MODEL_B,
        "Use the existing helper?",
    );
}

/// While a Prepare-chat request stands, the Mutator's messages go to the
/// model whose conversation the request resumes, whoever spoke last: only
/// that model's handover can take the request's outcome when it comes.
#[test]
fn a_standing_request_takes_held_questions_to_the_model_that_made_it() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture(true);
    turn(&mut runtime, MODEL_B, "b-first");
    turn(&mut runtime, MODEL_A, "a-last");
    reload_roster(&mut runtime);
    assert_eq!(runtime.last_question_routing_model(), Some(MODEL_A));
    paused_prepare_chat_request(&mut runtime);
    let offer = held(&mut runtime, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", false);
    runtime.advance_question_routing();
    handover(
        &runtime,
        &held_question_item(&offer),
        MODEL_B,
        "Use the existing helper?",
    );
}

#[track_caller]
fn provider(runtime: &mut ChatHostRuntime, active: bool) {
    let identity = AgentIdentity::of_mixed_member(MODEL_B, &runtime.own_identity()).unwrap();
    runtime.host.session.runner = Some(test_claude_runner(identity, 1));
    claude_client_mut(runtime).turn_active = active;
    runtime.core.status = if active {
        ChatStatus::Streaming
    } else {
        ChatStatus::Ready
    };
}

#[test]
fn a_running_mixed_turn_defers_delivery_until_it_finishes() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    provider(&mut runtime, true);
    let offer = held(&mut runtime, "77777777777777777777777777777777", false);
    let queue_path = store(&runtime).queued_path(&runtime.own_identity());
    // A queue read would fail on this directory. A running turn must defer
    // the delivery using only memory, before trying to read its sidecar.
    std::fs::create_dir(&queue_path).unwrap();
    runtime.advance_question_routing();
    assert!(!runtime.question_routing.held[0].told);
    assert!(runtime
        .question_routing_problem
        .as_deref()
        .unwrap()
        .contains("turn is still running"));
    std::fs::remove_dir(&queue_path).unwrap();
    assert!(queued(&runtime).is_empty());
    claude_client_mut(&mut runtime).turn_active = false;
    runtime.core.status = ChatStatus::Ready;
    runtime.advance_question_routing();
    handover(
        &runtime,
        &held_question_item(&offer),
        MODEL_B,
        "Use the existing helper?",
    );
    assert!(
        runtime.host.session.runner.as_ref().unwrap().stream_ended,
        "the idle process is fenced so durable recovery can take the handover"
    );
}

#[test]
fn a_replayed_handover_does_not_stop_its_running_delivery() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    let offer = held(&mut runtime, "88888888888888888888888888888888", false);
    instruct_held_question(&mut runtime, &offer);
    provider(&mut runtime, true);
    runtime.provider_queue_recovery_needed = false;
    let records = queued(&runtime);
    let pending = only_queued_handover(&runtime);
    runtime
        .host
        .session
        .runner
        .as_mut()
        .unwrap()
        .pending
        .push_back(pending);
    runtime.advance_question_routing();
    assert_eq!(queued(&runtime), records);
    assert!(!runtime.host.session.runner.as_ref().unwrap().stream_ended);
    assert!(runtime.question_routing.held[0].told);
}

#[test]
fn a_silent_later_handover_and_legacy_transcript_both_choose_the_last_model() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture(true);
    turn(&mut runtime, MODEL_A, "a-only");
    runtime
        .host
        .session
        .note_fed(MODEL_B, runtime.core.transcript_messages_total, "b-silent")
        .unwrap();
    assert_eq!(runtime.last_question_routing_model(), Some(MODEL_B));
    runtime.host.session.roster = Some(crate::MixedRoster::empty());
    assert_eq!(runtime.last_question_routing_model(), Some(MODEL_A));
}

#[test]
fn person_only_questions_still_cannot_be_answered_by_the_mixed_holder() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    let offer = held(&mut runtime, "99999999999999999999999999999999", true);
    runtime.advance_question_routing();
    handover(
        &runtime,
        &held_question_item(&offer),
        MODEL_B,
        "only they may decide it",
    );
    assert!(runtime
        .question_routing
        .respond(
            CHILD,
            &offer.key,
            HeldQuestionResponse::Answered {
                answers: vec!["Yes".into()],
            }
        )
        .unwrap_err()
        .to_string()
        .contains("only the person"));
    assert_eq!(
        runtime.question_routing.held[0].state,
        HeldQuestionState::Waiting
    );
}

#[test]
fn an_idle_single_model_still_queues_an_instruction() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture(false);
    let offer = held(&mut runtime, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", false);
    runtime.advance_question_routing();
    let records = queued(&runtime);
    assert!(
        matches!(records.as_slice(), [QueuedMessageRecord::Instruction { item, text, .. }]
        if item == &held_question_item(&offer) && text.contains("Use the existing helper?")),
        "{records:?}"
    );
    assert!(runtime.provider_queue_recovery_needed);
}

/// A restart between recording the first prompt and acknowledging its
/// parent's outbox must acknowledge the stable transcript item, without
/// running the dormant provider or queuing a second mixed handover.
#[test]
fn opening_followups_are_acknowledged_without_replaying_after_a_host_restart() {
    for mixed in [false, true] {
        let (_temporary, mut runtime) = fixture(mixed);
        let identity = runtime.own_identity();
        let store = store(&runtime);
        link_to_parent(&runtime);
        let message = interrupt_msg(
            "33333333333333333333333333333333",
            PARENT,
            "Also inspect the shared helper",
        );
        let notice = crate::CarriedNotice {
            item: chat_message_item(&message.id),
            text: chat_message_text(&message, &crate::chat_links::ChatLink::Parent, None),
            after_message: true,
            prompt: None,
        };
        runtime
            .host
            .session
            .record_following_notices(&mut runtime.core, std::slice::from_ref(&notice))
            .unwrap();
        runtime
            .host
            .session
            .record_following_notices(&mut runtime.core, &[notice])
            .unwrap();
        runtime.host.session.retains_dormant_build = false;
        assert!(runtime.host.session.runner.is_none());
        runtime
            .hand_chat_message(&message, &crate::chat_links::ChatLink::Parent)
            .unwrap();
        runtime
            .hand_chat_message(&message, &crate::chat_links::ChatLink::Parent)
            .unwrap();
        assert_eq!(runtime.question_routing.received, [message.id]);
        assert!(queued(&runtime).is_empty());
        assert!(!runtime.provider_queue_recovery_needed);
        assert!(runtime.host.session.runner.is_none());
        let log = crate::open_chat_log(&store.log_path(&identity))
            .unwrap()
            .unwrap();
        assert_eq!(
            log.messages
                .iter()
                .filter(|entry| entry.speaker == crate::Speaker::Instruction
                    && entry.text.contains("Also inspect the shared helper"))
                .count(),
            1
        );
    }
}

#[test]
fn a_holder_whose_agent_stopped_passes_its_questions_on_at_once() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture(false);
    let offer = held(&mut runtime, "33333333333333333333333333333333", false);
    runtime.core.status = ChatStatus::Failed("the agent process is gone".into());
    runtime.advance_question_routing();
    let wire = runtime.question_routing.held_wire();
    assert!(
        matches!(wire.as_slice(), [held] if held.key == offer.key
            && matches!(&held.response, Some(HeldQuestionResponse::PassedUp {
                reason, recommendations
            }) if reason.contains("stopped working") && recommendations.is_empty())),
        "{wire:?}"
    );
}

#[test]
fn a_usage_limited_holder_keeps_questions_until_it_can_answer() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
    for mixed in [false, true] {
        for told_before_limit in [false, true] {
            let (_temporary, mut runtime) = fixture(mixed);
            if mixed {
                two_turns(&mut runtime);
            }
            let offer = held(&mut runtime, "33333333333333333333333333333333", false);
            if told_before_limit {
                runtime.advance_question_routing();
                assert!(runtime.question_routing.held[0].told);
            }
            runtime.core.status = ChatStatus::UsageLimited;
            runtime.core.completed_turns += 1;
            for _ in 0..3 {
                clock.advance(std::time::Duration::from_secs(24 * 60 * 60));
                runtime.advance_question_routing();
                let entry = &runtime.question_routing.held[0];
                assert_eq!(entry.offer, offer);
                assert_eq!(entry.state, HeldQuestionState::Waiting);
                assert!(!entry.reminded);
                assert!(runtime.question_routing.held_wire()[0].response.is_none());
            }
            reload_question_routing(&mut runtime);
            assert_eq!(runtime.question_routing.held[0].offer, offer);
            assert_eq!(
                runtime.question_routing.held[0].state,
                HeldQuestionState::Waiting
            );
            runtime.core.status = ChatStatus::Streaming;
            let response = HeldQuestionResponse::Answered {
                answers: vec!["Use the existing helper".into()],
            };
            let mut record = runtime.question_routing.clone();
            record.respond(CHILD, &offer.key, response.clone()).unwrap();
            runtime.save_question_routing(record).unwrap();
            runtime.advance_question_routing();
            assert_eq!(
                runtime.question_routing.held_wire()[0].response,
                Some(response)
            );
        }
    }
}

/// An active, ready or provider-waiting holder keeps the question.
#[test]
fn a_holder_whose_agent_can_answer_keeps_the_question() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture(false);
    let offer = held(&mut runtime, "33333333333333333333333333333333", false);
    for status in [
        ChatStatus::Ready,
        ChatStatus::Streaming,
        ChatStatus::CapacityLimited,
        ChatStatus::UsageLimited,
    ] {
        runtime.core.status = status;
        runtime.advance_question_routing();
        assert_eq!(
            runtime.question_routing.held[0].state,
            HeldQuestionState::Waiting,
            "{offer:?}"
        );
    }
}

/// A window hands a host whatever any chat wrote to it; the host hands its
/// agent only what a chat linked with it wrote, labelled with how the two
/// stand, and never remembers the rest as taken.
#[test]
fn only_a_linked_chats_message_reaches_the_agent() {
    seeddesk_test_seal::seal_test!();
    const SIBLING: &str = "44444444444444444444444444444444";
    const STRANGER: &str = "55555555555555555555555555555555";
    let (_temporary, mut runtime) = fixture(false);
    link_to_parent(&runtime);
    store(&runtime)
        .write_chat_spawned_by(SIBLING, PARENT)
        .unwrap();
    let message = |id: &str, from: &str| interrupt_msg(id, from, format!("Written by {from}"));
    let unlinked = message("66666666666666666666666666666666", STRANGER);
    let linked = message("77777777777777777777777777777777", SIBLING);
    receive_messages(&mut runtime, vec![unlinked.clone(), linked.clone()]);
    runtime.advance_question_routing();
    assert!(!runtime.question_routing.received.contains(&unlinked.id));
    assert!(runtime.question_routing.received.contains(&linked.id));
    let records = queued(&runtime);
    let handed = records
        .iter()
        .filter_map(|record| match record {
            QueuedMessageRecord::Instruction { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        matches!(handed.as_slice(), [text]
            if text.starts_with(&format!("[A chat prepared beside this one](chat:{SIBLING})"))
                && text.ends_with(&linked.text)),
        "{records:?}"
    );
}

/// Park the mixed chat on a children wait its last model asked for, as a
/// host that took the saved wait up finds it: reaped and waiting.
fn park_for_children(runtime: &mut ChatHostRuntime, id: char) -> String {
    let durable = crate::landing_wait::DurableLandingWait {
        coordinator: false,
        children: true,
        child_change: None,
        child_changes: Vec::new(),
        id: id.to_string().repeat(32),
        model: MODEL_B,
        wake_on: crate::landing_wait::WakeOn::Any,
        until: crate::landing_wait::Until::Landed,
        chats: Vec::new(),
        woke: None,
        restarted: false,
    };
    store(runtime)
        .write_landing_wait(&runtime.own_identity(), &durable)
        .unwrap();
    runtime
        .suspension
        .set_landing(Some(
            crate::host::runtime::landing_wait::LandingWait::recovered(durable.clone()),
        ))
        .unwrap();
    assert!(runtime.provider_parked());
    format!("children-wait-resume:{}", durable.id)
}

/// Prevents a mixed-coordinator livelock when ending a wait takes the single handover slot: the
/// triggering notice must ride along with the resume instead of being refused and causing the agent
/// to wake empty and re-park every tick.
#[test]
fn a_routed_notice_rides_along_with_the_children_wait_it_ends() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    let resume = park_for_children(&mut runtime, 'a');
    let notice = person_notice("cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd");
    receive_person_notice(&mut runtime, &notice);
    runtime.advance_question_routing();
    assert_eq!(runtime.question_routing_problem, None);
    assert!(runtime.question_routing.person_notices.is_empty());
    assert!(runtime.suspension.landing().is_none());
    handover(&runtime, &resume, MODEL_B, "ending the wait");
    handover(&runtime, &resume, MODEL_B, "who is deciding");
    accept_handover(&mut runtime);

    // The agent parks again with nothing new: the delivered notice does not
    // end that wait, however many ticks follow.
    park_for_children(&mut runtime, 'b');
    for _ in 0..3 {
        receive_person_notice(&mut runtime, &notice);
        runtime.advance_question_routing();
        assert!(runtime.suspension.landing().is_some());
        assert!(queued(&runtime).is_empty());
    }
}

/// A message that cannot ride along with a wait's resume is refused before
/// the wait is touched: the agent stays parked and the message pending.
#[test]
fn a_refused_delivery_leaves_the_wait_standing() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    park_for_children(&mut runtime, 'a');
    // Another handover the resume could not join is already queued.
    let store = store(&runtime);
    let other = QueuedMessageRecord::Handover {
        item: "prepared-chat-continuation:x:handover".into(),
        text: "Another handover.".into(),
        model: MODEL_A,
        fed: runtime.core.transcript_messages_total,
        dispatch_unknown: crate::ProviderDispatchState::Ready,
    };
    store
        .write_chat_queued(&runtime.own_identity(), std::slice::from_ref(&other))
        .unwrap();
    held(&mut runtime, "56565656565656565656565656565656", false);
    for _ in 0..3 {
        runtime.advance_question_routing();
        assert_eq!(
            runtime.question_routing_problem.as_deref(),
            Some(HANDOVER_ALREADY_DURABLE)
        );
        assert!(runtime.suspension.landing().is_some());
        assert_eq!(queued(&runtime), std::slice::from_ref(&other));
        assert!(!runtime.question_routing.held[0].told);
    }
    store
        .write_chat_queued(&runtime.own_identity(), &[])
        .unwrap();
    runtime.advance_question_routing();
    assert!(runtime.suspension.landing().is_none());
    assert!(runtime.question_routing.held[0].told);
    handover(
        &runtime,
        "children-wait-resume:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        MODEL_B,
        "Use the existing helper?",
    );
}

/// Messages that piled up while a mixed chat could not take them arrive a
/// bounded batch per turn: they join the wait's resume only while it stays
/// within its size, and the rest wait for later turns, in order.
#[test]
fn piled_up_messages_arrive_in_bounded_turns() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    link_to_parent(&runtime);
    let messages: Vec<_> = (1..=5)
        .map(|index| {
            interrupt_msg(
                format!("{index:032x}"),
                PARENT,
                format!(
                    "Message {index} {}",
                    "x".repeat(MAX_JOINED_RESUME_BYTES / 3)
                ),
            )
        })
        .collect();
    receive_messages(&mut runtime, messages.clone());
    let mut delivered = 0;
    for id in ['a', 'b', 'c'] {
        let resume = park_for_children(&mut runtime, id);
        runtime.advance_question_routing();
        assert!(runtime.suspension.landing().is_none());
        let records = queued(&runtime);
        let [QueuedMessageRecord::Handover { item, text, .. }] = records.as_slice() else {
            panic!("{records:?}");
        };
        assert_eq!(item, &format!("{resume}:handover"));
        assert!(text.len() <= MAX_JOINED_RESUME_BYTES + MAX_JOINED_RESUME_BYTES / 3);
        let batch = messages[delivered..]
            .iter()
            .take_while(|message| {
                text.contains(&format!("Message {} ", message.id.trim_start_matches('0')))
            })
            .count();
        assert!(batch >= 1, "every wake carries news");
        delivered += batch;
        assert_eq!(runtime.pending_parent_messages, messages[delivered..]);
        accept_handover(&mut runtime);
        if delivered == messages.len() {
            break;
        }
        assert_eq!(
            runtime.question_routing_problem.as_deref(),
            Some(HANDOVER_ALREADY_DURABLE)
        );
    }
    assert_eq!(delivered, messages.len());
    assert!(runtime.pending_parent_messages.is_empty());
}

/// The person's Stop holds until they resume the chat. What other chats
/// write waits meanwhile, questions it holds go on to someone who can
/// answer, and nothing routed starts the agent again.
#[test]
fn routed_messages_wait_for_the_person_to_resume_a_stopped_chat() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    link_to_parent(&runtime);
    runtime
        .core
        .note_mixed_agent_ended(MODEL_B, "you stopped it");
    // As a new host finds it from the transcript.
    runtime.wakes.person_stopped_at = crate::host::runtime::person_stop_in(&runtime.core);
    assert!(runtime.person_stopped());
    let message = interrupt_msg(format!("{:032x}", 7), PARENT, "Please look at this.");
    receive_messages(&mut runtime, vec![message.clone()]);
    for _ in 0..3 {
        runtime.advance_question_routing();
        assert!(queued(&runtime).is_empty());
        assert!(!runtime.provider_queue_recovery_needed);
        assert_eq!(
            runtime.pending_parent_messages,
            std::slice::from_ref(&message)
        );
        assert_eq!(
            runtime.question_routing_problem.as_deref(),
            Some("the person stopped this chat; the message waits until they resume it")
        );
    }
    let offer = held(&mut runtime, "57575757575757575757575757575757", false);
    runtime.advance_question_routing();
    assert!(
        matches!(
            runtime
                .question_routing
                .held
                .iter()
                .find(|held| held.offer.key == offer.key)
                .unwrap()
                .state,
            HeldQuestionState::Responded {
                response: HeldQuestionResponse::PassedUp { .. }
            }
        ),
        "a stopped chat passes its questions on"
    );

    assert!(runtime.core.push_user_message("Go on."));
    assert!(!runtime.person_stopped());
    // The window offers what is still undelivered with every snapshot.
    receive_messages(&mut runtime, vec![message.clone()]);
    runtime.advance_question_routing();
    assert_eq!(runtime.wakes.person_stopped_at, None);
    handover(
        &runtime,
        &chat_message_item(&message.id),
        MODEL_B,
        "Please look at this.",
    );
}

/// A wait the Mutator ends whose agent is never given what it was ended
/// for is a failure: after a few in a row the Mutator leaves the next wait
/// standing and says so in the chat, until news reaches the agent.
#[test]
fn waits_ended_without_news_stop_being_ended() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    for (wake, id) in ['a', 'b', 'c'].into_iter().enumerate() {
        park_for_children(&mut runtime, id);
        assert_eq!(
            runtime
                .end_suspension_for_input(crate::host::wake::WakeCause::ChatMessage)
                .unwrap(),
            Some("children"),
            "wake {wake}"
        );
        accept_handover(&mut runtime);
    }
    park_for_children(&mut runtime, 'd');
    let refused = runtime
        .end_suspension_for_input(crate::host::wake::WakeCause::ChatMessage)
        .unwrap_err();
    assert_eq!(
        crate::host::wake::DeliveryDeferral::class_of(&refused),
        "wakes_without_news"
    );
    assert!(runtime.suspension.landing().is_some());
    assert!(runtime
        .core
        .messages
        .iter()
        .any(|message| message.text.contains("stopped doing that")));
    // The person's own input still ends it.
    assert_eq!(
        runtime
            .end_suspension_for_input(crate::host::wake::WakeCause::Person)
            .unwrap(),
        Some("children")
    );
}

#[test]
fn informational_routing_leaves_gate_and_diagnostic_providers_parked() {
    seeddesk_test_seal::seal_test!();
    for mixed in [false, true] {
        for diagnostic in [false, true] {
            let (_temporary, mut runtime) = fixture(mixed);
            if mixed {
                two_turns(&mut runtime);
            }
            let store = store(&runtime);
            let identity = runtime.own_identity();
            link_to_parent(&runtime);
            let mut durable = crate::store::test_saved_gate_wait();
            if diagnostic {
                durable.diagnostic = Some(crate::DiagnosticOperation {
                    inputs: None,
                    operation: "focused_command".into(),
                    command: Some("true".into()),
                    vm_case: None,
                    vm_selection: None,
                    fresh_install: None,
                });
            }
            store.write_gate_wait(&identity, &durable).unwrap();
            runtime
                .suspension
                .set_gate(Some(super::super::gate_wait::GateWait::recovered(
                    durable.clone(),
                )))
                .unwrap();
            let updates = (1..=10)
                .map(|id| {
                    parent_msg(
                        format!("{id:032x}"),
                        PARENT,
                        format!("Progress {id}"),
                        crate::question_routing::MessageDelivery::Informational,
                    )
                })
                .collect::<Vec<_>>();
            let hold = QuestionRoutingHold {
                parent_messages: updates,
                ..Default::default()
            };
            runtime.receive_question_routing(&hold);
            runtime.advance_question_routing();
            runtime.receive_question_routing(&hold);
            runtime.advance_question_routing();
            assert!(runtime.host.session.runner.is_none());
            assert!(runtime.provider_parked());
            assert!(!runtime.provider_queue_recovery_needed);
            assert_eq!(store.read_gate_wait(&identity).unwrap(), Some(durable));
            assert!(queued(&runtime).is_empty());
            assert_eq!(runtime.host.session.provider_tool_notices.len(), 10);
            assert!(runtime.question_routing.received.is_empty());
            assert_eq!(runtime.question_routing.queued_updates.len(), 10);
            // The gate/diagnostic stays subscribed to the exact attempt through
            // any number of ordinary updates: no delivered-update wake/repark.
            reload_question_routing(&mut runtime);
            // Simulate recovery after saving the destination queue but before
            // the sender's receipt was durably recorded.
            runtime.question_routing.queued_updates.clear();
            store
                .write_question_routing(&identity, &runtime.question_routing)
                .unwrap();
            runtime.host.session.provider_tool_notices.clear();
            runtime.receive_question_routing(&hold);
            runtime.advance_question_routing();
            assert_eq!(
                store
                    .read_provider_tools(&identity)
                    .unwrap()
                    .unwrap()
                    .notices
                    .len(),
                10
            );
        }
    }
}

#[test]
fn an_informational_message_satisfies_an_explicit_coordinator_message_wait() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = mixed_two_turns();
    let store = store(&runtime);
    link_to_parent(&runtime);
    park_for_children(&mut runtime, 'b');
    let wait = runtime.suspension.landing_mut().unwrap();
    wait.durable.children = false;
    wait.durable.coordinator = true;
    wait.durable.wake_on = crate::landing_wait::WakeOn::All;
    wait.durable.chats = vec![crate::landing_wait::WaitedChat::waiting(PARENT)];
    let durable = wait.durable.clone();
    store
        .write_landing_wait(&runtime.own_identity(), &durable)
        .unwrap();
    receive_messages(
        &mut runtime,
        vec![parent_msg(
            "c".repeat(32),
            PARENT,
            "The requested instructions are ready",
            crate::question_routing::MessageDelivery::Informational,
        )],
    );
    runtime.advance_question_routing();
    assert!(runtime.suspension.landing().is_none());
    let records = queued(&runtime);
    assert!(
        matches!(records.as_slice(), [QueuedMessageRecord::Handover {text,..}] if text.contains("requested instructions"))
    );
}

#[test]
fn ten_distinct_updates_need_no_wake_and_join_one_useful_turn() {
    seeddesk_test_seal::seal_test!();
    use crate::question_routing::{MessageDelivery, MessageOptions};
    for delivery in [MessageDelivery::Informational, MessageDelivery::Interrupt] {
        let (_temporary, mut runtime) = mixed_two_turns();
        let store = store(&runtime);
        link_to_parent(&runtime);
        let mut wakes = 0;
        for index in 1..=10 {
            if runtime.suspension.landing().is_none() {
                park_for_children(&mut runtime, char::from(b'0' + index - 1));
            }
            let mut source = store
                .read_question_routing(PARENT)
                .unwrap()
                .unwrap_or_default();
            source.outgoing.push(crate::question_routing::ChildMessage {
                id: format!("{index:032x}"),
                chat: runtime.own_identity(),
                text: format!("Distinct update {index}"),
                options: MessageOptions {
                    delivery,
                    progress_key: None,
                },
            });
            store.write_question_routing(PARENT, &source).unwrap();
            receive_messages(
                &mut runtime,
                vec![parent_msg(
                    format!("{index:032x}"),
                    PARENT,
                    format!("Distinct update {index}"),
                    delivery,
                )],
            );
            runtime.advance_question_routing();
            if runtime.suspension.landing().is_none() {
                wakes += 1;
                accept_handover(&mut runtime);
            }
        }
        if delivery == MessageDelivery::Interrupt {
            assert_eq!(wakes, 10, "each explicit action ends the requested wait");
        } else {
            assert_eq!(wakes, 0, "delivered information never ends a healthy wait");
            runtime.end_suspension_for_input(WakeCause::Person).unwrap();
            let input = only_queued_handover(&runtime);
            let batch = runtime
                .host
                .session
                .carry_provider_tool_notices(&mut runtime.core, &input)
                .unwrap()
                .unwrap();
            assert_eq!(batch.text().matches("Distinct update").count(), 10);
            assert_eq!(
                queued(&runtime).len(),
                1,
                "all ten updates share the person's useful turn"
            );
            assert!(
                runtime.host.session.runner.is_none(),
                "the deterministic test starts no provider"
            );
            runtime.advance_question_routing();
            assert_eq!(runtime.question_routing.received.len(), 10);
            assert!(runtime.question_routing.queued_updates.is_empty());
        }
    }
}

#[test]
fn saved_dependency_cards_still_load_and_tool_is_removed() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture(false);
    open_questions(&mut runtime);
    let release = crate::dependency_approvals::Release {
        name: "alpha".into(),
        version: "1.2.3".into(),
        checksum: "a".repeat(64),
        criteria: "safe-to-run".into(),
        reason: "Completed review of all fixture archive files.".into(),
    };
    let card = QuestionCard::asked_for_dependency(release.clone()).unwrap();
    let mut changed = card.clone();
    changed.dependency_approval.as_mut().unwrap().checksum = "b".repeat(64);
    assert!(
        changed.validate().is_err(),
        "the displayed material must match the action"
    );
    changed = card.clone();
    changed.routing.holder = Some(PARENT.into());
    assert!(
        changed.validate().is_err(),
        "an ancestor agent cannot hold the approval"
    );
    runtime.core.questions.insert(card.clone()).unwrap();
    assert!(runtime
        .answer_own_question(&card.key, Some(vec!["yes".into()]))
        .is_err());
    runtime
        .answer_own_question(
            &card.key,
            Some(vec![crate::dependency_approvals::ACCEPT.into()]),
        )
        .unwrap();
    assert_eq!(
        reopened_question_cards(&runtime)
            .iter()
            .find(|c| c.key == card.key)
            .unwrap()
            .state,
        QuestionState::Answered
    );
    assert!(crate::question_routing::parse_tool_call(
        "request_dependency_approval",
        &serde_json::json!({
            "name": "alpha",
            "version": "1.2.3",
            "checksum": "a".repeat(64),
            "criteria": "safe-to-run",
            "reason": "Legacy tool is gone.",
        })
    )
    .is_err());
}

/// Terminal preparer messages reach the agent labelled as the terminal agent (never a chat or
/// person), with informational waiting for a turn and interrupt delivering immediately; unknown
/// sender identities are ignored like unlinked chats.
#[test]
fn a_terminal_preparers_message_is_labelled_and_only_an_interrupt_starts_a_turn() {
    seeddesk_test_seal::seal_test!();
    use crate::question_routing::{MessageDelivery, TerminalCli, TerminalPreparer};
    let (_temporary, mut runtime) = fixture(false);
    let store = store(&runtime);
    let identity = runtime.own_identity();
    let preparer = TerminalPreparer::new(
        TerminalCli::ClaudeCode,
        "0b9b6c9e-3f43-4a8d-9a52-5c2f5d0e4a11",
    );
    store.write_chat_command_line_origin(&identity).unwrap();
    store
        .write_chat_terminal_preparer(&identity, &preparer)
        .unwrap();
    let update = parent_msg(
        "a".repeat(32),
        &preparer.sender,
        "Only half of the problem is covered.",
        MessageDelivery::Informational,
    );
    let stranger = parent_msg(
        "b".repeat(32),
        &"5".repeat(32),
        "Written by nobody this chat knows.",
        MessageDelivery::Interrupt,
    );
    receive_messages(&mut runtime, vec![update.clone(), stranger.clone()]);
    runtime.advance_question_routing();
    assert!(queued(&runtime).is_empty(), "an update starts no turn");
    assert!(!runtime.provider_queue_recovery_needed);
    assert!(runtime.host.session.runner.is_none());
    assert_eq!(
        runtime.question_routing.queued_updates,
        std::slice::from_ref(&update.id)
    );
    assert!(!runtime.question_routing.received.contains(&stranger.id));
    let notices = &runtime.host.session.provider_tool_notices;
    assert_eq!(notices.len(), 1, "{notices:?}");
    let queued_text = &notices[0].notice.text;
    assert!(
        queued_text.starts_with("The terminal agent that prepared this chat writes to you")
            && queued_text.contains("not the person's")
            && queued_text.contains("cannot reach it")
            && queued_text.ends_with(&update.text)
            && !queued_text.contains("(chat:"),
        "{queued_text}"
    );

    let action = parent_msg(
        "c".repeat(32),
        &preparer.sender,
        "Stop and extend the fix to the second half.",
        MessageDelivery::Interrupt,
    );
    receive_messages(&mut runtime, vec![action.clone()]);
    runtime.advance_question_routing();
    assert!(runtime.question_routing.received.contains(&action.id));
    let records = queued(&runtime);
    assert!(
        matches!(records.as_slice(), [QueuedMessageRecord::Instruction { item, text, .. }]
            if item == &chat_message_item(&action.id)
                && text.starts_with("The terminal agent that prepared this chat writes to you")
                && text.ends_with(&action.text)),
        "{records:?}"
    );
    assert!(
        runtime.provider_queue_recovery_needed,
        "an interrupt asks for the agent's turn"
    );
}

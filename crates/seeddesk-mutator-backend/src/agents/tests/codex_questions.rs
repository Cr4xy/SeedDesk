use super::helpers::*;
use super::*;
use crate::questions::{QuestionBook, QuestionOrigin, QuestionState};

fn fixture() -> (CodexClient, ConversationCore, mpsc::Receiver<AgentWrite>) {
    let mut client = codex_cat_client(Some("root"), Some("turn"));
    // The adapter queues each request synchronously; dedicated transport tests
    // cover delivery through the real writer, child and reader.
    let (sender, writes) = mpsc::sync_channel(MAX_QUEUED_AGENT_WRITES);
    client.process.input.writes = sender;
    let mut chat = chosen_chat(AgentModel::CodexSol);
    chat.status = ChatStatus::Streaming;
    (client, chat, writes)
}

fn question(thread: &str, id: Value) -> Value {
    json!({"id":id,"method":"item/tool/requestUserInput","params":{
        "threadId":thread,"turnId":"turn","itemId":"ask", "isBlocking":false,"autoResolutionMs":1,
        "questions":[{"id":"choice","header":"Direction","question":"Which direction?","isOther":true,"isSecret":false,
            "options":[{"label":"Left","description":"Keep the current layout"},{"label":"Right","description":"Move the panel"}]}]
    }})
}

pub(super) fn asynchronous(thread: &str) -> Value {
    json!({"method":"item/completed","params":{"threadId":thread,"turnId":"turn","item":{
        "id":"async-question","type":"agentMessage","delivery":"async","text":"Which direction?",
        "questions":[{"title":"Which direction?","options":["Left","Right"]}]
    }}})
}

fn resolved(thread: &str, id: Value) -> Value {
    json!({"method":"serverRequest/resolved","params":{"threadId":thread,"requestId":id}})
}

#[track_caller]
fn frame(writes: &mpsc::Receiver<AgentWrite>) -> Value {
    let write = writes
        .try_recv()
        .expect("the adapter queued an app-server frame");
    assert_eq!(write.bytes.last(), Some(&b'\n'), "a complete envelope");
    serde_json::from_slice(&write.bytes).unwrap()
}

#[track_caller]
fn no_frame(writes: &mpsc::Receiver<AgentWrite>) {
    assert!(matches!(writes.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[track_caller]
fn expect_sentinel_only(client: &mut CodexClient, writes: &mpsc::Receiver<AgentWrite>) {
    client.process.send(&json!({"sentinel":true})).unwrap();
    assert_eq!(frame(writes), json!({"sentinel":true}));
}

#[track_caller]
fn answer_first(
    client: &mut CodexClient,
    chat: &mut ConversationCore,
    answers: Option<Vec<String>>,
) -> String {
    let key = chat.questions.cards[0].key.clone();
    client.answer_question(chat, &key, answers, 1).unwrap();
    key
}

#[test]
fn codex_question_replies_keep_submission_order_and_time_across_acknowledgement_and_recovery() {
    for request in [question("root", json!(9)), asynchronous("root")] {
        for answers in [Some(vec!["Elsewhere".to_owned()]), None] {
            let (_temp, store) = test_chat_store();
            let identity = uuid::Uuid::new_v4().simple().to_string();
            let (mut client, mut chat, writes) = fixture();
            chat.recorder = Some(
                store
                    .create_recorder(&test_created_record(&identity, 1))
                    .unwrap(),
            );
            chat.questions = QuestionBook::open(&store, &identity).unwrap();
            codex_handle(&mut client, &mut chat, request.clone());
            let question_time = chat.messages[0].at_unix_ms;
            chat.upsert_system_notice("work-before".into(), "Work before the reply.".into());

            let before_reply = crate::now_unix_ms();
            let key = answer_first(&mut client, &mut chat, answers.clone());
            let sent = frame(&writes);
            let reply_time = chat.questions.cards[0].replied_at_unix_ms.unwrap();
            assert!((before_reply..=crate::now_unix_ms()).contains(&reply_time));
            assert_eq!(chat.messages.len(), 3);
            assert_eq!(chat.messages[0].at_unix_ms, question_time);
            assert!(!chat.messages[0].text.contains("Your reply:"));
            assert_eq!(chat.messages[1].text, "Work before the reply.");
            let reply = chat.messages.last().unwrap();
            assert_eq!(reply.at_unix_ms, Some(reply_time));
            assert!(reply.text.contains("Which direction?"));
            assert!(reply.text.contains(if answers.is_some() {
                "Elsewhere"
            } else {
                "[Cancelled by the user]"
            }));

            chat.upsert_system_notice("work-after".into(), "Work after the reply.".into());
            client
                .answer_question(&mut chat, &key, answers.clone(), 1)
                .unwrap();
            no_frame(&writes);
            let ack = if request.get("id").is_some() {
                resolved("root", json!(9))
            } else {
                json!({"id":sent["id"],"result":{"turnId":"turn"}})
            };
            codex_handle(&mut client, &mut chat, ack);
            assert_eq!(
                chat.questions.cards[0].state,
                if answers.is_some() {
                    QuestionState::Answered
                } else {
                    QuestionState::Cancelled
                }
            );
            assert_eq!(chat.messages.len(), 4);
            assert_eq!(chat.messages[2].at_unix_ms, Some(reply_time));
            assert_eq!(chat.messages[3].text, "Work after the reply.");

            let loaded = open_chat_log(&store.log_path(&identity)).unwrap().unwrap();
            assert_eq!(loaded.messages, chat.messages);
            chat.messages = loaded.messages;
            chat.questions = QuestionBook::open(&store, &identity).unwrap();
            let before_recovery = chat.messages.clone();
            chat.record_question_history().unwrap();
            assert_eq!(chat.messages, before_recovery);
        }
    }
}

#[test]
fn codex_question_answers_preserve_ids_text_and_keep_independent_work_running() {
    let (mut client, mut chat, writes) = fixture();
    // Numeric server IDs may collide with initialize and turn/start client IDs.
    let request = question("root", json!(1));
    codex_handle(&mut client, &mut chat, request.clone());
    codex_handle(&mut client, &mut chat, request);
    assert_eq!(chat.questions.cards.len(), 1);
    assert!(client.turn_active);
    codex_handle(
        &mut client,
        &mut chat,
        json!({"method":"item/agentMessage/delta","params":{"threadId":"root","itemId":"work","delta":"Independent work continues."}}),
    );
    assert!(chat
        .messages
        .iter()
        .any(|m| m.text == "Independent work continues."));
    assert!(chat.questions.blocks_watchdog());
    let answer = Some(vec!["A different direction\nwith detail".into()]);
    let key = answer_first(&mut client, &mut chat, answer.clone());
    client.answer_question(&mut chat, &key, answer, 1).unwrap();
    client.process.send(&json!({"sentinel":true})).unwrap();
    assert_eq!(
        frame(&writes),
        json!({"id":1,"result":{"answers":{"choice":{"answers":["A different direction\nwith detail"]}}}})
    );
    assert_eq!(
        frame(&writes),
        json!({"sentinel":true}),
        "a second click must not send another answer"
    );
    codex_handle(&mut client, &mut chat, resolved("root", json!(1)));
    assert_eq!(chat.questions.cards[0].state, QuestionState::Answered);
    assert!(!chat.questions.blocks_watchdog());
    assert!(!matches!(chat.status, ChatStatus::Failed(_)));
}

#[test]
fn codex_question_cancellation_sends_an_empty_answer_map_without_approval() {
    let (mut client, mut chat, writes) = fixture();
    codex_handle(&mut client, &mut chat, question("root", json!("ask")));
    answer_first(&mut client, &mut chat, None);
    assert_eq!(frame(&writes), json!({"id":"ask","result":{"answers":{}}}));
    codex_handle(&mut client, &mut chat, resolved("root", json!("ask")));
    assert_eq!(chat.questions.cards[0].state, QuestionState::Cancelled);
    assert!(client.turn_active);
}

#[test]
fn codex_question_resolution_and_turn_races_remove_only_the_exact_request() {
    let (mut client, mut chat, writes) = fixture();
    codex_handle(&mut client, &mut chat, resolved("root", json!(1)));
    codex_handle(&mut client, &mut chat, question("root", json!(1)));
    assert_eq!(chat.questions.cards[0].state, QuestionState::Withdrawn);
    let key = chat.questions.cards[0].key.clone();
    assert!(client
        .answer_question(&mut chat, &key, Some(vec!["Left".into()]), 1)
        .is_err());
    codex_handle(&mut client, &mut chat, question("root", json!(2)));
    codex_handle(&mut client, &mut chat, resolved("unrelated", json!(2)));
    assert_eq!(chat.questions.cards[1].state, QuestionState::Pending);
    codex_handle(
        &mut client,
        &mut chat,
        codex_turn_completed("root", Some("turn"), "completed", None),
    );
    assert_eq!(chat.questions.cards[1].state, QuestionState::Withdrawn);
    codex_handle(&mut client, &mut chat, question("root", json!(3)));
    assert_eq!(chat.questions.cards[2].state, QuestionState::Withdrawn);
    no_frame(&writes);
}

#[test]
fn codex_questions_wait_for_delegation_provenance_and_use_the_child_request() {
    let (mut client, mut chat, writes) = fixture();
    // Resolved requests from unattached threads must release their bounded
    // waiting slots without ever becoming actionable in this conversation.
    for id in 100..110 {
        codex_handle(&mut client, &mut chat, question("unattached", json!(id)));
        codex_handle(&mut client, &mut chat, resolved("unattached", json!(id)));
    }
    codex_handle(&mut client, &mut chat, question("child", json!(7)));
    assert!(chat.questions.cards.is_empty());
    codex_handle(
        &mut client,
        &mut chat,
        json!({"method":"thread/started","params":{"thread":{"id":"child","parentThreadId":"root","status":{"type":"active"}}}}),
    );
    assert!(chat.questions.cards[0].delegated);
    answer_first(&mut client, &mut chat, Some(vec!["Right".into()]));
    assert_eq!(frame(&writes)["id"], 7);
    codex_handle(
        &mut client,
        &mut chat,
        codex_turn_completed("child", Some("turn"), "completed", None),
    );
    assert!(client.turn_active);
    assert_eq!(chat.completed_turns, 0);
}

#[test]
fn codex_async_questions_survive_completion_and_steer_the_originating_thread() {
    let (mut client, mut chat, writes) = fixture();
    codex_handle(&mut client, &mut chat, asynchronous("root"));
    assert_eq!(chat.questions.cards[0].origin, QuestionOrigin::AsyncMessage);
    let completed = codex_turn_completed("root", Some("turn"), "completed", None);
    codex_handle(&mut client, &mut chat, completed.clone());
    assert_eq!(chat.questions.cards[0].state, QuestionState::Pending);
    answer_first(&mut client, &mut chat, Some(vec!["Right".into()]));
    let sent = frame(&writes);
    assert_eq!(sent["method"], "turn/start");
    assert_eq!(sent["params"]["threadId"], "root");
    assert!(sent["params"].get("cyberAccessProgram").is_none());
    assert!(sent["params"].get("effort").is_none());
    assert!(sent["params"]["input"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Which direction?\nRight"));
    assert_eq!(client.take_question_turn_epoch(), Some(2));
    codex_handle(&mut client, &mut chat, completed.clone());
    assert!(
        client.turn_active,
        "an old completion cannot clear a reply awaiting its start response"
    );
    codex_handle(&mut client, &mut chat, json!({"id":sent["id"],"result":{}}));
    assert_eq!(chat.questions.cards[0].state, QuestionState::Sending);
    codex_handle(
        &mut client,
        &mut chat,
        json!({"id":sent["id"],"result":{"turn":{"id":"reply-turn","status":"inProgress"}}}),
    );
    assert_eq!(chat.questions.cards[0].state, QuestionState::Answered);
    assert_eq!(client.turn_id.as_deref(), Some("reply-turn"));
    // Delayed completion of the old turn cannot end the new reply turn.
    codex_handle(&mut client, &mut chat, completed);
    assert!(client.turn_active);
}

#[test]
fn codex_async_question_retries_only_after_a_definite_steer_refusal() {
    let (mut client, mut chat, writes) = fixture();
    codex_handle(&mut client, &mut chat, asynchronous("root"));
    answer_first(&mut client, &mut chat, Some(vec!["Left".into()]));
    let sent = frame(&writes);
    assert_eq!(sent["method"], "turn/steer");
    codex_handle(&mut client, &mut chat, json!({"id":sent["id"]}));
    codex_handle(
        &mut client,
        &mut chat,
        json!({"id":sent["id"],"error":true}),
    );
    assert_eq!(chat.questions.cards[0].state, QuestionState::Sending);
    codex_handle(
        &mut client,
        &mut chat,
        json!({"id":sent["id"],"error":{"code":-32600,"message":"no active turn"}}),
    );
    let retry = frame(&writes);
    assert_eq!(retry["method"], "turn/start");
    assert_eq!(client.take_question_turn_epoch(), Some(2));
    assert_eq!(retry["params"]["threadId"], "root");
    assert_ne!(retry["id"], sent["id"]);
}

#[test]
fn codex_async_question_steer_rejection_cannot_restart_an_interrupted_turn() {
    let (mut client, mut chat, writes) = fixture();
    codex_handle(&mut client, &mut chat, asynchronous("root"));
    answer_first(&mut client, &mut chat, Some(vec!["Saved reply".into()]));
    let sent = frame(&writes);
    codex_handle(
        &mut client,
        &mut chat,
        codex_turn_completed("root", Some("turn"), "interrupted", None),
    );
    codex_handle(
        &mut client,
        &mut chat,
        json!({"id":sent["id"],"error":{"code":-32600,"message":"No active turn"}}),
    );
    assert_eq!(chat.questions.cards[0].state, QuestionState::Unconfirmed);
    assert_eq!(
        chat.questions.cards[0].reply,
        Some(vec!["Saved reply".into()])
    );
    assert!(!client.turn_active);
    expect_sentinel_only(&mut client, &writes);
}

#[test]
fn codex_questions_recovery_retains_answers_but_never_reuses_a_connection_id() {
    let (_temp, store) = test_chat_store();
    let identity = uuid::Uuid::new_v4().simple().to_string();
    let (mut client, mut chat, writes) = fixture();
    chat.questions = QuestionBook::open(&store, &identity).unwrap();
    codex_handle(&mut client, &mut chat, question("root", json!(9)));
    let key = answer_first(
        &mut client,
        &mut chat,
        Some(vec!["Saved before disconnect".into()]),
    );
    assert_eq!(frame(&writes)["id"], 9);
    let reply_time = chat.questions.cards[0].replied_at_unix_ms;
    chat.upsert_system_notice("later-work".into(), "Later work.".into());
    let recovered = QuestionBook::open(&store, &identity).unwrap();
    assert_eq!(recovered.cards[0].state, QuestionState::Unconfirmed);
    assert_eq!(
        recovered.cards[0].reply,
        Some(vec!["Saved before disconnect".into()])
    );
    chat.questions = recovered;
    chat.record_question_history().unwrap();
    assert_eq!(chat.messages.len(), 3);
    assert_eq!(chat.messages[1].at_unix_ms, reply_time);
    assert!(chat.messages[1].text.contains("did not confirm delivery"));
    assert_eq!(chat.messages[2].text, "Later work.");
    let (mut replacement, _, replacement_writes) = fixture();
    codex_handle(&mut replacement, &mut chat, question("root", json!(9)));
    assert_eq!(chat.questions.cards.len(), 2);
    assert!(replacement
        .answer_question(
            &mut chat,
            &key,
            Some(vec!["Saved before disconnect".into()]),
            1
        )
        .is_err());
    assert_eq!(chat.questions.cards[1].state, QuestionState::Pending);
    no_frame(&replacement_writes);
}

#[test]
fn codex_question_recovery_uses_the_saved_submission_time_after_interrupted_history() {
    let (_temp, store) = test_chat_store();
    let identity = uuid::Uuid::new_v4().simple().to_string();
    let (mut client, mut chat, writes) = fixture();
    chat.questions = QuestionBook::open(&store, &identity).unwrap();
    codex_handle(&mut client, &mut chat, question("root", json!(1)));
    let key = chat.questions.cards[0].key.clone();
    // The host persisted the answer but stopped before appending its history
    // or writing to Codex. Recovery retains the submission time, not now.
    chat.questions
        .update(&key, |card| {
            card.reply = Some(vec!["Saved reply".into()]);
            card.replied_at_unix_ms = Some(7);
            card.state = QuestionState::Sending;
            Ok(())
        })
        .unwrap();
    chat.questions = QuestionBook::open(&store, &identity).unwrap();
    chat.record_question_history().unwrap();
    assert_eq!(chat.messages.len(), 2);
    assert_eq!(chat.messages[1].at_unix_ms, Some(7));
    assert!(chat.messages[1].text.contains("Saved reply"));
    assert!(chat.messages[1].text.contains("did not confirm delivery"));
    expect_sentinel_only(&mut client, &writes);
}

#[test]
fn codex_question_legacy_replies_stay_in_their_existing_history() {
    let (mut client, mut chat, writes) = fixture();
    codex_handle(&mut client, &mut chat, question("root", json!(1)));
    // Old sidecars have no answer timestamp. Reopening one must not invent
    // a new reply at the end of an otherwise completed conversation.
    let mut legacy = serde_json::to_value(&chat.questions.cards[0]).unwrap();
    legacy.as_object_mut().unwrap().remove("replied_at_unix_ms");
    legacy["reply"] = json!(["Older answer"]);
    legacy["state"] = json!("answered");
    let card = serde_json::from_value(legacy).unwrap();
    let key = chat.questions.cards[0].key.clone();
    chat.questions
        .update(&key, |current| {
            *current = card;
            Ok(())
        })
        .unwrap();
    chat.record_question_history().unwrap();
    chat.upsert_system_notice("later-work".into(), "Later work.".into());
    assert_eq!(chat.messages.len(), 2);
    assert!(chat.messages[0].text.contains("Your reply: Older answer"));
    assert_eq!(chat.messages[1].text, "Later work.");
    no_frame(&writes);
}

#[test]
fn codex_question_adapter_refuses_malformed_and_secret_requests_without_failing_the_turn() {
    let (mut client, mut chat, writes) = fixture();
    let mut request = question("root", json!(1));
    request["params"]["questions"][0]["isSecret"] = json!(true);
    codex_handle(&mut client, &mut chat, request);
    assert_eq!(frame(&writes)["error"]["code"], -32602);
    let mut request = question("root", json!(2));
    request["params"]["questions"] = json!([]);
    codex_handle(&mut client, &mut chat, request);
    assert_eq!(frame(&writes)["error"]["code"], -32602);
    assert!(chat.questions.cards.is_empty());
    assert!(client.turn_active);
    assert!(!matches!(chat.status, ChatStatus::Failed(_)));
    let mut malformed = asynchronous("root");
    malformed["params"]["item"]["questions"] = json!([]);
    malformed["params"]["item"]
        .as_object_mut()
        .unwrap()
        .remove("text");
    codex_handle(&mut client, &mut chat, malformed);
    assert!(client.turn_active);
    assert!(!matches!(chat.status, ChatStatus::Failed(_)));
    codex_handle(
        &mut client,
        &mut chat,
        json!({"method":"item/permissions/requestApproval","id":10,"params":{"threadId":"root"}}),
    );
    assert_eq!(frame(&writes)["error"]["code"], -32601);
}

#[test]
fn codex_questions_cannot_change_an_existing_request_or_reappear_after_interruption() {
    let (mut client, mut chat, writes) = fixture();
    codex_handle(&mut client, &mut chat, question("root", json!(7)));
    let mut altered = question("root", json!(7));
    altered["params"]["questions"][0]["question"] = json!("A different question");
    codex_handle(&mut client, &mut chat, altered);
    assert_eq!(frame(&writes)["error"]["code"], -32602);
    assert_eq!(chat.questions.cards.len(), 1);
    assert_eq!(
        chat.questions.cards[0].questions[0].text,
        "Which direction?"
    );
    codex_handle(
        &mut client,
        &mut chat,
        codex_turn_completed("root", Some("turn"), "interrupted", None),
    );
    codex_handle(&mut client, &mut chat, asynchronous("root"));
    assert!(chat
        .questions
        .cards
        .iter()
        .all(|c| c.state == QuestionState::Withdrawn));
    let key = chat.questions.cards[1].key.clone();
    assert!(client
        .answer_question(&mut chat, &key, Some(vec!["Late answer".into()]), 1)
        .is_err());
    expect_sentinel_only(&mut client, &writes);
}

#[test]
fn codex_async_question_cancellation_stays_with_the_delegated_thread() {
    let (mut client, mut chat, writes) = fixture();
    codex_handle(
        &mut client,
        &mut chat,
        json!({"method":"thread/started","params":{"thread":{"id":"child","parentThreadId":"root"}}}),
    );
    codex_handle(&mut client, &mut chat, asynchronous("child"));
    let key = chat.questions.cards[0].key.clone();
    client.answer_question(&mut chat, &key, None, 9).unwrap();
    let request = frame(&writes);
    assert_eq!(request["method"], "turn/start");
    assert_eq!(request["params"]["threadId"], "child");
    assert!(request["params"]["input"][0]["text"]
        .as_str()
        .unwrap()
        .contains("[Cancelled by the user]"));
    assert_eq!(client.take_question_turn_epoch(), None);
    codex_handle(
        &mut client,
        &mut chat,
        json!({"id":request["id"],"result":{"turn":{"id":"child-reply"}}}),
    );
    assert_eq!(chat.questions.cards[0].state, QuestionState::Cancelled);
    assert_eq!(client.turn_id.as_deref(), Some("turn"));
    assert!(client.turn_active);
}

#[test]
fn codex_optional_extensions_cannot_end_a_turn_or_override_question_routing() {
    let (mut client, mut chat, writes) = fixture();
    codex_handle(
        &mut client,
        &mut chat,
        json!({"method":"future/event","params":{"status":"completed"}}),
    );
    no_frame(&writes);
    codex_handle(
        &mut client,
        &mut chat,
        json!({"method":"future/ask","id":"future","params":{"threadId":"root"}}),
    );
    let refusal = frame(&writes);
    assert_eq!(refusal["id"], "future");
    assert_eq!(refusal["error"]["code"], -32601);
    assert_eq!(chat.status, ChatStatus::Streaming);
    let mut ask = question("root", json!(55));
    ask["params"]["questions"][0]["futureHint"] = json!({"preferred":1});
    codex_handle(&mut client, &mut chat, ask);
    answer_first(&mut client, &mut chat, Some(vec!["Left".to_owned()]));
    assert_eq!(frame(&writes)["id"], 55);
    let malformed = json!({"method":"turn/completed","params":{"threadId":42,"turn":{"id":"turn","status":"completed"}}});
    let error = client
        .handle_message(malformed, &mut chat, 1, 1)
        .unwrap_err();
    assert!(error.to_string().contains("threadId"));
    assert_eq!(chat.status, ChatStatus::Streaming);
}

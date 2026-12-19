//! Hosted cross-chat ask_question routing and message_chat tests through the Codex double; see
//! crate::question_routing and frontend/headless/hosted.rs.

use super::hosted::{
    chat_after_a_first_turn, codex_tool_record_path, press_question, projection, question_book,
    reply_on_card, say_in_chat, select,
};
use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::question_routing::HeldQuestionState;
use crate::questions::{QuestionCard, QuestionState};

/// Session clock step between window turns while waiting for a host; the window polls chats on its
/// own time-driven cadence.
const STEP: Duration = Duration::from_millis(500);

/// A hosted window with two Codex chats that have had a first turn, the
/// second prepared by the first.
struct Family {
    headless: HeadlessMutator,
    parent: String,
    child: String,
}

impl Family {
    fn open() -> Self {
        let mut headless = HeadlessMutator::open_hosted_with_providers();
        headless.report_idle_merge_manager();
        let (_, parent) = chat_after_a_first_turn(&mut headless);
        let (_, child) = chat_after_a_first_turn(&mut headless);
        // What an approved Prepare-chat card writes for the chat it creates.
        headless
            .mutator
            .chat_store
            .write_chat_spawned_by(&child, &parent)
            .unwrap();
        let (learned, by) = (child.clone(), parent.clone());
        headless.run_until_time_passes(
            "the window to learn which chat prepared the other",
            STEP,
            |headless| {
                headless.mutator.chats.iter().any(|entry| {
                    entry.identity() == learned && entry.chat.spawned_by.as_deref() == Some(&by)
                })
            },
        );
        Self {
            headless,
            parent,
            child,
        }
    }

    fn index(&self, identity: &str) -> usize {
        self.headless.chat_index_of(identity)
    }

    fn say(&mut self, identity: &str, text: &str) {
        say_in_chat(&mut self.headless, identity, text);
    }

    fn call(
        &mut self,
        identity: &str,
        tool: &str,
        arguments: serde_json::Value,
    ) -> serde_json::Value {
        let path = codex_tool_record_path(&self.headless, &format!("seeddesk-mutator-tool-{tool}"));
        let _ = fs::remove_file(&path);
        self.say(identity, &format!("CallTool {tool} {arguments}"));
        self.headless
            .run_until_time_passes("the call to be answered", STEP, |_| {
                fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                    .is_some()
            });
        let document: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(document.get("probe_error").is_none(), "{document}");
        document["tool_result"]["call"].clone()
    }

    fn ask(&mut self, needs_person: bool) -> String {
        let child = self.child.clone();
        let arguments = serde_json::json!({
            "questions": [{
                "question": "Keep the existing VM coverage?",
                "options": [{"label": "Keep it (Recommended)"}, {"label": "Add the checks"}]
            }],
            "needs_person": needs_person
        });
        let call = self.call(&child, crate::question_routing::ASK_TOOL, arguments);
        assert_eq!(call["is_error"], false, "{call}");
        call["structured"]["question"]
            .as_str()
            .expect("the question's identity")
            .to_owned()
    }

    fn card(&self, key: &str) -> QuestionCard {
        question_book(&self.headless, &self.child)
            .into_iter()
            .find(|card| card.key == key)
            .expect("the child's card")
    }

    /// What the Mutator handed the agent of `identity`, oldest first.
    fn handed(&self, identity: &str) -> Vec<String> {
        projection(&self.headless, identity)
            .into_iter()
            .filter(|(speaker, _)| *speaker == Speaker::Instruction)
            .map(|(_, text)| text)
            .collect()
    }

    fn await_parent_told(&mut self, key: &str) {
        let (parent, key) = (self.parent.clone(), key.to_owned());
        self.headless.run_until_time_passes(
            "the chat that prepared the asker to be handed its question",
            STEP,
            |headless| {
                projection(headless, &parent).iter().any(|(speaker, text)| {
                    *speaker == Speaker::Instruction
                        && text.contains(&key)
                        && text.contains("Keep the existing VM coverage?")
                })
            },
        );
    }

    fn wants_the_person(&self, identity: &str) -> bool {
        chat_attention_state(
            &self.headless.mutator.chats[self.index(identity)],
            None,
            false,
            false,
        )
        .pending_question
    }
}

/// A prepared chat's question raises no person attention while held by its parent; the parent
/// receives it as a message, its reply reaches the asker labelled as another agent's, and the
/// parent is told it is settled.
#[test]
fn a_prepared_chats_question_is_answered_by_the_chat_that_prepared_it() {
    seeddesk_test_seal::seal_test!();
    let mut family = Family::open();
    let key = family.ask(false);
    let card = family.card(&key);
    assert_eq!(card.routing.holder.as_deref(), Some(family.parent.as_str()));
    assert!(!card.waits_for_person());

    family.await_parent_told(&key);
    let child = family.child.clone();
    family
        .headless
        .run_until_time_passes("the window to see the held card", STEP, |headless| {
            headless.mutator.chats.iter().any(|entry| {
                entry.identity() == child
                    && entry.shared.questions.iter().any(|card| card.key == key)
            })
        });
    assert!(
        !family.wants_the_person(&child),
        "a question another chat holds asks nothing of the person"
    );

    let parent = family.parent.clone();
    let answered = family.call(
        &parent,
        crate::question_routing::ANSWER_TOOL,
        serde_json::json!({"chat": child, "question": key, "answers": ["Keep it"]}),
    );
    assert_eq!(answered["is_error"], false, "{answered}");
    family.headless.run_until_time_passes(
        "the answer to reach the asking agent",
        STEP,
        |headless| {
            projection(headless, &child).iter().any(|(speaker, text)| {
                *speaker == Speaker::Instruction
                    && text.contains("answered the question you asked")
                    && text.contains("another agent's answer")
                    && text.contains("Answer: Keep it")
            })
        },
    );
    // The host records the hand-over on the card just after the message, so
    // the card is waited for rather than read at the moment the message is.
    let answered_key = key.clone();
    family
        .headless
        .run_until_time_passes("the card to record the hand-over", STEP, |headless| {
            question_book(headless, &child)
                .iter()
                .any(|card| card.key == answered_key && card.routing.delivered)
        });
    let card = family.card(&key);
    assert_eq!(card.state, QuestionState::Answered);
    assert_eq!(card.routing.answered_by.as_deref(), Some(parent.as_str()));
    let store = family.headless.mutator.chat_store.clone();
    family
        .headless
        .run_until_time_passes("the holder to be told it settled", STEP, |_| {
            store
                .read_question_routing(&parent)
                .unwrap()
                .is_some_and(|record| {
                    record
                        .held
                        .iter()
                        .all(|held| matches!(held.state, HeldQuestionState::Settled { .. }))
                })
        });
    assert_eq!(
        family
            .handed(&child)
            .iter()
            .filter(|text| text.contains("answered the question you asked"))
            .count(),
        1,
        "the answer is handed over once"
    );
}

/// Questions marked needs_person cannot be answered by the holding parent: it passes them up with a
/// reason and pre-filled recommendation, and the person's reply reaches the asker labelled as the
/// person's.
#[test]
fn a_question_only_the_person_may_decide_reaches_them_with_the_recommendation() {
    seeddesk_test_seal::seal_test!();
    let mut family = Family::open();
    let key = family.ask(true);
    family.await_parent_told(&key);
    let (parent, child) = (family.parent.clone(), family.child.clone());
    let refused = family.call(
        &parent,
        crate::question_routing::ANSWER_TOOL,
        serde_json::json!({"chat": child, "question": key, "answers": ["Add the checks"]}),
    );
    assert_eq!(refused["is_error"], true, "{refused}");
    assert!(refused.to_string().contains("only the person"), "{refused}");

    let passed = family.call(
        &parent,
        crate::question_routing::ESCALATE_TOOL,
        serde_json::json!({
            "chat": child,
            "question": key,
            "reason": "Only the person may approve new VM coverage.",
            "recommendations": ["Keep it"]
        }),
    );
    assert_eq!(passed["is_error"], false, "{passed}");
    family
        .headless
        .run_until_time_passes("the question to reach the person", STEP, |headless| {
            headless.mutator.chats.iter().any(|entry| {
                entry.identity() == child
                    && entry
                        .shared
                        .questions
                        .iter()
                        .any(QuestionCard::waits_for_person)
            })
        });
    let card = family.card(&key);
    assert_eq!(card.routing.holder, None);
    assert_eq!(card.routing.escalations[0].by, parent);
    assert_eq!(card.routing.escalations[0].recommendations, ["Keep it"]);
    assert!(family.wants_the_person(&child));

    let index = family.index(&child);
    if family.headless.mutator.active_chat != Some(index) {
        select(&mut family.headless, &child);
    }
    press_question(&mut family.headless, QuestionControl::Open(0, 0));
    let panel = family
        .headless
        .mutator
        .shown_question_panel()
        .expect("the card opened");
    assert!(
        panel.account().contains(r#"answers=["Keep it"]"#),
        "the recommendation is the choice already picked: {}",
        panel.account()
    );
    let book_key = key.clone();
    reply_on_card(
        &mut family.headless,
        QuestionControl::Send,
        "the person's reply to be taken",
        |headless| {
            question_book(headless, &headless.mutator.chats[index].shared.identity)
                .iter()
                .any(|card| card.key == book_key && card.state == QuestionState::Answered)
        },
    );
    family.headless.run_until_time_passes(
        "the person's reply to reach the agent",
        STEP,
        |headless| {
            projection(headless, &child).iter().any(|(speaker, text)| {
                *speaker == Speaker::Instruction
                    && text.contains("The person answered the question you asked")
                    && text.contains("Answer: Keep it")
            })
        },
    );
    assert_eq!(family.card(&key).routing.answered_by, None);
    // The window learns the card was answered from its next snapshot of the
    // chat, which the log can be ahead of.
    let child_index = family.index(&child);
    family.headless.run_until_time_passes(
        "the window to stop asking the person",
        STEP,
        |headless| {
            !chat_attention_state(&headless.mutator.chats[child_index], None, false, false)
                .pending_question
        },
    );
}

#[test]
fn await_chat_schedules_an_immediate_poll_while_the_clock_stands_still() {
    seeddesk_test_seal::seal_test!();
    let holder = "00000000000000000000000000000a73";
    let mut headless = HeadlessMutator::open();
    headless.store_started_chat(holder, "Holder conversation");
    headless.settle();
    assert!(headless.mutator.remove_chat_entry_by_identity(holder));

    // Clear every unrelated readiness flag so only `await_chat` can wake
    // `poll_shared_chats` while the behaviour clock stands still.
    headless.mutator.readiness.catalog = false;
    headless.mutator.readiness.store_requests = false;
    headless.mutator.readiness.resync = None;
    headless.mutator.readiness.models = false;
    headless.mutator.readiness.manager = false;
    headless.mutator.readiness.drafts = false;
    headless.mutator.readiness.tails = crate::events::store::DirtyChats::default();
    headless.mutator.readiness.sidecars = crate::events::store::DirtyChats::default();
    headless.mutator.next_shared_poll = None;
    headless.mutator.frames.clear();
    assert!(!headless.mutator.shared_work_ready());

    headless.mutator.await_chat(holder.to_owned());
    assert_eq!(
        headless.mutator.next_shared_poll,
        Some(seeddesk_core::clock::behaviour())
    );
    assert_eq!(
        headless.mutator.next_dispatch_timeout(),
        Some(Duration::ZERO)
    );

    headless.mutator.poll_shared_chats();
    // The window reads the chat on its observation worker, never on its own
    // thread, and the answer wakes the next turn.
    assert!(
        headless
            .mutator
            .workers
            .chat_store_observation_pending
            .is_some(),
        "the immediate poll asks the store observation for the awaited chat"
    );
    headless.run(crate::frontend::headless::Lane::StoreObservation);
    headless.deliver(crate::frontend::headless::Lane::StoreObservation);
    assert!(headless.mutator.shared_work_ready());
    headless.mutator.poll_shared_chats();
    assert!(
        headless
            .mutator
            .chats
            .iter()
            .any(|entry| entry.identity() == holder),
        "await_chat adopts an already-stored unlisted chat without advancing the clock"
    );
    assert!(!headless.mutator.awaited_chats.contains_key(holder));
}

fn await_message(family: &mut Family, reader: &str, text: &str) -> String {
    let (reader, text) = (reader.to_owned(), text.to_owned());
    family
        .headless
        .run_until_time_passes("the message to reach its chat", STEP, |headless| {
            projection(headless, &reader)
                .iter()
                .any(|(speaker, handed)| {
                    *speaker == Speaker::Instruction
                        && handed.contains("writes to you")
                        && handed.contains(&text)
                })
        });
    family
        .handed(&reader)
        .into_iter()
        .find(|handed| handed.contains("writes to you") && handed.contains(&text))
        .unwrap()
}

/// Linked chats exchange relationship-labelled messages while unlinked targets are refused; the
/// first message over a person-created link shows the linking message once, and the writer's
/// preparer inherits direct access.
#[test]
fn linked_chats_write_to_each_other_and_to_no_other() {
    seeddesk_test_seal::seal_test!();
    let mut family = Family::open();
    let (parent, child) = (family.parent.clone(), family.child.clone());
    let (_, stranger) = chat_after_a_first_turn(&mut family.headless);

    let upward = family.call(
        &child,
        crate::question_routing::MESSAGE_CHAT_TOOL,
        serde_json::json!({"chat": parent, "text": "Your helper has a rough edge."}),
    );
    assert_eq!(upward["is_error"], false, "{upward}");
    let handed = await_message(&mut family, &parent, "Your helper has a rough edge.");
    assert!(handed.starts_with("[A chat this one prepared]"), "{handed}");

    let refused = family.call(
        &child,
        crate::question_routing::MESSAGE_CHAT_TOOL,
        serde_json::json!({"chat": stranger, "text": "Hello"}),
    );
    assert_eq!(refused["is_error"], true, "{refused}");
    assert!(refused.to_string().contains("not linked"), "{refused}");

    // What the window records when the person drags the stranger's row into
    // a message to the child (`chat_row_drag.rs` proves that part).
    let store = family.headless.mutator.chat_store.clone();
    store
        .record_person_links(
            &child,
            std::slice::from_ref(&stranger),
            "Propose the rough edges you find to that chat. It decides.",
            crate::now_unix_ms(),
        )
        .unwrap();
    for text in ["The first rough edge.", "The second rough edge."] {
        let sent = family.call(
            &child,
            crate::question_routing::MESSAGE_CHAT_TOOL,
            serde_json::json!({"chat": stranger, "text": text}),
        );
        assert_eq!(sent["is_error"], false, "{sent}");
    }
    let first = await_message(&mut family, &stranger, "The first rough edge.");
    assert!(
        first.starts_with("[A chat the person linked with this one]"),
        "{first}"
    );
    assert!(
        first.contains("> Propose the rough edges you find to that chat. It decides."),
        "{first}"
    );
    let second = await_message(&mut family, &stranger, "The second rough edge.");
    assert!(!second.contains("> Propose"), "shown once: {second}");
    let back = family.call(
        &stranger,
        crate::question_routing::MESSAGE_CHAT_TOOL,
        serde_json::json!({"chat": child, "text": "Taken; I will build it."}),
    );
    assert_eq!(back["is_error"], false, "{back}");
    let answered = await_message(&mut family, &child, "Taken; I will build it.");
    assert!(
        !answered.contains("> Propose"),
        "the chat the person wrote in is shown nothing: {answered}"
    );

    let across = family.call(
        &parent,
        crate::question_routing::MESSAGE_CHAT_TOOL,
        serde_json::json!({"chat": stranger, "text": "The helper is mine to share."}),
    );
    assert_eq!(across["is_error"], false, "{across}");
    let joined = await_message(&mut family, &stranger, "The helper is mine to share.");
    assert!(
        joined.starts_with(&format!(
            "[A chat linked with this one through another chat](chat:{parent})"
        )),
        "{joined}"
    );
    assert!(
        joined.contains(&format!("(chat:{child})")),
        "names the chat joining them: {joined}"
    );

    let written = family.call(
        &parent,
        crate::question_routing::MESSAGE_CHAT_TOOL,
        serde_json::json!({"chat": child, "text": "Use the shared helper."}),
    );
    assert_eq!(written["is_error"], false, "{written}");
    let store = family.headless.mutator.chat_store.clone();
    family.headless.run_until_time_passes(
        "the message to reach the chat below",
        STEP,
        |headless| {
            projection(headless, &child).iter().any(|(speaker, text)| {
                *speaker == Speaker::Instruction
                    && text.contains("writes to you")
                    && text.contains("Use the shared helper.")
            }) && store
                .read_question_routing(&parent)
                .unwrap()
                .is_none_or(|record| record.outgoing.is_empty())
        },
    );
    assert_eq!(
        family
            .handed(&child)
            .iter()
            .filter(|text| text.contains("Use the shared helper."))
            .count(),
        1,
        "the message is handed over once"
    );
}

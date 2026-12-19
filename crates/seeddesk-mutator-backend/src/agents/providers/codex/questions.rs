use super::client::CodexClient;
use crate::questions::{Question, QuestionCard, QuestionOption, QuestionOrigin, QuestionState};
use crate::ConversationCore;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Decode only the fields used by the card and its reply.
/// Async questions also arrive as completed agentMessage items with delivery=async.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InputParams {
    pub(super) thread_id: String,
    pub(super) turn_id: String,
    item_id: String,
    is_blocking: bool,
    pub(super) questions: Vec<InputQuestion>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InputQuestion {
    pub(super) id: String,
    header: String,
    question: String,
    #[serde(default)]
    is_secret: bool,
    options: Option<Vec<QuestionOption>>,
}

pub(super) fn decode_input(id: &Value, params: &Value) -> Result<InputParams> {
    ensure!(
        id.as_i64().is_some() || id.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 512),
        "Codex question has an invalid request identity"
    );
    let p: InputParams = serde_json::from_value(params.clone())
        .map_err(|_| anyhow::anyhow!("Invalid fields in Codex item/tool/requestUserInput"))?;
    ensure!(p.questions.iter().all(|q| !q.is_secret), "Mutator questions do not collect passwords or secrets. Ask for ordinary clarification instead.");
    Ok(p)
}

pub(super) fn input_reply<'a>(
    id: &Value,
    answers: impl Iterator<Item = (&'a str, &'a str)>,
) -> Value {
    let answers: serde_json::Map<_, _> = answers
        .map(|(key, answer)| (key.to_owned(), json!({"answers":[answer]})))
        .collect();
    json!({"id":id,"result":{"answers":answers}})
}

#[derive(Default)]
pub(in crate::agents) struct CodexQuestions {
    pub(in crate::agents) connection: String,
    /// Requests can precede their parent-side collaboration relation.
    waiting: Vec<Value>,
    resolved: Vec<(String, Value)>,
    pub(super) turns: BTreeMap<String, (String, bool)>,
    replies: BTreeMap<u64, (String, bool)>,
    started_epoch: Option<u64>,
    interrupted: Vec<(String, String)>,
    closed_threads: Vec<String>,
}

impl CodexClient {
    fn owns_question_thread(&self, thread: &str) -> bool {
        self.root_thread_id() == Some(thread) || self.collaboration.contains(thread)
    }

    pub(in crate::agents) fn observe_questions(
        &mut self,
        message: &Value,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<bool> {
        if self.questions.connection.is_empty() {
            self.questions.connection = uuid::Uuid::new_v4().to_string();
        }
        let method = message.get("method").and_then(Value::as_str);
        if method.is_none() {
            if let Some(id) = message.get("id").and_then(Value::as_u64) {
                if let Some((key, steered)) = self.questions.replies.get(&id).cloned() {
                    if !chat
                        .questions
                        .cards
                        .iter()
                        .any(|c| c.key == key && c.state == QuestionState::Sending)
                    {
                        // Interruption or disconnect can retire the card before
                        // a rejected steer arrives. It must never restart work.
                        self.questions.replies.remove(&id);
                        return Ok(true);
                    }
                    let error = message.get("error").filter(|e| !e.is_null());
                    if error.is_some_and(|e| {
                        e.get("code").and_then(Value::as_i64).is_none()
                            || e.get("message").and_then(Value::as_str).is_none()
                    }) {
                        return Ok(true);
                    }
                    if error.is_none()
                        && !message
                            .pointer(if steered {
                                "/result/turnId"
                            } else {
                                "/result/turn/id"
                            })
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                    {
                        return Ok(true);
                    }
                    if !steered {
                        let thread = chat
                            .questions
                            .cards
                            .iter()
                            .find(|c| c.key == key)
                            .context("The reply lost its question")?
                            .thread
                            .clone();
                        if let Some(turn) =
                            message.pointer("/result/turn/id").and_then(Value::as_str)
                        {
                            self.questions
                                .turns
                                .insert(thread.clone(), (turn.to_owned(), true));
                            let root = self.root_thread_id().map(str::to_owned);
                            self.collaboration.observe(root.as_deref(), &json!({"method":"turn/started", "params":{"threadId":thread,"turn":{"id":turn}}}));
                            chat.live_subordinate_agents = self.collaboration.live_count();
                            if self.root_thread_id() == Some(thread.as_str()) {
                                self.turn_id = Some(turn.to_owned());
                                self.turn_active = true;
                            }
                        } else if error.is_some()
                            && self.root_thread_id() == Some(thread.as_str())
                            && self.turn_id.is_none()
                        {
                            self.turn_active = false;
                        }
                    }
                    if error.is_some() && steered {
                        // A rejected steer did not consume the reply. Starting a new
                        // turn is allowed only after that explicit provider refusal.
                        self.send_async_question_reply(chat, &key, false, turn_epoch)?;
                    } else {
                        chat.questions.update(&key, |c| {
                            c.state = if error.is_some() {
                                QuestionState::Unconfirmed
                            } else if c.reply.is_some() {
                                QuestionState::Answered
                            } else {
                                QuestionState::Cancelled
                            };
                            Ok(())
                        })?;
                    }
                    self.questions.replies.remove(&id);
                    return Ok(true);
                }
            }
        }
        let thread = message.pointer("/params/threadId").and_then(Value::as_str);
        if let Some(thread) = thread {
            match method {
                Some("serverRequest/resolved") => {
                    if let Some(id) = message.pointer("/params/requestId") {
                        if self.questions.resolved.len() == 128 {
                            self.questions.resolved.remove(0);
                        }
                        self.questions
                            .resolved
                            .push((thread.to_owned(), id.clone()));
                        self.questions.waiting.retain(|pending| {
                            pending.pointer("/params/threadId").and_then(Value::as_str)
                                != Some(thread)
                                || pending.get("id") != Some(id)
                        });
                        let keys: Vec<_> = chat.questions.cards.iter().filter(|c| c.connection == self.questions.connection && c.thread == thread && matches!(&c.origin, QuestionOrigin::Request { request_id, .. } if request_id == id)).map(|c| c.key.clone()).collect();
                        for key in keys {
                            chat.questions.update(&key, |c| {
                                c.state = match c.state {
                                    QuestionState::Pending => QuestionState::Withdrawn,
                                    QuestionState::Sending if c.reply.is_some() => {
                                        QuestionState::Answered
                                    }
                                    QuestionState::Sending => QuestionState::Cancelled,
                                    ref state => state.clone(),
                                };
                                Ok(())
                            })?;
                        }
                    }
                    return Ok(true);
                }
                Some("turn/started" | "turn/completed") => {
                    if let Some(turn) = message.pointer("/params/turn/id").and_then(Value::as_str) {
                        let active = method == Some("turn/started");
                        if active
                            || self
                                .questions
                                .turns
                                .get(thread)
                                .is_none_or(|(current, _)| current == turn)
                        {
                            self.questions
                                .turns
                                .insert(thread.to_owned(), (turn.to_owned(), active));
                        }
                        let interrupted = message
                            .pointer("/params/turn/status")
                            .and_then(Value::as_str)
                            .is_some_and(|s| s != "completed" && !active);
                        if interrupted {
                            if self.questions.interrupted.len() == 128 {
                                self.questions.interrupted.remove(0);
                            }
                            self.questions
                                .interrupted
                                .push((thread.to_owned(), turn.to_owned()));
                        }
                        self.questions.waiting.retain(|pending| {
                            let same_thread =
                                pending.pointer("/params/threadId").and_then(Value::as_str)
                                    == Some(thread);
                            let same_turn =
                                pending.pointer("/params/turnId").and_then(Value::as_str)
                                    == Some(turn);
                            !(same_thread
                                && (if active { !same_turn } else { same_turn })
                                && (interrupted || pending.get("id").is_some()))
                        });
                        self.close_question_turn(chat, thread, Some(turn), active, interrupted)?;
                    }
                }
                Some("thread/closed" | "thread/archived" | "thread/deleted") => {
                    if self.questions.closed_threads.len() == 128 {
                        self.questions.closed_threads.remove(0);
                    }
                    self.questions.closed_threads.push(thread.to_owned());
                    self.questions.waiting.retain(|pending| {
                        pending.pointer("/params/threadId").and_then(Value::as_str) != Some(thread)
                    });
                    self.close_question_turn(chat, thread, None, false, true)?
                }
                _ => {}
            }
        }

        let is_request =
            method == Some("item/tool/requestUserInput") && message.get("id").is_some();
        let is_async = method == Some("item/completed")
            && message.pointer("/params/item/type").and_then(Value::as_str) == Some("agentMessage")
            && message
                .pointer("/params/item/delivery")
                .and_then(Value::as_str)
                == Some("async")
            && message
                .pointer("/params/item/questions")
                .is_some_and(|q| !q.is_null());
        if is_request || is_async {
            match self.decode_question(message) {
                Ok(card) => {
                    if self.owns_question_thread(&card.thread) {
                        if let Err(error) = chat.questions.insert(card) {
                            if is_request {
                                self.refuse_question(message, &format!("{error:#}"))?;
                            } else {
                                Self::unavailable_question(chat)?;
                            }
                        }
                    } else if self.questions.waiting.len() < 8 {
                        if !self.questions.waiting.contains(message) {
                            self.questions.waiting.push(message.clone());
                        }
                    } else if is_request {
                        self.refuse_question(message, "Too many questions from threads that have not been attached to this chat")?;
                    }
                }
                Err(error) if is_request => self.refuse_question(message, &format!("{error:#}"))?,
                Err(_) => Self::unavailable_question(chat)?,
            }
        }
        let waiting = std::mem::take(&mut self.questions.waiting);
        for pending in waiting {
            let card = self.decode_question(&pending)?;
            if self.owns_question_thread(&card.thread) {
                if let Err(error) = chat.questions.insert(card) {
                    if pending.get("id").is_some() {
                        self.refuse_question(&pending, &format!("{error:#}"))?;
                    } else {
                        Self::unavailable_question(chat)?;
                    }
                }
            } else {
                self.questions.waiting.push(pending);
            }
        }
        // The durable card already records an async message's questions.
        // Do not parse a malformed question again as an ordinary chat item.
        Ok(is_request || is_async)
    }

    fn unavailable_question(chat: &mut ConversationCore) -> Result<()> {
        chat.upsert_system_notice(
            "codex-question-unavailable".into(),
            "Codex sent a question Mutator could not display. Ask the agent to restate it in the conversation.".into()
        );
        ensure!(
            chat.transcript_durability_problem().is_none(),
            "The question notice could not be saved"
        );
        Ok(())
    }

    pub(super) fn question_turn_is_starting(&self, chat: &ConversationCore) -> bool {
        self.questions.replies.values().any(|(key, steered)| {
            !steered
                && chat
                    .questions
                    .cards
                    .iter()
                    .any(|c| c.key == *key && self.root_thread_id() == Some(c.thread.as_str()))
        })
    }

    fn refuse_question(&mut self, message: &Value, detail: &str) -> Result<()> {
        self.process
            .send(&json!({"id":message["id"], "error":{"code":-32602,"message":detail}}))
    }

    fn decode_question(&self, message: &Value) -> Result<QuestionCard> {
        let params = message
            .get("params")
            .context("Codex question has no details")?;
        let (thread, turn, item, origin, questions) = if message.get("id").is_some() {
            let id = &message["id"];
            let p = decode_input(id, params)?;
            let questions = p
                .questions
                .into_iter()
                .map(|q| Question {
                    id: q.id,
                    header: q.header,
                    text: q.question,
                    options: q.options.unwrap_or_default(),
                })
                .collect();
            (
                p.thread_id,
                p.turn_id,
                p.item_id,
                QuestionOrigin::Request {
                    request_id: id.clone(),
                    blocking: p.is_blocking,
                },
                questions,
            )
        } else {
            #[derive(Deserialize)]
            struct AsyncQuestion {
                title: String,
                options: Option<Vec<String>>,
            }
            let qs: Vec<AsyncQuestion> =
                serde_json::from_value(params["item"]["questions"].clone())?;
            let get = |path| -> Result<String> {
                Ok(params
                    .pointer(path)
                    .and_then(Value::as_str)
                    .context("Codex question is missing its origin")?
                    .to_owned())
            };
            (
                get("/threadId")?,
                get("/turnId")?,
                get("/item/id")?,
                QuestionOrigin::AsyncMessage,
                qs.into_iter()
                    .enumerate()
                    .map(|(i, q)| Question {
                        id: i.to_string(),
                        header: String::new(),
                        text: q.title,
                        options: q
                            .options
                            .unwrap_or_default()
                            .into_iter()
                            .map(|label| QuestionOption {
                                label,
                                description: String::new(),
                            })
                            .collect(),
                    })
                    .collect(),
            )
        };
        let stale = self.questions.closed_threads.contains(&thread)
            || self
                .questions
                .interrupted
                .contains(&(thread.clone(), turn.clone()))
            || matches!(&origin, QuestionOrigin::Request {request_id,..} if self.questions.resolved.contains(&(thread.clone(),request_id.clone())))
            || matches!(origin, QuestionOrigin::Request { .. })
                && self
                    .questions
                    .turns
                    .get(&thread)
                    .is_some_and(|(latest, active)| latest != &turn || !active);
        let card = QuestionCard {
            key: uuid::Uuid::new_v4().to_string(),
            connection: self.questions.connection.clone(),
            delegated: self.root_thread_id() != Some(thread.as_str()),
            thread,
            turn,
            item,
            origin,
            questions,
            state: if stale {
                QuestionState::Withdrawn
            } else {
                QuestionState::Pending
            },
            reply: None,
            replied_at_unix_ms: None,
            routing: Default::default(),
            wishlist: None,
            dependency_approval: None,
        };
        card.validate()?;
        Ok(card)
    }

    fn close_question_turn(
        &mut self,
        chat: &mut ConversationCore,
        thread: &str,
        turn: Option<&str>,
        starting: bool,
        include_async: bool,
    ) -> Result<()> {
        let keys: Vec<_> = chat
            .questions
            .cards
            .iter()
            .filter(|c| {
                c.connection == self.questions.connection
                    && c.thread == thread
                    && (include_async || matches!(c.origin, QuestionOrigin::Request { .. }))
                    && turn.is_none_or(|turn| {
                        if starting {
                            c.turn != turn
                        } else {
                            c.turn == turn
                        }
                    })
                    && matches!(c.state, QuestionState::Pending | QuestionState::Sending)
            })
            .map(|c| c.key.clone())
            .collect();
        for key in keys {
            chat.questions.update(&key, |c| {
                c.state = if c.state == QuestionState::Sending {
                    QuestionState::Unconfirmed
                } else {
                    QuestionState::Withdrawn
                };
                Ok(())
            })?;
        }
        Ok(())
    }

    pub fn answer_question(
        &mut self,
        chat: &mut ConversationCore,
        key: &str,
        answers: Option<Vec<String>>,
        turn_epoch: u64,
    ) -> Result<()> {
        let card = chat
            .questions
            .cards
            .iter()
            .find(|c| c.key == key)
            .context("This question is no longer available")?
            .clone();
        ensure!(
            card.connection == self.questions.connection && self.owns_question_thread(&card.thread),
            "This question belongs to a Codex connection that has ended"
        );
        // Retry of an already committed frontend command never writes another frame.
        if card.state != QuestionState::Pending {
            ensure!(
                card.reply == answers
                    && matches!(
                        card.state,
                        QuestionState::Sending | QuestionState::Answered | QuestionState::Cancelled
                    ),
                "Codex has already closed this question. The saved reply has not been changed."
            );
            return Ok(());
        }
        if let Some(reply) = &answers {
            card.validate_reply(reply)?;
        }
        chat.questions.update(key, |c| {
            c.reply = answers;
            c.replied_at_unix_ms = Some(crate::now_unix_ms());
            c.state = QuestionState::Sending;
            Ok(())
        })?;
        let saved = chat
            .questions
            .cards
            .iter()
            .find(|c| c.key == key)
            .unwrap()
            .clone();
        chat.record_question_history()?;
        let result = match card.origin {
            QuestionOrigin::Request { request_id, .. } => {
                let answers = saved
                    .questions
                    .iter()
                    .zip(saved.reply.iter().flatten())
                    .map(|(q, a)| (q.id.as_str(), a.as_str()));
                self.process.send(&input_reply(&request_id, answers))
            }
            QuestionOrigin::Mutator => {
                anyhow::bail!("This question belongs to the Mutator, not to Codex")
            }
            QuestionOrigin::AsyncMessage => {
                let active = self
                    .questions
                    .turns
                    .get(&card.thread)
                    .is_some_and(|(_, active)| *active)
                    || self.root_thread_id() == Some(card.thread.as_str()) && self.turn_active;
                self.send_async_question_reply(chat, key, active, turn_epoch)
            }
        };
        if result.is_err() {
            chat.questions.update(key, |c| {
                c.state = QuestionState::Unconfirmed;
                Ok(())
            })?;
        }
        chat.record_question_history()?;
        result
    }

    pub fn take_question_turn_epoch(&mut self) -> Option<u64> {
        self.questions.started_epoch.take()
    }

    fn send_async_question_reply(
        &mut self,
        chat: &mut ConversationCore,
        key: &str,
        steer: bool,
        turn_epoch: u64,
    ) -> Result<()> {
        let card = chat
            .questions
            .cards
            .iter()
            .find(|c| c.key == key)
            .context("The saved question disappeared")?;
        let id = self.next_request_id;
        self.next_request_id = id
            .checked_add(1)
            .context("Codex request sequence is full")?;
        let turn = self
            .questions
            .turns
            .get(&card.thread)
            .map(|(turn, _)| turn.as_str())
            .or(self.turn_id.as_deref());
        let starts_root = !steer && self.root_thread_id() == Some(card.thread.as_str());
        let request = if steer {
            super::requests::turn_steer_request(
                id,
                &card.thread,
                turn.context("Codex has not named the turn for this reply")?,
                &card.reply_text(),
                crate::now_unix_ms(),
            )
        } else {
            // Replies normally inherit the thread settings. Only an explicit
            // standard choice on the imported root needs a turn override.
            let fork = self
                .terminal_fork()
                .filter(|fork| starts_root && fork.explicit_standard);
            super::requests::turn_start_request(
                id,
                &card.thread,
                &card.reply_text(),
                crate::now_unix_ms(),
                self.model,
                fork,
            )
        };
        self.require_account_access()?;
        if starts_root {
            let epoch = turn_epoch
                .checked_add(1)
                .context("Mutator turn sequence is full")?;
            self.questions.started_epoch = Some(epoch);
            self.process.begin_turn(epoch)?;
        }
        if let Err(error) = self.process.send(&request) {
            self.process.abandon_pending_fence();
            return Err(error);
        }
        if starts_root {
            self.turn_active = true;
            self.turn_id = None;
        }
        self.questions.replies.insert(id, (key.to_owned(), steer));
        Ok(())
    }
}

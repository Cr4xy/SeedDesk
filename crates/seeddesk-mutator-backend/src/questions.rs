//! Provider clarification and explicit typed person-action cards.
use crate::question_routing::capitalized;
use crate::ChatStore;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::OpenOptions,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

// Limits below describe agent-generated control cards, not the person's free-text answers.
pub const MAX_QUESTION_TEXT: usize = 4096;
/// The transcript item of the notice that records the person's answer to one
/// question card, followed by the card's key. The conversation reads it back
/// as the person having written into the chat.
pub const QUESTION_REPLY_ITEM_PREFIX: &str = "question-reply-";
// Active control cards are bounded; retired replies remain in the durable transcript.
const MAX_CARDS: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub header: String,
    pub text: String,
    pub options: Vec<QuestionOption>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuestionOrigin {
    Request {
        request_id: Value,
        blocking: bool,
    },
    AsyncMessage,
    /// Host-owned card from `ask_question` with no provider connection: it outlives the asking
    /// process, parks, and restarts, and delivers its answer as a message.
    Mutator,
}

impl QuestionOrigin {
    /// Whether a provider connection carries this card, so that the card
    /// closes when the connection does.
    pub fn provider_owned(&self) -> bool {
        !matches!(self, Self::Mutator)
    }
}

/// The most chats one question passes through on its way up: far more than
/// any chain of chats preparing chats, and what keeps a card bounded.
pub const MAX_QUESTION_ESCALATIONS: usize = 8;
pub const MAX_ESCALATION_REASON: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionEscalation {
    /// The chat that held the question and passed it up.
    pub by: String,
    pub reason: String,
    /// What that chat recommends, one entry per question, empty where it
    /// recommends nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommendations: Vec<String>,
    /// Passed up by the Mutator for that chat — it was archived, deleted, or
    /// did not answer in time — rather than by its agent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub automatic: bool,
}

/// Routing state for Mutator-owned cards (provider cards go straight to the person since they close
/// with the connection): starts at the preparing chat and escalates one level up until answered by
/// a holder or the person at the top.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionRouting {
    /// The chat whose agent is asked now, or none when the person is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
    /// Every chat that passed the question up, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escalations: Vec<QuestionEscalation>,
    /// The chat whose agent answered, when one did rather than the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<String>,
    /// Asked about something `AGENTS.md` leaves to the person alone, such as
    /// approving new VM coverage or anything a press in the Mutator window
    /// answers: a chat holding it may only pass it up, with its recommendation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_person: bool,
    /// Ancestors still to be told that this coordinator child's question went
    /// straight to the person. They receive a notice, never hold the question.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub person_notice_chats: Vec<String>,
    /// Whether the answer, or the cancellation, was handed to the agent that
    /// asked. Kept apart from the answer itself so a host that stops between
    /// the two still hands it over, once.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delivered: bool,
    /// Linked chat (`crate::chat_links`) the asker targeted directly instead of its preparing chat;
    /// if that chat passes it on, routing returns to the asking chat's own preparing-chat chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addressed: Option<String>,
}

impl QuestionRouting {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }

    pub fn with_person(&self) -> bool {
        self.holder.is_none()
    }

    /// Every chat the question was asked of, in order: those that passed it
    /// on, then the one holding it now.
    fn asked(&self) -> impl Iterator<Item = &str> {
        self.escalations
            .iter()
            .map(|e| e.by.as_str())
            .chain(self.holder.as_deref())
    }

    /// The chat that prepared the asking chat, which a routed question is
    /// asked of first, or right after the chat it was addressed to.
    fn parent(&self) -> Option<&str> {
        self.asked().nth(usize::from(self.addressed.is_some()))
    }

    pub fn chat_label(&self, chat: &str) -> &'static str {
        if self.addressed.as_deref() == Some(chat) {
            "the chat it was addressed to"
        } else if self.parent() == Some(chat) {
            "the chat that prepared this one"
        } else {
            "a chat further up"
        }
    }

    pub fn history(&self) -> String {
        let Some(first) = self.asked().next() else {
            return String::new();
        };
        let mut text = format!(
            "Asked of [{}](chat:{first}) first.\n",
            self.chat_label(first)
        );
        for escalation in &self.escalations {
            let label = self.chat_label(&escalation.by);
            if escalation.automatic {
                text.push_str(&format!(
                    "Passed up for [{label}](chat:{}): {}\n",
                    escalation.by, escalation.reason
                ));
            } else {
                text.push_str(&format!(
                    "[{}](chat:{}) passed it up: {}\n",
                    capitalized(label),
                    escalation.by,
                    escalation.reason
                ));
            }
            let recommended = escalation
                .recommendations
                .iter()
                .filter(|r| !r.trim().is_empty())
                .map(String::as_str)
                .collect::<Vec<_>>();
            if !recommended.is_empty() {
                text.push_str(&format!("It recommends: {}\n", recommended.join("; ")));
            }
        }
        if let Some(holder) = &self.holder {
            if !self.escalations.is_empty() {
                text.push_str(&format!(
                    "Now with [{}](chat:{holder}).\n",
                    self.chat_label(holder)
                ));
            }
        } else if self.answered_by.is_none() {
            text.push_str("Now with you.\n");
        }
        text.push('\n');
        text
    }

    fn validate(&self, questions: usize, tool_owned: bool) -> Result<()> {
        ensure!(
            self.escalations.len() <= MAX_QUESTION_ESCALATIONS
                || (tool_owned
                    && self.escalations.len() == MAX_QUESTION_ESCALATIONS + 1
                    && self.holder.is_none()),
            "A question passed through more chats than it can record"
        );
        for chat in self
            .holder
            .iter()
            .chain(self.answered_by.iter())
            .chain(self.addressed.iter())
            .chain(self.escalations.iter().map(|e| &e.by))
            .chain(self.person_notice_chats.iter())
        {
            ensure!(
                crate::is_chat_identity(chat),
                "A question names a chat by something other than its identity"
            );
        }
        ensure!(
            self.person_notice_chats.is_empty() || (self.needs_person && self.holder.is_none()),
            "Only a question sent directly to the person notifies the coordinator tree"
        );
        for escalation in &self.escalations {
            ensure!(
                escalation.reason.len() <= MAX_ESCALATION_REASON
                    && (escalation.recommendations.is_empty()
                        || escalation.recommendations.len() == questions)
                    && escalation
                        .recommendations
                        .iter()
                        .all(|r| r.len() <= MAX_QUESTION_TEXT),
                "A chat's reason or recommendation for passing a question up is too long"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionState {
    Pending,
    Sending,
    Answered,
    Cancelled,
    Withdrawn,
    Disconnected,
    Unconfirmed,
}

impl QuestionState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Pending => "Choose an answer, write your own, or cancel the question.",
            Self::Sending => "Reply saved. Waiting for Codex to acknowledge it.",
            Self::Answered => "Reply saved. Codex closed the question.",
            Self::Cancelled => "Question cancelled.",
            Self::Withdrawn => "Codex closed this question. It can no longer be answered.",
            Self::Disconnected => "Codex disconnected. This question can no longer be answered.",
            Self::Unconfirmed => "Your reply is saved below. Codex did not confirm delivery. It will not be sent again automatically.",
        }
    }
}

/// The label of the one choice a wishlist card offers. Declining is the
/// card's own Decline, which cancels it.
pub const WISHLIST_ACCEPT: &str = "Accept";

/// A card asking the person to let this chat implement one harness
/// wishlist entry, instead of a question in words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WishlistRequest {
    pub entry: String,
    /// The entry's title when the chat asked, for the card and the
    /// transcript; the entry itself may change or go meanwhile.
    pub title: String,
    /// What the chat agreed with the person to build.
    pub plan: String,
    pub requested_unix_ms: u64,
    /// What the person's Accept came to, written before the agent is told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<WishlistOutcome>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WishlistOutcome {
    /// The entry now records this chat as the one implementing it.
    Adopted,
    /// The entry could not be given to this chat, and why: another chat
    /// took it first, or it was deleted.
    Refused { reason: String },
}

impl WishlistRequest {
    pub fn link(&self) -> String {
        format!(
            "[{}]({}{})",
            self.title.replace(['[', ']'], "").replace('\n', " "),
            crate::harness_wishlist::REFERENCE_PREFIX,
            self.entry
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionCard {
    pub key: String,
    pub connection: String,
    pub thread: String,
    pub turn: String,
    pub item: String,
    pub delegated: bool,
    pub origin: QuestionOrigin,
    pub questions: Vec<Question>,
    pub state: QuestionState,
    /// None means cancellation; a saved answer is retained even if delivery is uncertain.
    pub reply: Option<Vec<String>>,
    /// Saved with the reply before delivery. Older cards keep their original
    /// inline history because they have no recorded answer time.
    #[serde(default)]
    pub replied_at_unix_ms: Option<u64>,
    /// Who the question is with. A provider's card is always the person's,
    /// and writes nothing here, so a window of any age reads it as before.
    #[serde(default, skip_serializing_if = "QuestionRouting::is_default")]
    pub routing: QuestionRouting,
    /// Present when the card asks the person to let this chat implement a
    /// wishlist entry. A window that predates it reads the card's one
    /// question and its Accept choice as any other question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wishlist: Option<WishlistRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency_approval: Option<crate::dependency_approvals::Release>,
}

impl QuestionCard {
    /// A question this chat's agent asked with the `ask_question` tool,
    /// waiting for `holder` — the chat that prepared this one — or for the
    /// person when no chat did.
    pub fn asked_with_tool(
        questions: Vec<Question>,
        needs_person: bool,
        holder: Option<String>,
    ) -> Result<Self> {
        let card = Self {
            key: uuid::Uuid::new_v4().simple().to_string(),
            connection: String::new(),
            thread: String::new(),
            turn: String::new(),
            item: String::new(),
            delegated: false,
            origin: QuestionOrigin::Mutator,
            questions,
            state: QuestionState::Pending,
            reply: None,
            replied_at_unix_ms: None,
            routing: QuestionRouting {
                holder,
                needs_person,
                ..QuestionRouting::default()
            },
            wishlist: None,
            dependency_approval: None,
        };
        card.validate()?;
        Ok(card)
    }

    /// Creates a wishlist implementation card routed straight to the person (`entry` and agreed
    /// `plan`), bypassing parent chats because only the person decides what a chat works on.
    pub fn asked_for_wishlist_entry(
        entry: &crate::harness_wishlist::Entry,
        plan: &str,
        requested_unix_ms: u64,
    ) -> Result<Self> {
        let request = WishlistRequest {
            entry: entry.id.clone(),
            title: entry.title.clone(),
            plan: plan.trim().to_owned(),
            requested_unix_ms,
            outcome: None,
        };
        let mut card = Self::asked_with_tool(
            vec![Question {
                id: "wishlist".to_owned(),
                header: "Wishlist entry".to_owned(),
                text: format!(
                    "Let this chat implement the harness wishlist entry \"{}\"?\n\nWhat it will build:\n{}",
                    entry.title, request.plan
                ),
                options: vec![QuestionOption {
                    label: WISHLIST_ACCEPT.to_owned(),
                    description: "Mark the entry as this chat's work, as if the chat had been started from the wishlist.".to_owned(),
                }],
            }],
            true,
            None,
        )?;
        card.wishlist = Some(request);
        card.validate()?;
        Ok(card)
    }

    pub fn waits_for_person(&self) -> bool {
        self.state == QuestionState::Pending && self.routing.with_person()
    }

    pub fn state_label(&self) -> &'static str {
        if self.origin.provider_owned() {
            return self.state.label();
        }
        if let Some(request) = &self.wishlist {
            return match (&self.state, &request.outcome) {
                (QuestionState::Pending, _) => {
                    "Accept or decline it here, or on the entry in Harness wishlist."
                }
                (_, Some(WishlistOutcome::Adopted)) => {
                    "Accepted. The entry is marked as this chat's work, and the agent was told."
                }
                (_, Some(WishlistOutcome::Refused { .. })) => {
                    "Accepted, but the entry could not be given to this chat. The agent was told why."
                }
                (QuestionState::Cancelled, _) => {
                    "Declined. The entry is unchanged, and the agent was told."
                }
                (QuestionState::Answered | QuestionState::Sending, None) => {
                    "Accepted. Recording it on the entry."
                }
                _ => "This request can no longer be answered.",
            };
        }
        match self.state {
            QuestionState::Pending if self.routing.with_person() => self.state.label(),
            QuestionState::Pending if self.routing.addressed.is_some() => {
                "Asked of the chat it was addressed to first. You can still answer it yourself."
            }
            QuestionState::Pending => {
                "Asked of the chat that prepared this one first. You can still answer it yourself."
            }
            QuestionState::Answered if self.routing.answered_by.is_some() => {
                "Answered by an agent. The reply was handed to this chat's agent."
            }
            QuestionState::Answered => "Reply saved and handed to the agent.",
            QuestionState::Cancelled => "Question cancelled. The agent was told.",
            QuestionState::Sending | QuestionState::Unconfirmed => {
                "Reply saved and handed to the agent."
            }
            QuestionState::Withdrawn | QuestionState::Disconnected => {
                "This question can no longer be answered."
            }
        }
    }

    pub fn asked_for_dependency(release: crate::dependency_approvals::Release) -> Result<Self> {
        release.validate()?;
        let mut card = Self::asked_with_tool(vec![Question {
            id: "dependency".into(), header: "Dependency approval".into(), text: release.question(),
            options: vec![QuestionOption { label: crate::dependency_approvals::ACCEPT.into(), description: "Save approval for this exact archive. Later versions need another decision.".into() }],
        }], true, None)?;
        card.dependency_approval = Some(release);
        card.validate()?;
        Ok(card)
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(release) = &self.dependency_approval {
            release.validate()?;
            ensure!(
                self.origin == QuestionOrigin::Mutator
                    && self.routing.needs_person
                    && self.routing.holder.is_none()
                    && self.routing.answered_by.is_none()
                    && self.wishlist.is_none()
                    && self.questions.len() == 1
                    && self.questions[0].text == release.question()
                    && self.questions[0].options.len() == 1
                    && self.questions[0].options[0].label == crate::dependency_approvals::ACCEPT,
                "A dependency decision must show the exact material and go only to the person"
            );
        }
        ensure!(
            !self.questions.is_empty() && self.questions.len() <= 8,
            "Codex questions must contain between one and eight questions"
        );
        if let Some(request) = &self.wishlist {
            ensure!(
                !self.origin.provider_owned()
                    && self.questions.len() == 1
                    && self.routing.needs_person
                    && crate::is_chat_identity(&request.entry)
                    && !request.title.trim().is_empty()
                    && request.title.len() <= crate::harness_wishlist::MAX_TITLE_BYTES
                    && !request.plan.trim().is_empty()
                    && request.plan.len() <= crate::harness_wishlist::MAX_PLAN_BYTES
                    && request.requested_unix_ms > 0
                    && request
                        .outcome
                        .as_ref()
                        .is_none_or(|outcome| match outcome {
                            WishlistOutcome::Adopted => true,
                            WishlistOutcome::Refused { reason } =>
                                reason.len() <= MAX_QUESTION_TEXT,
                        }),
                "A wishlist card is incomplete or too long"
            );
        }
        ensure!(
            !self.key.is_empty() && self.key.len() <= 512,
            "Codex question identity is missing or too long"
        );
        if self.origin.provider_owned() {
            ensure!(
                [&self.thread, &self.turn, &self.item, &self.connection]
                    .iter()
                    .all(|s| !s.is_empty() && s.len() <= 512),
                "Codex question identity is missing or too long"
            );
            ensure!(
                self.routing == QuestionRouting::default(),
                "A provider's question is always the person's to answer"
            );
        }
        self.routing
            .validate(self.questions.len(), !self.origin.provider_owned())?;
        let mut ids = std::collections::BTreeSet::new();
        for q in &self.questions {
            ensure!(
                !q.id.is_empty() && q.id.len() <= 512 && ids.insert(&q.id),
                "Codex question identities must be unique"
            );
            ensure!(
                !q.text.trim().is_empty()
                    && q.text.len() <= MAX_QUESTION_TEXT
                    && q.header.len() <= 256,
                "Codex question text is empty or too long"
            );
            ensure!(
                q.options.len() <= 8
                    && q.options.iter().all(|o| !o.label.trim().is_empty()
                        && o.label.len() <= 512
                        && o.description.len() <= 1024),
                "Codex question choices exceed the supported size"
            );
        }
        if let Some(reply) = &self.reply {
            self.validate_reply(reply)?;
        }
        Ok(())
    }

    pub fn validate_reply(&self, reply: &[String]) -> Result<()> {
        if self.dependency_approval.is_some() {
            ensure!(
                reply == [crate::dependency_approvals::ACCEPT],
                "Use the exact approval choice or decline this dependency card"
            );
            return Ok(());
        }
        if self.wishlist.is_some() {
            ensure!(
                reply == [WISHLIST_ACCEPT],
                "Accept or decline this card; it takes no written answer."
            );
            return Ok(());
        }
        ensure!(
            reply.len() == self.questions.len() && reply.iter().all(|a| !a.trim().is_empty()),
            "Answer every question before sending, or cancel the question."
        );
        Ok(())
    }

    pub fn reply_text(&self) -> String {
        if let Some(release) = &self.dependency_approval {
            return if self.reply.is_some() {
                format!(
                    "You approved {} {} under {}. The durable receipt names archive SHA-256 {}.\n",
                    release.name, release.version, release.criteria, release.checksum
                )
            } else {
                format!(
                    "You declined dependency approval for {} {}. No receipt was created.\n",
                    release.name, release.version
                )
            };
        }
        if let Some(request) = &self.wishlist {
            return match &self.reply {
                Some(_) => format!(
                    "You accepted: this chat implements the wishlist entry {}.\n",
                    request.link()
                ),
                None => format!(
                    "You declined to let this chat implement the wishlist entry {}.\n",
                    request.link()
                ),
            };
        }
        let mut text = match &self.routing.answered_by {
            Some(chat) => format!(
                "[{}](chat:{chat}) answered the agent's questions:\n",
                capitalized(self.routing.chat_label(chat))
            ),
            None => String::from("Reply to the agent's questions:\n"),
        };
        for (i, q) in self.questions.iter().enumerate() {
            text.push_str(&format!(
                "\n{}\n{}\n",
                q.text,
                self.reply
                    .as_ref()
                    .map_or("[Cancelled by the user]", |a| a[i].as_str())
            ));
        }
        text
    }
}

#[derive(Debug, Default)]
pub struct QuestionBook {
    pub cards: Vec<QuestionCard>,
    store: Option<(ChatStore, String)>,
    changed: Vec<QuestionCard>,
}

impl QuestionBook {
    pub fn open(store: &ChatStore, identity: &str) -> Result<Self> {
        let path = store.directory.join(format!("{identity}.questions"));
        let mut book = Self {
            cards: Vec::new(),
            changed: Vec::new(),
            store: Some((store.clone(), identity.to_owned())),
        };
        match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => {
                let metadata = file.metadata()?;
                ensure!(
                    metadata.is_file()
                        && metadata.uid() == unsafe { libc::geteuid() }
                        && metadata.nlink() == 1,
                    "The saved questions are not a private regular file owned by this user"
                );
                let bytes = crate::read_content_bytes(file)?;
                ensure!(
                    bytes.len() as u64 == metadata.len(),
                    "The saved questions changed while read"
                );
                book.cards =
                    serde_json::from_slice(&bytes).context("read saved Codex questions")?;
                ensure!(
                    book.cards.len() <= MAX_CARDS,
                    "Too many saved Codex questions"
                );
                for card in &book.cards {
                    card.validate()?;
                }
                // A new host cannot reconnect to a dead app-server's stdio requests.
                // Never replay a response under a new connection's numeric ID.
                book.disconnect(None)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("open saved Codex questions"),
        }
        book.changed = book.cards.clone();
        Ok(book)
    }

    fn commit(&mut self, cards: Vec<QuestionCard>) -> Result<()> {
        for card in &cards {
            card.validate()?;
        }
        let bytes = crate::encode_content_json(&cards)?;
        if let Some((store, identity)) = &self.store {
            store.replace_sidecar(
                &store.directory.join(format!("{identity}.questions")),
                &bytes,
            )?;
            store.ensure_sidecars_durable()?;
        }
        for card in &cards {
            if !self.cards.contains(card) {
                self.changed.retain(|c| c.key != card.key);
                self.changed.push(card.clone());
            }
        }
        self.cards = cards;
        Ok(())
    }

    pub fn insert(&mut self, card: QuestionCard) -> Result<()> {
        card.validate()?;
        if let Some(existing) = self.cards.iter().find(|c| {
            c.connection == card.connection
                && match (&c.origin, &card.origin) {
                    (
                        QuestionOrigin::Request {
                            request_id: first, ..
                        },
                        QuestionOrigin::Request {
                            request_id: second, ..
                        },
                    ) => first == second,
                    (QuestionOrigin::AsyncMessage, QuestionOrigin::AsyncMessage) => {
                        c.thread == card.thread && c.item == card.item && c.turn == card.turn
                    }
                    _ => false,
                }
        }) {
            ensure!(
                existing.thread == card.thread
                    && existing.turn == card.turn
                    && existing.item == card.item
                    && existing.origin == card.origin
                    && existing.questions == card.questions,
                "Codex reused a question identity with different details"
            );
            return Ok(());
        }
        let mut cards = self.cards.clone();
        cards.push(card);
        while cards.len() > MAX_CARDS {
            let old = cards
                .iter()
                .position(|c| {
                    !matches!(c.state, QuestionState::Pending | QuestionState::Sending)
                        && c.routing.person_notice_chats.is_empty()
                })
                .context("Please finish an earlier question before opening another")?;
            cards.remove(old);
        }
        self.commit(cards)
    }

    pub fn update(
        &mut self,
        key: &str,
        update: impl FnOnce(&mut QuestionCard) -> Result<()>,
    ) -> Result<()> {
        let mut cards = self.cards.clone();
        update(
            cards
                .iter_mut()
                .find(|c| c.key == key)
                .context("This question is no longer available")?,
        )?;
        self.commit(cards)
    }

    /// Close the cards a provider connection carried, `connection` or every
    /// one. A card the Mutator owns has no connection and stays open.
    pub fn disconnect(&mut self, connection: Option<&str>) -> Result<()> {
        let mut cards = self.cards.clone();
        for c in &mut cards {
            if !c.origin.provider_owned()
                || connection.is_some_and(|connection| c.connection != connection)
            {
                continue;
            }
            c.state = match c.state {
                QuestionState::Pending => QuestionState::Disconnected,
                QuestionState::Sending => QuestionState::Unconfirmed,
                ref state => state.clone(),
            };
        }
        if cards != self.cards {
            self.commit(cards)?;
        }
        Ok(())
    }

    pub fn blocks_watchdog(&self) -> bool {
        self.cards.iter().any(|c| {
            matches!(c.state, QuestionState::Pending | QuestionState::Sending)
                && matches!(c.origin, QuestionOrigin::Request { .. })
        })
    }
}

impl crate::ConversationCore {
    pub fn record_question_history(&mut self) -> Result<()> {
        while let Some(card) = self.questions.changed.first().cloned() {
            if let Some(request) = &card.wishlist {
                let mut text = format!(
                    "The agent asks to implement the wishlist entry {}\n\nWhat it will build:\n{}\n\n",
                    request.link(),
                    request.plan
                );
                if let Some(WishlistOutcome::Refused { reason }) = &request.outcome {
                    text.push_str(&format!("{reason}\n\n"));
                }
                text.push_str(card.state_label());
                self.upsert_system_notice(format!("question-{}", card.key), text);
                if let Some(at_unix_ms) = card.replied_at_unix_ms {
                    self.apply_and_record(crate::TranscriptRecord::Notice {
                        item: format!("{QUESTION_REPLY_ITEM_PREFIX}{}", card.key),
                        text: card.reply_text(),
                        at_unix_ms: Some(at_unix_ms),
                    });
                }
                ensure!(
                    self.transcript_durability_problem().is_none(),
                    "The question history could not be saved"
                );
                self.questions.changed.remove(0);
                continue;
            }
            let mut text = format!(
                "{} questions\n\n",
                if !card.origin.provider_owned() {
                    "Agent"
                } else if card.delegated {
                    "Delegated agent"
                } else {
                    "Codex"
                }
            );
            for (i, question) in card.questions.iter().enumerate() {
                text.push_str(&question.text);
                for option in &question.options {
                    text.push_str(&format!("\n- {}: {}", option.label, option.description));
                }
                if card.replied_at_unix_ms.is_none() {
                    if let Some(answers) = &card.reply {
                        text.push_str(&format!("\n\nYour reply: {}", answers[i]));
                    }
                }
                text.push_str("\n\n");
            }
            text.push_str(&card.routing.history());
            text.push_str(card.state_label());
            self.upsert_system_notice(format!("question-{}", card.key), text);
            // A reply belongs where the person submitted it, after any work
            // that continued while the question was open. Its own identity
            // keeps acknowledgement and recovery from moving or duplicating it.
            if let Some(at_unix_ms) = card.replied_at_unix_ms {
                self.apply_and_record(crate::TranscriptRecord::Notice {
                    item: format!("{QUESTION_REPLY_ITEM_PREFIX}{}", card.key),
                    text: format!("{}\n{}", card.reply_text(), card.state_label()),
                    at_unix_ms: Some(at_unix_ms),
                });
            }
            ensure!(
                self.transcript_durability_problem().is_none(),
                "The question history could not be saved"
            );
            self.questions.changed.remove(0);
        }
        Ok(())
    }
}

/// Formats a card for panel display with each escalating chat's recommendations added as choices,
/// returning `(card, chat_notes, newest_recommended_choice_per_question)`.
pub fn displayed_question_card(
    mut card: QuestionCard,
) -> (QuestionCard, Vec<String>, Vec<Option<usize>>) {
    let routing = card.routing.clone();
    let notes = routing
        .escalations
        .iter()
        .map(|escalation| {
            let label = routing.chat_label(&escalation.by);
            if escalation.automatic {
                format!("Passed up for {label}: {}", escalation.reason)
            } else {
                format!(
                    "{} passed it up: {}",
                    crate::question_routing::capitalized(label),
                    escalation.reason
                )
            }
        })
        .collect();
    let mut recommended = vec![None; card.questions.len()];
    for (page, question) in card.questions.iter_mut().enumerate() {
        for escalation in &routing.escalations {
            let label = routing.chat_label(&escalation.by);
            if let Some(text) = escalation
                .recommendations
                .get(page)
                .filter(|text| !text.trim().is_empty())
            {
                question.options.push(QuestionOption {
                    label: text.clone(),
                    description: format!("Recommended by {label}"),
                });
                recommended[page] = Some(question.options.len() - 1);
            }
        }
    }
    (card, notes, recommended)
}

/// Saved definitions include recommendations appended for display. Validate
/// their bounded source and require the displayed suffix to match that source.
pub fn validate_recovered_question_card(saved: &QuestionCard) -> Result<()> {
    let mut base = saved.clone();
    for (page, question) in base.questions.iter_mut().enumerate() {
        let appended = base
            .routing
            .escalations
            .iter()
            .filter(|entry| {
                entry
                    .recommendations
                    .get(page)
                    .is_some_and(|words| !words.trim().is_empty())
            })
            .count();
        ensure!(
            question.options.len() >= appended,
            "recovered recommendations are incomplete"
        );
        question.options.truncate(question.options.len() - appended);
    }
    base.validate()?;
    ensure!(
        displayed_question_card(base).0.questions == saved.questions,
        "recovered choices disagree with their question definition"
    );
    Ok(())
}

#[cfg(test)]
mod boundary_tests {
    use super::*;
    fn legacy_card(passes: usize, holder: Option<String>) -> QuestionCard {
        let mut card = QuestionCard::asked_with_tool(
            vec![Question {
                id: "choice".into(),
                header: "Choice".into(),
                text: "Keep it?".into(),
                options: vec![],
            }],
            false,
            holder,
        )
        .unwrap();
        card.routing.escalations = (1..=passes)
            .map(|n| QuestionEscalation {
                by: format!("{n:032x}"),
                reason: format!("reason {n}"),
                recommendations: vec![format!("recommendation {n}")],
                automatic: n % 2 == 0,
            })
            .collect();
        card
    }
    #[test]
    fn legacy_terminal_histories_reopen_verbatim_and_invalid_writes_change_nothing() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        let identity = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let path = store.directory.join(format!("{identity}.questions"));
        for state in [
            QuestionState::Pending,
            QuestionState::Answered,
            QuestionState::Cancelled,
        ] {
            let mut card = legacy_card(9, None);
            card.state = state;
            card.reply = Some(vec!["kept reply".into()]);
            card.replied_at_unix_ms = Some(10);
            let bytes = crate::encode_content_json(&vec![card.clone()]).unwrap();
            store.replace_sidecar(&path, &bytes).unwrap();
            let mut book = QuestionBook::open(&store, identity).unwrap();
            assert_eq!(book.cards, [card.clone()]);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            let before_changed = book.changed.clone();
            for invalid in [
                legacy_card(10, None),
                legacy_card(9, Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into())),
            ] {
                assert!(book
                    .update(&card.key, |candidate| {
                        *candidate = invalid;
                        Ok(())
                    })
                    .is_err());
                assert_eq!(book.cards, [card.clone()]);
                assert_eq!(book.changed, before_changed);
                assert_eq!(std::fs::read(&path).unwrap(), bytes);
            }
            book.update(&card.key, |_| Ok(())).unwrap();
            assert_eq!(QuestionBook::open(&store, identity).unwrap().cards, [card]);
        }
        let card = legacy_card(8, Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into()));
        let bytes = crate::encode_content_json(&vec![card.clone()]).unwrap();
        store.replace_sidecar(&path, &bytes).unwrap();
        assert_eq!(QuestionBook::open(&store, identity).unwrap().cards, [card]);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}

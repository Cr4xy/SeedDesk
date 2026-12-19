//! Host-side inter-chat question routing: agent tool calls, window snapshot holds, agent delivery,
//! and forwarding unanswerable held questions.

use super::{newly_failing, ChatHostRuntime};
use crate::chat_links::{link_between, message_sender_link, ChatLink, UNLINKED};
use crate::host::wake::{DeliveryDeferral, WakeCause};
use crate::landing_wait::StoredChatFacts;
use crate::question_routing::{
    answer_item, answer_text, chat_message_item, chat_message_text, held_question_item,
    held_question_reminder_item, held_question_reminder_text, held_question_text, introduction,
    next_holder, person_notice_chats, person_notice_item, person_notice_text, wishlist_answer_text,
    ChildMessageOutcome, HeldQuestionOffer, HeldQuestionResponse, HeldQuestionRest,
    HeldQuestionState, ParentMessage, QuestionRoutingHold, QuestionRoutingRecord,
    QuestionRoutingUpdate, QuestionToolCall, QUESTION_REST_SETTLES_AFTER,
};
use crate::questions::{QuestionCard, QuestionEscalation, QuestionOrigin, QuestionState};
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use crate::ChatStatus;
use crate::{
    bounded_chat_control_text, diagnostic_line, HostCommand, HostCommandReply, HostCommandRequest,
    TranscriptRecord, MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::json;

/// The most calls one tick answers; the queue holds no more.
const CALLS_PER_TICK: usize = 4;

/// Max resume size (32 KiB) when joining piled-up routed messages; messages beyond this wait for a
/// later turn so handovers stay bounded.
const MAX_JOINED_RESUME_BYTES: usize = 32 * 1024;

impl ChatHostRuntime {
    pub fn own_identity(&self) -> String {
        self.host.session.workspace.identity.clone()
    }

    pub(in crate::host::runtime) fn save_question_routing(
        &mut self,
        record: QuestionRoutingRecord,
    ) -> Result<()> {
        let identity = self.own_identity();
        self.host
            .session
            .ownership
            .store
            .write_question_routing(&identity, &record)?;
        self.question_routing = record;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    pub(in crate::host::runtime) fn note(&mut self, text: String) {
        self.core.apply_and_record(TranscriptRecord::System {
            text,
            at_unix_ms: None,
        });
        self.revision = self.revision.wrapping_add(1).max(1);
    }

    /// Answer every question tool call the running turn made. A call made
    /// while the transcript waits to recover is refused, because the cards
    /// and notes it would write are that transcript's.
    pub(in crate::host::runtime) fn poll_question_tools(&mut self) {
        self.poll_fleet_observation();
        let Some(tools) = self
            .host
            .session
            .build_broker
            .vm_gateway()
            .question_tools
            .clone()
        else {
            return;
        };
        for _ in 0..CALLS_PER_TICK {
            let Some(request) = tools.take() else {
                break;
            };
            if matches!(
                request.call,
                QuestionToolCall::Coordinator {
                    call: crate::coordinator_tools::CoordinatorToolCall::FleetStatus(_)
                }
            ) && !self.transcript_durability_frozen
            {
                let reply = request.reply.clone();
                if let Err(error) = self.start_fleet_observation(request) {
                    let _ = reply.try_send(VmPortalReply::new(
                        VmPortalOutcome::Refused,
                        format!("Fleet observation could not start: {error:#}"),
                        json!({"tool":"fleet_status"}),
                    ));
                }
                continue;
            }
            if matches!(request.call, QuestionToolCall::SubmitAcceptedWork)
                && !self.transcript_durability_frozen
            {
                self.answer_keep_going_submission(request);
                continue;
            }
            let tool = request.call.tool();
            let reply = if self.transcript_durability_frozen {
                Err(anyhow::anyhow!(
                    "this chat's transcript is waiting to recover"
                ))
            } else {
                self.answer_question_tool(&request.call)
            };
            let reply = reply.unwrap_or_else(|error| {
                VmPortalReply::new(
                    VmPortalOutcome::Refused,
                    bounded_chat_control_text(
                        &format!("Nothing was recorded: {error:#}"),
                        MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
                    ),
                    json!({"tool": tool}),
                )
            });
            let _ = request.reply.try_send(reply);
        }
    }

    fn answer_question_tool(&mut self, call: &QuestionToolCall) -> Result<VmPortalReply> {
        let own_identity = self.own_identity();
        let own_roles =
            crate::coordination::tool_roles(&self.host.session.ownership.store, &own_identity);
        if let Some(role) = own_roles.quarantine {
            let allowed = matches!(
                (role, call),
                (
                    crate::coordinator_tools::QuarantineToolRole::Active,
                    QuestionToolCall::MarkDone { .. }
                )
            );
            if !allowed {
                bail!(role.refusal());
            }
        }
        call.validate()?;
        ensure!(
            self.requesting_turn_is_running(),
            "the turn that made the call is no longer running"
        );
        let identity = self.own_identity();
        let store = self.host.session.ownership.store.clone();
        match call {
            QuestionToolCall::Ask {
                questions,
                needs_person,
                to,
            } => {
                // A question only the person may decide goes straight to them
                // in a coordinator tree, whatever chat it names, and the
                // coordinators above are told of it.
                let direct = *needs_person && store.read_child_setting(&identity)?.is_some();
                let ancestors = if direct {
                    person_notice_chats(&store, &identity)?
                } else {
                    Vec::new()
                };
                let parent = if direct {
                    None
                } else {
                    store.read_chat_spawned_by(&identity)
                };
                // Addressing the chat that prepared this one is asking the
                // way every question is asked.
                let addressed = if direct {
                    None
                } else {
                    to.clone().filter(|to| Some(to) != parent.as_ref())
                };
                if let Some(to) = &addressed {
                    if let Some(reason) = crate::coordination::quarantine_refusal(&store, to) {
                        bail!(reason);
                    }
                    link_between(&store, &identity, to).context(UNLINKED)?;
                    let facts = StoredChatFacts::read(&store, to);
                    ensure!(facts.present, "that chat no longer exists");
                    ensure!(!facts.archived, "that chat is archived");
                }
                let holder = addressed.clone().or_else(|| parent.clone());
                let mut card = QuestionCard::asked_with_tool(
                    questions.clone(),
                    *needs_person,
                    holder.clone(),
                )?;
                card.routing.addressed.clone_from(&addressed);
                card.routing.person_notice_chats = ancestors;
                let key = card.key.clone();
                self.core.questions.insert(card)?;
                self.core.record_question_history()?;
                self.revision = self.revision.wrapping_add(1).max(1);
                let asked = match (&addressed, &parent) {
                    (Some(to), Some(parent)) => format!(
                        "It goes to the chat you addressed ({to}), which answers it or passes it \
                         on; passed on, it goes to the chat that prepared this one ({parent}), \
                         then up from there. The person is asked only when no chat can answer, \
                         and may answer at any time."
                    ),
                    (Some(to), None) => format!(
                        "It goes to the chat you addressed ({to}), which answers it or passes it \
                         on to the person. The person may answer it at any time."
                    ),
                    (None, Some(parent)) => format!(
                        "It goes to the chat that prepared this one ({parent}) first, which \
                         answers it or passes it up; the person is asked only when no chat \
                         above can answer, and may answer at any time."
                    ),
                    (None, None) => "It goes to the person.".to_owned(),
                };
                Ok(VmPortalReply::new(
                    VmPortalOutcome::Ok,
                    format!(
                        "Your question is recorded. {asked} The answer reaches you as a message \
                         from the Mutator, starting a turn if none runs. Keep working on \
                         whatever does not depend on it, park, or end your turn."
                    ),
                    json!({"tool": call.tool(), "question": key, "asked": holder}),
                ))
            }
            QuestionToolCall::Answer {
                chat,
                question,
                answers,
            } => {
                let mut record = self.question_routing.clone();
                record.respond(
                    chat,
                    question,
                    HeldQuestionResponse::Answered {
                        answers: answers.clone(),
                    },
                )?;
                self.save_question_routing(record)?;
                self.note(format!(
                    "Answered the question [another chat](chat:{chat}) asked:\n{}",
                    answers.join("\n")
                ));
                Ok(VmPortalReply::new(
                    VmPortalOutcome::Ok,
                    "Your answer is on its way to the chat that asked, which is told it is an \
                     agent's answer.",
                    json!({"tool": call.tool(), "chat": chat, "question": question}),
                ))
            }
            QuestionToolCall::Escalate {
                chat,
                question,
                reason,
                recommendations,
            } => {
                let mut record = self.question_routing.clone();
                record.respond(
                    chat,
                    question,
                    HeldQuestionResponse::PassedUp {
                        reason: reason.clone(),
                        recommendations: recommendations.clone(),
                    },
                )?;
                self.save_question_routing(record)?;
                let up = self.where_a_held_question_goes(&store, chat, question);
                self.note(format!(
                    "Passed the question [another chat](chat:{chat}) asked on to {up}: {reason}"
                ));
                Ok(VmPortalReply::new(
                    VmPortalOutcome::Ok,
                    format!("The question goes on to {up}, with your reason and recommendation."),
                    json!({"tool": call.tool(), "chat": chat, "question": question}),
                ))
            }
            QuestionToolCall::MessageChat {
                chat,
                text,
                options,
            } => self.message_chat_with_options(chat, text, options),
            QuestionToolCall::ImplementWishlistEntry { .. }
                if !crate::maintainer_mode(&store.shared_state_directory) =>
            {
                bail!(crate::coordinator_tools::unoffered_tool_refusal(
                    call.tool()
                ))
            }
            QuestionToolCall::ImplementWishlistEntry { entry, plan } => {
                // Asking again for an entry whose card still waits is the same
                // request: a resumed turn must not raise a second card.
                if let Some(waiting) = self.core.questions.cards.iter().find(|card| {
                    card.state == QuestionState::Pending
                        && card
                            .wishlist
                            .as_ref()
                            .is_some_and(|request| request.entry == *entry)
                }) {
                    return Ok(VmPortalReply::new(
                        VmPortalOutcome::Ok,
                        "Your request to implement this entry already waits for the person. \
                         Carry on with the work they asked for; their answer reaches you as a \
                         message from the Mutator.",
                        json!({"tool": call.tool(), "question": waiting.key, "entry": entry}),
                    ));
                }
                let wishlist =
                    crate::harness_wishlist::WishlistStore::open(&store.shared_state_directory)?;
                let found = wishlist.implementable(entry, &identity)?;
                let card =
                    QuestionCard::asked_for_wishlist_entry(&found, plan, crate::now_unix_ms())?;
                let key = card.key.clone();
                self.core.questions.insert(card)?;
                self.core.record_question_history()?;
                self.revision = self.revision.wrapping_add(1).max(1);
                Ok(VmPortalReply::new(
                    VmPortalOutcome::Ok,
                    "The person is asked on a card in this chat and on the entry in Harness \
                     wishlist. Carry on with the work they asked for meanwhile. Their answer \
                     reaches you as a message from the Mutator, starting a turn if none runs; \
                     once accepted, that message hands you the entry the way a chat started \
                     from the wishlist receives it.",
                    json!({"tool": call.tool(), "question": key, "entry": entry}),
                ))
            }
            QuestionToolCall::MarkDone { done } => self.mark_done(*done),
            QuestionToolCall::LeaveKeepGoing { reason } => self.leave_keep_going(reason),
            QuestionToolCall::SubmitAcceptedWork => {
                bail!("this chat's transcript is waiting to recover")
            }
            QuestionToolCall::Coordinator { call } => self.answer_coordinator_tool(call),
        }
    }

    /// Describes where a held question forwards (asker's path if addressed here, else one level
    /// up); [`next_holder`] on the asker's host decides it, this only formats it.
    fn where_a_held_question_goes(
        &self,
        store: &crate::ChatStore,
        asker: &str,
        key: &str,
    ) -> &'static str {
        let own = self.own_identity();
        let asker_parent = store.read_chat_spawned_by(asker);
        let held = self
            .question_routing
            .held
            .iter()
            .find(|held| held.offer.chat == asker && held.offer.key == key);
        if held.is_some_and(|held| {
            held.offer.escalations.len().saturating_add(1)
                >= crate::questions::MAX_QUESTION_ESCALATIONS
        }) {
            return "the person";
        }
        let addressed = asker_parent.as_deref() != Some(own.as_str())
            && held.is_some_and(|held| held.offer.escalations.is_empty());
        let next = if addressed {
            asker_parent
        } else {
            store.read_chat_spawned_by(&own)
        };
        match next {
            Some(next)
                if next == own
                    || next == asker
                    || held.is_some_and(|held| {
                        held.offer.escalations.iter().any(|pass| pass.by == next)
                    }) =>
            {
                "the person"
            }
            Some(_) if addressed => "the chat that prepared the asking chat",
            Some(_) => "the chat that prepared this one",
            None => "the person",
        }
    }

    /// Write `text` to the chat `chat`, which has to be linked with this
    /// one: the one delivery path of `message_chat`, which a coordinator's
    /// message to all of its children takes for each child too.
    pub(in crate::host::runtime) fn message_chat_with_options(
        &mut self,
        chat: &str,
        text: &str,
        options: &crate::question_routing::MessageOptions,
    ) -> Result<VmPortalReply> {
        let identity = self.own_identity();
        let store = self.host.session.ownership.store.clone();
        if let Some(reason) = crate::coordination::quarantine_refusal(&store, &identity)
            .or_else(|| crate::coordination::quarantine_refusal(&store, chat))
        {
            bail!(reason);
        }
        let link = link_between(&store, &identity, chat).context(UNLINKED)?;
        let facts = StoredChatFacts::read(&store, chat);
        ensure!(facts.present, "that chat no longer exists");
        ensure!(!facts.archived, "that chat is archived");
        let held = !crate::open_chat_log(&store.log_path(chat))?
            .is_some_and(|log| log.has_agent_input_ever);
        // Record the child follow-up before writing the message so the coordinator's wait already
        // counts it.
        self.record_child_follow_up(chat, options.delivery)?;
        let mut record = self.question_routing.clone();
        let id = record.write_to_chat_with_options(chat, text, options)?;
        self.save_question_routing(record)?;
        if let Some(turn) = self.live_turn_key() {
            if let Some(item) = self
                .suspension
                .mid_turn_chat_message_item(turn, chat)
                .map(str::to_owned)
            {
                if !self.runner_has_pending_item(&item) {
                    self.suspension.clear_mid_turn_chat_message(chat);
                }
            }
        }
        self.note(format!("Wrote to [{}](chat:{chat}):\n{text}", link.label()));
        Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            if held {
                "Your message is held. It will reach that chat's agent when the person \
                 opens it, after the opening and labelled as a message from this chat. \
                 Holding it starts no agent."
            } else if options.delivery == crate::question_routing::MessageDelivery::Informational {
                "Your update is recorded. It waits durably for that chat's next useful turn; it does not end a wait or start a provider."
            } else {
                "Your message is on its way. It reaches that chat's agent as a message from \
                 the Mutator, labelled as yours, starting a turn if none runs."
            },
            json!({"tool": crate::question_routing::MESSAGE_CHAT_TOOL, "chat": chat, "message": id}),
        ))
    }

    /// Consumes items from a window's snapshot side-channel; unaccepted items are re-offered on
    /// every snapshot until this host's snapshot shows them taken.
    pub(in crate::host::runtime) fn receive_question_routing(
        &mut self,
        hold: &QuestionRoutingHold,
    ) {
        if let Err(error) = self.take_question_routing(hold) {
            let _ = diagnostic_line(format!(
                "mutator_question_routing_refused chat={} reason={}\n",
                self.own_identity(),
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
    }

    fn take_question_routing(&mut self, hold: &QuestionRoutingHold) -> Result<()> {
        hold.validate()?;
        let identity = self.own_identity();
        let store = self.host.session.ownership.store.clone();
        if crate::coordination::quarantine_refusal(&store, &identity).is_some() {
            return Ok(());
        }
        let mut record = self.question_routing.clone();
        for notice in &hold.person_notices {
            if !record.received.contains(&notice.key)
                && !record
                    .person_notices
                    .iter()
                    .any(|known| known.key == notice.key)
            {
                record.person_notices.push(notice.clone());
            }
        }
        for offer in &hold.held {
            if let Err(error) = record.hold(offer) {
                let _ = diagnostic_line(format!(
                    "mutator_question_routing_hold_refused chat={identity} asked={} reason={}\n",
                    offer.chat,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
        let mut settled_notes = Vec::new();
        for settled in &hold.settled {
            let was_waiting = record.held.iter().any(|held| {
                held.offer.chat == settled.chat
                    && held.offer.key == settled.key
                    && held.state == HeldQuestionState::Waiting
                    && held.told
            });
            if record.settle(&settled.chat, &settled.key, &settled.outcome) && was_waiting {
                settled_notes.push(format!(
                    "The question [another chat](chat:{}) asked no longer waits for this chat: {}",
                    settled.chat, settled.outcome
                ));
            }
        }
        for outcome in &hold.child_message_outcomes {
            let Some(index) = record.outgoing.iter().position(|message| match outcome {
                ChildMessageOutcome::Taken { id } | ChildMessageOutcome::Refused { id, .. } => {
                    &message.id == id
                }
            }) else {
                continue;
            };
            let message = record.outgoing.remove(index);
            let text = match outcome {
                ChildMessageOutcome::Taken { .. } if message.options.delivery == crate::question_routing::MessageDelivery::Informational => format!(
                    "The update to [another chat](chat:{}) was queued for its next useful turn:\n{}",
                    message.chat, message.text
                ),
                ChildMessageOutcome::Taken { .. } => format!(
                    "The message to [another chat](chat:{}) was delivered:\n{}",
                    message.chat, message.text
                ),
                ChildMessageOutcome::Refused { reason, .. } => format!(
                    "The message to [another chat](chat:{}) was not delivered: {reason}\n{}",
                    message.chat, message.text
                ),
            };
            // Record the outcome before retiring the writer's durable copy.
            // A crash replays the same notice, rather than losing or repeating it.
            ensure!(
                self.core.apply_and_record(TranscriptRecord::Notice {
                    item: format!("child-message-outcome:{}", message.id),
                    text,
                    at_unix_ms: None,
                }),
                "record what became of the message to the other chat"
            );
        }
        if record != self.question_routing {
            self.save_question_routing(record)?;
        }
        for note in settled_notes {
            self.note(note);
        }
        for update in &hold.updates {
            self.apply_question_update(update, &identity, &store)?;
        }
        // A message from another chat is remembered only once the agent was
        // handed it; until then the window keeps handing it over.
        self.pending_parent_messages = hold
            .parent_messages
            .iter()
            .filter(|message| {
                !self.question_routing.received.contains(&message.id)
                    && !self.question_routing.queued_updates.contains(&message.id)
            })
            .cloned()
            .collect();
        self.suspension
            .retain_promoted_coordinator_messages(&self.pending_parent_messages);
        if !self.pending_parent_messages.is_empty() {
            crate::events::notify();
        }
        Ok(())
    }

    fn apply_question_update(
        &mut self,
        update: &QuestionRoutingUpdate,
        identity: &str,
        store: &crate::ChatStore,
    ) -> Result<()> {
        let (key, by) = match update {
            QuestionRoutingUpdate::Answered { key, by, .. }
            | QuestionRoutingUpdate::PassedUp { key, by, .. }
            | QuestionRoutingUpdate::PersonNoticeTaken { key, by } => (key, by),
        };
        let Some(card) = self
            .core
            .questions
            .cards
            .iter()
            .find(|card| &card.key == key)
            .cloned()
        else {
            return Ok(());
        };
        if matches!(update, QuestionRoutingUpdate::PersonNoticeTaken { .. }) {
            if card.origin == QuestionOrigin::Mutator
                && card.routing.person_notice_chats.contains(by)
            {
                self.core.questions.update(key, |card| {
                    card.routing.person_notice_chats.retain(|chat| chat != by);
                    Ok(())
                })?;
                self.core.record_question_history()?;
                self.revision = self.revision.wrapping_add(1).max(1);
            }
            return Ok(());
        }
        // Only the chat holding an open question decides it; anything else
        // is a window handing over again what was already taken.
        if card.origin != QuestionOrigin::Mutator
            || card.state != QuestionState::Pending
            || card.routing.holder.as_deref() != Some(by.as_str())
        {
            return Ok(());
        }
        match update {
            QuestionRoutingUpdate::PersonNoticeTaken { .. } => unreachable!(),
            QuestionRoutingUpdate::Answered { answers, .. } => {
                if card.routing.needs_person || card.validate_reply(answers).is_err() {
                    return Ok(());
                }
                self.core.questions.update(key, |card| {
                    card.reply = Some(answers.clone());
                    card.replied_at_unix_ms = Some(crate::now_unix_ms());
                    card.routing.answered_by = Some(by.clone());
                    card.state = QuestionState::Answered;
                    Ok(())
                })?;
            }
            QuestionRoutingUpdate::PassedUp {
                reason,
                recommendations,
                automatic,
                ..
            } => {
                let next = next_holder(
                    &card,
                    identity,
                    by,
                    store.read_chat_spawned_by(by),
                    store.read_chat_spawned_by(identity),
                );
                let recommendations = if recommendations.len() == card.questions.len() {
                    recommendations.clone()
                } else {
                    Vec::new()
                };
                self.core.questions.update(key, |card| {
                    card.routing.escalations.push(QuestionEscalation {
                        by: by.clone(),
                        reason: reason.clone(),
                        recommendations,
                        automatic: *automatic,
                    });
                    card.routing.holder = next;
                    Ok(())
                })?;
            }
        }
        self.core.record_question_history()?;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    /// The person's reply on a card the Mutator owns: no provider carries
    /// it, so the host decides it here and hands it to the agent itself.
    /// Repeating the same reply changes nothing.
    pub(in crate::host::runtime) fn answer_own_question(
        &mut self,
        key: &str,
        answers: Option<Vec<String>>,
    ) -> Result<()> {
        let card = self
            .core
            .questions
            .cards
            .iter()
            .find(|card| card.key == key)
            .cloned()
            .context("This question is no longer available")?;
        ensure!(
            card.origin == QuestionOrigin::Mutator,
            "This question belongs to the agent's provider"
        );
        if card.state != QuestionState::Pending {
            ensure!(
                card.reply == answers && card.routing.answered_by.is_none(),
                "This question was already answered. The saved reply has not been changed."
            );
            return Ok(());
        }
        if let Some(reply) = &answers {
            card.validate_reply(reply)?;
        }
        // The person's Accept on a wishlist card is carried out here, before
        // the card records it, so the agent is told what actually happened.
        let outcome = match (&card.wishlist, &answers) {
            (Some(request), Some(_)) => Some(self.adopt_wishlist_entry(request)),
            _ => None,
        };
        self.core.questions.update(key, |card| {
            card.state = if answers.is_some() {
                QuestionState::Answered
            } else {
                QuestionState::Cancelled
            };
            card.reply = answers;
            card.replied_at_unix_ms = Some(crate::now_unix_ms());
            card.routing.answered_by = None;
            if let (Some(request), Some(outcome)) = (card.wishlist.as_mut(), outcome) {
                request.outcome = Some(outcome);
            }
            Ok(())
        })?;
        self.core.record_question_history()?;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    /// Record this chat on the wishlist entry `request` names, as the person
    /// accepted, and say what came of it. An entry another chat took first,
    /// or one deleted meanwhile, is refused with the reason the agent reads.
    fn adopt_wishlist_entry(
        &self,
        request: &crate::questions::WishlistRequest,
    ) -> crate::questions::WishlistOutcome {
        let identity = self.own_identity();
        let store = &self.host.session.ownership.store;
        let workspace = &self.host.session.workspace;
        let adopted = (|| -> Result<()> {
            let header = crate::open_chat_log_header(&store.log_path(&identity))?
                .context("this chat's history could not be read")?;
            crate::harness_wishlist::WishlistStore::open(&store.shared_state_directory)?.adopt(
                &request.entry,
                &crate::harness_wishlist::AdoptingChat {
                    identity: &identity,
                    chat_number: header.chat,
                    agent: self.core.agent,
                    base_oid: &workspace.base_oid,
                    base_branch: &workspace.base_branch,
                },
                &request.plan,
                request.requested_unix_ms,
            )?;
            Ok(())
        })();
        match adopted {
            Ok(()) => {
                let _ = diagnostic_line(format!(
                    "mutator_wishlist_entry_adopted chat={identity} entry={}\n",
                    request.entry
                ));
                crate::questions::WishlistOutcome::Adopted
            }
            Err(error) => crate::questions::WishlistOutcome::Refused {
                reason: bounded_chat_control_text(
                    &format!("{error:#}"),
                    crate::questions::MAX_QUESTION_TEXT,
                ),
            },
        }
    }

    /// Delivers held questions, answers, and linked-chat messages to the agent, then forwards held
    /// questions it cannot answer; deferred items (e.g. parking provider) retry next tick.
    pub(in crate::host::runtime) fn advance_question_routing(&mut self) {
        // Always run watch_held_questions even if delivery fails (a stopped agent takes nothing but
        // must still forward held questions); person_stopped_at clears once resumed.
        if self.wakes.person_stopped_at.is_some() && !self.person_stopped() {
            self.wakes.person_stopped_at = None;
        }
        let handed = self
            .settle_queued_updates()
            .and_then(|()| self.hand_question_routing_to_agent());
        let watched = self.watch_held_questions();
        let outcome = handed.and(watched);
        // The journal's projection keeps only the class of what holds the
        // message back and how long it has, never the chat or the text.
        match &outcome {
            Ok(()) => self.wakes.delivered(),
            Err(error) => {
                let class = DeliveryDeferral::class_of(error);
                if let Some(waited) = self
                    .wakes
                    .deferred(class, seeddesk_core::clock::behaviour())
                {
                    let _ = diagnostic_line(format!(
                        "mutator_question_routing_deferred elapsed_ms={} outcome={class} chat={}\n",
                        waited.as_millis(),
                        self.own_identity(),
                    ));
                }
            }
        }
        // A provider still parking holds a message back for a few ticks; the
        // journal hears of each reason once rather than on every tick.
        if let Some(problem) = newly_failing(&mut self.question_routing_problem, outcome) {
            let _ = diagnostic_line(format!(
                "mutator_question_routing_undelivered chat={} reason={}\n",
                self.own_identity(),
                serde_json::to_string(&problem).unwrap_or_default()
            ));
        }
    }

    /// What this chat's agent has to be shown, once, about `chat` with the
    /// first message or question from it: the message the person linked the
    /// two chats in, when they wrote it into the other chat.
    fn introduction_to(&self, link: &ChatLink, chat: &str) -> Option<String> {
        if self
            .question_routing
            .introduced
            .iter()
            .any(|known| known == chat)
        {
            return None;
        }
        introduction(link, &self.own_identity())
    }

    fn remember_introduced(&mut self, chat: &str, introduced: bool) -> Result<()> {
        if !introduced {
            return Ok(());
        }
        let mut record = self.question_routing.clone();
        if record.remember_introduced(chat) {
            self.save_question_routing(record)?;
        }
        Ok(())
    }

    /// A durable attachment (or recorded supersession) spends the sender's
    /// copy, not the earlier inbox save. This also reconstructs receipts if a
    /// host died between the two saves. Pending unbound notices keep theirs.
    fn settle_queued_updates(&mut self) -> Result<()> {
        if self.question_routing.queued_updates.is_empty() {
            return Ok(());
        }
        let pending = self
            .host
            .session
            .provider_tool_notices
            .iter()
            .filter(|notice| notice.handover.is_none())
            .filter_map(|notice| notice.update.as_ref().map(|update| update.id.as_str()))
            .collect::<std::collections::BTreeSet<_>>();
        let settled = self
            .question_routing
            .queued_updates
            .iter()
            .filter(|id| !pending.contains(id.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        if settled.is_empty() {
            return Ok(());
        }
        let mut record = self.question_routing.clone();
        record.queued_updates.retain(|id| !settled.contains(id));
        for id in settled {
            record.remember_received(&id);
        }
        self.save_question_routing(record)
    }

    fn hand_question_routing_to_agent(&mut self) -> Result<()> {
        let identity = self.own_identity();
        let store = self.host.session.ownership.store.clone();
        while let Some(notice) = self.question_routing.person_notices.first().cloned() {
            let item = person_notice_item(&notice);
            let text = person_notice_text(&notice);
            // Durable history is the final deduplication boundary even if a
            // stale window reoffers a notice after its recent receipt aged out.
            match self.host.durable_command(
                &self.core,
                crate::HostCommandItemScope::Exact,
                &item,
                &item,
                crate::StableCommandSpeaker::Instruction,
                &text,
            )? {
                crate::StableUserOperation::Exact => {}
                crate::StableUserOperation::Absent => {
                    self.instruct_own_agent(WakeCause::QuestionNotice, &item, &text)?
                }
                crate::StableUserOperation::Conflict => {
                    bail!("the person-only question notice conflicts with durable history")
                }
            }
            let mut record = self.question_routing.clone();
            record.person_notices.remove(0);
            record.remember_received(&notice.key);
            self.save_question_routing(record)?;
        }
        while let Some(held) = self
            .question_routing
            .held
            .iter()
            .find(|held| !held.told && held.state == HeldQuestionState::Waiting)
            .cloned()
        {
            let link = link_between(&store, &identity, &held.offer.chat);
            let introduced = link
                .as_ref()
                .and_then(|link| self.introduction_to(link, &held.offer.chat));
            self.instruct_own_agent(
                WakeCause::HeldQuestion,
                &held_question_item(&held.offer),
                &held_question_text(&held.offer, link.as_ref(), introduced.as_deref()),
            )?;
            let mut record = self.question_routing.clone();
            if let Some(entry) = record.held.iter_mut().find(|entry| {
                entry.offer.chat == held.offer.chat && entry.offer.key == held.offer.key
            }) {
                entry.told = true;
            }
            self.save_question_routing(record)?;
            self.remember_introduced(&held.offer.chat, introduced.is_some())?;
        }
        while let Some(card) = self
            .core
            .questions
            .cards
            .iter()
            .find(|card| {
                card.origin == QuestionOrigin::Mutator
                    && matches!(
                        card.state,
                        QuestionState::Answered | QuestionState::Cancelled
                    )
                    && !card.routing.delivered
            })
            .cloned()
        {
            let text = match &card.wishlist {
                None => answer_text(&card),
                Some(request) => {
                    let entry = crate::harness_wishlist::WishlistStore::read_entries(
                        &store.shared_state_directory,
                    )?
                    .into_iter()
                    .find(|entry| entry.id == request.entry);
                    wishlist_answer_text(&card, entry.as_ref())
                }
            };
            self.instruct_own_agent(WakeCause::QuestionAnswer, &answer_item(&card.key), &text)?;
            self.core.questions.update(&card.key, |card| {
                card.routing.delivered = true;
                Ok(())
            })?;
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        // Queue informational updates independently of urgent delivery. A routine
        // update at the front must never block an actionable message behind it.
        let updates = self
            .pending_parent_messages
            .iter()
            .filter(|message| {
                message.options.delivery == crate::question_routing::MessageDelivery::Informational
            })
            .cloned()
            .collect::<Vec<_>>();
        for message in updates {
            let waits_on_coordinator =
                self.suspension.landing().is_some_and(|wait| {
                    wait.durable.coordinator
                        && wait
                            .durable
                            .chats
                            .iter()
                            .any(|chat| chat.chat == message.from)
                }) || self.suspension.pending_landing().is_some_and(|pending| {
                    pending.coordinator && pending.chats.iter().any(|chat| chat == &message.from)
                }) || self.suspension.is_promoted_coordinator_message(&message.id);
            if waits_on_coordinator {
                // The explicitly requested input satisfies this wait, even if
                // an older caller did not select interrupt delivery.
                if let Some(link) = message_sender_link(&store, &identity, &message.from) {
                    self.hand_chat_message(&message, &link)?;
                }
                self.pending_parent_messages
                    .retain(|pending| pending.id != message.id);
                continue;
            }
            if let Some(link) = message_sender_link(&store, &identity, &message.from) {
                let introduced = self.introduction_to(&link, &message.from);
                let text = chat_message_text(&message, &link, None);
                self.host.session.queue_chat_update(
                    &mut self.core,
                    &message,
                    &text,
                    introduced.as_deref(),
                )?;
                let mut record = self.question_routing.clone();
                if !record.queued_updates.contains(&message.id) {
                    record.queued_updates.push(message.id.clone());
                }
                if introduced.is_some() {
                    record.remember_introduced(&message.from);
                }
                self.save_question_routing(record)?;
            }
            self.pending_parent_messages
                .retain(|pending| pending.id != message.id);
        }
        while let Some(message) = self.pending_parent_messages.first().cloned() {
            // The window delivers what any chat wrote; only a chat linked
            // with this one is heard.
            if let Some(link) = message_sender_link(&store, &identity, &message.from) {
                self.hand_chat_message(&message, &link)?;
            }
            // Leave the failed message and everything behind it pending.
            self.pending_parent_messages.remove(0);
        }
        Ok(())
    }

    fn hand_chat_message(&mut self, message: &ParentMessage, link: &ChatLink) -> Result<()> {
        if self.question_routing.received.contains(&message.id) {
            return Ok(());
        }
        let item = chat_message_item(&message.id);
        let introduced = self.introduction_to(link, &message.from);
        let text = chat_message_text(message, link, introduced.as_deref());
        let turn_before = self
            .requesting_turn_is_running()
            .then(|| self.live_turn_key())
            .flatten();
        match self.host.durable_command(
            &self.core,
            crate::HostCommandItemScope::Exact,
            &item,
            &item,
            crate::StableCommandSpeaker::Instruction,
            &text,
        )? {
            crate::StableUserOperation::Exact => {}
            crate::StableUserOperation::Absent => {
                self.instruct_own_agent(WakeCause::ChatMessage, &item, &text)?;
                if let Some(turn) = turn_before {
                    if self.requesting_turn_is_running() && self.live_turn_key() == Some(turn) {
                        self.suspension
                            .note_mid_turn_chat_message(turn, &message.from, &item);
                    }
                }
            }
            crate::StableUserOperation::Conflict => {
                bail!("the other chat's message conflicts with durable history")
            }
        }
        self.suspension
            .forget_promoted_coordinator_message(&message.id);
        let mut record = self.question_routing.clone();
        record.remember_received(&message.id);
        if introduced.is_some() {
            record.remember_introduced(&message.from);
        }
        self.save_question_routing(record)
    }

    /// Why this chat's agent cannot answer the questions it holds now, when
    /// its state shows that it stopped working. Provider waits, including
    /// exhausted account usage, keep the question here until it can resume.
    fn why_the_agent_cannot_answer(&self) -> Option<&'static str> {
        if self.person_stopped() {
            return Some("The Mutator passed it on for that chat, which the person stopped.");
        }
        match self.core.status {
            ChatStatus::Failed(_) => {
                Some("The Mutator passed it on for that chat, whose agent stopped working.")
            }
            _ => None,
        }
    }

    /// Whether this chat's agent stands at rest: no turn running, nothing
    /// waiting to reach it, and nothing working on its behalf. A gate it
    /// parked on leaves it at rest, because it ended its turn to wait.
    pub(in crate::host::runtime) fn agent_rests(&self) -> bool {
        self.core.status == ChatStatus::Ready
            && self.core.background_tasks == 0
            && self.core.live_subordinate_agents == 0
            && self.host.session.durable_pending_message_count() == 0
            && !self.provider_queue_recovery_needed
            && self.handover_preparation.is_none()
            && !self.requesting_turn_is_running()
            && !self
                .host
                .session
                .runner
                .as_ref()
                .is_some_and(|runner| !runner.stream_ended && runner.client.turn_active())
    }

    /// Pass on every question this chat holds whose agent shows it cannot
    /// answer, and remind or pass on for the agent that came to rest without
    /// answering one it was told of ([`QUESTION_REST_SETTLES_AFTER`]).
    fn watch_held_questions(&mut self) -> Result<()> {
        let waiting = self
            .question_routing
            .held
            .iter()
            .filter(|held| held.state == HeldQuestionState::Waiting)
            .cloned()
            .collect::<Vec<_>>();
        self.question_rest.retain(|(chat, key), _| {
            waiting
                .iter()
                .any(|held| held.told && &held.offer.chat == chat && &held.offer.key == key)
        });
        if waiting.is_empty() {
            return Ok(());
        }
        if let Some(reason) = self.why_the_agent_cannot_answer() {
            for held in &waiting {
                self.pass_on_for_agent(&held.offer, reason)?;
            }
            return Ok(());
        }
        let now = seeddesk_core::clock::behaviour();
        let rests = self.agent_rests();
        let turns = self.core.completed_turns;
        for held in waiting.iter().filter(|held| held.told) {
            let watch = self
                .question_rest
                .entry((held.offer.chat.clone(), held.offer.key.clone()))
                .or_insert(HeldQuestionRest { turns, since: None });
            // Only a turn that ended after the agent was told counts, and
            // only once the agent has stood at rest since it for as long as
            // any agent may before it is taken to have stopped.
            if !rests || turns <= watch.turns {
                watch.since = None;
                continue;
            }
            let since = *watch.since.get_or_insert(now);
            if now.saturating_duration_since(since) < QUESTION_REST_SETTLES_AFTER {
                continue;
            }
            if held.reminded {
                self.pass_on_for_agent(
                    &held.offer,
                    "The Mutator passed it on for that chat, whose agent came to rest twice \
                     without answering it or passing it on, the second time after a reminder.",
                )?;
                continue;
            }
            self.instruct_own_agent(
                WakeCause::QuestionReminder,
                &held_question_reminder_item(&held.offer),
                &held_question_reminder_text(&held.offer),
            )?;
            let mut record = self.question_routing.clone();
            if let Some(entry) = record.held.iter_mut().find(|entry| {
                entry.offer.chat == held.offer.chat && entry.offer.key == held.offer.key
            }) {
                entry.reminded = true;
            }
            self.save_question_routing(record)?;
            self.question_rest.insert(
                (held.offer.chat.clone(), held.offer.key.clone()),
                HeldQuestionRest {
                    turns: self.core.completed_turns,
                    since: None,
                },
            );
        }
        Ok(())
    }

    fn pass_on_for_agent(&mut self, offer: &HeldQuestionOffer, reason: &str) -> Result<()> {
        let mut record = self.question_routing.clone();
        record.respond(
            &offer.chat,
            &offer.key,
            HeldQuestionResponse::PassedUp {
                reason: reason.to_owned(),
                recommendations: Vec::new(),
            },
        )?;
        self.save_question_routing(record)?;
        self.question_rest
            .remove(&(offer.chat.clone(), offer.key.clone()));
        let _ = diagnostic_line(format!(
            "mutator_question_passed_on_for_agent chat={} asked={} question={} reason={}\n",
            self.own_identity(),
            offer.chat,
            offer.key,
            serde_json::to_string(reason).unwrap_or_default()
        ));
        self.note(format!(
            "The question [another chat](chat:{}) asked was passed on: {reason}",
            offer.chat
        ));
        Ok(())
    }

    /// Model whose conversation a standing Prepare-chat or diagnostic request will resume; Mutator
    /// messages must target this model so they can join its outcome in one turn.
    fn standing_request_model(&self) -> Option<crate::AgentModel> {
        self.pending_prepared_chat
            .as_ref()
            .map(|pending| pending.durable.source_model)
            .or_else(|| {
                self.pending_diagnostic
                    .as_ref()
                    .and_then(|pending| pending.durable.as_ref())
                    .map(|durable| durable.source_model)
            })
    }

    /// Picks target model from durable history, including unanswered handovers: feed marks at or
    /// beyond the latest answer belong to a later handover (ties prefer that answer's model); older
    /// rosters without handover identities keep their feed marks.
    fn last_question_routing_model(&self) -> Option<crate::AgentModel> {
        let voice = self
            .core
            .messages
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, message)| {
                message
                    .model
                    .map(|model| (model, self.core.transcript_base + index + 1))
            });
        let member = self.host.session.roster.as_ref().and_then(|roster| {
            roster
                .members
                .iter()
                .filter(|member| member.last_handover.is_some() || member.fed > 0)
                .max_by_key(|member| {
                    (
                        member.fed,
                        voice.is_some_and(|(model, _)| model == member.model),
                    )
                })
        });
        match (member, voice) {
            (Some(member), Some((_, ordinal))) if member.fed >= ordinal => Some(member.model),
            (_, Some((model, _))) => Some(model),
            (Some(member), None) => Some(member.model),
            (None, None) => None,
        }
    }

    /// Delivers text as a Mutator message under stable item (idempotent on replay), waking parked
    /// waits (recording cause) or starting idle agents; on refusal, both message and wait stay
    /// intact for retry.
    pub(in crate::host::runtime) fn instruct_own_agent(
        &mut self,
        cause: WakeCause,
        item: &str,
        text: &str,
    ) -> Result<()> {
        let outcome = self.hand_own_agent(cause, item, text);
        if outcome.is_ok() {
            self.wakes.news_delivered();
        }
        outcome
    }

    /// Whether the person's Stop still holds this chat: it came after
    /// everything else that happened to the agent, nothing runs or parks it,
    /// and neither the person nor any of its models has written since.
    pub(in crate::host::runtime) fn person_stopped(&self) -> bool {
        let Some(at) = self.wakes.person_stopped_at else {
            return false;
        };
        let runs = self
            .host
            .session
            .runner
            .as_ref()
            .is_some_and(|runner| !runner.stream_ended && !runner.termination_started());
        if runs
            || self.provider_parked()
            || self.host.session.scripted_turn.is_some()
            || self.core.transcript_base > at
        {
            return false;
        }
        !self
            .core
            .messages
            .iter()
            .skip(at - self.core.transcript_base)
            .any(|message| {
                matches!(
                    message.speaker,
                    crate::Speaker::User | crate::Speaker::Agent
                )
            })
    }

    pub(in crate::host::runtime) fn hand_own_agent(
        &mut self,
        cause: WakeCause,
        item: &str,
        text: &str,
    ) -> Result<()> {
        // Preparing a chat never starts it: only the person does.
        ensure!(self.core.has_agent_input(), DeliveryDeferral::NotOpened);
        // Nor does what another chat or the Mutator writes start a chat the
        // person stopped. It waits where it is until they resume the chat.
        ensure!(!self.person_stopped(), DeliveryDeferral::PersonStopped);
        let provider_runs = self
            .host
            .session
            .runner
            .as_ref()
            .is_some_and(|runner| !runner.stream_ended);
        let parked = self.provider_parked();
        if let crate::ChatAgent::Single { model } = self.core.agent {
            if !provider_runs && !parked && !self.host.session.retains_dormant_build {
                // Nothing runs the agent, and an ordinary instruction starts
                // none: the message is queued the way a restart notice is,
                // and the provider's recovery starts the agent for it.
                self.queue_trusted_portal_continuation(model, item, text, "question routing")?;
                self.provider_queue_recovery_needed = true;
                self.revision = self.revision.wrapping_add(1).max(1);
                return Ok(());
            }
        }
        if self.core.agent.is_mixed() && self.hand_mixed_agent(cause, item, text, parked)? {
            return Ok(());
        }
        self.wake_suspension_for_input(cause)?;
        self.ensure_dormant_agent_started()?;
        // The request's identity is derived from the item, so handing the
        // same thing over again is the same request.
        let request_id = crate::derived_prepare_chat_uuid(
            b"seeddesk-question-routing-instruction-v1",
            &self.own_identity(),
            item,
        )
        .hyphenated()
        .to_string();
        let reply = self.host.apply(
            &mut self.core,
            HostCommandRequest {
                personal_takeover: None,
                request_id,
                deadline_unix_ms: crate::host::wire::REQUEST_LIFETIME
                    .wall_unix_millis()
                    .saturating_add(60_000),
                durable_item: Some(item.to_owned()),
                command: HostCommand::Instruction {
                    text: text.to_owned(),
                },
            },
        );
        self.revision = self.revision.wrapping_add(1).max(1);
        match reply {
            HostCommandReply::Applied(outcome) | HostCommandReply::Replayed(outcome)
                if outcome.accepted() =>
            {
                Ok(())
            }
            HostCommandReply::Applied(outcome) | HostCommandReply::Replayed(outcome) => {
                bail!("the agent was not handed the message: {outcome:?}")
            }
            HostCommandReply::Rejected(reason) | HostCommandReply::Retry(reason) => {
                bail!("the agent was not handed the message: {reason}")
            }
        }
    }

    /// Queues text as a mixed chat's next-turn handover (returns false if no model has run yet).
    /// Ends a parked wait only after all checks pass so the message joins its resume (up to
    /// [`MAX_JOINED_RESUME_BYTES`]); never wakes a wait without the message.
    fn hand_mixed_agent(
        &mut self,
        cause: WakeCause,
        item: &str,
        text: &str,
        parked: bool,
    ) -> Result<bool> {
        let handover_item = format!("{item}:handover");
        let completed_model = self.host.session.roster.as_ref().and_then(|roster| {
            roster.members.iter().find_map(|member| {
                (member.last_handover.as_deref() == Some(handover_item.as_str()))
                    .then_some(member.model)
            })
        });
        if let Some(model) = completed_model {
            self.queue_trusted_portal_continuation(model, item, text, "question routing")?;
            self.revision = self.revision.wrapping_add(1).max(1);
            return Ok(true);
        }
        let standing = self.standing_request_model();
        let model = if parked {
            let Some(model) = self.parked_wait_model() else {
                return Ok(false);
            };
            ensure!(
                standing.is_none_or(|standing| standing == model),
                DeliveryDeferral::StandingRequest
            );
            model
        } else {
            match standing.or_else(|| self.last_question_routing_model()) {
                Some(model) => model,
                None => return Ok(false),
            }
        };
        let can_start = self.handover_preparation.is_none()
            && !self.requesting_turn_is_running()
            && !self
                .host
                .session
                .runner
                .as_ref()
                .is_some_and(|runner| !runner.stream_ended && runner.client.turn_active());
        // Let in-memory replay deliveries reach durable checks, but defer new ones without polling
        // the queue file every tick.
        let replay_pending = self.host.session.runner.as_ref().is_some_and(|runner| {
            runner
                .pending
                .iter()
                .any(|message| message.outbox_id() == Some(handover_item.as_str()))
        });
        ensure!(
            can_start || replay_pending || self.provider_queue_recovery_needed,
            DeliveryDeferral::TurnRunning
        );
        let queued = self
            .host
            .session
            .ownership
            .store
            .read_chat_queued(&self.own_identity())?;
        let joinable = |record: &super::QueuedMessageRecord| match record {
            super::QueuedMessageRecord::Handover {
                item: queued_item,
                text: queued_text,
                model: queued_model,
                dispatch_unknown,
                ..
            } => {
                !parked
                    && (super::session::is_wait_resume_handover(queued_item)
                        || queued_item
                            .starts_with(super::landing_wait::CHILDREN_RESUME_ITEM_PREFIX))
                    && *queued_model == model
                    && crate::ProviderDispatchState::is_ready(dispatch_unknown)
                    && queued_text.len().saturating_add(text.len()) <= MAX_JOINED_RESUME_BYTES
                    && !self.host.session.runner.as_ref().is_some_and(|runner| {
                        runner
                            .pending
                            .iter()
                            .any(|message| message.outbox_id() == Some(queued_item.as_str()))
                    })
            }
            _ => false,
        };
        ensure!(
            !queued.iter().any(|record| matches!(
                record,
                super::QueuedMessageRecord::Handover { item, .. }
                    if item != &handover_item && !joinable(record)
            )),
            DeliveryDeferral::HandoverQueued
        );
        let replay = queued
            .iter()
            .any(|record| record.item() == Some(&handover_item));
        ensure!(replay || can_start, DeliveryDeferral::TurnRunning);
        if parked {
            // Every check above passed, so the message is sure to ride along
            // with the resume ending the wait queues for `model`.
            self.end_suspension_for_input(cause)?;
            self.provider_recovery_retry.reset();
        }
        self.queue_trusted_portal_continuation(model, item, text, "question routing")?;
        // An idle provider can still have a live process. Fence it so
        // ordinary durable recovery takes up the handover, just as it takes
        // up the Mutator's other continuations.
        if let Some(runner) = self.host.session.runner.as_mut() {
            if !runner
                .pending
                .iter()
                .any(|message| message.outbox_id() == Some(handover_item.as_str()))
            {
                runner.terminate(&mut self.core);
            }
        }
        self.provider_queue_recovery_needed = true;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(true)
    }

    /// True when this host must stay up for inter-chat routing: its own open question (only its
    /// running host shows/answers it), an undelivered answer, or an outbound item.
    pub(in crate::host::runtime) fn question_routing_holds_the_host(&self) -> bool {
        self.core.questions.cards.iter().any(|card| {
            card.origin == QuestionOrigin::Mutator
                && (!card.routing.person_notice_chats.is_empty()
                    || card.state == QuestionState::Pending
                    || (matches!(
                        card.state,
                        QuestionState::Answered | QuestionState::Cancelled
                    ) && !card.routing.delivered))
        }) || self.question_routing.has_outbound_work()
            || !self.question_routing.queued_updates.is_empty()
            || !self.pending_parent_messages.is_empty()
            || self
                .question_routing
                .held
                .iter()
                .any(|held| !held.told && held.state == HeldQuestionState::Waiting)
    }
}

#[cfg(test)]
#[path = "question_routing_tests.rs"]
mod tests;

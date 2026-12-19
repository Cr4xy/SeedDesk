use super::super::{
    finish_provider_writer_admission, gate_wait::GateWaitWaker,
    provider_writer_admission_was_rejected, AgentRunner, CarriedNotice, ChatSession,
    PendingDelivery, PendingMessage, QueuedMessageRecord,
};
use crate::{
    diagnostic_line, diagnostic_steer_sent, message_disposition, queued_item_matches,
    ConversationCore, HostCommandOutcome, MessageDisposition, ProviderDispatchState,
    TranscriptRecord,
};
use anyhow::{bail, ensure, Context, Result};

impl ChatSession {
    /// The opening is recorded before these notices. A replay consults the
    /// complete durable history, so trimming the visible tail cannot repeat
    /// a preparing chat's message.
    pub(in crate::host::runtime) fn record_following_notices(
        &self,
        chat: &mut ConversationCore,
        notices: &[CarriedNotice],
    ) -> Result<()> {
        for notice in notices.iter().filter(|notice| notice.after_message) {
            let operation = crate::durable_host_command_operation(
                &self.ownership.store.log_path(&self.workspace.identity),
                &self.workspace.identity,
                crate::HostCommandItemScope::Exact,
                &notice.item,
                &notice.item,
                crate::StableCommandSpeaker::Instruction,
                &notice.text,
            )?;
            ensure!(
                operation != crate::StableUserOperation::Conflict,
                "the preparing chat's message conflicts with its durable transcript item"
            );
            if operation == crate::StableUserOperation::Absent {
                ensure!(
                    chat.push_instruction_message_with_item(Some(&notice.item), &notice.text),
                    "record the preparing chat's message after the opening"
                );
            }
        }
        Ok(())
    }

    pub(in crate::host::runtime) fn submit(
        &mut self,
        chat: &mut ConversationCore,
        text: &str,
    ) -> Result<u64> {
        let mut runner = self
            .runner
            .take()
            .context("this chat runs no agent to send to")?;
        let submitted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let submitted = runner.submit(chat, text);
            if submitted.is_ok() {
                if let Err(error) = self.record_runner_session(&mut runner) {
                    if !runner.session_problem_reported {
                        runner.session_problem_reported = true;
                        chat.apply_and_record(TranscriptRecord::System {
                            text: format!(
                                "Error: this chat's backend conversation could not be recorded, so \
                                 no later window can resume it: {error:#}"
                            ),
                            at_unix_ms: None,
                        });
                    }
                }
            }
            submitted
        }));
        // Restore the process owner before resuming a frontend-recoverable
        // panic. Dropping this local would invoke AgentProcess::drop and kill
        // the exact agent the replacement frontend is meant to preserve.
        self.runner = Some(runner);
        match submitted {
            Ok(submitted) => submitted,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    pub(in crate::host::runtime) fn disposition(
        &self,
        chat: &ConversationCore,
    ) -> MessageDisposition {
        let Some(runner) = self.runner.as_ref() else {
            // No runner holds the chat: single-agent chats whose process exited must be resumed,
            // while mixed chats between handovers only record input without sending it.
            return MessageDisposition::Refuse;
        };
        message_disposition(
            &chat.status,
            runner.client.turn_active(),
            runner.client.can_steer(),
        )
    }

    /// Joins the active turn without consuming a turn epoch so diagnostics stay attached. Leaves
    /// stall and transport watchdogs untouched because writing input is not evidence the agent is
    /// answering.
    fn steer(&mut self, text: &str) -> Result<u64> {
        let runner = self
            .runner
            .as_mut()
            .context("this chat runs no agent to send to")?;
        let delivery_id = runner.client.steer(text)?;
        diagnostic_steer_sent(text.len(), self.id, runner.identity.backend)?;
        Ok(delivery_id)
    }

    /// Records an undeliverable message (stopped chat or stopped mixed model) into history and
    /// spends its outbox entry. Leaving it queued in a mixed chat blocks handover and keeps
    /// handover controls dimmed.
    pub(in crate::host::runtime) fn give_message_back_to_the_transcript(
        &mut self,
        chat: &mut ConversationCore,
        message: &PendingMessage,
    ) -> Result<()> {
        self.give_message_back_to_the_transcript_with_claim(chat, message, None)
    }

    fn record_message_in_transcript(
        &self,
        chat: &mut ConversationCore,
        message: &PendingMessage,
    ) -> Result<()> {
        if !message.recorded() {
            let recorded = match message {
                PendingMessage::User { .. } => chat.push_user_message_with_item(
                    message.transcript_item(),
                    message.transcript_text(),
                ),
                PendingMessage::Instruction { .. } => chat.push_instruction_message_with_item(
                    message.transcript_item(),
                    message.transcript_text(),
                ),
                PendingMessage::Handover { .. } => true,
            };
            ensure!(
                recorded,
                "the durable transcript refused a message no model will answer"
            );
        }
        self.record_following_notices(chat, message.carried())?;
        Ok(())
    }

    fn give_message_back_to_the_transcript_with_claim(
        &mut self,
        chat: &mut ConversationCore,
        message: &PendingMessage,
        claim: Option<&crate::WorkspaceLifecycleClaim>,
    ) -> Result<()> {
        let outbox_id = message
            .outbox_id()
            .context("a message no model will answer has no outbox identifier")?;
        // The conversation carries it first. Until it does, the outbox entry
        // about to be spent is the only copy of the message there is.
        self.record_message_in_transcript(chat, message)?;
        let runner = self
            .runner
            .as_ref()
            .context("a message no model will answer has no outbox to leave")?;
        ensure!(
            runner.pending.front().and_then(PendingMessage::outbox_id) == Some(outbox_id),
            "the message no model will answer is not this outbox's front"
        );
        // Durable outbox before its in-memory projection, as with every other
        // way an entry is spent: a death between the two is recovered as the
        // completed state rather than as a message queued for nobody.
        self.store_runner_pending_messages_with_claim(runner, 1, claim)?;
        self.runner
            .as_mut()
            .and_then(|runner| runner.pending.pop_front())
            .context("the message no model will answer disappeared from memory")?;
        self.provider_admission_retry.reset();
        Ok(())
    }

    /// Empties the durable outbox on explicit Stop so the next host does not auto-start a provider;
    /// unbegun chats revert their opening to prepared instead of transcript (spoken without backend
    /// conversation won't resume). Guardian retirement must never call this.
    pub(in crate::host::runtime) fn retire_outbox_after_stop(
        &mut self,
        chat: &mut ConversationCore,
        claim: Option<&crate::WorkspaceLifecycleClaim>,
    ) -> Result<usize> {
        if !chat.has_agent_input() {
            self.give_the_unsent_opening_back_with_claim(claim)?;
            return Ok(0);
        }
        let mut written_by_the_person = 0;
        while let Some(message) = self
            .runner
            .as_ref()
            .and_then(|runner| runner.pending.front())
            .cloned()
        {
            // Only a message the conversation does not already carry was
            // never sent. One it does reached the provider, which is exactly
            // when the transcript takes it.
            if matches!(message, PendingMessage::User { .. }) && !message.recorded() {
                written_by_the_person += 1;
            }
            self.give_message_back_to_the_transcript_with_claim(chat, &message, claim)?;
        }
        if let Some(runner) = self.runner.as_mut() {
            // The writer thread this was flushed to belongs to the process
            // being killed, so no acknowledgement of it can still arrive.
            runner.delivery_in_flight = None;
        }
        // Hosts started without a provider (merge, Take Over, or scripted first turn) still own
        // predecessor outbox records with no in-memory runner. Move user words into the transcript
        // and empty the durable outbox.
        written_by_the_person += crate::host::stop::empty_durable_outbox_with_claim(
            &self.ownership.store,
            &self.workspace.identity,
            chat,
            "stop",
            claim,
        )?;
        Ok(written_by_the_person)
    }

    /// Persist the unsent opening in its target store before clearing the outbox, since the outbox
    /// is the sole copy until then. A crash between writes leaves it in both places rather than
    /// losing it.
    fn give_the_unsent_opening_back_with_claim(
        &mut self,
        claim: Option<&crate::WorkspaceLifecycleClaim>,
    ) -> Result<()> {
        crate::host::stop::give_unsent_opening_back_with_claim(
            &self.ownership.store,
            &self.workspace.identity,
            claim,
        )?;
        if let Some(runner) = self.runner.as_mut() {
            runner.pending.clear();
            runner.delivery_in_flight = None;
        }
        self.provider_admission_retry.reset();
        Ok(())
    }

    /// Dispatches a message to the agent or leaves it untouched if unsendable. Records the message
    /// in the transcript once across refused steers and subsequent retries.
    pub(in crate::host::runtime) fn send(
        &mut self,
        chat: &mut ConversationCore,
        message: &PendingMessage,
    ) -> Result<MessageDisposition> {
        // Finish only the work preceding this handoff's pause. Later input
        // stays durable for the replacement provider, including direct IPC
        // submissions that would otherwise steer the old turn.
        if self.subagent_handoff_holds_message(message) {
            return Ok(MessageDisposition::Hold);
        }
        let disposition = match self.disposition(chat) {
            // A handover is the conversation itself, given to a model so that
            // it answers: that is a turn of its own, never a correction to one
            // already under way.
            MessageDisposition::Steer if message.is_handover() => MessageDisposition::Hold,
            // In mixed chats only a handover opens a turn; other messages become Recorded instead
            // of Submit so a stopped or refused model is not restarted unasked. The next handover
            // reads them from the transcript.
            MessageDisposition::Submit if self.roster.is_some() && !message.is_handover() => {
                MessageDisposition::Recorded
            }
            disposition => disposition,
        };
        if matches!(
            disposition,
            MessageDisposition::Hold | MessageDisposition::Refuse
        ) {
            return Ok(disposition);
        }
        if disposition == MessageDisposition::Recorded {
            self.give_message_back_to_the_transcript(chat, message)?;
            return Ok(disposition);
        }
        // Terminal errors and account-switch exits can leave a thread identity or ready flag behind
        // before recovery runs later in the tick. Hold the durable message until the replacement is
        // ready.
        if self.review_provider_spent
            || self
                .runner
                .as_ref()
                .is_none_or(|runner| runner.stream_ended || !runner.client.ready_for_input())
        {
            return Ok(MessageDisposition::Hold);
        }
        let backend = self
            .runner
            .as_ref()
            .context("this chat runs no agent to send to")?
            .identity
            .backend;
        if !self
            .provider_settings
            .load()?
            .enabled_providers
            .contains(&backend)
        {
            if self.provider_pause_reported != Some(backend) {
                chat.upsert_system_notice(format!("provider-disabled:{}", backend.diagnostic_name()),
                    format!("{} was disabled while a message was waiting. Enable it in Mutator Settings → Providers to continue with the same model and conversation. The message stays queued.", backend.label()));
                self.provider_pause_reported = Some(backend);
            }
            self.provider_admission_retry.next_attempt =
                Some(seeddesk_core::clock::behaviour() + std::time::Duration::from_secs(1));
            return Ok(MessageDisposition::Hold);
        }
        self.provider_pause_reported = None;
        let carried = self.carry_provider_tool_notices(chat, message)?;
        let message = carried.as_ref().unwrap_or(message);
        // Record the user operation in the transcript before handing it to the provider so a
        // successful handoff never leaves the sidecar as the sole copy or deletes it after a failed
        // journal append.
        let transcript_recorded = match message {
            PendingMessage::User {
                recorded: false, ..
            } => chat
                .push_user_message_with_item(message.transcript_item(), message.transcript_text()),
            PendingMessage::Instruction {
                recorded: false, ..
            } => chat.push_instruction_message_with_item(
                message.transcript_item(),
                message.transcript_text(),
            ),
            PendingMessage::User { recorded: true, .. }
            | PendingMessage::Instruction { recorded: true, .. }
            | PendingMessage::Handover { .. } => true,
        };
        if !transcript_recorded {
            bail!("the durable transcript refused the provider-bound message");
        }
        self.record_following_notices(chat, message.carried())?;
        if !message.recorded() {
            self.mark_front_transcript_recorded(
                message
                    .outbox_id()
                    .context("a transcript operation has no stable outbox identifier")?,
            )?;
        }
        let outbox_id = message
            .outbox_id()
            .context("provider-bound outbox message has no stable identifier")?;
        // Durable point of no automatic return: once sent, the provider may consume the request
        // before ack is recorded. Correlation IDs are not idempotent across resumed CLI processes,
        // so recovery must pause rather than replay.
        self.mark_front_dispatch_unknown(outbox_id)?;
        // Clear any done mark before handing input to the provider (`crate::done`); if still done,
        // the agent re-marks it. Failure to clear is reported rather than blocking delivery.
        if let Err(error) = self
            .ownership
            .store
            .clear_chat_done(&self.workspace.identity)
        {
            let _ = crate::diagnostic_line(format!(
                "mutator_chat_done_clear_failed chat={} reason={}\n",
                self.workspace.identity,
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
        self.ownership
            .store
            .ensure_chat_publications_durable()
            .context("publish this chat durably before provider dispatch")?;
        self.ownership
            .store
            .ensure_sidecars_durable()
            .context("fence durable outbox state before provider dispatch")?;
        let delivery = match disposition {
            MessageDisposition::Submit => self.submit(chat, &message.text()),
            MessageDisposition::Steer => self.steer(&message.text()),
            MessageDisposition::Hold
            | MessageDisposition::Recorded
            | MessageDisposition::Refuse => {
                unreachable!("undelivered messages return before transcript recording")
            }
        };
        // Immediate errors from `submit`/`steer` prove the frame never entered `send_tracked`
        // across the ambiguous pipe boundary. Durably reset dispatch state to `Ready` for automatic
        // retry before returning the transport error.
        let delivery_id = finish_provider_writer_admission(delivery, || {
            self.set_front_dispatch_state(outbox_id, ProviderDispatchState::Ready)
        })?;
        let updates = self.routed_updates_in_input(message);
        if updates > 0 {
            let _ = diagnostic_line(format!(
                "mutator_updates_delivered elapsed_ms=0 records={updates}\n"
            ));
        }
        let runner = self
            .runner
            .as_mut()
            .context("provider accepted a message without retaining its runner")?;
        if runner.delivery_in_flight.is_some() {
            bail!("provider accepted a second message before acknowledging the first");
        }
        runner.delivery_in_flight = Some(PendingDelivery {
            id: delivery_id,
            outbox_id: outbox_id.to_owned(),
            disposition,
            writer_written: false,
            provider_evidence: false,
            problem_reported: false,
        });
        Ok(disposition)
    }

    /// Fold waking input into a mixed chat's pending wait resume; separate entries let the model
    /// open a turn on the resume alone and claim no message arrived. Keep the resume's
    /// model/identity and advance its feed mark.
    pub(in crate::host::runtime) fn include_input_in_wait_resume(
        &mut self,
        chat: &ConversationCore,
        writer: GateWaitWaker,
        input: &str,
    ) -> Result<bool> {
        let Some(runner) = self.runner.as_ref() else {
            return Ok(false);
        };
        if self.roster.is_none()
            || self.subagent_handoff.is_some()
            || runner.delivery_in_flight.is_some()
            || runner.pending.len() != 1
        {
            return Ok(false);
        }
        let Some(PendingMessage::Handover {
            item,
            text,
            model,
            dispatch_unknown: ProviderDispatchState::Ready,
            ..
        }) = runner.pending.front()
        else {
            return Ok(false);
        };
        // An explicit handover has its own immutable command fingerprint.
        // Only the host's trusted resume may take the waking input along.
        if !is_wait_resume_handover(item) {
            return Ok(false);
        }
        let heading = match writer {
            GateWaitWaker::Person => "=== The user now writes ===",
            GateWaitWaker::Mutator => "=== The Mutator now writes ===",
        };
        let text = format!("{text}\n\n{heading}\n{input}");
        let replacement = PendingMessage::Handover {
            item: item.clone(),
            text,
            model: *model,
            fed: chat.transcript_messages_total,
            dispatch_unknown: ProviderDispatchState::Ready,
        };
        self.ownership.store.write_chat_queued(
            &self.workspace.identity,
            &[pending_message_record(&replacement)],
        )?;
        self.runner.as_mut().unwrap().pending[0] = replacement;
        self.ownership.store.ensure_sidecars_durable()?;
        Ok(true)
    }

    /// Appends to the durable outbox, absorbing any unattempted head notices already in the
    /// transcript (e.g. gate-wait resumes) in one atomic rewrite. Sending those notices alone would
    /// start a turn before the agent sees the message.
    pub(in crate::host::runtime) fn queue_pending_message(
        &mut self,
        message: PendingMessage,
    ) -> Result<PendingMessage> {
        let single_agent = self.roster.is_none();
        let runner = self.runner.as_mut().context("no agent runs this chat")?;
        let mut queued = message;
        let mut taken = std::collections::VecDeque::new();
        let notices = (single_agent
            && self.subagent_handoff.is_none()
            && runner.delivery_in_flight.is_none()
            && !runner.pending.is_empty())
        .then(|| {
            runner
                .pending
                .iter()
                .cloned()
                .map(PendingMessage::into_carried_notices)
                .collect::<Option<Vec<_>>>()
        })
        .flatten();
        if let Some(notices) = notices {
            let mut carrier = queued.clone();
            carrier.carry(notices.into_iter().flatten().collect());
            taken = std::mem::take(&mut runner.pending);
            queued = carrier;
        }
        runner.pending.push_back(queued.clone());
        if let Err(error) = self.store_pending_messages() {
            if let Some(runner) = self.runner.as_mut() {
                runner.pending.pop_back();
                if !taken.is_empty() {
                    runner.pending = taken;
                }
            }
            return Err(error);
        }
        Ok(queued)
    }

    pub(in crate::host::runtime) fn message_is_waiting(&self) -> bool {
        self.runner
            .as_ref()
            .is_some_and(|runner| !runner.pending.is_empty())
    }

    /// Clones the front outbox entry without spending it; removal happens only after both provider
    /// handoff and transcript append return normally so an unwind preserves the authoritative copy.
    fn waiting_message(&self) -> Option<PendingMessage> {
        if self.review_provider_spent {
            return None;
        }
        let runner = self.runner.as_ref()?;
        runner
            .delivery_in_flight
            .is_none()
            .then(|| {
                runner
                    .pending
                    .front()
                    .filter(|message| message.dispatch_state() == ProviderDispatchState::Ready)
                    .cloned()
            })
            .flatten()
    }

    /// Retries the front outbox message once a connecting provider becomes `Ready` (host-owned
    /// across frontend lifetimes). Keeps the entry in `pending` until writer ack and provider
    /// evidence commit it; `delivery_in_flight` bounds attempts to one per tick.
    pub fn dispatch_waiting_message(&mut self, chat: &mut ConversationCore) -> Result<bool> {
        let now = seeddesk_core::clock::behaviour();
        if !self.provider_admission_retry.ready(now) {
            return Ok(false);
        }
        let Some(message) = self.waiting_message() else {
            return Ok(false);
        };
        let bytes = message.text().len();
        let provider_pause_before = self.provider_pause_reported;
        match self.send(chat, &message) {
            Ok(MessageDisposition::Submit | MessageDisposition::Steer) => {
                self.provider_admission_retry.reset();
                let _ = diagnostic_line(format!(
                    "mutator_pending_submit_sent chat={} bytes={bytes}\n",
                    self.workspace.identity
                ));
                Ok(true)
            }
            // `send` has already left the message with the conversation and
            // taken its entry out of the queue, so the projection changed
            // even though no provider frame did.
            Ok(MessageDisposition::Recorded) => {
                let _ = diagnostic_line(format!(
                    "mutator_pending_message_recorded chat={} bytes={bytes}\n",
                    self.workspace.identity
                ));
                Ok(true)
            }
            Ok(MessageDisposition::Hold | MessageDisposition::Refuse) => {
                Ok(self.provider_pause_reported != provider_pause_before)
            }
            Err(error) if provider_writer_admission_was_rejected(&error) => {
                let delay = self.provider_admission_retry.failed(now);
                let _ = diagnostic_line(format!(
                    "mutator_pending_submit_deferred chat={} retry_ms={} reason={}\n",
                    self.workspace.identity,
                    delay.as_millis(),
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                // Transcript/outbox phases may have advanced even though no
                // provider frame did. Publish that projection while leaving
                // the chat Ready for this bounded automatic retry.
                Ok(true)
            }
            Err(error) => Err(error),
        }
    }

    pub fn store_pending_messages(&self) -> Result<()> {
        self.store_pending_messages_skipping(0)
    }

    /// Advance the durable transcript phase of the oldest outbox operation
    /// before its provider can observe it. Recovery independently verifies
    /// this bit against the complete log, so either crash ordering converges.
    fn mark_front_transcript_recorded(&mut self, outbox_id: &str) -> Result<()> {
        let changed = {
            let front = self
                .runner
                .as_mut()
                .and_then(|runner| runner.pending.front_mut())
                .context("the transcript operation has no durable outbox front")?;
            ensure!(
                front.outbox_id() == Some(outbox_id),
                "the transcript operation does not match the durable outbox front"
            );
            match front {
                PendingMessage::User { recorded, .. }
                | PendingMessage::Instruction { recorded, .. }
                    if !*recorded =>
                {
                    *recorded = true;
                    true
                }
                PendingMessage::User { .. }
                | PendingMessage::Instruction { .. }
                | PendingMessage::Handover { .. } => false,
            }
        };
        if changed {
            self.store_pending_messages()
                .context("store the outbox transcript phase")?;
        }
        Ok(())
    }

    pub fn set_front_dispatch_state(
        &mut self,
        outbox_id: &str,
        state: ProviderDispatchState,
    ) -> Result<()> {
        let previous = {
            let front = self
                .runner
                .as_mut()
                .and_then(|runner| runner.pending.front_mut())
                .context("the dispatch operation has no durable outbox front")?;
            ensure!(
                front.outbox_id() == Some(outbox_id),
                "the dispatch operation does not match the durable outbox front"
            );
            let previous = front.dispatch_state();
            front.set_dispatch_state(state);
            previous
        };
        if previous == state {
            return Ok(());
        }
        if let Err(error) = self.store_pending_messages() {
            if let Some(front) = self
                .runner
                .as_mut()
                .and_then(|runner| runner.pending.front_mut())
            {
                if front.outbox_id() == Some(outbox_id) {
                    front.set_dispatch_state(previous);
                }
            }
            return Err(error).context("store the outbox provider-dispatch phase");
        }
        Ok(())
    }

    fn mark_front_dispatch_unknown(&mut self, outbox_id: &str) -> Result<()> {
        self.set_front_dispatch_state(outbox_id, ProviderDispatchState::Unknown)
    }

    pub fn unknown_dispatch(&self) -> Option<&PendingMessage> {
        let runner = self.runner.as_ref()?;
        if runner.delivery_in_flight.is_some() {
            return None;
        }
        runner.pending.front().filter(|message| {
            matches!(
                message.dispatch_state(),
                ProviderDispatchState::Unknown | ProviderDispatchState::Refused
            )
        })
    }

    pub(in crate::host::runtime) fn unknown_dispatch_notice(&self) -> Option<String> {
        let message = self.unknown_dispatch()?;
        let item = message.outbox_id()?;
        let provider_session = self
            .runner
            .as_ref()
            .and_then(|runner| runner.client.session())
            .map_or_else(
                || "the provider conversation recorded for this chat".to_owned(),
                |session| format!("{} conversation {}", session.backend.label(), session.id),
            );
        match message.dispatch_state() {
            ProviderDispatchState::Unknown => Some(format!(
                "Delivery of stored operation {item} is unknown: the previous Mutator crossed the \
                 provider-dispatch boundary but did not durably observe acceptance or refusal. It \
                 will not be replayed automatically. Write again and it is dropped, together \
                 with anything queued behind it, so the chat is never waiting on a decision. \
                 To choose instead, inspect {provider_session} and type `/dispatch accept` if it \
                 arrived or `/dispatch resend` if it did not. The stored identity is {item}."
            )),
            ProviderDispatchState::Refused => Some(format!(
                "The provider explicitly refused stored operation {item}, so it was not accepted \
                 and will not be submitted in a loop. Write again and it is dropped, together \
                 with anything queued behind it. To choose instead, type `/dispatch resend` to \
                 try it as a new request or `/dispatch drop` to remove it. The stored identity \
                 is {item}."
            )),
            ProviderDispatchState::Ready | ProviderDispatchState::RetryAfterTurn => None,
        }
    }

    pub(in crate::host::runtime) fn authorize_unknown_dispatch_replay(
        &mut self,
        outbox_id: &str,
    ) -> Result<()> {
        ensure!(
            self.runner
                .as_ref()
                .is_some_and(|runner| runner.delivery_in_flight.is_none()),
            "the provider delivery is still in flight"
        );
        ensure!(
            self.unknown_dispatch().and_then(PendingMessage::outbox_id) == Some(outbox_id),
            "{outbox_id:?} is not a paused dispatch at the front of this chat"
        );
        self.set_front_dispatch_state(outbox_id, ProviderDispatchState::Ready)?;
        self.provider_admission_retry.reset();
        Ok(())
    }

    /// Drops an unacknowledged ambiguous head dispatch and all entries behind it (durably first) so
    /// a new message can unblock the chat; messages remain in the transcript and are reported.
    pub fn discard_pending_dispatches(
        &mut self,
        chat: &mut ConversationCore,
    ) -> Result<Vec<String>> {
        let Some(runner) = self.runner.as_ref() else {
            return Ok(Vec::new());
        };
        if runner.pending.is_empty() {
            return Ok(Vec::new());
        }
        ensure!(
            runner.delivery_in_flight.is_none(),
            "a provider delivery is still in flight"
        );
        ensure!(
            self.unknown_dispatch().is_some(),
            "no paused provider dispatch stands at the front of this chat"
        );
        // Append all unrecorded queued entries and carried notices to the durable transcript before
        // clearing the outbox; an append failure leaves the queue intact so messages behind the
        // stuck head are not lost.
        for message in &runner.pending {
            self.record_message_in_transcript(chat, message)?;
        }
        let discarded = runner
            .pending
            .iter()
            .flat_map(|message| {
                message
                    .carried()
                    .iter()
                    .filter(|notice| !notice.after_message)
                    .map(|notice| notice.text.clone())
                    .chain(std::iter::once(message.transcript_text().to_owned()))
                    .chain(
                        message
                            .carried()
                            .iter()
                            .filter(|notice| notice.after_message)
                            .map(|notice| notice.text.clone()),
                    )
            })
            .collect::<Vec<_>>();
        // Durable state first: a death here leaves the queue intact (and
        // replay will not duplicate any message already recorded under its
        // stable item identity).
        let count = runner.pending.len();
        self.store_runner_pending_messages(runner, count)?;
        self.ownership
            .store
            .ensure_sidecars_durable()
            .context("fence the cleared outbox")?;
        if let Some(runner) = self.runner.as_mut() {
            runner.pending.clear();
        }
        self.provider_admission_retry.reset();
        Ok(discarded)
    }

    /// Withdraws a queued user message only if unrecorded and before provider dispatch. Missing
    /// items succeed idempotently so duplicate or racing window requests settle cleanly.
    pub(in crate::host::runtime) fn withdraw_queued_user_message(
        &mut self,
        core: &ConversationCore,
        item: &str,
    ) -> Result<HostCommandOutcome> {
        if item.is_empty() {
            return Ok(HostCommandOutcome::Refused(
                "That queued message could not be named.".to_owned(),
            ));
        }
        let Some(runner) = self.runner.as_ref() else {
            return Ok(withdraw_queued_absent_outcome(core, item));
        };
        if runner
            .delivery_in_flight
            .as_ref()
            .is_some_and(|delivery| queued_item_matches(&delivery.outbox_id, item))
        {
            return Ok(HostCommandOutcome::Refused(
                "That message is already on its way to the agent.".to_owned(),
            ));
        }
        let matches = runner
            .pending
            .iter()
            .enumerate()
            .filter(|(_, message)| {
                message
                    .outbox_id()
                    .is_some_and(|held| queued_item_matches(held, item))
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if matches.len() > 1 {
            return Ok(HostCommandOutcome::Refused(
                "That request names more than one queued message.".to_owned(),
            ));
        }
        let Some(index) = matches.first().copied() else {
            return Ok(withdraw_queued_absent_outcome(core, item));
        };
        let message = runner
            .pending
            .get(index)
            .context("the queued message vanished")?;
        if !matches!(message, PendingMessage::User { .. }) {
            return Ok(HostCommandOutcome::Refused(
                "Only a message you wrote can be deleted from the queue.".to_owned(),
            ));
        }
        if message.dispatch_state() != ProviderDispatchState::Refused
            && (message.recorded() || message.dispatch_state() != ProviderDispatchState::Ready)
        {
            return Ok(HostCommandOutcome::Refused(
                "That message is already on its way to the agent.".to_owned(),
            ));
        }
        // The notices it was taking along are still the agent's to read, so
        // they go back where the message stood, exactly as they were queued.
        let restored = message
            .carried()
            .iter()
            .filter(|notice| !notice.after_message)
            .cloned()
            .map(CarriedNotice::into_pending)
            .collect::<Vec<_>>();
        let remaining = runner
            .pending
            .iter()
            .enumerate()
            .flat_map(|(held, message)| {
                if held == index {
                    restored.iter().map(pending_message_record).collect()
                } else {
                    vec![pending_message_record(message)]
                }
            })
            .collect::<Vec<_>>();
        self.ownership
            .store
            .write_chat_queued(&self.workspace.identity, &remaining)
            .context("store the remaining queued messages")?;
        let runner = self
            .runner
            .as_mut()
            .context("the queued message vanished after it was stored")?;
        runner
            .pending
            .remove(index)
            .context("the queued message vanished after it was stored")?;
        for (offset, notice) in restored.into_iter().enumerate() {
            runner.pending.insert(index + offset, notice);
        }
        Ok(HostCommandOutcome::Withdrawn)
    }

    /// Clears undeliverable outbox entries only after proving provider exit, durably first. When no
    /// runner exists (e.g. reaped wait), clears pinned wait resumes too since they would refuse
    /// another model and their text is already in the transcript.
    pub(in crate::host::runtime) fn abandon_undeliverable_outbox(&mut self) -> Result<usize> {
        let Some(runner) = self.runner.as_ref() else {
            let abandoned = self
                .ownership
                .store
                .read_chat_queued(&self.workspace.identity)?
                .len();
            if abandoned > 0 {
                self.ownership
                    .store
                    .write_chat_queued(&self.workspace.identity, &[])?;
                self.provider_admission_retry.reset();
            }
            return Ok(abandoned);
        };
        debug_assert!(
            runner.stream_ended,
            "only an ended provider's outbox is undeliverable"
        );
        let abandoned = runner.pending.len();
        if abandoned == 0 {
            return Ok(0);
        }
        self.store_runner_pending_messages(runner, abandoned)?;
        if let Some(runner) = self.runner.as_mut() {
            runner.pending.clear();
            runner.delivery_in_flight = None;
        }
        self.provider_admission_retry.reset();
        Ok(abandoned)
    }

    pub(in crate::host::runtime) fn accept_unknown_dispatch(
        &mut self,
        outbox_id: &str,
    ) -> Result<()> {
        ensure!(
            self.runner
                .as_ref()
                .is_some_and(|runner| runner.delivery_in_flight.is_none()),
            "the provider delivery is still in flight"
        );
        let message = self
            .unknown_dispatch()
            .filter(|message| {
                message.outbox_id() == Some(outbox_id)
                    && message.dispatch_state() == ProviderDispatchState::Unknown
            })
            .cloned()
            .with_context(|| {
                format!("{outbox_id:?} is not the unknown dispatch at the front of this chat")
            })?;
        if let PendingMessage::Handover {
            item, model, fed, ..
        } = &message
        {
            self.note_fed(*model, *fed, item)?;
        }
        // Advance the durable outbox before its in-memory projection. A
        // failure leaves the same explicit decision waiting; success makes a
        // process death indistinguishable from the normal committed state.
        let runner = self
            .runner
            .as_ref()
            .context("the unknown dispatch has no running provider")?;
        self.store_runner_pending_messages(runner, 1)?;
        self.runner
            .as_mut()
            .and_then(|runner| runner.pending.pop_front())
            .context("the accepted unknown dispatch disappeared from memory")?;
        self.provider_admission_retry.reset();
        Ok(())
    }

    pub(in crate::host::runtime) fn drop_refused_dispatch(
        &mut self,
        outbox_id: &str,
    ) -> Result<()> {
        ensure!(
            self.runner
                .as_ref()
                .is_some_and(|runner| runner.delivery_in_flight.is_none()),
            "the provider delivery is still in flight"
        );
        let _message = self
            .unknown_dispatch()
            .filter(|message| {
                message.outbox_id() == Some(outbox_id)
                    && message.dispatch_state() == ProviderDispatchState::Refused
            })
            .cloned()
            .with_context(|| {
                format!("{outbox_id:?} is not the refused dispatch at the front of this chat")
            })?;
        let runner = self
            .runner
            .as_ref()
            .context("the refused dispatch has no running provider")?;
        self.store_runner_pending_messages(runner, 1)?;
        self.runner
            .as_mut()
            .and_then(|runner| runner.pending.pop_front())
            .context("the refused dispatch disappeared from memory")?;
        self.provider_admission_retry.reset();
        Ok(())
    }

    fn store_pending_messages_skipping(&self, skip: usize) -> Result<()> {
        let Some(runner) = self.runner.as_ref() else {
            return self
                .ownership
                .store
                .write_chat_queued(&self.workspace.identity, &[]);
        };
        self.store_runner_pending_messages(runner, skip)
    }

    pub(in crate::host::runtime) fn store_runner_pending_messages(
        &self,
        runner: &AgentRunner,
        skip: usize,
    ) -> Result<()> {
        self.store_runner_pending_messages_with_claim(runner, skip, None)
    }

    fn store_runner_pending_messages_with_claim(
        &self,
        runner: &AgentRunner,
        skip: usize,
        claim: Option<&crate::WorkspaceLifecycleClaim>,
    ) -> Result<()> {
        let queued = runner
            .pending
            .iter()
            .skip(skip)
            .map(pending_message_record)
            .collect::<Vec<_>>();
        if let Some(claim) = claim {
            self.ownership
                .store
                .write_chat_queued_held(&self.workspace.identity, &queued, claim)
        } else {
            self.ownership
                .store
                .write_chat_queued(&self.workspace.identity, &queued)
        }
    }

    pub(in crate::host::runtime) fn transition_runner_front_dispatch_state(
        &self,
        runner: &mut AgentRunner,
        outbox_id: &str,
        state: ProviderDispatchState,
    ) -> Result<bool> {
        let front = runner
            .pending
            .front_mut()
            .context("the provider response has no durable outbox front")?;
        ensure!(
            front.outbox_id() == Some(outbox_id),
            "the provider response does not match the durable outbox front"
        );
        let previous = front.dispatch_state();
        if previous == state {
            return Ok(false);
        }
        front.set_dispatch_state(state);
        if let Err(error) = self.store_runner_pending_messages(runner, 0) {
            if let Some(front) = runner.pending.front_mut() {
                if front.outbox_id() == Some(outbox_id) {
                    front.set_dispatch_state(previous);
                }
            }
            return Err(error).context("store the provider response's durable dispatch state");
        }
        Ok(true)
    }

    pub(in crate::host::runtime) fn rearm_retry_after_turn(
        &self,
        runner: &mut AgentRunner,
    ) -> Result<bool> {
        if runner.client.turn_active() || runner.delivery_in_flight.is_some() {
            return Ok(false);
        }
        let Some(outbox_id) = runner
            .pending
            .front()
            .filter(|message| message.dispatch_state() == ProviderDispatchState::RetryAfterTurn)
            .and_then(PendingMessage::outbox_id)
            .map(str::to_owned)
        else {
            return Ok(false);
        };
        self.transition_runner_front_dispatch_state(
            runner,
            &outbox_id,
            ProviderDispatchState::Ready,
        )
    }

    pub fn durable_pending_message_count(&self) -> usize {
        self.runner.as_ref().map_or(0, |runner| {
            runner
                .pending
                .iter()
                .filter(|message| {
                    matches!(
                        message,
                        PendingMessage::User { .. }
                            | PendingMessage::Instruction { .. }
                            | PendingMessage::Handover { .. }
                    )
                })
                .count()
        })
    }

    pub(in crate::host::runtime) fn durable_pending_message_bytes(&self) -> usize {
        self.runner.as_ref().map_or(0, |runner| {
            runner
                .pending
                .iter()
                .map(PendingMessage::retained_bytes)
                .sum()
        })
    }

    /// Whether a scripted program holds the turn; this is the only state that legitimately accepts
    /// a message without a running provider instead of starting one first.
    pub(in crate::host::runtime) fn a_program_holds_this_turn(&self) -> bool {
        self.runner.is_none() && self.scripted_turn.is_some()
    }

    /// Writes directly to the durable outbox when a scripted turn runs without a runner, so
    /// `run_agent` can hand the records to a fallback model if the program fails. Appends to the
    /// transcript first while the outbox is the only copy.
    pub(in crate::host::runtime) fn queue_message_while_a_program_holds_the_turn(
        &mut self,
        chat: &mut ConversationCore,
        message: &PendingMessage,
    ) -> Result<HostCommandOutcome> {
        let mut queued = self
            .ownership
            .store
            .read_chat_queued(&self.workspace.identity)?;
        let record = match message {
            PendingMessage::User {
                item,
                text,
                prompt,
                dispatch_unknown,
                carried,
                ..
            } => {
                if !chat.push_user_message_with_item(Some(item), text) {
                    return Ok(HostCommandOutcome::Refused(
                        "the message could not be recorded durably".to_owned(),
                    ));
                }
                self.record_following_notices(chat, message.carried())?;
                QueuedMessageRecord::User {
                    item: item.clone(),
                    text: text.clone(),
                    recorded: true,
                    prompt: prompt.clone(),
                    dispatch_unknown: *dispatch_unknown,
                    carried: carried.clone(),
                }
            }
            PendingMessage::Instruction {
                item,
                text,
                prompt,
                dispatch_unknown,
                carried,
                ..
            } => {
                if !chat.push_instruction_message_carrying(Some(item), text, prompt.is_some()) {
                    return Ok(HostCommandOutcome::Refused(
                        "the instruction could not be recorded durably".to_owned(),
                    ));
                }
                QueuedMessageRecord::Instruction {
                    item: item.clone(),
                    text: text.clone(),
                    recorded: true,
                    prompt: prompt.clone(),
                    dispatch_unknown: *dispatch_unknown,
                    carried: carried.clone(),
                }
            }
            // A handover belongs to a mixed chat, and a mixed chat answers no
            // program: `begin_scripted_turn_if_due` gives the record up the
            // moment it finds one.
            PendingMessage::Handover { .. } => bail!("a program's chat hands no turn over"),
        };
        queued.push(record);
        self.ownership
            .store
            .write_chat_queued(&self.workspace.identity, &queued)?;
        self.ownership
            .store
            .ensure_sidecars_durable()
            .context("fence the message this chat's program holds for its model")?;
        Ok(HostCommandOutcome::Message(MessageDisposition::Hold))
    }
}

fn pending_message_record(message: &PendingMessage) -> QueuedMessageRecord {
    match message {
        PendingMessage::User {
            item,
            text,
            recorded,
            prompt,
            dispatch_unknown,
            carried,
        } => QueuedMessageRecord::User {
            item: item.clone(),
            text: text.clone(),
            recorded: *recorded,
            prompt: prompt.clone(),
            dispatch_unknown: *dispatch_unknown,
            carried: carried.clone(),
        },
        PendingMessage::Instruction {
            item,
            text,
            recorded,
            prompt,
            dispatch_unknown,
            carried,
        } => QueuedMessageRecord::Instruction {
            item: item.clone(),
            text: text.clone(),
            recorded: *recorded,
            prompt: prompt.clone(),
            dispatch_unknown: *dispatch_unknown,
            carried: carried.clone(),
        },
        PendingMessage::Handover {
            item,
            text,
            model,
            fed,
            dispatch_unknown,
        } => QueuedMessageRecord::Handover {
            item: item.clone(),
            text: text.clone(),
            model: *model,
            fed: *fed,
            dispatch_unknown: *dispatch_unknown,
        },
    }
}

fn withdraw_queued_absent_outcome(core: &ConversationCore, item: &str) -> HostCommandOutcome {
    if core.messages.iter().any(|message| {
        message
            .item_id
            .as_deref()
            .is_some_and(|held| queued_item_matches(held, item))
    }) {
        HostCommandOutcome::Refused("That message has already been sent.".to_owned())
    } else {
        HostCommandOutcome::Withdrawn
    }
}

/// Checks if a handover is a wait resume. Every wait type must be listed here; any omission lets
/// the resumed turn open without the waking input and report that no message arrived.
pub(in crate::host::runtime) fn is_wait_resume_handover(item: &str) -> bool {
    item.strip_suffix(":handover").is_some_and(|resume| {
        [
            super::super::gate_wait::RESUME_ITEM_PREFIX,
            crate::landing_wait::RESUME_ITEM_PREFIX,
            crate::restart_wait::RESUME_PREFIX,
            crate::release_check_wait::RESUME_PREFIX,
        ]
        .into_iter()
        .any(|prefix| resume.starts_with(prefix))
    })
}

#[cfg(test)]
mod tests {
    use crate::host::runtime::test_support::{
        runner_pid, test_agent_runner, test_claude_client, test_runtime_socket,
    };
    use crate::host::runtime::{
        chat_host_may_restore_without_provider, chat_host_queue_recovery, ChatHostQueueRecovery,
    };
    use crate::tests_prelude::*;

    #[track_caller]
    fn host_queued(host: &HostedChat) -> Vec<QueuedMessageRecord> {
        host.session
            .ownership
            .store
            .read_chat_queued(&host.session.workspace.identity)
            .unwrap()
    }

    fn user_queued(item: &str, text: &str, recorded: bool) -> QueuedMessageRecord {
        QueuedMessageRecord::User {
            item: item.to_owned(),
            text: text.to_owned(),
            recorded,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        }
    }

    fn pending_user(
        item: &str,
        text: &str,
        recorded: bool,
        dispatch_unknown: ProviderDispatchState,
    ) -> PendingMessage {
        PendingMessage::User {
            item: item.to_owned(),
            text: text.to_owned(),
            recorded,
            prompt: None,
            dispatch_unknown,
            carried: Vec::new(),
        }
    }

    #[test]
    fn queued_user_messages_survive_until_the_backend_takes_them() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000020";
        assert!(store.read_chat_queued(uuid).unwrap().is_empty());
        let queued = [
            QueuedMessageRecord::User {
                item: "user:test-second".to_owned(),
                text: "second turn".to_owned(),
                recorded: false,
                prompt: Some("copied context and second turn".to_owned()),
                dispatch_unknown: ProviderDispatchState::Ready,
                carried: Vec::new(),
            },
            QueuedMessageRecord::Instruction {
                item: "instruction:test-merge".to_owned(),
                text: "finish the merge".to_owned(),
                recorded: false,
                prompt: None,
                dispatch_unknown: ProviderDispatchState::Ready,
                carried: Vec::new(),
            },
        ];
        store.write_chat_queued(uuid, &queued).unwrap();
        assert_eq!(store.read_chat_queued(uuid).unwrap(), queued);
        store.write_chat_queued(uuid, &[]).unwrap();
        assert!(store.read_chat_queued(uuid).unwrap().is_empty());
        assert!(!store.queued_path(uuid).exists());
    }

    #[test]
    fn large_user_content_survives_a_durable_outbox_restart_whole() {
        let (_temporary, repository) = test_repository();
        let store = ChatStore::open(&repository).unwrap();
        let identity = "00000000000000000000000000000020";
        let text = format!("{}end", "pasted 🦀 全部 ".repeat(180_000));
        assert!(text.len() > 2 * 1024 * 1024);
        let queued = [QueuedMessageRecord::User {
            item: "user:large-restart".to_owned(),
            text: text.clone(),
            recorded: false,
            prompt: Some(text.clone()),
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        }];
        store.write_chat_queued(identity, &queued).unwrap();
        drop(store);
        let reopened = ChatStore::open(&repository).unwrap();
        assert_eq!(reopened.read_chat_queued(identity).unwrap(), queued);
    }

    #[track_caller]
    fn connecting_chat_holding_one_unsent_message(
        chat_id: u64,
        text: &str,
        spoken: bool,
    ) -> (TempDir, HostedChat, ConversationCore) {
        let (temporary, mut host, mut chat) = test_hosted_single_chat(chat_id);
        let identity = host.session.workspace.identity.clone();
        if spoken {
            assert!(
                chat.push_user_message_with_item(Some("user:an-earlier-turn"), "an earlier turn")
            );
            assert!(chat.has_spoken());
        }
        let waiting = PendingMessage::unsent(text.to_owned());
        let agent = AgentIdentity::of_chat(chat.agent, &identity)
            .unwrap()
            .unwrap();
        let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap();
        let client = AgentClient::Claude(ClaudeClient {
            ready: false,
            turn_active: false,
            ..test_claude_client(&agent, process)
        });
        host.session.runner = Some(AgentRunner {
            pending: VecDeque::from([waiting]),
            ..test_agent_runner(agent, client)
        });
        host.session.store_pending_messages().unwrap();
        assert_eq!(host_queued(&host).len(), 1);
        (temporary, host, chat)
    }

    /// Prove that nothing durable is left which a later host would read as
    /// work this chat still owes a provider, so no later host starts one.
    fn nothing_takes_the_stopped_chat_up_again(host: &HostedChat, chat: &ConversationCore) {
        let store = host.session.ownership.store.clone();
        let identity = host.session.workspace.identity.clone();
        assert!(store.read_chat_queued(&identity).unwrap().is_empty());
        let recovery = chat_host_queue_recovery(
            &store,
            &identity,
            chat.agent,
            chat.transcript_messages_total,
        )
        .unwrap();
        assert_eq!(recovery, ChatHostQueueRecovery::None);
        assert!(
            chat_host_may_restore_without_provider(
                recovery,
                BuildReadiness::Ready,
                &host.session.workspace_assessment.eligibility,
            ),
            "a host taking this chat's retained build up would start the agent the person stopped"
        );
    }

    fn apply_stop(
        host: &mut HostedChat,
        chat: &mut ConversationCore,
        request_id: &str,
        explicit: bool,
    ) {
        assert!(matches!(
            host.apply(
                chat,
                test_host_request(request_id, HostCommand::Stop { explicit }),
            ),
            HostCommandReply::Applied(HostCommandOutcome::Stopped)
        ));
    }

    #[test]
    fn stopping_a_connecting_first_message_gives_the_opening_back_unsent() {
        let text = "find the printers";
        let (_temporary, mut host, mut chat) =
            connecting_chat_holding_one_unsent_message(934, text, false);
        let store = host.session.ownership.store.clone();
        let identity = host.session.workspace.identity.clone();

        apply_stop(
            &mut host,
            &mut chat,
            "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff",
            true,
        );

        nothing_takes_the_stopped_chat_up_again(&host, &chat);
        // Guards against writing an unbegun opening into the transcript, which would leave a spoken
        // chat with no backend conversation to resume that no later host would open.
        assert_eq!(store.read_chat_prepared(&identity), vec![text.to_owned()]);
        assert!(!chat.has_spoken());
        assert_eq!(
            chat.status,
            ChatStatus::Failed("you stopped this chat's agent".to_owned()),
        );
    }

    #[test]
    fn stopping_a_connecting_agent_keeps_the_waiting_message_in_the_conversation() {
        let text = "and now the printers";
        let (_temporary, mut host, mut chat) =
            connecting_chat_holding_one_unsent_message(936, text, true);

        apply_stop(
            &mut host,
            &mut chat,
            "dddddddd-eeee-4fff-8aaa-bbbbbbbbbbbb",
            true,
        );

        nothing_takes_the_stopped_chat_up_again(&host, &chat);
        assert!(chat
            .messages
            .iter()
            .any(|message| message.speaker == Speaker::User && message.text == text));
        assert!(chat
            .messages
            .iter()
            .any(|message| message.text == unsent_when_stopped_message(1)));
        assert_eq!(
            chat.status,
            ChatStatus::Failed("you stopped this chat's agent".to_owned()),
        );
    }

    #[test]
    fn explicit_stop_ends_the_agent_before_waiting_for_the_chats_save_lock() {
        let (temporary, mut host, mut chat) = test_hosted_single_chat(939);
        let _clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        let store = host.session.ownership.store.clone();
        let identity = host.session.workspace.identity.clone();
        assert!(chat.push_user_message_with_item(Some("user:an-earlier-turn"), "an earlier turn"));
        assert!(chat.has_spoken());
        let first_text = "first waiting message";
        let second_text = "second waiting message";
        let runner = claude_runner_holding(
            &host,
            &chat,
            VecDeque::from([
                PendingMessage::unsent(first_text.to_owned()),
                PendingMessage::unsent(second_text.to_owned()),
            ]),
            true,
        );
        let pid = runner_pid(&runner);
        host.session.runner = Some(runner);
        host.session.store_pending_messages().unwrap();
        assert_eq!(host_queued(&host).len(), 2);

        let process = seeddesk_wait::Process::pin(pid)
            .unwrap()
            .expect("agent process must be running before Stop");
        let claim = store
            .claim_workspace_lifecycle(
                &identity,
                seeddesk_core::lock_diagnostics::CrossProcessLockPurpose::WorkspaceFrontendDraft,
            )
            .unwrap()
            .expect("claim workspace lifecycle");
        let deadline = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
        let holder = std::thread::spawn(move || {
            let exited = process
                .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
                .unwrap();
            assert!(
                exited,
                "explicit Stop must end the agent before waiting for the chat's save lock"
            );
            drop(claim);
        });

        apply_stop(
            &mut host,
            &mut chat,
            "eeeeeeee-ffff-4aaa-8bbb-cccccccccccc",
            true,
        );
        holder.join().unwrap();

        assert!(store.read_chat_queued(&identity).unwrap().is_empty());
        for text in [first_text, second_text] {
            assert!(
                chat.messages
                    .iter()
                    .any(|message| message.speaker == Speaker::User && message.text == text),
                "missing retired waiting message {text:?}"
            );
        }
        assert!(
            !chat
                .messages
                .iter()
                .any(|message| message.text.contains("Could not give up the messages")),
            "Stop should give up both waiting messages cleanly: {:?}",
            chat.messages
        );
    }

    #[test]
    fn stopping_an_instruction_only_chat_keeps_pending_input_in_its_conversation() {
        let text = "inspect the gate before continuing";
        let (_temporary, mut host, mut chat) =
            connecting_chat_holding_one_unsent_message(937, text, false);
        assert!(chat.push_instruction_message_with_item(
            Some("instruction:repair"),
            "Repair the failed check."
        ));
        assert!(!chat.person_has_written());
        apply_stop(
            &mut host,
            &mut chat,
            "dddddddd-eeee-4fff-8aaa-bbbbbbbbbbbb",
            true,
        );
        nothing_takes_the_stopped_chat_up_again(&host, &chat);
        assert!(host
            .session
            .ownership
            .store
            .read_chat_prepared(&host.session.workspace.identity)
            .is_empty());
        assert!(chat
            .messages
            .iter()
            .any(|message| message.speaker == Speaker::User && message.text == text));
    }

    /// A wait left open in the saved conversation is closed by the next host
    /// while it starts. After an explicit Stop that would land after a window
    /// counted the conversation for a handover, and the handover is refused.
    #[test]
    fn an_explicit_stop_closes_the_provider_wait_in_the_saved_conversation() {
        for explicit in [true, false] {
            let (_temporary, mut host, mut chat) = test_hosted_single_chat(938);
            let store = host.session.ownership.store.clone();
            let identity = host.session.workspace.identity.clone();
            assert!(
                chat.push_user_message_with_item(Some("user:an-earlier-turn"), "an earlier turn")
            );
            chat.fail_turn_for_usage(
                1,
                Backend::Claude,
                UsageLimitWindowKind::Session,
                "You've hit your session limit",
            );
            assert!(open_chat_log(&store.log_path(&identity))
                .unwrap()
                .unwrap()
                .usage_limit
                .is_some());

            apply_stop(
                &mut host,
                &mut chat,
                "eeeeeeee-ffff-4aaa-8bbb-cccccccccccc",
                explicit,
            );

            assert!(chat.usage_limit.is_none());
            let saved = open_chat_log(&store.log_path(&identity)).unwrap().unwrap();
            assert_eq!(saved.usage_limit.is_none(), explicit);
            assert_eq!(
                saved.transcript_messages_total,
                chat.transcript_messages_total
            );
            assert_eq!(
                chat
                    .messages
                    .iter()
                    .any(|message| message.text == crate::host::stop::STOPPED_PROVIDER_WAIT_MESSAGE),
                explicit,
            );
        }
    }

    #[test]
    fn a_detached_retirement_keeps_the_queue_the_next_host_must_still_deliver() {
        let text = "keep this for the replacement host";
        let (_temporary, mut host, mut chat) =
            connecting_chat_holding_one_unsent_message(935, text, true);
        let store = host.session.ownership.store.clone();
        let identity = host.session.workspace.identity.clone();

        // Retirement ends the same process through the same command, but it
        // is the guardian tidying up rather than the person saying anything,
        // so the durable work belongs to the host that comes next.
        apply_stop(
            &mut host,
            &mut chat,
            "cccccccc-dddd-4eee-8fff-aaaaaaaaaaaa",
            false,
        );

        assert_eq!(store.read_chat_queued(&identity).unwrap().len(), 1);
        assert_eq!(
            chat_host_queue_recovery(
                &store,
                &identity,
                chat.agent,
                chat.transcript_messages_total,
            )
            .unwrap(),
            ChatHostQueueRecovery::SingleAgent,
        );
        assert!(!chat
            .messages
            .iter()
            .any(|message| message.text == unsent_when_stopped_message(1)));
    }

    #[test]
    fn a_reader_can_take_back_an_unsent_queued_user_message() {
        let (_temporary, mut host, mut chat) = test_hosted_single_chat(921);
        let first = PendingMessage::unsent("and now the clock".to_owned());
        let second = PendingMessage::unsent("then the tray".to_owned());
        let first_item = first.outbox_id().unwrap().to_owned();
        let second_item = second.outbox_id().unwrap().to_owned();
        host.session.runner = Some(claude_runner_holding(
            &host,
            &chat,
            VecDeque::from([first, second]),
            true,
        ));
        host.session.store_pending_messages().unwrap();

        assert!(matches!(
            host.apply(
                &mut chat,
                test_host_request(
                    "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
                    HostCommand::WithdrawQueued {
                        item: second_item.clone(),
                    },
                ),
            ),
            HostCommandReply::Applied(HostCommandOutcome::Withdrawn)
        ));
        assert_eq!(
            host.session
                .runner
                .as_ref()
                .unwrap()
                .pending
                .iter()
                .filter_map(PendingMessage::outbox_id)
                .collect::<Vec<_>>(),
            [first_item.as_str()]
        );
        assert_eq!(
            host_queued(&host)
                .iter()
                .filter_map(QueuedMessageRecord::item)
                .collect::<Vec<_>>(),
            [first_item.as_str()]
        );

        assert!(
            matches!(
                host.apply(
                    &mut chat,
                    test_host_request(
                        "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff",
                        HostCommand::WithdrawQueued { item: second_item },
                    ),
                ),
                HostCommandReply::Applied(HostCommandOutcome::Withdrawn)
            ),
            "taking the same message back again is the same success"
        );

        chat.push_user_message_with_item(Some(&first_item), "and now the clock");
        if let Some(PendingMessage::User { recorded, .. }) =
            host.session.runner.as_mut().unwrap().pending.front_mut()
        {
            *recorded = true;
        }
        assert!(matches!(
            host.apply(
                &mut chat,
                test_host_request(
                    "cccccccc-dddd-4eee-8fff-000000000000",
                    HostCommand::WithdrawQueued {
                        item: first_item,
                    },
                ),
            ),
            HostCommandReply::Applied(HostCommandOutcome::Refused(reason))
                if reason.contains("already")
        ));
    }

    #[track_caller]
    fn claude_runner_holding(
        host: &HostedChat,
        chat: &ConversationCore,
        pending: VecDeque<PendingMessage>,
        turn_active: bool,
    ) -> AgentRunner {
        let agent_identity = AgentIdentity::of_chat(chat.agent, &host.session.workspace.identity)
            .unwrap()
            .unwrap_or_else(|| {
                AgentIdentity::of_mixed_member(
                    AgentModel::ClaudeOpus,
                    &host.session.workspace.identity,
                )
                .unwrap()
            });
        let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap();
        let client = AgentClient::Claude(ClaudeClient {
            turn_active,
            ..test_claude_client(&agent_identity, process)
        });
        AgentRunner {
            pending,
            turn_epoch: 1,
            ..test_agent_runner(agent_identity, client)
        }
    }

    fn recorded_notice(item: &str, text: &str) -> PendingMessage {
        CarriedNotice {
            after_message: false,
            prompt: None,
            item: item.to_owned(),
            text: text.to_owned(),
        }
        .into_pending()
    }

    fn mixed_chat_holding_a_resume(
        chat_id: u64,
        item: &str,
        resume: &str,
    ) -> (tempfile::TempDir, HostedChat, ConversationCore) {
        let (temporary, mut host, mut chat) = test_hosted_mixed_chat(chat_id);
        let continuation = item.strip_suffix(":handover").unwrap();
        assert!(chat.push_instruction_message_with_item(Some(continuation), resume));
        let pending = PendingMessage::Handover {
            item: item.to_owned(),
            text: resume.to_owned(),
            model: AgentModel::ClaudeOpus,
            fed: chat.transcript_messages_total,
            dispatch_unknown: ProviderDispatchState::Ready,
        };
        host.session.runner = Some(claude_runner_holding(
            &host,
            &chat,
            VecDeque::from([pending]),
            false,
        ));
        chat.status = ChatStatus::Ready;
        host.session.store_pending_messages().unwrap();
        (temporary, host, chat)
    }

    /// Guards against sending waking input behind a wait resume, which let mixed-chat models open
    /// the resumed turn and answer that no message had arrived.
    #[test]
    fn every_mixed_wait_resume_takes_the_waking_input_and_its_feed_mark_across_recovery() {
        let gate = crate::host::runtime::gate_wait::RESUME_ITEM_PREFIX;
        let landing = crate::landing_wait::RESUME_ITEM_PREFIX;
        let restart = crate::restart_wait::RESUME_PREFIX;
        for (chat_id, prefix, command, heading) in [
            (
                924,
                gate,
                HostCommand::Submit {
                    text: "Inspect the test.".to_owned(),
                },
                "=== The user now writes ===",
            ),
            (
                925,
                landing,
                HostCommand::Submit {
                    text: "Inspect the test.".to_owned(),
                },
                "=== The user now writes ===",
            ),
            (
                926,
                restart,
                HostCommand::Submit {
                    text: "Inspect the test.".to_owned(),
                },
                "=== The user now writes ===",
            ),
            (
                927,
                restart,
                HostCommand::Instruction {
                    text: "Inspect the test.".to_owned(),
                },
                "=== The Mutator now writes ===",
            ),
        ] {
            let item = format!("{prefix}one:handover");
            let resume = "Mutator resumed this conversation. The person sent new input.";
            let (_temporary, mut host, mut chat) =
                mixed_chat_holding_a_resume(chat_id, &item, resume);
            let identity = host.session.workspace.identity.clone();
            let store = host.session.ownership.store.clone();
            let request = test_host_request("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", command);
            assert_eq!(
                host.apply(&mut chat, request.clone()),
                HostCommandReply::Applied(HostCommandOutcome::Message(MessageDisposition::Hold)),
                "{item}"
            );
            let queued = store.read_chat_queued(&identity).unwrap();
            assert_eq!(
                queued,
                [QueuedMessageRecord::Handover {
                    item: item.clone(),
                    text: format!("{resume}\n\n{heading}\nInspect the test."),
                    model: AgentModel::ClaudeOpus,
                    fed: chat.transcript_messages_total,
                    dispatch_unknown: ProviderDispatchState::Ready,
                }],
                "{item}"
            );
            assert_eq!(
                chat_host_queue_recovery(
                    &store,
                    &identity,
                    ChatAgent::Mixed,
                    chat.transcript_messages_total,
                )
                .unwrap(),
                ChatHostQueueRecovery::Mixed(AgentModel::ClaudeOpus),
                "{item}"
            );
            // Losing the in-memory receipt must not append the input twice.
            let mut restarted = HostedChat::new(host.session);
            assert_eq!(
                restarted.apply(&mut chat, request),
                HostCommandReply::Applied(HostCommandOutcome::Recorded),
                "{item}"
            );
            assert_eq!(store.read_chat_queued(&identity).unwrap(), queued, "{item}");
        }
    }

    /// A handover the host queued for anything but a wait's end keeps its
    /// own words: a message written meanwhile is only recorded, as in any
    /// mixed chat, and goes to whichever model is handed the turn next.
    #[test]
    fn a_mixed_handover_that_ends_no_wait_keeps_its_words() {
        let item = format!(
            "{}:handover",
            crate::portals::prepared_chat_continuation_item("one")
        );
        let (_temporary, mut host, mut chat) =
            mixed_chat_holding_a_resume(928, &item, "Prepared 1 chat for opening 1.");
        let identity = host.session.workspace.identity.clone();
        let queued = host
            .session
            .ownership
            .store
            .read_chat_queued(&identity)
            .unwrap();
        assert_eq!(
            host.apply(
                &mut chat,
                test_host_request(
                    "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
                    HostCommand::Submit {
                        text: "Inspect the test.".to_owned(),
                    },
                ),
            ),
            HostCommandReply::Applied(HostCommandOutcome::Recorded)
        );
        assert_eq!(
            host.session
                .ownership
                .store
                .read_chat_queued(&identity)
                .unwrap(),
            queued
        );
    }

    /// Guards against splitting a gate-wait resume and waking input into two turns, which caused
    /// the agent to answer about "new input" before receiving the user's words.
    #[test]
    fn a_message_takes_the_unsent_notices_ahead_of_it_into_its_turn() {
        let (_temporary, mut host, mut chat) = test_hosted_single_chat(922);
        let identity = host.session.workspace.identity.clone();
        let resume =
            "Mutator resumed this conversation from its gate wait.\nThe person sent new input.";
        assert!(chat.push_instruction_message_with_item(Some("gate-wait-resume:one"), resume));
        host.session.runner = Some(claude_runner_holding(
            &host,
            &chat,
            VecDeque::from([recorded_notice("gate-wait-resume:one", resume)]),
            false,
        ));
        host.session.store_pending_messages().unwrap();

        assert_eq!(
            host.apply(
                &mut chat,
                test_host_request(
                    "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
                    HostCommand::Submit {
                        text: "Failed".to_owned(),
                    },
                ),
            ),
            HostCommandReply::Applied(HostCommandOutcome::Message(MessageDisposition::Hold))
        );
        let pending = host.session.runner.as_ref().unwrap().pending.clone();
        assert_eq!(pending.len(), 1, "{pending:?}");
        let carrier = &pending[0];
        assert!(matches!(carrier, PendingMessage::User { text, .. } if text == "Failed"));
        assert_eq!(
            carrier.text(),
            format!("=== The Mutator wrote ===\n{resume}\n\n=== The user now writes ===\nFailed"),
            "the agent reads the notice first and then the words that woke it"
        );
        assert_eq!(
            carrier.transcript_text(),
            "Failed",
            "the conversation already shows the notice, so the message records only itself"
        );
        let durable = host
            .session
            .ownership
            .store
            .read_chat_queued(&identity)
            .unwrap();
        assert_eq!(durable.len(), 1, "{durable:?}");
        assert_eq!(
            durable[0].identities().collect::<Vec<_>>(),
            [carrier.outbox_id().unwrap(), "gate-wait-resume:one"]
        );

        // Taking the message back leaves the notice queued where it stood,
        // exactly as it was, rather than taking it back too.
        let carrier_item = carrier.outbox_id().unwrap().to_owned();
        assert_eq!(
            host.apply(
                &mut chat,
                test_host_request(
                    "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff",
                    HostCommand::WithdrawQueued { item: carrier_item },
                ),
            ),
            HostCommandReply::Applied(HostCommandOutcome::Withdrawn)
        );
        assert_eq!(
            host.session.runner.as_ref().unwrap().pending,
            [recorded_notice("gate-wait-resume:one", resume)]
        );
        assert_eq!(
            host.session
                .ownership
                .store
                .read_chat_queued(&identity)
                .unwrap(),
            [QueuedMessageRecord::Instruction {
                item: "gate-wait-resume:one".to_owned(),
                text: resume.to_owned(),
                recorded: true,
                prompt: None,
                dispatch_unknown: ProviderDispatchState::Ready,
                carried: Vec::new(),
            }]
        );
    }

    /// Only notices standing alone at the head of the outbox are carried: one
    /// behind the reader's own earlier message, or one already on its way, is
    /// left exactly as it was.
    #[test]
    fn a_message_leaves_queued_work_it_cannot_carry_where_it_is() {
        let (_temporary, mut host, mut chat) = test_hosted_single_chat(923);
        let earlier = PendingMessage::unsent("and now the clock".to_owned());
        let behind_a_message = VecDeque::from([
            earlier.clone(),
            recorded_notice("gate-wait-resume:two", "resumed"),
        ]);
        host.session.runner = Some(claude_runner_holding(
            &host,
            &chat,
            behind_a_message.clone(),
            false,
        ));
        host.session.store_pending_messages().unwrap();
        assert!(matches!(
            host.apply(
                &mut chat,
                test_host_request(
                    "cccccccc-dddd-4eee-8fff-000000000000",
                    HostCommand::Submit {
                        text: "then the tray".to_owned(),
                    },
                ),
            ),
            HostCommandReply::Applied(HostCommandOutcome::Message(MessageDisposition::Hold))
        ));
        let pending = &host.session.runner.as_ref().unwrap().pending;
        assert_eq!(pending.len(), 3);
        assert!(pending.iter().all(|message| message.carried().is_empty()));

        let on_its_way = recorded_notice("gate-wait-resume:three", "resumed");
        let mut runner =
            claude_runner_holding(&host, &chat, VecDeque::from([on_its_way.clone()]), true);
        runner.delivery_in_flight = Some(PendingDelivery {
            id: 1,
            outbox_id: "gate-wait-resume:three".to_owned(),
            disposition: MessageDisposition::Submit,
            writer_written: true,
            provider_evidence: false,
            problem_reported: false,
        });
        host.session.runner = Some(runner);
        host.session.store_pending_messages().unwrap();
        assert!(matches!(
            host.apply(
                &mut chat,
                test_host_request(
                    "dddddddd-eeee-4fff-8000-111111111111",
                    HostCommand::Submit {
                        text: "and the bell".to_owned(),
                    },
                ),
            ),
            HostCommandReply::Applied(HostCommandOutcome::Message(MessageDisposition::Hold))
        ));
        let pending = &host.session.runner.as_ref().unwrap().pending;
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0], on_its_way);
        assert!(pending[1].carried().is_empty());
    }

    #[test]
    fn outbox_recovery_finds_a_recorded_operation_after_render_history_trimmed_it() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000041";
        let mut recorder = store
            .create_recorder(&test_created_record(identity, 1))
            .unwrap();
        recorder
            .record(&TranscriptRecord::User {
                item: Some("user:durable-old".to_owned()),
                text: "do this once".to_owned(),
                at_unix_ms: Some(2),
            })
            .unwrap();
        for index in 0..MAX_RETAINED_TRANSCRIPT_MESSAGES + 32 {
            recorder
                .record(&TranscriptRecord::System {
                    text: format!("later-{index}"),
                    at_unix_ms: Some(3 + index as u64),
                })
                .unwrap();
        }
        drop(recorder);
        let loaded = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
        assert!(
            message_position(&loaded.messages, "user:durable-old", Speaker::User).is_none(),
            "the test must actually evict the old operation from rendered memory"
        );

        let mut queued = [user_queued("user:durable-old", "do this once", false)];
        assert!(reconcile_queued_transcript_operations(
            &store.log_path(identity),
            identity,
            &mut queued
        )
        .unwrap());
        assert!(matches!(
            queued[0],
            QueuedMessageRecord::User { recorded: true, .. }
        ));
    }

    /// Guards against outbox/transcript representation mismatch on trailing newlines or control
    /// characters so provider recovery recognizes the message as already recorded instead of
    /// refusing.
    #[test]
    fn outbox_recovery_reads_the_transcript_in_the_form_the_outbox_keeps() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000043";
        let written = "\u{1b}[31merror\u{1b}[0m: the gate failed\r\n\tsee the log\n";
        let mut recorder = store
            .create_recorder(&test_created_record(identity, 1))
            .unwrap();
        recorder
            .record(&TranscriptRecord::Instruction {
                item: Some("instruction:raw".to_owned()),
                text: written.to_owned(),
                at_unix_ms: Some(2),
                solo_catch_up: false,
            })
            .unwrap();
        drop(recorder);
        store
            .write_chat_queued(
                identity,
                &[QueuedMessageRecord::Instruction {
                    item: "instruction:raw".to_owned(),
                    text: written.to_owned(),
                    recorded: false,
                    prompt: None,
                    dispatch_unknown: ProviderDispatchState::Ready,
                    carried: Vec::new(),
                }],
            )
            .unwrap();

        let mut queued = store.read_chat_queued(identity).unwrap();
        assert!(
            matches!(&queued[..], [QueuedMessageRecord::Instruction { text, .. }] if text != written),
            "the outbox must actually keep a different form for this to test anything"
        );
        assert!(reconcile_queued_transcript_operations(
            &store.log_path(identity),
            identity,
            &mut queued
        )
        .unwrap());
        assert!(matches!(
            queued[0],
            QueuedMessageRecord::Instruction { recorded: true, .. }
        ));
    }

    #[test]
    fn outbox_recovery_rejects_a_claimed_or_conflicting_transcript_phase() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000042";
        let mut recorder = store
            .create_recorder(&test_created_record(identity, 1))
            .unwrap();
        recorder
            .record(&TranscriptRecord::User {
                item: Some("user:one".to_owned()),
                text: "original".to_owned(),
                at_unix_ms: Some(2),
            })
            .unwrap();
        drop(recorder);

        let mut absent = [user_queued("user:absent", "never journaled", true)];
        assert!(reconcile_queued_transcript_operations(
            &store.log_path(identity),
            identity,
            &mut absent
        )
        .is_err());

        let mut conflicting = [user_queued("user:one", "different payload", false)];
        assert!(reconcile_queued_transcript_operations(
            &store.log_path(identity),
            identity,
            &mut conflicting
        )
        .is_err());
    }

    #[test]
    fn hosted_dispatch_resolutions_unpause_and_advance_the_exact_durable_queue() {
        for (index, action, initial_state, retained_front) in [
            (0_u64, "resend", ProviderDispatchState::Unknown, "first"),
            (1, "accept", ProviderDispatchState::Unknown, "second"),
            (2, "drop", ProviderDispatchState::Refused, "second"),
        ] {
            let (_temporary, mut host, mut chat) = test_hosted_single_chat(813 + index);
            let identity = host.session.workspace.identity.clone();
            let first_item = format!("user:dispatch-{action}-first");
            let second_item = format!("user:dispatch-{action}-second");
            assert!(chat.push_user_message_with_item(
                Some(first_item.as_str()),
                "the provider may already have this operation",
            ));
            let queued = vec![
                QueuedMessageRecord::User {
                    item: first_item.clone(),
                    text: "the provider may already have this operation".to_owned(),
                    recorded: true,
                    prompt: None,
                    dispatch_unknown: initial_state,
                    carried: Vec::new(),
                },
                user_queued(
                    &second_item,
                    "the next operation must not stay stranded",
                    false,
                ),
            ];
            host.session
                .ownership
                .store
                .write_chat_queued(&identity, &queued)
                .unwrap();
            let mut runner = claude_runner_holding(
                &host,
                &chat,
                VecDeque::from([
                    pending_user(
                        &first_item,
                        "the provider may already have this operation",
                        true,
                        initial_state,
                    ),
                    pending_user(
                        &second_item,
                        "the next operation must not stay stranded",
                        false,
                        ProviderDispatchState::Ready,
                    ),
                ]),
                false,
            );
            runner.turn_epoch = 0;
            host.session.runner = Some(runner);
            let mut runtime = test_runtime_socket(host, chat, "i-44-09abcdef.sock");
            runtime.core.status = ChatStatus::Failed(
                "provider delivery is paused for an explicit decision".to_owned(),
            );

            // The bare verb has to resolve it: a reader whose chat is paused
            // cannot be asked to retype a hundred opaque characters. Naming
            // the operation is still accepted, and both are exercised here.
            let typed = if action == "accept" {
                format!("/dispatch {action}")
            } else {
                format!("/dispatch {action} {first_item}")
            };
            runtime.execute_dispatch(&typed).unwrap();
            assert_eq!(runtime.core.status, ChatStatus::Ready, "action={action}");
            runtime.tick();
            let runner = runtime.host.session.runner.as_ref().unwrap();
            let expected_item = if retained_front == "first" {
                first_item.as_str()
            } else {
                second_item.as_str()
            };
            assert_eq!(
                runner.pending.front().and_then(PendingMessage::outbox_id),
                Some(expected_item),
                "action={action}",
            );
            assert!(runner.delivery_in_flight.is_some(), "action={action}");
            assert_eq!(
                runtime.core.messages.len(),
                if action == "resend" { 1 } else { 2 },
                "action={action}",
            );
        }
    }

    #[test]
    fn a_fresh_host_uses_the_full_durable_transcript_as_its_receipt_authority() {
        let (_temporary, mut host, mut chat) = test_hosted_mixed_chat(802);
        let request_id = "22222222-3333-4444-8555-666666666666";
        let original = test_host_request(
            request_id,
            HostCommand::Submit {
                text: "the durable operation".to_owned(),
            },
        );
        let prefix = original.item_prefix();
        assert!(matches!(
            host.apply(&mut chat, original.clone()),
            HostCommandReply::Applied(HostCommandOutcome::Recorded)
        ));
        chat.apply_and_record(TranscriptRecord::System {
            text: "newer projection-only tail".to_owned(),
            at_unix_ms: None,
        });
        chat.trim_retained_transcript_to(1, MAX_RETAINED_TRANSCRIPT_BYTES);
        assert!(chat.messages.iter().all(|message| !message
            .item_id
            .as_deref()
            .is_some_and(|item| item.starts_with(&prefix))));

        let unseen = test_host_request(
            "99999999-aaaa-4bbb-8ccc-dddddddddddd",
            HostCommand::Submit {
                text: "a genuinely new operation".to_owned(),
            },
        );
        let log_path = host
            .session
            .ownership
            .store
            .log_path(&host.session.workspace.identity);
        let hidden_log = log_path.with_extension("hidden-for-host-index-test");
        fs::rename(&log_path, &hidden_log).unwrap();
        assert_eq!(
            host.durable_command(
                &chat,
                unseen.item_scope(),
                &unseen.item_prefix(),
                &unseen.item(),
                StableCommandSpeaker::User,
                "a genuinely new operation",
            )
            .unwrap(),
            StableUserOperation::Absent,
            "a definite bounded-index miss must not touch the unbounded transcript"
        );
        assert!(
            host.durable_command(
                &chat,
                original.item_scope(),
                &original.item_prefix(),
                &original.item(),
                StableCommandSpeaker::User,
                "the durable operation",
            )
            .is_err(),
            "a possible historical match must still consult durable authority"
        );
        fs::rename(&hidden_log, &log_path).unwrap();

        let session = host.session;
        let mut restarted = HostedChat::new(session);
        assert_eq!(
            restarted.apply(&mut chat, original),
            HostCommandReply::Applied(HostCommandOutcome::Recorded),
            "receipt eviction or host restart must not append a trimmed durable operation"
        );

        let session = restarted.session;
        let mut restarted = HostedChat::new(session);
        let conflict = test_host_request(
            request_id,
            HostCommand::Instruction {
                text: "reuse the UUID for another command".to_owned(),
            },
        );
        assert!(matches!(
            restarted.apply(&mut chat, conflict),
            HostCommandReply::Applied(HostCommandOutcome::Refused(reason))
                if reason.contains("different durable operation")
        ));
        let loaded = open_chat_log(
            &restarted
                .session
                .ownership
                .store
                .log_path(&restarted.session.workspace.identity),
        )
        .unwrap()
        .unwrap();
        assert!(loaded.host_command_index.maybe_contains(&prefix));
        assert_eq!(
            loaded
                .messages
                .iter()
                .filter(|message| message
                    .item_id
                    .as_deref()
                    .is_some_and(|item| item.starts_with(&prefix)))
                .count(),
            1
        );
    }

    #[test]
    fn instruction_retry_after_commit_uses_a_fresh_core_and_host_without_duplication() {
        let (_temporary, mut host, mut chat) = test_hosted_mixed_chat(806);
        let request = test_host_request(
            "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
            HostCommand::Instruction {
                text: "durably inspect the crash boundary".to_owned(),
            },
        );
        let prefix = request.item_prefix();
        assert_eq!(
            host.apply(&mut chat, request.clone()),
            HostCommandReply::Applied(HostCommandOutcome::Recorded)
        );

        // Lose every process-memory receipt and projection exactly after the
        // transcript append but before the caller observes a response.
        let identity = host.session.workspace.identity.clone();
        let store = host.session.ownership.store.clone();
        let loaded = open_chat_log(&store.log_path(&identity)).unwrap().unwrap();
        let mut fresh_core = ConversationCore::new(ChatAgent::Mixed);
        fresh_core.host_command_index = loaded.host_command_index;
        fresh_core.transcript_base = loaded.transcript_base;
        fresh_core.transcript_messages_total = loaded.transcript_messages_total;
        let session = host.session;
        let mut restarted = HostedChat::new(session);
        assert_eq!(
            restarted.apply(&mut fresh_core, request.clone()),
            HostCommandReply::Applied(HostCommandOutcome::Recorded),
            "the durable item, not an in-memory receipt, must authorize replay"
        );
        let reloaded = open_chat_log(&store.log_path(&identity)).unwrap().unwrap();
        assert_eq!(
            reloaded
                .messages
                .iter()
                .filter(|message| message
                    .item_id
                    .as_deref()
                    .is_some_and(|item| item.starts_with(&prefix)))
                .count(),
            1
        );

        let conflict = test_host_request(
            &request.request_id,
            HostCommand::Instruction {
                text: "different semantics under the same UUID".to_owned(),
            },
        );
        assert!(matches!(
            restarted.apply(&mut fresh_core, conflict),
            HostCommandReply::Rejected(reason) if reason.contains("different operation")
        ));
    }

    #[test]
    fn handover_retry_after_fresh_store_open_replays_the_durable_feed_mark() {
        let (_temporary, host, _chat) = test_hosted_mixed_chat(807);
        let request = test_host_request(
            "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff",
            HostCommand::Handover {
                text: "continue from the exact durable boundary".to_owned(),
                model: AgentModel::CodexSol,
                fed: 0,
            },
        );
        let item = request.item();
        let store = host.session.ownership.store.clone();
        let identity = host.session.workspace.identity.clone();
        let mut roster = MixedRoster::empty();
        roster.entry(AgentModel::CodexSol).last_handover = Some(item.clone());
        store.write_mixed_roster(&identity, &roster).unwrap();

        // A new store object and new HostedChat have no receipt memory from
        // the process which committed the feed mark.
        let reopened = independently_reopened_chat_store(&store);
        let mut session = host.session;
        session.roster = Some(reopened.read_mixed_roster(&identity).unwrap());
        let mut restarted = HostedChat::new(session);
        let mut fresh_core = ConversationCore::new(ChatAgent::Mixed);
        fresh_core.transcript_messages_total = 4;
        let conflict = test_host_request(
            &request.request_id,
            HostCommand::Handover {
                text: "reuse with a changed model".to_owned(),
                model: AgentModel::ClaudeOpus,
                fed: 0,
            },
        );
        assert!(matches!(
            restarted.completed_or_pending_handover(
                conflict.item_scope(),
                &conflict.item_prefix(),
                &conflict.item(),
                &conflict.command,
            ),
            Some(HostCommandOutcome::Refused(reason)) if reason.contains("different completed handover")
        ));
        assert_eq!(
            restarted.apply(&mut fresh_core, request.clone()),
            HostCommandReply::Applied(HostCommandOutcome::HandoverQueued)
        );
        assert_eq!(
            restarted
                .session
                .roster
                .as_ref()
                .unwrap()
                .members
                .iter()
                .filter(|member| member.last_handover.as_deref() == Some(item.as_str()))
                .count(),
            1,
            "replay must not advance or duplicate a durable handover"
        );
        assert_eq!(restarted.session.durable_pending_message_count(), 0);
    }

    #[test]
    fn real_writer_pressure_retries_one_durable_message_exactly_once() {
        let (_temporary, mut host, mut chat) = test_hosted_single_chat(811);
        let identity = host.session.workspace.identity.clone();
        let agent_identity = AgentIdentity::of_chat(chat.agent, &identity)
            .unwrap()
            .unwrap();
        let mut sleeper = Command::new("/bin/sleep");
        sleeper.arg("infinity");
        let mut process = AgentProcess::start(sleeper, Backend::Claude).unwrap();
        let (writes, queued_writes) = mpsc::sync_channel(1);
        writes
            .try_send(AgentWrite {
                bytes: b"occupied".to_vec(),
                diagnostic_fence: None,
                delivery_id: None,
            })
            .unwrap();
        process.input = AgentInput {
            writes,
            pending_fence: None,
            next_delivery_id: 1,
        };
        let client = AgentClient::Claude(ClaudeClient {
            turn_active: false,
            ..test_claude_client(&agent_identity, process)
        });
        host.session.runner = Some(AgentRunner {
            session_recorded: false,
            ..test_agent_runner(agent_identity, client)
        });
        chat.status = ChatStatus::Ready;

        let reply = host.apply(
            &mut chat,
            test_host_request(
                "11111111-2222-4333-8444-555555555555",
                HostCommand::Submit {
                    text: "survive ordinary global writer pressure".to_owned(),
                },
            ),
        );
        assert!(matches!(
            reply,
            HostCommandReply::Applied(HostCommandOutcome::Message(MessageDisposition::Hold))
        ));
        let runner = host.session.runner.as_ref().unwrap();
        assert_eq!(runner.turn_epoch, 0);
        assert!(matches!(
            runner.pending.front(),
            Some(PendingMessage::User {
                recorded: false,
                dispatch_unknown: ProviderDispatchState::Ready,
                ..
            })
        ));
        assert!(chat.messages.is_empty());
        assert!(host.session.dispatch_waiting_message(&mut chat).unwrap());
        assert_eq!(chat.status, ChatStatus::Ready);
        let runner = host.session.runner.as_ref().unwrap();
        assert_eq!(runner.turn_epoch, 1);
        assert!(runner.delivery_in_flight.is_none());
        assert!(matches!(
            runner.pending.front(),
            Some(PendingMessage::User {
                recorded: true,
                dispatch_unknown: ProviderDispatchState::Ready,
                ..
            })
        ));
        assert!(matches!(
            &runner.client,
            AgentClient::Claude(client) if client.process.input.pending_fence.is_none()
        ));

        drop(queued_writes.try_recv().unwrap());
        host.session.provider_admission_retry.next_attempt =
            Some(seeddesk_core::clock::behaviour() - Duration::from_millis(1));
        assert!(host.session.dispatch_waiting_message(&mut chat).unwrap());
        let admitted = queued_writes.try_recv().unwrap();
        assert_eq!(
            admitted.delivery_id,
            Some(2),
            "the rejected pre-admission attempt consumes only its local transport ID"
        );
        assert_eq!(admitted.diagnostic_fence, Some(2));
        let runner = host.session.runner.as_ref().unwrap();
        assert_eq!(runner.turn_epoch, 2);
        assert!(runner.delivery_in_flight.is_some());
        assert!(matches!(
            runner.pending.front(),
            Some(PendingMessage::User {
                dispatch_unknown: ProviderDispatchState::Unknown,
                ..
            })
        ));
        assert!(
            !host.session.dispatch_waiting_message(&mut chat).unwrap(),
            "an admitted retry cannot be submitted twice before acknowledgement"
        );
        assert_eq!(chat.messages.len(), 1);
    }

    #[test]
    fn discard_pending_dispatches_refuses_while_delivery_is_in_flight() {
        let (_temporary, mut host, mut chat) = test_hosted_single_chat(929);
        let identity = host.session.workspace.identity.clone();
        let first_item = "user:in-flight-head".to_owned();
        let follower_item = "user:in-flight-follower".to_owned();
        assert!(chat.push_user_message_with_item(Some(&first_item), "head in flight"));
        let mut runner = claude_runner_holding(
            &host,
            &chat,
            VecDeque::from([
                pending_user(
                    &first_item,
                    "head in flight",
                    true,
                    ProviderDispatchState::Unknown,
                ),
                pending_user(
                    &follower_item,
                    "queued behind in-flight delivery",
                    false,
                    ProviderDispatchState::Ready,
                ),
            ]),
            true,
        );
        runner.delivery_in_flight = Some(crate::host::runtime::PendingDelivery {
            id: 7,
            outbox_id: first_item,
            disposition: MessageDisposition::Submit,
            writer_written: false,
            provider_evidence: false,
            problem_reported: false,
        });
        host.session.runner = Some(runner);
        host.session.store_pending_messages().unwrap();

        let error = host
            .session
            .discard_pending_dispatches(&mut chat)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("still in flight"),
            "{error:#}"
        );
        assert_eq!(host.session.runner.as_ref().unwrap().pending.len(), 2);
        assert_eq!(
            host.session
                .ownership
                .store
                .read_chat_queued(&identity)
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            chat.messages.len(),
            1,
            "refusing an in-flight discard must not append followers prematurely"
        );
    }
}

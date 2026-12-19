use super::{
    gate_wait::GateWaitWaker, provider_writer_admission_was_rejected, ChatSession, PendingMessage,
};
use crate::{
    diagnostic_line, durable_host_command_operation, ensure_mixed_history_attachment,
    mixed_history_note, retained_host_command_operation, solo_catch_up_prompt, AgentModel,
    ChatStatus, ConversationCore, DurableHostStop, HostCommand, HostCommandAdmission,
    HostCommandItemScope, HostCommandOutcome, HostCommandReceipts, HostCommandReply,
    HostCommandRequest, MessageDisposition, ProviderDispatchState, StableCommandSpeaker,
    StableUserOperation, TranscriptRecord,
};
use anyhow::{ensure, Context, Result};
use std::ops::{Deref, DerefMut};

/// The conversation policy and provider session owned by one isolated chat
/// host. Frontends receive only bounded snapshots and submit mutations over
/// authenticated host IPC.
pub struct HostedChat {
    pub session: ChatSession,
    receipts: HostCommandReceipts,
}

/// Admitted conversation command ticket held across compound setup (e.g. starting a provider
/// process) before queuing.
/// Prevents the transport deadline from splitting one accepted operation in two.
pub struct AdmittedHostCommand {
    request: HostCommandRequest,
}

impl AdmittedHostCommand {
    pub(in crate::host::runtime) fn item(&self) -> String {
        self.request.item()
    }

    /// Bind Git's outcome to an admitted merge instruction. Admission keeps
    /// the immutable intent fingerprint in the receipt; only its eventual
    /// instruction text changes, never the UUID, deadline or command kind.
    pub(in crate::host::runtime) fn bind_instruction_text(&mut self, text: String) -> Result<()> {
        let HostCommand::Instruction {
            text: admitted_text,
        } = &mut self.request.command
        else {
            anyhow::bail!("only an admitted instruction may bind outcome text");
        };
        *admitted_text = text;
        Ok(())
    }
}

pub enum HostCommandReservation {
    Admitted(AdmittedHostCommand),
    Settled(HostCommandReply),
}

impl HostedChat {
    pub fn new(session: ChatSession) -> Self {
        Self {
            session,
            receipts: HostCommandReceipts::default(),
        }
    }

    pub fn restore_durable_stop(&mut self, stop: DurableHostStop) {
        self.receipts.restore_stop(stop);
    }

    pub fn apply(
        &mut self,
        core: &mut ConversationCore,
        request: HostCommandRequest,
    ) -> HostCommandReply {
        self.apply_with_precommit(core, request, || Ok(()))
    }

    /// Execute `precommit` only after strict UUID admission and before the
    /// semantic mutation. Stop uses it to atomically publish inactive owner
    /// state plus its durable receipt before terminating any process.
    pub fn apply_with_precommit(
        &mut self,
        core: &mut ConversationCore,
        request: HostCommandRequest,
        precommit: impl FnOnce() -> Result<()>,
    ) -> HostCommandReply {
        let admitted = match self.reserve(request) {
            HostCommandReservation::Admitted(admitted) => admitted,
            HostCommandReservation::Settled(reply) => return reply,
        };
        self.apply_admitted_with_precommit(core, admitted, precommit, None, None)
    }

    pub(in crate::host::runtime) fn apply_stop_with_claim(
        &mut self,
        core: &mut ConversationCore,
        request: HostCommandRequest,
        claim: &crate::WorkspaceLifecycleClaim,
        precommit: impl FnOnce() -> Result<()>,
    ) -> HostCommandReply {
        let admitted = match self.reserve(request) {
            HostCommandReservation::Admitted(admitted) => admitted,
            HostCommandReservation::Settled(reply) => return reply,
        };
        self.apply_admitted_with_precommit(core, admitted, precommit, None, Some(claim))
    }

    pub fn reserve(&mut self, request: HostCommandRequest) -> HostCommandReservation {
        match self.receipts.admit(
            &request,
            crate::host::wire::REQUEST_LIFETIME.wall_unix_millis(),
        ) {
            HostCommandAdmission::Replay(outcome) => {
                HostCommandReservation::Settled(HostCommandReply::Replayed(outcome))
            }
            HostCommandAdmission::Reject(reason) => {
                HostCommandReservation::Settled(HostCommandReply::Rejected(reason))
            }
            HostCommandAdmission::Execute => {
                HostCommandReservation::Admitted(AdmittedHostCommand { request })
            }
        }
    }

    pub fn apply_admitted(
        &mut self,
        core: &mut ConversationCore,
        admitted: AdmittedHostCommand,
    ) -> HostCommandReply {
        self.apply_admitted_with_precommit(core, admitted, || Ok(()), None, None)
    }

    /// Only a still-fenced internal handover may cover an older transcript ordinal.
    pub(in crate::host::runtime) fn apply_prepared_handover(
        &mut self,
        core: &mut ConversationCore,
        request: HostCommandRequest,
        preparation: Option<&super::PendingHandoverPreparation>,
    ) -> HostCommandReply {
        let admitted = match self.reserve(request) {
            HostCommandReservation::Admitted(admitted) => admitted,
            HostCommandReservation::Settled(reply) => return reply,
        };
        self.apply_admitted_with_precommit(core, admitted, || Ok(()), preparation, None)
    }

    fn apply_admitted_with_precommit(
        &mut self,
        core: &mut ConversationCore,
        admitted: AdmittedHostCommand,
        precommit: impl FnOnce() -> Result<()>,
        preparation: Option<&super::PendingHandoverPreparation>,
        stop_claim: Option<&crate::WorkspaceLifecycleClaim>,
    ) -> HostCommandReply {
        let request = admitted.request;
        // The wire admission revokes hunt authority before dispatching any
        // personal input. Do not acquire the claims lock again for Submit.
        let prepared_feed = preparation.is_some_and(|fence| fence.authorizes(&request));
        if let Err(error) = precommit() {
            return HostCommandReply::Retry(format!("{error:#}"));
        }
        let item_scope = request.item_scope();
        let item_prefix = request.item_prefix();
        let item = request.item();
        match self.execute(
            core,
            item_scope,
            &item_prefix,
            &item,
            request.command,
            (prepared_feed, stop_claim),
        ) {
            Ok(outcome) => {
                self.receipts.complete(&request.request_id, outcome.clone());
                HostCommandReply::Applied(outcome)
            }
            Err(error) => HostCommandReply::Retry(format!("{error:#}")),
        }
    }

    fn execute(
        &mut self,
        core: &mut ConversationCore,
        item_scope: HostCommandItemScope,
        item_prefix: &str,
        item: &str,
        command: HostCommand,
        authority: (bool, Option<&crate::WorkspaceLifecycleClaim>),
    ) -> Result<HostCommandOutcome> {
        let (prepared_feed, stop_claim) = authority;
        match command {
            HostCommand::Submit { text } => {
                // User-submitted messages temporarily clear the usage-limit wait for this
                // admission.
                // Save and restore prior state if refused or uncommitted so failed overrides do not
                // cancel automatic continuation.
                let usage_before = core.usage_limit;
                let status_before = core.status.clone();
                if usage_before.is_some() && core.status.waits_for_provider() {
                    core.clear_usage_limit();
                    // A provider ended to move the chat to another account
                    // still reads as ready; its replacement takes the message.
                    core.status = if self.session.runner.as_ref().is_some_and(|runner| {
                        !runner.stream_ended && runner.client.ready_for_input()
                    }) {
                        ChatStatus::Ready
                    } else {
                        ChatStatus::Connecting
                    };
                }
                let result = self.submit(core, item_scope, item_prefix, item, text);
                if !matches!(&result, Ok(outcome) if outcome.accepted()) {
                    core.usage_limit = usage_before;
                    core.status = status_before;
                }
                let outcome = result?;
                self.note_message_posted(&outcome);
                Ok(outcome)
            }
            HostCommand::Instruction { text } => {
                self.instruct(core, item_scope, item_prefix, item, text)
            }
            HostCommand::Handover { text, model, fed } => {
                let outcome = self.queue_handover(
                    core,
                    item_scope,
                    item_prefix,
                    item,
                    text,
                    model,
                    fed,
                    prepared_feed,
                )?;
                self.note_message_posted(&outcome);
                Ok(outcome)
            }
            HostCommand::WithdrawQueued { item } => {
                self.session.withdraw_queued_user_message(core, &item)
            }
            HostCommand::Stop { explicit } => {
                self.session.stop_with_claim(core, explicit, stop_claim);
                Ok(HostCommandOutcome::Stopped)
            }
        }
    }

    /// Resets the build-broker gate failure count on any accepted user message (new turn, steer, or
    /// queued outbox).
    /// Refused messages were never posted and leave the failure count unchanged.
    pub fn note_message_posted(&self, outcome: &HostCommandOutcome) {
        if outcome.accepted() {
            self.session.build_broker.forget_gate_failures();
        }
    }

    pub fn durable_command(
        &self,
        core: &ConversationCore,
        item_scope: HostCommandItemScope,
        item_prefix: &str,
        item: &str,
        speaker: StableCommandSpeaker,
        text: &str,
    ) -> Result<StableUserOperation> {
        match retained_host_command_operation(
            &core.messages,
            item_scope,
            item_prefix,
            item,
            speaker,
            text,
        ) {
            StableUserOperation::Absent
                if item_scope == HostCommandItemScope::GeneratedPrefix
                    && !core.host_command_index.maybe_contains(item_prefix) =>
            {
                Ok(StableUserOperation::Absent)
            }
            StableUserOperation::Absent => durable_host_command_operation(
                &self
                    .session
                    .ownership
                    .store
                    .log_path(&self.session.workspace.identity),
                &self.session.workspace.identity,
                item_scope,
                item_prefix,
                item,
                speaker,
                text,
            ),
            operation => Ok(operation),
        }
    }

    fn pending_command(
        &self,
        item_scope: HostCommandItemScope,
        item_prefix: &str,
        item: &str,
        command: &HostCommand,
    ) -> Option<HostCommandOutcome> {
        let mut matching = self
            .session
            .runner
            .as_ref()?
            .pending
            .iter()
            .filter(|pending| {
                pending
                    .outbox_id()
                    .is_some_and(|queued| item_scope.matches(queued, item_prefix, item))
            });
        let pending = matching.next()?;
        if matching.next().is_some() {
            return Some(HostCommandOutcome::Refused(
                "this request UUID names more than one durable outbox operation".to_owned(),
            ));
        }
        if pending.outbox_id() != Some(item) {
            return Some(HostCommandOutcome::Refused(
                "this request UUID already names a different durable outbox operation".to_owned(),
            ));
        }
        let exact = match (pending, command) {
            (
                PendingMessage::User { text, .. },
                HostCommand::Submit {
                    text: expected_text,
                },
            ) => text == expected_text,
            (
                PendingMessage::Instruction { text, .. },
                HostCommand::Instruction {
                    text: expected_text,
                },
            ) => text == expected_text,
            (
                PendingMessage::Handover {
                    text, model, fed, ..
                },
                HostCommand::Handover {
                    text: expected_text,
                    model: expected_model,
                    fed: expected_fed,
                },
            ) => text == expected_text && model == expected_model && fed == expected_fed,
            _ => false,
        };
        Some(if exact {
            match command {
                HostCommand::Handover { .. } => HostCommandOutcome::HandoverQueued,
                HostCommand::Submit { .. } | HostCommand::Instruction { .. } => {
                    HostCommandOutcome::Message(MessageDisposition::Hold)
                }
                HostCommand::WithdrawQueued { .. } | HostCommand::Stop { .. } => {
                    HostCommandOutcome::Refused(
                        "a withdraw or stop command cannot be a durable outbox operation"
                            .to_owned(),
                    )
                }
            }
        } else {
            HostCommandOutcome::Refused(
                "this request UUID conflicts with its durable outbox payload".to_owned(),
            )
        })
    }

    pub fn completed_or_pending_handover(
        &self,
        item_scope: HostCommandItemScope,
        item_prefix: &str,
        item: &str,
        command: &HostCommand,
    ) -> Option<HostCommandOutcome> {
        if let Some(outcome) = self.pending_command(item_scope, item_prefix, item, command) {
            return Some(outcome);
        }
        let mut matching = self
            .session
            .roster
            .as_ref()?
            .members
            .iter()
            .filter(|member| {
                member
                    .last_handover
                    .as_deref()
                    .is_some_and(|queued| item_scope.matches(queued, item_prefix, item))
            });
        let recorded = matching.next()?;
        if matching.next().is_some() {
            return Some(HostCommandOutcome::Refused(
                "this request UUID names more than one completed handover".to_owned(),
            ));
        }
        Some(if recorded.last_handover.as_deref() == Some(item) {
            HostCommandOutcome::HandoverQueued
        } else {
            HostCommandOutcome::Refused(
                "this request UUID already names a different completed handover".to_owned(),
            )
        })
    }

    fn submit(
        &mut self,
        core: &mut ConversationCore,
        item_scope: HostCommandItemScope,
        item_prefix: &str,
        item: &str,
        text: String,
    ) -> Result<HostCommandOutcome> {
        match self.durable_command(
            core,
            item_scope,
            item_prefix,
            item,
            StableCommandSpeaker::User,
            &text,
        )? {
            StableUserOperation::Exact => {
                // Settle any unfinished directory fence from a prior attempt before accepting a
                // replay.
                self.session.ownership.store.ensure_sidecars_durable()?;
                if let Some(HostCommandOutcome::Refused(reason)) = self.pending_command(
                    item_scope,
                    item_prefix,
                    item,
                    &HostCommand::Submit { text: text.clone() },
                ) {
                    return Ok(HostCommandOutcome::Refused(reason));
                }
                if core.agent.is_mixed() {
                    self.record_mixed_opening_followups(core)?;
                }
                return Ok(HostCommandOutcome::Recorded);
            }
            StableUserOperation::Conflict => {
                return Ok(HostCommandOutcome::Refused(
                    "this request UUID already names a different durable operation".to_owned(),
                ))
            }
            StableUserOperation::Absent => {}
        }
        if core.agent.is_mixed() {
            return self.submit_to_mixed(core, item, text);
        }
        if let Some(outcome) = self.pending_command(
            item_scope,
            item_prefix,
            item,
            &HostCommand::Submit { text: text.clone() },
        ) {
            self.session.ownership.store.ensure_sidecars_durable()?;
            return Ok(outcome);
        }
        let prompt = match self.solo_catch_up_for(core, &text)? {
            Some(prompt) => Some(prompt),
            None => core.duplicate_prompt_for(&text)?,
        };
        let mut message = PendingMessage::with_prompt_and_item(text, prompt, item.to_owned());
        if !core.has_agent_input() {
            message.carry(
                self.session
                    .ownership
                    .store
                    .parent_messages_for_opening(&self.session.workspace.identity)?,
            );
        }
        // First-turn program chats have no provider yet; record the message in the transcript and
        // durable outbox so a fallback model reads it if the program fails.
        // Validate/encode the text against the model the chat would start.
        let backend = match self
            .session
            .runner
            .as_ref()
            .map(|runner| runner.identity.backend)
        {
            Some(backend) => Some(backend),
            None if self.session.a_program_holds_this_turn() => core.agent.backend(),
            None => None,
        };
        let Some(_backend) = backend else {
            return Ok(HostCommandOutcome::Refused(
                "no agent runs this chat".to_owned(),
            ));
        };
        if self.session.a_program_holds_this_turn() {
            return self
                .session
                .queue_message_while_a_program_holds_the_turn(core, &message);
        }
        // Never block the user from writing on an unresolved outbox delivery; writing again drops
        // pending undelivered dispatches in favor of the new message.
        if self.session.unknown_dispatch().is_some() {
            match self.session.discard_pending_dispatches(core) {
                Ok(discarded) if !discarded.is_empty() => {
                    core.apply_and_record(TranscriptRecord::Failure {
                        text: discarded_dispatch_report(&discarded),
                        at_unix_ms: None,
                    });
                    core.status = ChatStatus::Ready;
                }
                Ok(_) => {}
                Err(error) => {
                    return Err(error)
                        .context("the unsent messages ahead of this one could not be cleared");
                }
            }
        }
        let outcome = self.queue_submitted_message(message)?;
        self.session.review_waits_for_person = false;
        Ok(outcome)
    }

    /// Builds the catch-up prompt for `text` when leaving mixed mode while other models' messages
    /// are still owed (`solo_catch_up_prompt`).
    /// Returns `None` once caught up or while a user message carrying the catch-up is still queued.
    fn solo_catch_up_for(&self, core: &ConversationCore, text: &str) -> Result<Option<String>> {
        self.solo_catch_up_before(core, "=== The user now writes ===", text)
    }

    /// The same catch-up, ending in `message` under `heading`: the user's
    /// words, or a continuation the Mutator resumes the solo model with.
    pub(in crate::host::runtime) fn solo_catch_up_before(
        &self,
        core: &ConversationCore,
        heading: &str,
        message: &str,
    ) -> Result<Option<String>> {
        let Some(solo) = core.owed_solo_catch_up() else {
            return Ok(None);
        };
        if self.session.runner.as_ref().is_some_and(|runner| {
            runner
                .pending
                .iter()
                .any(|pending| matches!(pending, PendingMessage::User { .. }))
        }) {
            return Ok(None);
        }
        let history_gaps = core.mixed_handover_history_gaps(solo.fed, solo.at);
        let history_note = if history_gaps > 0 {
            let history = ensure_mixed_history_attachment(
                &self.session.ownership.store,
                &self.session.workspace.identity,
            )?;
            Some(mixed_history_note(history_gaps, &history))
        } else {
            None
        };
        Ok(Some(solo_catch_up_prompt(
            &core.messages,
            solo.fed.saturating_sub(core.transcript_base),
            solo.at.saturating_sub(core.transcript_base),
            solo.model,
            core.duplicated_message_boundary(),
            history_note.as_deref(),
            heading,
            message,
        )))
    }

    /// Records a mixed-chat message to the transcript first (independent of any model), then queues
    /// it only if a model turn is running or starting (`Steer`/`Hold`).
    /// Between handovers nothing is sent; this path must never open a new turn on its own (see
    /// `ChatSession::send`).
    fn submit_to_mixed(
        &mut self,
        core: &mut ConversationCore,
        item: &str,
        text: String,
    ) -> Result<HostCommandOutcome> {
        if !core.push_user_message_with_item(Some(item), &text) {
            return Ok(HostCommandOutcome::Refused(
                "the message could not be recorded durably".to_owned(),
            ));
        }
        self.record_mixed_opening_followups(core)?;
        if self
            .session
            .include_input_in_wait_resume(core, GateWaitWaker::Person, &text)?
        {
            return Ok(HostCommandOutcome::Message(MessageDisposition::Hold));
        }
        // Only a running turn takes a message. `Hold` is one about to be able
        // to — a provider still connecting, or one that has not named the
        // turn it just started — and the outbox is what waits those out.
        if !matches!(
            self.session.disposition(core),
            MessageDisposition::Steer | MessageDisposition::Hold
        ) {
            return Ok(HostCommandOutcome::Recorded);
        }
        let message = PendingMessage::User {
            item: item.to_owned(),
            text,
            recorded: true,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        };
        let Some(_backend) = self
            .session
            .runner
            .as_ref()
            .map(|runner| runner.identity.backend)
        else {
            return Ok(HostCommandOutcome::Recorded);
        };
        // Neither outbox failure nor missing active runner is a refusal because the transcript
        // already holds the message for the next handover.
        // Emit a visible notice so the user knows the currently running model will not see it.
        match self.queue_submitted_message(message) {
            Err(error)
                if !self.session.runner.as_ref().is_some_and(|runner| {
                    runner
                        .pending
                        .iter()
                        .any(|message| message.outbox_id() == Some(item))
                }) =>
            {
                core.apply_and_record(TranscriptRecord::System {
                    text: format!(
                        "This message could not be stored for delivery to {}, so the turn it is \
                         running does not have it: {error:#}. It stands in this conversation and goes \
                         to whichever model is handed the turn next.",
                        core.voice_label()
                    ),
                    at_unix_ms: None,
                });
                Ok(HostCommandOutcome::Recorded)
            }
            result => result,
        }
    }

    fn record_mixed_opening_followups(&self, core: &mut ConversationCore) -> Result<()> {
        // Until the first handover, the transcript is the model's future
        // prompt. Once a model has read it, ordinary routing must steer new
        // parent messages rather than merely recording them here.
        if !core.has_answered()
            && self
                .session
                .roster
                .as_ref()
                .is_some_and(|roster| roster.members.iter().all(|member| member.fed == 0))
        {
            let notices = self
                .session
                .ownership
                .store
                .parent_messages_for_opening(&self.session.workspace.identity)?;
            self.session.record_following_notices(core, &notices)?;
        }
        Ok(())
    }

    /// Acknowledgement transfers responsibility to the durable outbox. The
    /// ordinary tick dispatcher performs transcript and provider work later.
    fn queue_submitted_message(&mut self, message: PendingMessage) -> Result<HostCommandOutcome> {
        let started = seeddesk_core::clock::measurement();
        let stored = self.session.queue_pending_message(message).map(drop);
        let store_elapsed = seeddesk_core::clock::measured_since(started);
        let fence_started = seeddesk_core::clock::measurement();
        let result = stored
            .context("store the user message before acknowledging it")
            .and_then(|()| self.session.ownership.store.ensure_sidecars_durable());
        let _ = diagnostic_line(format!(
            "mutator_submit_outbox_timing chat={} store_us={} fence_us={} durable={}\n",
            self.session.workspace.identity,
            store_elapsed.as_micros(),
            seeddesk_core::clock::measured_since(fence_started).as_micros(),
            result.is_ok(),
        ));
        result?;
        Ok(HostCommandOutcome::Message(MessageDisposition::Hold))
    }

    fn instruct(
        &mut self,
        core: &mut ConversationCore,
        item_scope: HostCommandItemScope,
        item_prefix: &str,
        item: &str,
        text: String,
    ) -> Result<HostCommandOutcome> {
        match self.durable_command(
            core,
            item_scope,
            item_prefix,
            item,
            StableCommandSpeaker::Instruction,
            &text,
        )? {
            StableUserOperation::Exact => {
                if let Some(HostCommandOutcome::Refused(reason)) = self.pending_command(
                    item_scope,
                    item_prefix,
                    item,
                    &HostCommand::Instruction { text: text.clone() },
                ) {
                    return Ok(HostCommandOutcome::Refused(reason));
                }
                return Ok(HostCommandOutcome::Recorded);
            }
            StableUserOperation::Conflict => {
                return Ok(HostCommandOutcome::Refused(
                    "this request UUID already names a different durable operation".to_owned(),
                ))
            }
            StableUserOperation::Absent => {}
        }
        if core.agent.is_mixed() {
            if !core.push_instruction_message_with_item(Some(item), &text) {
                return Ok(HostCommandOutcome::Refused(
                    "the instruction could not be recorded durably".to_owned(),
                ));
            }
            // An instruction that ended a wait goes into the turn the wait's
            // resume opens, as a person's message does.
            if self
                .session
                .include_input_in_wait_resume(core, GateWaitWaker::Mutator, &text)?
            {
                return Ok(HostCommandOutcome::Message(MessageDisposition::Hold));
            }
            return Ok(HostCommandOutcome::Recorded);
        }
        let command = HostCommand::Instruction { text: text.clone() };
        if let Some(outcome) = self.pending_command(item_scope, item_prefix, item, &command) {
            return Ok(outcome);
        }
        let message = PendingMessage::Instruction {
            item: item.to_owned(),
            text,
            recorded: false,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        };
        // As in `submit` above: while a program holds this chat's first turn
        // the instruction is written straight into the durable outbox, which
        // is what the model reads when one is finally started.
        let backend = match self
            .session
            .runner
            .as_ref()
            .map(|runner| runner.identity.backend)
        {
            Some(backend) => Some(backend),
            None if self.session.a_program_holds_this_turn() => core.agent.backend(),
            None => None,
        };
        let Some(_backend) = backend else {
            core.apply_and_record(TranscriptRecord::System {
                text: "Error: no agent runs this chat any more, so the Mutator instruction was not queued."
                    .to_owned(),
                at_unix_ms: None,
            });
            return Ok(HostCommandOutcome::Refused(
                "no agent runs this chat".to_owned(),
            ));
        };
        if self.session.a_program_holds_this_turn() {
            return self
                .session
                .queue_message_while_a_program_holds_the_turn(core, &message);
        }
        let message = self
            .session
            .queue_pending_message(message)
            .context("store the instruction before provider delivery")?;
        let already_waiting = self
            .session
            .runner
            .as_ref()
            .is_some_and(|runner| runner.pending.len() > 1);
        if !core.push_instruction_message_with_item(
            message.transcript_item(),
            message.transcript_text(),
        ) {
            return Err(anyhow::anyhow!(
                "record the instruction before provider delivery"
            ));
        }
        if already_waiting {
            return Ok(HostCommandOutcome::Message(MessageDisposition::Hold));
        }
        match self.session.send(core, &message) {
            Ok(disposition) => Ok(HostCommandOutcome::Message(disposition)),
            Err(error) => {
                if provider_writer_admission_was_rejected(&error) {
                    let delay = self
                        .session
                        .provider_admission_retry
                        .failed(seeddesk_core::clock::behaviour());
                    return Ok(HostCommandOutcome::StoredForRetry(format!(
                        "the provider writer did not admit the instruction; its durable outbox will retry in {} ms: {error:#}",
                        delay.as_millis()
                    )));
                }
                let detail = format!(
                    "what the Mutator just wrote is stored for retry because the provider handoff failed: {error:#}"
                );
                core.apply_and_record(TranscriptRecord::System {
                    text: format!("Error: {detail}"),
                    at_unix_ms: None,
                });
                Ok(HostCommandOutcome::StoredForRetry(detail))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn queue_handover(
        &mut self,
        core: &mut ConversationCore,
        item_scope: HostCommandItemScope,
        item_prefix: &str,
        item: &str,
        text: String,
        model: AgentModel,
        fed: usize,
        prepared_feed: bool,
    ) -> Result<HostCommandOutcome> {
        if item_scope == HostCommandItemScope::Exact {
            return Ok(HostCommandOutcome::Refused(
                "handover commands require a fingerprinted host-command identity".to_owned(),
            ));
        }
        if !core.agent.is_mixed() {
            return Ok(HostCommandOutcome::Refused(
                "only a mixed chat accepts a handover".to_owned(),
            ));
        }
        let command = HostCommand::Handover {
            text: text.clone(),
            model,
            fed,
        };
        if let Some(outcome) =
            self.completed_or_pending_handover(item_scope, item_prefix, item, &command)
        {
            return Ok(outcome);
        }
        if fed != core.transcript_messages_total
            && !(prepared_feed && fed < core.transcript_messages_total)
        {
            return Ok(HostCommandOutcome::Refused(format!(
                "the handover covers transcript ordinal {fed}, but the hosted conversation is at {}",
                core.transcript_messages_total
            )));
        }
        let message = PendingMessage::Handover {
            item: item.to_owned(),
            text,
            model,
            fed,
            dispatch_unknown: ProviderDispatchState::Ready,
        };
        let runner = self
            .session
            .runner
            .as_mut()
            .context("the handed-over model's agent was not retained")?;
        ensure!(
            runner.identity.model == model,
            "the running mixed-chat model does not match the handover"
        );
        runner.pending.push_back(message);
        if let Err(error) = self.session.store_pending_messages() {
            if let Some(runner) = self.session.runner.as_mut() {
                runner.pending.pop_back();
            }
            return Err(error).context("store the pending model handover");
        }
        Ok(HostCommandOutcome::HandoverQueued)
    }
}

impl Deref for HostedChat {
    type Target = ChatSession;

    fn deref(&self) -> &Self::Target {
        &self.session
    }
}

impl DerefMut for HostedChat {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.session
    }
}

/// Formats the notice when a new write drops a stuck outbox queue, quoting the dropped texts
/// verbatim rather than counting them so the user can resend.
pub fn discarded_dispatch_report(discarded: &[String]) -> String {
    let mut report = String::from(
        "An earlier message could not be confirmed as delivered, so it was never replayed. \
         Sending this one dropped it, together with anything queued behind it — they are \
         still here to read and to say again:",
    );
    for text in discarded {
        let line = text.trim();
        let mut summary = line.chars().take(120).collect::<String>();
        if line.chars().count() > 120 {
            summary.push('…');
        }
        report.push_str("\n  · ");
        report.push_str(&summary);
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::runtime::test_support::*;
    use crate::tests_prelude::*;

    #[test]
    fn failed_ambiguous_outbox_cleanup_does_not_accept_a_new_message() {
        let mut rig = HostTestRig::single_socket(914, "i-51-cleanup.sock");
        let item = "user:stranded";
        let text = "the message whose delivery is unknown";
        assert!(rig
            .runtime
            .core
            .push_user_message_with_item(Some(item), text));
        let queued = vec![QueuedMessageRecord::User {
            item: item.to_owned(),
            text: text.to_owned(),
            recorded: true,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Unknown,
            carried: Vec::new(),
        }];
        rig.store.write_chat_queued(&rig.identity, &queued).unwrap();
        let mut runner = test_claude_runner_for_chat(rig.runtime.core.agent, &rig.identity, 0);
        runner.pending = VecDeque::from([PendingMessage::User {
            item: item.to_owned(),
            text: text.to_owned(),
            recorded: true,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Unknown,
            carried: Vec::new(),
        }]);
        rig.runtime.host.session.runner = Some(runner);
        claude_client_mut(&mut rig.runtime).turn_active = false;
        let path = rig.store.queued_path(&rig.identity);
        let saved = path.with_extension("saved");
        fs::rename(&path, &saved).unwrap();
        fs::create_dir(&path).unwrap();
        seeddesk_atomic_file::write(path.join("block-unlink"), "keep").unwrap();
        let pending = rig
            .runtime
            .host
            .session
            .runner
            .as_ref()
            .unwrap()
            .pending
            .clone();
        let revision = rig.runtime.revision;
        let request = rig.wire_request(
            "51515151-2323-4545-8787-515151515151",
            ChatHostWireCommand::Submit {
                text: "new input that must remain retryable".to_owned(),
                agent: None,
            },
        );
        for _ in 0..2 {
            let response = rig.runtime.answer_ipc(&request);
            assert!(!response.ok, "{response:?}");
            assert!(response.retryable);
            assert!(response.error.unwrap().contains("could not be cleared"));
            assert!(!matches!(
                response.payload,
                Some(ChatHostWirePayload::Command { accepted: true, .. })
            ));
            assert_eq!(rig.runtime.revision, revision);
            assert_eq!(
                rig.runtime.host.session.runner.as_ref().unwrap().pending,
                pending
            );
        }
        assert!(!open_chat_log(&rig.store.log_path(&rig.identity))
            .unwrap()
            .unwrap()
            .messages
            .iter()
            .any(|message| message.speaker == Speaker::User
                && message.text == "new input that must remain retryable"));
        fs::remove_dir_all(&path).unwrap();
        fs::rename(saved, path).unwrap();
        assert_eq!(rig.queued(), queued);
        let response = rig.runtime.answer_ipc(&request);
        assert!(response.ok, "{response:?}");
        assert!(matches!(
            response.payload,
            Some(ChatHostWirePayload::Command { accepted: true, .. })
        ));
        assert_eq!(rig.queued().len(), 1);
    }

    /// The conversion waits for a turn instead of landing in the middle of
    /// one, and says so in the exact words the frontend holds it by.
    #[test]
    fn a_working_agent_holds_the_conversion_instead_of_losing_it() {
        let mut rig = HostTestRig::single_socket(817, "i-47-09abcdef.sock");
        rig.runtime.core.status = ChatStatus::Streaming;

        let response = rig.answer(
            "48484848-2323-4545-8787-484848484848",
            ChatHostWireCommand::ToMixed,
        );
        assert!(!response.ok);
        assert!(response.retryable);
        assert_eq!(
            response.error.as_deref(),
            Some(TO_MIXED_AGENT_STILL_WORKING),
            "the frontend recognises a held conversion by this exact sentence"
        );
        assert_eq!(
            rig.runtime.core.agent,
            ChatAgent::chosen(AgentModel::ClaudeOpus),
            "and nothing about the chat changed while it was refused"
        );
    }

    #[test]
    fn an_accepted_message_notifies_every_window_to_refresh_its_host() {
        let mut rig = HostTestRig::mixed_socket(843, "i-50-09abcdef.sock");
        assert!(rig.store.take_chat_changes().is_empty());

        let response = rig.answer(
            "49494949-2323-4545-8787-494949494949",
            ChatHostWireCommand::Submit {
                text: "refresh the attention feed without waiting for its rotation".to_owned(),
                agent: None,
            },
        );
        assert!(response.ok, "{response:?}");
        assert!(matches!(
            response.payload,
            Some(ChatHostWirePayload::Command { accepted: true, .. })
        ));
        assert_eq!(
            rig.store.take_chat_changes(),
            vec![rig.identity],
            "the host's accepted turn wakes peers which may hold the light duty"
        );
    }

    #[test]
    fn a_stop_is_precommitted_and_a_fresh_host_replays_it_without_stopping_again() {
        let (_temporary, mut host, mut chat) = test_hosted_mixed_chat(805);
        let store = host.session.ownership.store.clone();
        let identity = host.session.workspace.identity.clone();
        let owner = test_host_descriptor(&identity, "i-42-stop-replay.sock", 42);
        store.write_owner_host(&identity, &owner, true).unwrap();
        let request = test_host_request(
            "66666666-7777-4888-8999-aaaaaaaaaaaa",
            HostCommand::Stop { explicit: true },
        );
        let fingerprint = request.fingerprint();
        let request_id = request.request_id.clone();
        assert!(matches!(
            host.apply_with_precommit(&mut chat, request.clone(), || {
                store.record_host_stop_observed(
                    &identity,
                    &owner,
                    &request_id,
                    fingerprint,
                    true,
                    |store| {
                        store.ensure_sidecars_durable_observed(|_| {
                            Err(anyhow::anyhow!("injected stop-admission fence failure"))
                        })
                    },
                )
            }),
            HostCommandReply::Retry(reason)
                if reason.contains("injected stop-admission fence failure")
        ));
        let visible_but_unfenced = store.read_owner_record(&identity).unwrap().unwrap();
        assert!(!visible_but_unfenced.active);
        assert_eq!(
            visible_but_unfenced.last_stop,
            Some(DurableHostStop {
                request_id: request.request_id.clone(),
                fingerprint,
                explicit: true,
                last_explicit_request_id: Some(request.request_id.clone()),
            })
        );
        let retried_precommit = std::cell::Cell::new(false);
        assert_eq!(
            host.apply_with_precommit(&mut chat, request.clone(), || {
                retried_precommit.set(true);
                store.record_host_stop(&identity, &owner, &request_id, fingerprint, true)
            }),
            HostCommandReply::Applied(HostCommandOutcome::Stopped)
        );
        assert!(
            retried_precommit.get(),
            "a failed durability fence cannot complete the stop receipt or execute Stop"
        );
        let stopped = store.read_owner_record(&identity).unwrap().unwrap();
        assert!(!stopped.active, "stop admission durably releases recovery");
        assert_eq!(
            stopped.last_stop,
            Some(DurableHostStop {
                request_id: request.request_id.clone(),
                fingerprint,
                explicit: true,
                last_explicit_request_id: Some(request.request_id.clone()),
            })
        );

        // Simulate resuming in a new host process: taking ownership marks the chat active again,
        // but must preserve the old stop receipt so a stale frontend retry cannot kill the new
        // provider incarnation.
        let session = host.session;
        let mut restarted = HostedChat::new(session);
        restarted.restore_durable_stop(stopped.last_stop.unwrap());
        store.write_owner_host(&identity, &owner, true).unwrap();
        let precommit_ran = std::cell::Cell::new(false);
        assert_eq!(
            restarted.apply_with_precommit(&mut chat, request.clone(), || {
                precommit_ran.set(true);
                Ok(())
            }),
            HostCommandReply::Replayed(HostCommandOutcome::Stopped)
        );
        assert!(
            !precommit_ran.get(),
            "a replay cannot execute its mutation hook"
        );
        assert!(store.read_owner_record(&identity).unwrap().unwrap().active);

        let conflict = test_host_request(
            &request.request_id,
            HostCommand::Instruction {
                text: "not the stopped operation".to_owned(),
            },
        );
        assert!(matches!(
            restarted.apply(&mut chat, conflict),
            HostCommandReply::Rejected(reason) if reason.contains("different operation")
        ));
    }
}

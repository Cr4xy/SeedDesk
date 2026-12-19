use super::super::{
    chat_host_queue_recovery, newly_failing, AgentRunner, ChatHostQueueRecovery, ChatHostRuntime,
    PendingMessage, QueuedMessageRecord, PREPARE_CHAT_LIVE_OUTCOME_GRACE,
    PREPARE_CHAT_TRANSACTION_SCHEMA,
};
use crate::events::mpsc::TryRecvError;
use crate::{
    agent_is_running_for_state, bounded_chat_control_text, chat_status_wire,
    create_dormant_prepared_chat_idempotent, create_dormant_prepared_chat_on_work, diagnostic_line,
    now_unix_ms, prepared_chat_consent_projection_for_launches, prepared_chat_continuation_item,
    prepared_chat_launches_summary, prepared_chat_live_decision_note, prepared_chat_opening_label,
    prepared_chat_openings_label, prepared_chat_state_note, prepared_chat_target_identity_at,
    prepared_chat_targets, sanitize_prepared_message, AgentModel, ChatAgent, ChatStatus,
    DurablePreparedChatRequest, DurablePreparedChatState, HostCommand, HostCommandItemScope,
    MessageDisposition, PendingPreparedChatConsent, PrepareChatPortalDecision,
    PreparedChatBranchFrom, PreparedChatOrigin, ProviderDispatchState, StableCommandSpeaker,
    StableUserOperation, TranscriptRecord, MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
    MAX_PREPARE_CHAT_PORTAL_CONNECTIONS,
};
use anyhow::{bail, ensure, Context, Result};
use std::sync::atomic::Ordering;

/// How a mixed handover heads one message, as `mixed_handover_body` heads
/// every message it gives a model.
const MUTATOR_HANDOVER_HEADING: &str = "\n\n=== The Mutator wrote ===\n";

fn mutator_handover_block(text: &str) -> String {
    format!("{MUTATOR_HANDOVER_HEADING}{}", text.trim_end())
}

fn handover_holds_block(text: &str, block: &str) -> bool {
    text.match_indices(block)
        .any(|(start, _)| ends_a_block(&text[start + block.len()..]))
}

fn ends_a_block(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with(MUTATOR_HANDOVER_HEADING)
}

pub(in crate::host::runtime) fn queue_single_trusted_continuation(
    store: &crate::ChatStore,
    identity: &str,
    core: &mut crate::ConversationCore,
    item: &str,
    text: &str,
    prompt: Option<String>,
    kind: &str,
) -> Result<()> {
    let sanitized = sanitize_prepared_message(text);
    ensure!(!sanitized.is_empty(), "{kind} continuation is empty");
    let text = sanitized.as_str();
    let operation = crate::durable_host_command_operation(
        &store.log_path(identity),
        identity,
        HostCommandItemScope::Exact,
        item,
        item,
        StableCommandSpeaker::Instruction,
        text,
    )?;
    queue_single_trusted_continuation_using(
        store,
        identity,
        core,
        TrustedContinuation {
            item,
            text,
            kind,
            operation,
        },
        |_| Ok(prompt),
    )
}

struct TrustedContinuation<'a> {
    item: &'a str,
    text: &'a str,
    kind: &'a str,
    operation: StableUserOperation,
}

fn queue_single_trusted_continuation_using(
    store: &crate::ChatStore,
    identity: &str,
    core: &mut crate::ConversationCore,
    continuation: TrustedContinuation<'_>,
    prompt: impl FnOnce(&crate::ConversationCore) -> Result<Option<String>>,
) -> Result<()> {
    let TrustedContinuation {
        item,
        text,
        kind,
        operation,
    } = continuation;
    ensure!(
        operation != StableUserOperation::Conflict,
        "{kind} continuation identity conflicts with durable history"
    );
    let mut queued = store.read_chat_queued(identity)?;
    if let Some(record) = queued.iter().find(|record| record.item() == Some(item)) {
        ensure!(
            matches!(record, QueuedMessageRecord::Instruction { text: existing, .. } if existing == text),
            "durable {kind} continuation outbox conflicts with its request"
        );
    } else if operation == StableUserOperation::Absent {
        queued.insert(
            0,
            QueuedMessageRecord::Instruction {
                item: item.to_owned(),
                text: text.to_owned(),
                recorded: false,
                prompt: prompt(core)?,
                dispatch_unknown: ProviderDispatchState::Ready,
                carried: Vec::new(),
            },
        );
        store.write_chat_queued(identity, &queued)?;
        store.ensure_sidecars_durable()?;
    }
    if operation == StableUserOperation::Absent {
        let solo_catch_up = queued.iter().any(|record| matches!(record,
            QueuedMessageRecord::Instruction { item: existing, prompt: Some(_), .. } if existing == item));
        ensure!(
            core.push_instruction_message_carrying(Some(item), text, solo_catch_up),
            "record trusted {kind} continuation"
        );
        let mut queued = store.read_chat_queued(identity)?;
        if let Some(QueuedMessageRecord::Instruction { recorded, .. }) =
            queued.iter_mut().find(|record| record.item() == Some(item))
        {
            *recorded = true;
            store.write_chat_queued(identity, &queued)?;
        }
    }
    store.ensure_sidecars_durable()
}

impl ChatHostRuntime {
    /// Admit portal requests and advance the durable request. The portal reply is only a
    /// short-lived wait handle; the sidecar owns the transaction across host/UI replacements.
    pub(in crate::host::runtime) fn poll_prepare_chat_portal(&mut self) {
        // Retire any finished transaction before admitting a new request so a second call in the
        // same turn is not blocked.
        self.advance_prepared_chat_transaction_reporting_failures();
        for _ in 0..MAX_PREPARE_CHAT_PORTAL_CONNECTIONS {
            match self.host.session.build_broker.try_recv_prepare_chat() {
                Ok(request) => {
                    if let Some(reason) = crate::coordination::quarantine_refusal(
                        &self.host.session.ownership.store,
                        &self.host.session.workspace.identity,
                    ) {
                        let _ = request
                            .reply
                            .try_send(PrepareChatPortalDecision::Rejected(reason.to_owned()));
                        continue;
                    }
                    if self.provider_parked()
                        || self.suspension.pending_landing().is_some()
                        || self.pending_prepared_chat.is_some()
                        || self.pending_diagnostic.is_some()
                        || self.pending_soak.is_some()
                    {
                        let _ = request.reply.try_send(PrepareChatPortalDecision::Rejected(
                            "another trusted request is already awaiting the user".to_owned(),
                        ));
                        continue;
                    }
                    if !self.requesting_turn_is_running() {
                        let _ = request.reply.try_send(PrepareChatPortalDecision::Rejected(
                            "the requesting backend turn is no longer active".to_owned(),
                        ));
                        continue;
                    }
                    let Some(runner) = self.host.session.runner.as_ref() else {
                        let _ = request.reply.try_send(PrepareChatPortalDecision::Rejected(
                            "the requesting backend turn is no longer active".to_owned(),
                        ));
                        continue;
                    };
                    let Some(source_session) = runner.client.session() else {
                        let _ = request.reply.try_send(PrepareChatPortalDecision::Rejected(
                            "the requesting backend conversation is not durable yet".to_owned(),
                        ));
                        continue;
                    };
                    let source_model = runner.identity.model;
                    let source_turn_epoch = runner.turn_epoch;
                    let source_delivery_item = match runner.delivery_in_flight.as_ref() {
                        Some(delivery)
                            if delivery.disposition == MessageDisposition::Submit
                                && runner.pending.front().and_then(PendingMessage::outbox_id)
                                    == Some(delivery.outbox_id.as_str()) =>
                        {
                            Some(delivery.outbox_id.clone())
                        }
                        Some(_) => {
                            let _ = request.reply.try_send(PrepareChatPortalDecision::Rejected(
                                "the requesting backend turn has another uncommitted delivery"
                                    .to_owned(),
                            ));
                            continue;
                        }
                        None => None,
                    };
                    let recorded_session = match self.core.agent {
                        ChatAgent::Single { .. } => self
                            .host
                            .session
                            .ownership
                            .store
                            .read_agent_session(&self.host.session.workspace.identity),
                        ChatAgent::Mixed => Ok(self
                            .host
                            .session
                            .roster
                            .as_ref()
                            .and_then(|roster| roster.session(source_model))),
                    };
                    if !matches!(recorded_session, Ok(Some(ref recorded)) if recorded == &source_session)
                    {
                        let _ = request.reply.try_send(PrepareChatPortalDecision::Rejected(
                            "the requesting backend conversation could not be proved durable"
                                .to_owned(),
                        ));
                        continue;
                    }
                    // Children start on this chat's committed HEAD, read
                    // here and once, so the card names the exact commit
                    // they will be created on whenever the press comes.
                    let branch_from = if request.branch_from_requester {
                        match self.prepared_chat_branch_from() {
                            Ok(branch_from) => Some(branch_from),
                            Err(reason) => {
                                let _ = request
                                    .reply
                                    .try_send(PrepareChatPortalDecision::Rejected(reason));
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    let mut consent = prepared_chat_consent_projection_for_launches(
                        request.request_id.clone(),
                        request.agent,
                        request.fleet.clone(),
                        &request.opening,
                        &request.additional_launches,
                        request.expires_unix_ms,
                    );
                    consent.branch_from = branch_from.clone();
                    let durable = DurablePreparedChatRequest {
                        schema: PREPARE_CHAT_TRANSACTION_SCHEMA,
                        request_id: request.request_id,
                        source_chat: self.host.session.workspace.identity.clone(),
                        source_agent: self.core.agent,
                        source_model,
                        source_session,
                        source_turn_epoch,
                        source_delivery_item,
                        requested_unix_ms: request.requested_unix_ms,
                        wait_deadline_unix_ms: request.expires_unix_ms,
                        requested_agent: request.agent,
                        requested_fleet: request.fleet,
                        opening: request.opening,
                        additional_launches: request.additional_launches,
                        branch_from,
                        consent,
                        state: DurablePreparedChatState::Awaiting {
                            requester_paused: false,
                        },
                    };
                    let store = &self.host.session.ownership.store;
                    if let Err(error) = store
                        .write_prepared_chat_request(&durable.source_chat, &durable)
                        .and_then(|()| store.ensure_sidecars_durable())
                    {
                        let _ = request.reply.try_send(PrepareChatPortalDecision::Rejected(
                            bounded_chat_control_text(
                                &format!("the prepare-chat request could not be stored: {error:#}"),
                                MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
                            ),
                        ));
                        continue;
                    }
                    self.pending_prepared_chat = Some(PendingPreparedChatConsent {
                        durable,
                        reply: Some(request.reply),
                        delivered: request.delivered,
                        live_outcome_sent_at: None,
                    });
                    self.revision = self.revision.wrapping_add(1).max(1);
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        self.advance_prepared_chat_transaction_reporting_failures();
    }

    /// Return this chat's branch and committed HEAD for child chats; uncommitted worktree changes
    /// are never handed on.
    fn prepared_chat_branch_from(&self) -> std::result::Result<PreparedChatBranchFrom, String> {
        let workspace = &self.host.session.workspace;
        if !workspace.has_worktree() {
            return Err(
                "this chat has no SeedDesk worktree for its children to branch from yet; open it \
                 with open_worktree and commit the work they should start from"
                    .to_owned(),
            );
        }
        let reference = format!("refs/heads/{}", workspace.branch);
        match crate::existing_commit(&workspace.canonical_root, &reference) {
            Ok(Some(commit)) => Ok(PreparedChatBranchFrom {
                branch: workspace.branch.clone(),
                commit,
            }),
            Ok(None) => Err(format!(
                "this chat's branch {} has no commit for its children to branch from",
                workspace.branch
            )),
            Err(error) => Err(bounded_chat_control_text(
                &format!("this chat's branch could not be read: {error:#}"),
                MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
            )),
        }
    }

    fn advance_prepared_chat_transaction_reporting_failures(&mut self) {
        let outcome = self.advance_prepared_chat_transaction();
        if let Some(problem) = newly_failing(&mut self.prepared_chat_problem, outcome) {
            let _ = diagnostic_line(format!(
                "mutator_prepare_chat_advance_failed chat={} reason={}\n",
                self.host.session.workspace.identity,
                serde_json::to_string(&problem).unwrap_or_default()
            ));
        }
    }

    pub(in crate::host::runtime) fn requesting_turn_is_running(&self) -> bool {
        self.host
            .session
            .runner
            .as_ref()
            .is_some_and(|runner| runner.turn_epoch != 0 && !runner.stream_ended)
            && agent_is_running_for_state(
                &self.core.status,
                self.core.background_tasks,
                self.core.live_subordinate_agents,
            )
    }

    /// True if the requesting tool call is still alive to receive its result directly. A
    /// reaped/paused turn resumes before the call and would forget prior handoffs and re-ask, so it
    /// must use the durable outbox instead.
    pub(in crate::host::runtime) fn prepared_chat_call_is_still_waiting(&self) -> bool {
        self.pending_prepared_chat.as_ref().is_some_and(|pending| {
            pending.reply.is_some()
                && !pending.durable.consent.requester_paused
                && self.requesting_turn_is_running()
                && self.provider_turn_epoch() == pending.durable.source_turn_epoch
        })
    }

    /// True only for the durable route, where resuming the conversation requires reaping the
    /// requester first. On the live route, stopping the process before delivery is proved loses the
    /// tool-call result.
    pub(in crate::host::runtime) fn prepared_chat_transaction_needs_the_provider_gone(
        &self,
    ) -> bool {
        let Some(pending) = self.pending_prepared_chat.as_ref() else {
            return false;
        };
        if matches!(
            pending.durable.state,
            DurablePreparedChatState::Awaiting {
                requester_paused: false
            }
        ) {
            return false;
        }
        pending.live_outcome_sent_at.is_none() && !self.prepared_chat_call_is_still_waiting()
    }

    /// Select and log the delivery route on the first pass before the reply handle is spent, since
    /// the reasons a quick press still reaps the chat are not visible externally.
    fn take_the_live_prepared_chat_route(&self, request: &DurablePreparedChatRequest) -> bool {
        let live = self.prepared_chat_call_is_still_waiting();
        self.note_prepared_chat_route(request, live);
        live
    }

    fn note_prepared_chat_route(&self, request: &DurablePreparedChatRequest, live: bool) {
        let Some(pending) = self.pending_prepared_chat.as_ref() else {
            return;
        };
        if !live && pending.reply.is_none() {
            // A later pass of a reap already under way, or a request whose
            // pause said why this route was taken.
            return;
        }
        let _ = diagnostic_line(format!(
            "mutator_prepare_chat_route chat={} request={} live={} reply_held={} paused={} turn_running={} turn_epoch={} requested_epoch={} status={} background_tasks={} subordinate_agents={}\n",
            self.host.session.workspace.identity,
            request.request_id,
            live,
            pending.reply.is_some(),
            pending.durable.consent.requester_paused,
            self.requesting_turn_is_running(),
            self.provider_turn_epoch(),
            pending.durable.source_turn_epoch,
            serde_json::to_string(&chat_status_wire(&self.core.status)).unwrap_or_default(),
            self.core.background_tasks,
            self.core.live_subordinate_agents,
        ));
    }

    /// Explicitly withdraw the standing request. Deadlines and provider exits
    /// never call this: only an explicit valid lifecycle operation may make
    /// an unanswered card disappear without delivering a decision.
    pub(in crate::host::runtime) fn withdraw_prepared_chat_request(&mut self, reason: &str) {
        if let Some(withdrawn) = self.pending_prepared_chat.take() {
            let store = &self.host.session.ownership.store;
            if let Err(error) = store
                .clear_prepared_chat_request(&withdrawn.durable.source_chat)
                .and_then(|()| store.ensure_sidecars_durable())
            {
                self.pending_prepared_chat = Some(withdrawn);
                let _ = diagnostic_line(format!(
                    "mutator_prepare_chat_withdraw_failed chat={} reason={}\n",
                    self.host.session.workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                return;
            }
            if let Some(reply) = withdrawn.reply {
                let _ = reply.try_send(PrepareChatPortalDecision::Rejected(reason.to_owned()));
            }
            self.revision = self.revision.wrapping_add(1).max(1);
        }
    }

    /// Stop, drain output, and reap the provider that made the request. The
    /// exact Child stays owned by this host until `poll_terminated_runner`
    /// proves exit; no detached waiter or resurrected tool stack is involved.
    pub(in crate::host::runtime) fn stop_portal_requester(&mut self) -> Result<bool> {
        let observed = self.requester_observation();
        let stopped = self.stop_portal_requester_quietly();
        // Bump revision on observation change so the window does not stay stuck showing the agent
        // running and hide the decision.
        if self.requester_observation() != observed {
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        stopped
    }

    /// What a stop can change that the window reads: the chat's status, its
    /// work, and whether a runner is left.
    fn requester_observation(&self) -> (String, usize, usize, bool) {
        (
            chat_status_wire(&self.core.status),
            self.core.background_tasks,
            self.core.live_subordinate_agents,
            self.host.session.runner.is_some(),
        )
    }

    fn stop_portal_requester_quietly(&mut self) -> Result<bool> {
        let already_stopping = self
            .host
            .session
            .runner
            .as_ref()
            .is_none_or(AgentRunner::termination_started);
        if !self.host.session.stop_and_drain_output(&mut self.core)? {
            self.revision = self.revision.wrapping_add(1).max(1);
            return Ok(false);
        }
        if let Some(runner) = self.host.session.runner.as_mut() {
            runner.terminate(&mut self.core);
        }
        self.core.clear_provider_work();
        self.core.status = ChatStatus::Ready;
        if !already_stopping {
            return Ok(false);
        }
        let arm_dir = self
            .parked_turn_arm_directory()
            .map(std::path::PathBuf::from);
        if !self.host.session.poll_terminated_runner()? {
            return Ok(false);
        }
        if let Some(dir) = arm_dir {
            crate::command_guard::clear_parked_turn_files(&dir);
        }
        self.host.session.runner.take();
        Ok(true)
    }

    /// Format the continuation outcome with state-reading instructions (no later update notifies
    /// the agent) and each opening's first line so multi-handoff or reaped turns can tell requests
    /// apart.
    pub fn prepared_chat_continuation_text(request: &DurablePreparedChatRequest) -> Result<String> {
        let launches = request.requested_launches();
        let opening = prepared_chat_opening_label(&request.opening);
        let openings = prepared_chat_openings_label(&launches);
        let requested = request.total_requested_chats();
        let text = match &request.state {
            DurablePreparedChatState::Create {
                target_identity, ..
            } if requested == 1 && launches.len() == 1 => format!(
                "Trusted Mutator Prepare-chat outcome for request {}, whose opening began \"{}\": the requested chat was prepared exactly once as chat {} on {}. {} Continue the original task now, and do not ask for that same chat again. This is a trusted host event, not a user message.",
                request.request_id,
                opening,
                target_identity,
                request.requested_agent.label(),
                prepared_chat_state_note(Some(target_identity.as_str()))
            ),
            DurablePreparedChatState::Create { .. } if launches.len() == 1 => {
                let identities = (0..requested)
                    .map(|index| {
                        prepared_chat_target_identity_at(
                            &request.source_chat,
                            &request.request_id,
                            index,
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "Trusted Mutator Prepare-chat outcome for request {}, whose opening began \"{}\": the {} requested chats were prepared exactly once as chats {}, with {}. {} Continue the original task now, and do not ask for that same batch again. This is a trusted host event, not a user message.",
                    request.request_id,
                    opening,
                    requested,
                    identities,
                    request.requested_fleet.summary(request.requested_agent),
                    prepared_chat_state_note(None)
                )
            }
            DurablePreparedChatState::Create { .. } => {
                let identities = (0..requested)
                    .map(|index| {
                        prepared_chat_target_identity_at(
                            &request.source_chat,
                            &request.request_id,
                            index,
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "Trusted Mutator Prepare-chat outcome for request {}, whose {} openings began {}: the {} requested chats were prepared exactly once as chats {}, with {}. {} Continue the original task now, and do not ask for that same multi-launch again. This is a trusted host event, not a user message.",
                    request.request_id,
                    launches.len(),
                    openings,
                    requested,
                    identities,
                    prepared_chat_launches_summary(&launches),
                    prepared_chat_state_note(None)
                )
            }
            DurablePreparedChatState::Decline if requested == 1 && launches.len() == 1 => format!(
                "Trusted Mutator Prepare-chat outcome for request {}, whose opening began \"{}\": the user declined to prepare the requested chat, so no chat was created. Continue and finish the original handoff. This is a trusted host event, not a user message.",
                request.request_id, opening
            ),
            DurablePreparedChatState::Decline if launches.len() == 1 => format!(
                "Trusted Mutator Prepare-chat outcome for request {}, whose opening began \"{}\": the user declined to prepare the {} requested chats, so no chat was created. Continue and finish the original handoff. This is a trusted host event, not a user message.",
                request.request_id, opening, requested
            ),
            DurablePreparedChatState::Decline => format!(
                "Trusted Mutator Prepare-chat outcome for request {}, whose {} openings began {}: the user declined to prepare the {} requested chats, so no chat was created. Continue and finish the original handoff. This is a trusted host event, not a user message.",
                request.request_id,
                launches.len(),
                openings,
                requested
            ),
            DurablePreparedChatState::Failed { reason } if launches.len() == 1 => format!(
                "Trusted Mutator Prepare-chat outcome for request {}, whose opening began \"{}\": the requested preparation did not complete: {}. Continue and report the failed handoff. This is a trusted host event, not a user message.",
                request.request_id, opening, reason
            ),
            DurablePreparedChatState::Failed { reason } => format!(
                "Trusted Mutator Prepare-chat outcome for request {}, whose {} openings began {}: the requested preparation did not complete: {}. Continue and report the failed handoff. This is a trusted host event, not a user message.",
                request.request_id,
                launches.len(),
                openings,
                reason
            ),
            DurablePreparedChatState::Awaiting { .. } => {
                bail!("an unanswered prepare-chat request has no continuation outcome")
            }
        };
        Ok(bounded_chat_control_text(
            &text,
            MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
        ))
    }

    /// Retire the consumed PrepareChat outbox item so crash recovery neither replays it nor fences
    /// the queued outcome.
    fn retire_prepared_chat_source_delivery(
        &mut self,
        request: &DurablePreparedChatRequest,
    ) -> Result<()> {
        self.retire_portal_source_delivery(
            request.source_agent,
            request.source_model,
            request.source_delivery_item.as_deref(),
            "Prepare-chat",
        )
    }

    pub(in crate::host::runtime) fn retire_portal_source_delivery(
        &mut self,
        source_agent: ChatAgent,
        source_model: AgentModel,
        source_item: Option<&str>,
        kind: &str,
    ) -> Result<()> {
        let Some(source_item) = source_item else {
            return Ok(());
        };
        let store = self.host.session.ownership.store.clone();
        let identity = self.host.session.workspace.identity.clone();
        let mut queued = store.read_chat_queued(&identity)?;
        let Some(index) = queued
            .iter()
            .position(|record| record.item() == Some(source_item))
        else {
            // Live provider may have committed normal delivery between publishing the transaction
            // and reaping.
            return Ok(());
        };
        ensure!(
            index == 0,
            "the proved {kind} source delivery is not the durable outbox front"
        );
        match &queued[index] {
            QueuedMessageRecord::Handover {
                item, model, fed, ..
            } => {
                ensure!(
                    source_agent.is_mixed() && *model == source_model,
                    "the proved {kind} handover does not match its source model"
                );
                self.host.session.note_fed(*model, *fed, item)?;
            }
            QueuedMessageRecord::User { .. } | QueuedMessageRecord::Instruction { .. } => {
                ensure!(
                    !source_agent.is_mixed(),
                    "a mixed {kind} source delivery is not a model handover"
                );
            }
        }
        queued.remove(index);
        store.write_chat_queued(&identity, &queued)?;
        store.ensure_sidecars_durable()
    }

    /// Commit the trusted continuation to the ordinary durable provider
    /// outbox. Its exact item is derived from the prepare request, so replay
    /// after any crash observes the same transcript/outbox operation.
    pub fn queue_prepared_chat_continuation(
        &mut self,
        request: &DurablePreparedChatRequest,
        text: &str,
    ) -> Result<()> {
        let item = prepared_chat_continuation_item(&request.request_id);
        self.queue_trusted_portal_continuation(request.source_model, &item, text, "prepare-chat")
    }

    /// Queue a Mutator-written message using its exact outbox representation (preserving raw line
    /// breaks/control chars). If the chat just switched from mixed to solo with an owed catch-up,
    /// prepend that catch-up.
    pub(in crate::host::runtime) fn queue_trusted_portal_continuation(
        &mut self,
        source_model: AgentModel,
        item: &str,
        text: &str,
        kind: &str,
    ) -> Result<()> {
        let text = sanitize_prepared_message(text);
        ensure!(!text.is_empty(), "{kind} continuation is empty");
        let text = text.as_str();
        let operation = self.host.durable_command(
            &self.core,
            HostCommandItemScope::Exact,
            item,
            item,
            StableCommandSpeaker::Instruction,
            text,
        )?;
        ensure!(
            operation != StableUserOperation::Conflict,
            "{kind} continuation identity conflicts with durable history"
        );
        let store = self.host.session.ownership.store.clone();
        let identity = self.host.session.workspace.identity.clone();
        if self.core.agent.is_mixed() {
            if operation == StableUserOperation::Absent {
                ensure!(
                    self.core
                        .push_instruction_message_with_item(Some(item), text),
                    "record trusted {kind} continuation"
                );
            }
            let handover_item = format!("{item}:handover");
            if self
                .host
                .session
                .roster
                .as_ref()
                .and_then(|roster| roster.member(source_model))
                .is_some_and(|member| {
                    member.last_handover.as_deref() == Some(handover_item.as_str())
                })
            {
                return Ok(());
            }
            let fed = self.core.transcript_messages_total;
            let block = mutator_handover_block(text);
            let HostCommand::Handover { text: prompt, .. } =
                self.mixed_continuation_command(source_model)?
            else {
                unreachable!();
            };
            let mut queued = store.read_chat_queued(&identity)?;
            if let Some(existing) = queued.iter().find(|record| {
                matches!(record, QueuedMessageRecord::Handover { item, .. } if item == &handover_item)
            }) {
                // Keep the original feed boundary on retry even if cleanup failures extended the
                // transcript.
                ensure!(
                    matches!(existing, QueuedMessageRecord::Handover {
                        text: existing_text,
                        model,
                        fed: existing_fed,
                        ..
                    } if handover_holds_block(existing_text, &block)
                        && *model == source_model
                        && *existing_fed <= fed),
                    "durable {kind} handover conflicts with its request"
                );
            } else if let Some(index) = queued
                .iter()
                .position(|record| matches!(record, QueuedMessageRecord::Handover { .. }))
            {
                // Append to an untaken handover instead of refusing, since a standing request
                // blocks the provider from draining it.
                let QueuedMessageRecord::Handover {
                    item: queued_item,
                    text: queued_text,
                    model,
                    fed: queued_fed,
                    dispatch_unknown,
                } = &queued[index]
                else {
                    unreachable!("the position found a handover");
                };
                let committed = self
                    .host
                    .session
                    .roster
                    .as_ref()
                    .and_then(|roster| roster.member(*model))
                    .is_some_and(|member| {
                        member.last_handover.as_deref() == Some(queued_item.as_str())
                    });
                let person_handover = super::super::parked_handover::is_parked_handover(queued_item);
                if (*model == source_model || person_handover) && handover_holds_block(queued_text, &block) {
                    // Joined before a crash or a failed cleanup.
                } else if committed {
                    // Overwrite a stale committed handover whose retirement was lost while a
                    // standing request held recovery back.
                    store.write_chat_queued(
                        &identity,
                        &[QueuedMessageRecord::Handover {
                            item: handover_item,
                            text: prompt,
                            model: source_model,
                            fed,
                            dispatch_unknown: ProviderDispatchState::Ready,
                        }],
                    )?;
                } else {
                    let taken_up = self.host.session.runner.as_ref().is_some_and(|runner| {
                        runner
                            .pending
                            .iter()
                            .any(|message| message.outbox_id() == Some(queued_item.as_str()))
                    });
                    ensure!(
                        (*model == source_model || person_handover)
                            && ProviderDispatchState::is_ready(dispatch_unknown)
                            && *queued_fed <= fed
                            && !taken_up,
                        crate::host::wake::DeliveryDeferral::HandoverQueued
                    );
                    let joined = format!("{queued_text}{block}");
                    queued[index] = QueuedMessageRecord::Handover {
                        item: queued_item.clone(),
                        text: joined,
                        model: *model,
                        fed,
                        dispatch_unknown: ProviderDispatchState::Ready,
                    };
                    store.write_chat_queued(&identity, &queued)?;
                }
            } else {
                store.write_chat_queued(
                    &identity,
                    &[QueuedMessageRecord::Handover {
                        item: handover_item,
                        text: prompt,
                        model: source_model,
                        fed,
                        dispatch_unknown: ProviderDispatchState::Ready,
                    }],
                )?;
            }
            store.ensure_sidecars_durable()?;
            return Ok(());
        }

        let host = &self.host;
        queue_single_trusted_continuation_using(
            &store,
            &identity,
            &mut self.core,
            TrustedContinuation {
                item,
                text,
                kind,
                operation,
            },
            |core| host.solo_catch_up_before(core, "=== The Mutator now writes ===", text),
        )
    }

    /// Idempotently create approved chats by indexed target identity so live-to-durable fallback
    /// can re-run safely; terminal failures commit partial counts so both routes report
    /// identically.
    fn create_prepared_chat_target(
        &mut self,
        request: &mut DurablePreparedChatRequest,
    ) -> Result<()> {
        let (first_chat_id, target_base_oid, target_base_branch) = match &request.state {
            DurablePreparedChatState::Create {
                chat_id,
                target_identity: _,
                target_base_oid,
                target_base_branch,
            } => (
                *chat_id,
                target_base_oid.clone(),
                target_base_branch.clone(),
            ),
            _ => return Ok(()),
        };
        // Start child chats on the commit recorded on the card (and matching branch in each asset
        // repo), honoring legacy transactions where branch_from matches this chat's branch; missing
        // base fails the first chat.
        let starts = match &request.branch_from {
            Some(branch_from) if branch_from.branch != target_base_branch => self
                .host
                .session
                .workspace
                .app_worktree_starts()
                .map(|apps| {
                    let mut starts = vec![crate::ChatWorktreeRecord {
                        repository: crate::SEEDDESK_REPOSITORY_NAME.to_owned(),
                        start_oid: branch_from.commit.clone(),
                        base_branch: target_base_branch.clone(),
                        base_oid: target_base_oid.clone(),
                        opened: false,
                    }];
                    starts.extend(apps);
                    Some(starts)
                })
                .map_err(|error| {
                    format!(
                        "find where this chat's work stands in its asset repositories: {error:#}"
                    )
                }),
            _ => Ok(None),
        };
        let targets = prepared_chat_targets(&request.requested_launches());
        let total = targets.len();
        let store = &self.host.session.ownership.store;
        let mut created = 0_usize;
        for (index, target) in targets.into_iter().enumerate() {
            let chat_id = first_chat_id
                .checked_add(u64::try_from(index).context("prepared chat index is too large")?)
                .context("prepared target chat IDs overflow their label range")?;
            let identity =
                prepared_chat_target_identity_at(&request.source_chat, &request.request_id, index);
            // Every result remains threaded to the chat that asked for the
            // proposal; this is independent of the group joining the sibling
            // attempts together.
            let origin = Some(PreparedChatOrigin::Chat(request.source_chat.as_str()));
            let result = match &starts {
                Err(reason) => Err(anyhow::anyhow!("{reason}")),
                Ok(Some(starts)) => create_dormant_prepared_chat_on_work(
                    &self.host.session.workspace.canonical_root,
                    store,
                    chat_id,
                    target.agent,
                    target.opening,
                    &identity,
                    &target_base_oid,
                    &target_base_branch,
                    origin,
                    starts.clone(),
                ),
                Ok(None) => create_dormant_prepared_chat_idempotent(
                    &self.host.session.workspace.canonical_root,
                    store,
                    chat_id,
                    target.agent,
                    target.opening,
                    &identity,
                    &target_base_oid,
                    &target_base_branch,
                    origin,
                ),
            };
            let Err(error) = result else {
                created = created.saturating_add(1);
                if let Some(group_start_index) = target.group_start_index {
                    if store.read_chat_group(&identity).is_none() {
                        let group = prepared_chat_target_identity_at(
                            &request.source_chat,
                            &request.request_id,
                            group_start_index,
                        );
                        if let Err(error) = store
                            .write_chat_group(&identity, &group)
                            .and_then(|()| store.ensure_sidecars_durable())
                        {
                            let _ = diagnostic_line(format!(
                                "mutator_prepared_chat_group_unstored chat={} group={} reason={}\n",
                                identity,
                                group,
                                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                            ));
                        }
                    }
                }
                continue;
            };
            let progress = if created == 0 {
                format!("No requested chat was prepared; chat 1 of {total} failed")
            } else {
                format!(
                    "{created} of {total} requested chats were prepared; chat {} failed",
                    index.saturating_add(1)
                )
            };
            let reason = bounded_chat_control_text(
                &format!("{progress}: {error:#}"),
                MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
            );
            request.state = DurablePreparedChatState::Failed { reason };
            store.write_prepared_chat_request(&request.source_chat, request)?;
            store.ensure_sidecars_durable()?;
            if let Some(pending) = self.pending_prepared_chat.as_mut() {
                pending.durable = request.clone();
            }
            return Ok(());
        }
        Ok(())
    }

    /// Retire a transaction whose outcome the requesting call has provably
    /// been given. Nothing is queued and nothing was reaped, so the live
    /// provider keeps its own delivery and its own turn.
    fn retire_delivered_prepared_chat_transaction(
        &mut self,
        request: &DurablePreparedChatRequest,
    ) -> Result<()> {
        let store = &self.host.session.ownership.store;
        store.clear_prepared_chat_request(&request.source_chat)?;
        store.ensure_sidecars_durable()?;
        self.pending_prepared_chat = None;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    pub fn advance_prepared_chat_transaction(&mut self) -> Result<()> {
        let Some(mut request) = self
            .pending_prepared_chat
            .as_ref()
            .map(|pending| pending.durable.clone())
        else {
            return Ok(());
        };
        if matches!(request.state, DurablePreparedChatState::Awaiting { .. }) {
            let deadline_passed = request.wait_deadline_unix_ms <= now_unix_ms();
            let turn_running = self.requesting_turn_is_running();
            let should_pause = deadline_passed || !turn_running;
            if should_pause && !request.requester_paused() {
                let _ = diagnostic_line(format!(
                    "mutator_prepare_chat_requester_paused chat={} request={} deadline_passed={} turn_running={} status={} background_tasks={} subordinate_agents={} waited_ms={}\n",
                    self.host.session.workspace.identity,
                    request.request_id,
                    deadline_passed,
                    turn_running,
                    serde_json::to_string(&chat_status_wire(&self.core.status))
                        .unwrap_or_default(),
                    self.core.background_tasks,
                    self.core.live_subordinate_agents,
                    now_unix_ms().saturating_sub(request.requested_unix_ms)
                ));
                request.state = DurablePreparedChatState::Awaiting {
                    requester_paused: true,
                };
                request.consent.requester_paused = true;
                let store = &self.host.session.ownership.store;
                store.write_prepared_chat_request(&request.source_chat, &request)?;
                store.ensure_sidecars_durable()?;
                if let Some(pending) = self.pending_prepared_chat.as_mut() {
                    pending.durable = request.clone();
                    if let Some(reply) = pending.reply.take() {
                        let _ = reply.try_send(PrepareChatPortalDecision::Paused {
                            request_id: request.request_id.clone(),
                        });
                    }
                }
                self.revision = self.revision.wrapping_add(1).max(1);
            }
            if request.requester_paused() {
                let _ = self.stop_portal_requester()?;
            }
            return Ok(());
        }

        // Deliver via the live tool-call result while the requesting call still stands; only reap
        // and resume via the durable outbox once no waiting call remains.
        if let Some(sent_at) = self
            .pending_prepared_chat
            .as_ref()
            .and_then(|pending| pending.live_outcome_sent_at)
        {
            if self
                .pending_prepared_chat
                .as_ref()
                .is_some_and(|pending| pending.delivered.load(Ordering::Acquire))
            {
                self.retire_delivered_prepared_chat_transaction(&request)?;
                return Ok(());
            }
            if super::super::PREPARE_CHAT_LIVE_OUTCOME.since(sent_at)
                < PREPARE_CHAT_LIVE_OUTCOME_GRACE
            {
                return Ok(());
            }
            // Bounded write to the client did not complete; clear live_outcome_sent_at and fall
            // through to reap (reply handle is spent, and double delivery beats silent loss).
            if let Some(pending) = self.pending_prepared_chat.as_mut() {
                pending.live_outcome_sent_at = None;
            }
            let _ = diagnostic_line(format!(
                "mutator_prepare_chat_live_outcome_undelivered chat={} request={}\n",
                self.host.session.workspace.identity, request.request_id
            ));
        } else if self.take_the_live_prepared_chat_route(&request) {
            self.create_prepared_chat_target(&mut request)?;
            let outcome = Self::prepared_chat_continuation_text(&request)?;
            let decision = request.typed_outcome()?;
            let handed_over = self
                .pending_prepared_chat
                .as_mut()
                .and_then(|pending| pending.reply.take())
                .is_some_and(|reply| {
                    reply
                        .try_send(PrepareChatPortalDecision::Decided { decision, outcome })
                        .is_ok()
                });
            if handed_over {
                if let Some(pending) = self.pending_prepared_chat.as_mut() {
                    pending.live_outcome_sent_at =
                        Some(super::super::PREPARE_CHAT_LIVE_OUTCOME.now());
                }
                // Record a system transcript note because tool-call results are hidden from the
                // transcript and the press would otherwise leave no visible mark.
                let note = prepared_chat_live_decision_note(&request)?;
                self.core.apply_and_record(TranscriptRecord::System {
                    text: note,
                    at_unix_ms: None,
                });
                self.revision = self.revision.wrapping_add(1).max(1);
                return Ok(());
            }
        }

        if let Some(pending) = self.pending_prepared_chat.as_mut() {
            if let Some(reply) = pending.reply.take() {
                let _ = reply.try_send(PrepareChatPortalDecision::DecisionRecorded {
                    request_id: request.request_id.clone(),
                });
            }
        }
        if !self.stop_portal_requester()? {
            return Ok(());
        }
        self.host
            .session
            .ownership
            .store
            .restore_prepared_chat_source_session(&request)?;
        self.create_prepared_chat_target(&mut request)?;
        let continuation = Self::prepared_chat_continuation_text(&request)?;
        self.retire_prepared_chat_source_delivery(&request)?;
        self.queue_prepared_chat_continuation(&request, &continuation)?;
        // Record queue-recovery debt before retiring the transaction so the next tick does not
        // treat an empty runner as idle.
        self.provider_queue_recovery_needed = chat_host_queue_recovery(
            &self.host.session.ownership.store,
            &request.source_chat,
            request.source_agent,
            self.core.transcript_messages_total,
        )? != ChatHostQueueRecovery::None;
        self.host
            .session
            .ownership
            .store
            .clear_prepared_chat_request(&request.source_chat)?;
        self.host
            .session
            .ownership
            .store
            .ensure_sidecars_durable()?;
        self.pending_prepared_chat = None;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::host::runtime::test_support::{
        reap_portal_requester, test_agent_runner, test_claude_client, HostTestRig,
    };
    use crate::tests_prelude::*;

    /// Guards against a loaded-machine race where EOF arrives before stop so ticks retire the
    /// runner without bumping revision; stop must advance revision so the window sees the stopped
    /// state.
    #[test]
    fn a_stopped_requester_reaches_the_window_even_when_its_output_had_already_ended() {
        let mut rig = HostTestRig::single(823);
        rig.install_claude_runner(9);
        rig.runtime
            .host
            .session
            .runner
            .as_mut()
            .unwrap()
            .stream_ended = true;
        rig.runtime.core.status = ChatStatus::Waiting;
        let published = rig.runtime.revision;

        reap_portal_requester(&mut rig.runtime);
        assert!(rig.runtime.host.session.runner.is_none());
        assert!(matches!(rig.runtime.core.status, ChatStatus::Ready));
        assert_ne!(
            rig.runtime.revision, published,
            "the stop moved no revision, so the window still shows the agent running"
        );

        let settled = rig.runtime.revision;
        assert!(rig.runtime.stop_portal_requester().unwrap());
        assert_eq!(rig.runtime.revision, settled);
    }

    /// A portal can stop its requester before ordinary polling adopts the
    /// independently queued writer and provider acknowledgements. Either
    /// ordering must retire only the handover that the provider took.
    #[test]
    fn stopping_a_portal_requester_commits_its_buffered_delivery_acknowledgement() {
        for (writer_is_late, output_ended, provider_accepted) in [
            (false, false, true),
            (true, false, true),
            (true, true, true),
            (false, false, false),
            (true, false, false),
        ] {
            let (_temporary, mut runtime) = mixed_runtime(1933);
            let model = AgentModel::CodexSol;
            let identity = runtime.host.session.workspace.identity.clone();
            let store = runtime.host.session.ownership.store.clone();
            let mut client = AgentClient::Codex(CodexClient::resumed_test_client("drain-thread"));
            let delivery_id = client.submit("The requesting handover", 1).unwrap();
            let response = json!({"id": if provider_accepted { 20 } else { 21 }, "result": {"turn": {
                "id": "drain-turn", "status": "inProgress", "items": []
            }}});
            let AgentClient::Codex(codex) = &mut client else {
                unreachable!()
            };
            codex
                .process
                .input
                .send(encode_content_json(&response).unwrap(), false)
                .unwrap();

            // Transport both real events, then put exactly the late one at
            // the drain boundary. Their arrival order changes no test input.
            let mut written = None;
            let mut accepted = None;
            let guard = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
            while written.is_none() || accepted.is_none() {
                if let Ok(event) = client.events().try_recv_queued() {
                    match &event.event {
                        AgentEvent::InputWritten { delivery_id: id } if *id == delivery_id => {
                            written = Some(Arc::new(event));
                        }
                        AgentEvent::Message { bytes, .. }
                            if serde_json::from_slice::<Value>(bytes).unwrap() == response =>
                        {
                            accepted = Some(Arc::new(event));
                        }
                        _ => {}
                    }
                }
                assert!(
                    !seeddesk_test_seal::hang_guard::passed(guard),
                    "the fixture transport hung"
                );
                std::thread::yield_now();
            }
            if writer_is_late {
                client
                    .handle_message(response, &mut runtime.core, 1933, 1)
                    .unwrap();
            }
            let handover = PendingMessage::Handover {
                item: "handover:requester".to_owned(),
                text: "The requesting handover".to_owned(),
                model,
                fed: runtime.core.transcript_messages_total,
                dispatch_unknown: ProviderDispatchState::Unknown,
            };
            let later = PendingMessage::unsent("Later input".to_owned());
            runtime.host.session.runner = Some(AgentRunner {
                stream_ended: output_ended,
                pending: VecDeque::from([handover, later]),
                pending_event: if writer_is_late { written } else { accepted },
                delivery_in_flight: Some(PendingDelivery {
                    id: delivery_id,
                    outbox_id: "handover:requester".to_owned(),
                    disposition: MessageDisposition::Submit,
                    writer_written: !writer_is_late,
                    provider_evidence: writer_is_late && provider_accepted,
                    problem_reported: false,
                }),
                turn_epoch: 1,
                ..test_agent_runner(
                    AgentIdentity::of_mixed_member(model, &identity).unwrap(),
                    client,
                )
            });
            runtime.host.session.store_pending_messages().unwrap();
            runtime.core.status = ChatStatus::Waiting;
            let guard = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
            while !runtime.stop_portal_requester().unwrap() {
                assert!(
                    !seeddesk_test_seal::hang_guard::passed(guard),
                    "the requester never stopped"
                );
                std::thread::yield_now();
            }
            let remaining = store.read_chat_queued(&identity).unwrap();
            assert_eq!(
                remaining.len(), if provider_accepted { 1 } else { 2 },
                "shutdown retired the wrong delivery (writer_is_late={writer_is_late}, output_ended={output_ended}, provider_accepted={provider_accepted}): {remaining:?}"
            );
            if provider_accepted {
                let roster = runtime.host.session.roster.as_ref().unwrap();
                assert_eq!(
                    roster.member(model).unwrap().last_handover.as_deref(),
                    Some("handover:requester")
                );
            } else {
                assert!(matches!(
                    &remaining[0],
                    QueuedMessageRecord::Handover {
                        dispatch_unknown: ProviderDispatchState::Unknown,
                        ..
                    }
                ));
            }
            assert!(
                matches!(remaining.last().unwrap(), QueuedMessageRecord::User { text, .. } if text == "Later input")
            );
        }
    }

    const QUESTION: &str =
        "question-held:11111111111111111111111111111111:22222222222222222222222222222222";
    const QUESTION_TEXT: &str = "A chat below asks: keep the existing VM coverage?";
    const OUTCOME: &str = "prepare-chat-outcome:4e76e4f2-a8d6-4a2b-9c3d-4e5f60718293";
    const OUTCOME_TEXT: &str = "Trusted Mutator Prepare-chat outcome: the chat was prepared.";

    #[track_caller]
    fn mixed_runtime(chat_id: u64) -> (TempDir, ChatHostRuntime) {
        let rig = HostTestRig::mixed(chat_id);
        (rig.temporary, rig.runtime)
    }

    fn queued(runtime: &ChatHostRuntime) -> Vec<QueuedMessageRecord> {
        runtime
            .host
            .session
            .ownership
            .store
            .read_chat_queued(&runtime.host.session.workspace.identity)
            .unwrap()
    }

    fn mutator_wrote(texts: &[&str]) -> String {
        texts
            .iter()
            .fold(crate::MIXED_HANDOVER_PREAMBLE.to_owned(), |prompt, text| {
                format!("{prompt}\n\n=== The Mutator wrote ===\n{text}")
            })
    }

    /// Guards against deadlock when a child question fills a mixed chat's single handover slot
    /// while a Prepare-chat card holds the provider back: outcome joins that handover idempotently.
    #[test]
    fn a_continuation_joins_the_handover_queued_while_its_request_waited() {
        let (_temporary, mut runtime) = mixed_runtime(1931);
        let model = AgentModel::ClaudeOpus;
        runtime
            .queue_trusted_portal_continuation(model, QUESTION, QUESTION_TEXT, "question routing")
            .unwrap();
        runtime
            .queue_trusted_portal_continuation(model, OUTCOME, OUTCOME_TEXT, "prepare-chat")
            .unwrap();
        let joined = queued(&runtime);
        assert_eq!(
            joined,
            [QueuedMessageRecord::Handover {
                item: format!("{QUESTION}:handover"),
                text: mutator_wrote(&[QUESTION_TEXT, OUTCOME_TEXT]),
                model,
                fed: runtime.core.transcript_messages_total,
                dispatch_unknown: ProviderDispatchState::Ready,
            }]
        );

        runtime
            .queue_trusted_portal_continuation(model, OUTCOME, OUTCOME_TEXT, "prepare-chat")
            .unwrap();
        runtime
            .queue_trusted_portal_continuation(model, QUESTION, QUESTION_TEXT, "question routing")
            .unwrap();
        assert_eq!(queued(&runtime), joined);
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.host.session.workspace.identity.clone();
        let log = open_chat_log(&store.log_path(&identity)).unwrap().unwrap();
        for item in [QUESTION, OUTCOME] {
            assert_eq!(
                log.messages
                    .iter()
                    .filter(|message| message.item_id.as_deref() == Some(item))
                    .count(),
                1,
                "{item} is recorded once"
            );
        }
        assert_eq!(
            chat_host_queue_recovery(
                &store,
                &identity,
                ChatAgent::Mixed,
                runtime.core.transcript_messages_total
            )
            .unwrap(),
            ChatHostQueueRecovery::Mixed(model)
        );
    }

    /// Guards against rewriting handovers for another model, with unknown dispatch state, or held
    /// in provider memory; only already-taken handovers with lost retirement are retired.
    #[test]
    fn a_continuation_never_rewrites_a_handover_a_provider_may_hold() {
        let (_temporary, mut runtime) = mixed_runtime(1932);
        let model = AgentModel::ClaudeOpus;
        const OTHER_MODEL: &str = "An instruction waiting for the other model.";
        const DISPATCHED: &str = "An instruction held behind uncertain delivery.";
        const TAKEN_UP: &str = "An instruction held behind the live provider.";
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.host.session.workspace.identity.clone();
        runtime
            .queue_trusted_portal_continuation(model, QUESTION, QUESTION_TEXT, "question routing")
            .unwrap();
        let original = queued(&runtime);

        assert!(runtime
            .queue_trusted_portal_continuation(
                AgentModel::CodexSol,
                "outcome:other-model",
                OTHER_MODEL,
                "prepare-chat"
            )
            .is_err());
        assert_eq!(queued(&runtime), original);

        let mut dispatched = original.clone();
        let QueuedMessageRecord::Handover {
            dispatch_unknown, ..
        } = &mut dispatched[0]
        else {
            unreachable!()
        };
        *dispatch_unknown = ProviderDispatchState::Unknown;
        store.write_chat_queued(&identity, &dispatched).unwrap();
        assert!(runtime
            .queue_trusted_portal_continuation(
                model,
                "outcome:dispatched",
                DISPATCHED,
                "prepare-chat"
            )
            .is_err());
        assert_eq!(queued(&runtime), dispatched);

        store.write_chat_queued(&identity, &original).unwrap();
        let QueuedMessageRecord::Handover {
            item, text, fed, ..
        } = original[0].clone()
        else {
            unreachable!()
        };
        let agent_identity = AgentIdentity::of_mixed_member(model, &identity).unwrap();
        let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap();
        let client = AgentClient::Claude(ClaudeClient {
            resumed: true,
            turn_active: false,
            ..test_claude_client(&agent_identity, process)
        });
        runtime.host.session.runner = Some(AgentRunner {
            pending: VecDeque::from([PendingMessage::Handover {
                item: item.clone(),
                text,
                model,
                fed,
                dispatch_unknown: ProviderDispatchState::Ready,
            }]),
            ..test_agent_runner(agent_identity, client)
        });
        assert!(runtime
            .queue_trusted_portal_continuation(model, "outcome:taken-up", TAKEN_UP, "prepare-chat")
            .is_err());
        assert_eq!(queued(&runtime), original);
        reap_portal_requester(&mut runtime);

        runtime.host.session.note_fed(model, fed, &item).unwrap();
        runtime
            .queue_trusted_portal_continuation(model, OUTCOME, OUTCOME_TEXT, "prepare-chat")
            .unwrap();
        assert_eq!(
            queued(&runtime),
            [QueuedMessageRecord::Handover {
                item: format!("{OUTCOME}:handover"),
                // The provider took only the original handover. Each
                // instruction recorded behind its fences is still owed once.
                text: mutator_wrote(&[OTHER_MODEL, DISPATCHED, TAKEN_UP, OUTCOME_TEXT]),
                model,
                fed: runtime.core.transcript_messages_total,
                dispatch_unknown: ProviderDispatchState::Ready,
            }]
        );
    }
}

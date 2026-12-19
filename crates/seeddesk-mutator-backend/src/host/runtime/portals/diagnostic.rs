use super::super::{
    chat_host_queue_recovery, newly_failing, ChatHostQueueRecovery, ChatHostRuntime,
    PendingMessage, DIAGNOSTIC_LIVE_OUTCOME_GRACE, DIAGNOSTIC_TRANSACTION_SCHEMA,
};
use crate::events::mpsc::TryRecvError;
use crate::{
    bounded_chat_control_text, diagnostic_consent_projection, diagnostic_continuation_item,
    diagnostic_continuation_text, diagnostic_line, diagnostic_turn_is_denied, now_unix_ms,
    ChatAgent, DiagnosticPortalDecision, DiagnosticTurnBinding, DurableDiagnosticRequest,
    DurableDiagnosticState, MessageDisposition, PendingDiagnosticConsent,
    MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES, MAX_DIAGNOSTIC_PORTAL_CONNECTIONS,
};
use anyhow::Result;
use std::sync::{atomic::Ordering, Arc};

impl ChatHostRuntime {
    /// Only explicit Stop may call this; provider exit, host replacement, and wait deadlines must
    /// not race the review panel.
    pub(in crate::host::runtime) fn withdraw_diagnostic_request(&mut self, reason: &str) {
        if let Some(withdrawn) = self.pending_diagnostic.take() {
            if let Some(durable) = withdrawn.durable.as_ref() {
                let store = &self.host.session.ownership.store;
                if let Err(error) = store
                    .clear_diagnostic_request(&durable.source_chat)
                    .and_then(|()| store.ensure_sidecars_durable())
                {
                    self.pending_diagnostic = Some(withdrawn);
                    let _ = diagnostic_line(format!(
                        "mutator_diagnostic_withdraw_failed chat={} reason={}\n",
                        self.host.session.workspace.identity,
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                    return;
                }
            }
            if let Some(reply) = withdrawn.reply {
                let _ = reply.try_send(DiagnosticPortalDecision::Deny(reason.to_owned()));
            }
            self.revision = self.revision.wrapping_add(1).max(1);
        }
    }

    fn retire_diagnostic_source_delivery(
        &mut self,
        request: &DurableDiagnosticRequest,
    ) -> Result<()> {
        self.retire_portal_source_delivery(
            request.source_agent,
            request.source_model,
            request.source_delivery_item.as_deref(),
            "diagnostic",
        )
    }

    fn queue_diagnostic_continuation(
        &mut self,
        request: &DurableDiagnosticRequest,
        text: &str,
    ) -> Result<()> {
        let item = diagnostic_continuation_item(&request.request_id);
        self.queue_trusted_portal_continuation(request.source_model, &item, text, "diagnostic")
    }

    pub(in crate::host::runtime) fn poll_diagnostic_portal(&mut self) {
        self.advance_diagnostic_transaction_reporting_failures();
        for _ in 0..MAX_DIAGNOSTIC_PORTAL_CONNECTIONS {
            match self.host.session.build_broker.try_recv_diagnostic() {
                Ok(request) => {
                    if let Some(reason) = crate::coordination::quarantine_refusal(
                        &self.host.session.ownership.store,
                        &self.host.session.workspace.identity,
                    ) {
                        let _ = request
                            .reply
                            .try_send(DiagnosticPortalDecision::Deny(reason.to_owned()));
                        continue;
                    }
                    if self.provider_parked()
                        || self.suspension.pending_landing().is_some()
                        || self.pending_diagnostic.is_some()
                        || self.pending_prepared_chat.is_some()
                        || self.pending_soak.is_some()
                    {
                        let _ = request.reply.try_send(DiagnosticPortalDecision::Deny(
                            "another trusted request is already awaiting the user".to_owned(),
                        ));
                        continue;
                    }
                    if !self.requesting_turn_is_running() {
                        let _ = request.reply.try_send(DiagnosticPortalDecision::Deny(
                            "the requesting backend turn is no longer active".to_owned(),
                        ));
                        continue;
                    }
                    let Some(runner) = self.host.session.runner.as_ref() else {
                        let _ = request.reply.try_send(DiagnosticPortalDecision::Deny(
                            "the requesting backend turn is no longer active".to_owned(),
                        ));
                        continue;
                    };
                    let binding = DiagnosticTurnBinding {
                        backend: runner.identity.backend,
                        model: runner.identity.model,
                        turn_epoch: runner.turn_epoch,
                    };
                    if diagnostic_turn_is_denied(&mut self.denied_diagnostic_turn, binding) {
                        let _ = request.reply.try_send(DiagnosticPortalDecision::Deny(
                            "raw diagnostics were already denied for this backend turn".to_owned(),
                        ));
                        continue;
                    }
                    let Some(source_session) = runner.client.session() else {
                        let _ = request.reply.try_send(DiagnosticPortalDecision::Deny(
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
                            let _ = request.reply.try_send(DiagnosticPortalDecision::Deny(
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
                        let _ = request.reply.try_send(DiagnosticPortalDecision::Deny(
                            "the requesting backend conversation could not be proved durable"
                                .to_owned(),
                        ));
                        continue;
                    }
                    let snapshot = Arc::clone(&request.snapshot);
                    let consent = diagnostic_consent_projection(
                        request.request_id.clone(),
                        request.reason.clone(),
                        &snapshot,
                        source_model.recorded_backend(),
                        source_model,
                        source_turn_epoch,
                    );
                    let durable = DurableDiagnosticRequest {
                        schema: DIAGNOSTIC_TRANSACTION_SCHEMA,
                        request_id: request.request_id,
                        source_chat: self.host.session.workspace.identity.clone(),
                        source_agent: self.core.agent,
                        source_model,
                        source_session,
                        source_turn_epoch,
                        source_delivery_item,
                        requested_unix_ms: request.requested_unix_ms,
                        wait_deadline_unix_ms: request.wait_deadline_unix_ms,
                        reason: request.reason,
                        snapshot: (*snapshot).clone(),
                        consent: consent.clone(),
                        state: DurableDiagnosticState::Awaiting {
                            requester_paused: false,
                        },
                    };
                    let store = &self.host.session.ownership.store;
                    if let Err(error) = store
                        .write_diagnostic_request(&durable.source_chat, &durable)
                        .and_then(|()| store.ensure_sidecars_durable())
                    {
                        let _ = request.reply.try_send(DiagnosticPortalDecision::Deny(
                            bounded_chat_control_text(
                                &format!("the diagnostic request could not be stored: {error:#}"),
                                MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
                            ),
                        ));
                        continue;
                    }
                    self.pending_diagnostic = Some(PendingDiagnosticConsent {
                        wire: consent,
                        snapshot,
                        reply: Some(request.reply),
                        user_attachment: false,
                        durable: Some(durable),
                        delivered: request.delivered,
                        live_outcome_sent_at: None,
                    });
                    self.revision = self.revision.wrapping_add(1).max(1);
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        self.advance_diagnostic_transaction_reporting_failures();
    }

    pub(in crate::host::runtime) fn advance_diagnostic_transaction_reporting_failures(&mut self) {
        let outcome = self.advance_diagnostic_transaction();
        if let Some(problem) = newly_failing(&mut self.diagnostic_problem, outcome) {
            let _ = diagnostic_line(format!(
                "mutator_diagnostic_advance_failed chat={} reason={}\n",
                self.host.session.workspace.identity,
                serde_json::to_string(&problem).unwrap_or_default()
            ));
        }
    }

    /// Whether the provider call that made the durable diagnostic request is
    /// still the exact call blocked in the portal.
    pub(in crate::host::runtime) fn diagnostic_call_is_still_waiting(&self) -> bool {
        self.pending_diagnostic.as_ref().is_some_and(|pending| {
            let Some(durable) = pending.durable.as_ref() else {
                return false;
            };
            pending.reply.is_some()
                && !durable.requester_paused()
                && durable.wait_deadline_unix_ms > now_unix_ms()
                && self.requesting_turn_is_running()
                && self.provider_turn_epoch() == durable.source_turn_epoch
        })
    }

    /// A decided or paused diagnostic transaction must own the provider
    /// process no longer before its durable continuation can be dispatched.
    pub(in crate::host::runtime) fn diagnostic_transaction_needs_the_provider_gone(&self) -> bool {
        let Some(pending) = self.pending_diagnostic.as_ref() else {
            return false;
        };
        let Some(durable) = pending.durable.as_ref() else {
            return false;
        };
        if matches!(
            durable.state,
            DurableDiagnosticState::Awaiting {
                requester_paused: false
            }
        ) {
            return false;
        }
        pending.live_outcome_sent_at.is_none() && !self.diagnostic_call_is_still_waiting()
    }

    fn retire_delivered_diagnostic_transaction(
        &mut self,
        request: &DurableDiagnosticRequest,
    ) -> Result<()> {
        let store = &self.host.session.ownership.store;
        store.clear_diagnostic_request(&request.source_chat)?;
        store.ensure_sidecars_durable()?;
        self.pending_diagnostic = None;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    /// Advance one durable raw-diagnostic transaction without ever treating
    /// the provider wait deadline as an approval expiry.
    pub fn advance_diagnostic_transaction(&mut self) -> Result<()> {
        let Some(mut request) = self
            .pending_diagnostic
            .as_ref()
            .and_then(|pending| pending.durable.clone())
        else {
            return Ok(());
        };
        if matches!(request.state, DurableDiagnosticState::Awaiting { .. }) {
            let deadline_passed = request.wait_deadline_unix_ms <= now_unix_ms();
            let turn_running = self.requesting_turn_is_running()
                && self.provider_turn_epoch() == request.source_turn_epoch;
            if (deadline_passed || !turn_running) && !request.requester_paused() {
                let _ = diagnostic_line(format!(
                    "mutator_diagnostic_requester_paused chat={} request={} deadline_passed={} turn_running={} waited_ms={}\n",
                    self.host.session.workspace.identity,
                    request.request_id,
                    deadline_passed,
                    turn_running,
                    now_unix_ms().saturating_sub(request.requested_unix_ms)
                ));
                request.state = DurableDiagnosticState::Awaiting {
                    requester_paused: true,
                };
                request.consent.requester_paused = true;
                let store = &self.host.session.ownership.store;
                store.write_diagnostic_request(&request.source_chat, &request)?;
                store.ensure_sidecars_durable()?;
                if let Some(pending) = self.pending_diagnostic.as_mut() {
                    pending.wire.requester_paused = true;
                    pending.durable = Some(request.clone());
                    if let Some(reply) = pending.reply.take() {
                        let _ = reply.try_send(DiagnosticPortalDecision::Paused {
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

        if let Some(sent_at) = self
            .pending_diagnostic
            .as_ref()
            .and_then(|pending| pending.live_outcome_sent_at)
        {
            if self
                .pending_diagnostic
                .as_ref()
                .is_some_and(|pending| pending.delivered.load(Ordering::Acquire))
            {
                self.retire_delivered_diagnostic_transaction(&request)?;
                return Ok(());
            }
            if super::super::DIAGNOSTIC_LIVE_OUTCOME.since(sent_at) < DIAGNOSTIC_LIVE_OUTCOME_GRACE
            {
                return Ok(());
            }
            if let Some(pending) = self.pending_diagnostic.as_mut() {
                pending.live_outcome_sent_at = None;
            }
            let _ = diagnostic_line(format!(
                "mutator_diagnostic_live_outcome_undelivered chat={} request={}\n",
                self.host.session.workspace.identity, request.request_id
            ));
        } else if self.diagnostic_call_is_still_waiting() {
            let decision = match request.state {
                DurableDiagnosticState::Share => DiagnosticPortalDecision::Share,
                DurableDiagnosticState::Deny => DiagnosticPortalDecision::Deny(
                    "the user denied this diagnostic snapshot".to_owned(),
                ),
                DurableDiagnosticState::Awaiting { .. } => unreachable!(),
            };
            let handed_over = self
                .pending_diagnostic
                .as_mut()
                .and_then(|pending| pending.reply.take())
                .is_some_and(|reply| reply.try_send(decision).is_ok());
            if handed_over {
                if let Some(pending) = self.pending_diagnostic.as_mut() {
                    pending.live_outcome_sent_at =
                        Some(super::super::DIAGNOSTIC_LIVE_OUTCOME.now());
                }
                return Ok(());
            }
        }

        if let Some(pending) = self.pending_diagnostic.as_mut() {
            if let Some(reply) = pending.reply.take() {
                let _ = reply.try_send(DiagnosticPortalDecision::DecisionRecorded {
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
            .restore_diagnostic_source_session(&request)?;
        let continuation = diagnostic_continuation_text(&request)?;
        self.retire_diagnostic_source_delivery(&request)?;
        self.queue_diagnostic_continuation(&request, &continuation)?;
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
            .clear_diagnostic_request(&request.source_chat)?;
        self.host
            .session
            .ownership
            .store
            .ensure_sidecars_durable()?;
        self.pending_diagnostic = None;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    /// Agent-originated durable transactions stay bound across provider exits; only menu
    /// attachments depend on current/next live backend.
    pub fn diagnostic_binding_is_current(&self, pending: &PendingDiagnosticConsent) -> bool {
        if pending.durable.is_some() {
            return true;
        }
        self.host.session.runner.as_ref().is_some_and(|runner| {
            runner.identity.backend.recorded() == pending.wire.backend
                && runner.identity.model == pending.wire.model
                && runner.turn_epoch == pending.wire.turn_epoch
                && !runner.stream_ended
        }) && pending.user_attachment
    }
}

#[cfg(test)]
mod tests {
    use crate::tests_prelude::*;

    /// The provider stops speaking for exactly as long as the person reads its
    /// permission card. That silence is explained, so it must not be reported
    /// as a stalled turn.
    #[test]
    fn a_displayed_permission_card_explains_its_provider_silence() {
        let (_temporary, mut host, chat) = test_hosted_single_chat(822);
        let identity = host.session.workspace.identity.clone();
        let agent_identity = AgentIdentity::of_chat(chat.agent, &identity)
            .unwrap()
            .unwrap();
        let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap();
        host.session.runner = Some(AgentRunner {
            egress_proxy: None,
            identity: agent_identity.clone(),
            client: AgentClient::Claude(ClaudeClient {
                account: None,
                process,
                stream: ClaudeStream::default(),
                session_id: agent_identity.claude_session,
                model: agent_identity.model,
                resumed: false,
                ready: true,
                turn_active: true,
                awaiting_command: None,
                lifecycle_correlated: false,
                stop_task_serial: 0,
            }),
            stream_ended: false,
            session_recorded: true,
            session_problem_reported: false,
            pending: VecDeque::new(),
            pending_event: None,
            delivery_in_flight: None,
            turn_epoch: 9,
            last_turn_activity_at: None,
            last_protocol_evidence_at: None,
            latest_status_evidence_at: None,
        });
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            "11111111-2222-4333-8444-555555555555",
            "0123456789abcdef0123456789abcdef",
            "i-45-09abcdef.sock",
        );
        let silent_since = seeddesk_core::clock::behaviour()
            - AGENT_RESPONSE_STALL_TIMEOUT
            - Duration::from_secs(1);

        runtime.core.status = ChatStatus::Streaming;
        let runner = runtime.host.session.runner.as_mut().expect("the live turn");
        runner.last_turn_activity_at = Some(silent_since);
        let mut budget = AgentPollBudget::for_ui_turn();
        runtime
            .host
            .session
            .poll_agent(&mut runtime.core, &mut budget, true)
            .unwrap();
        assert!(
            matches!(runtime.core.status, ChatStatus::Streaming),
            "waiting on a permission card is not a stalled turn: {:?}",
            runtime.core.status
        );

        let runner = runtime.host.session.runner.as_mut().expect("the live turn");
        runner.last_turn_activity_at = Some(silent_since);
        let mut budget = AgentPollBudget::for_ui_turn();
        runtime
            .host
            .session
            .poll_agent(&mut runtime.core, &mut budget, false)
            .unwrap();
        assert!(
            matches!(runtime.core.status, ChatStatus::Stalled),
            "an unexplained silence is still reported: {:?}",
            runtime.core.status
        );
    }
}

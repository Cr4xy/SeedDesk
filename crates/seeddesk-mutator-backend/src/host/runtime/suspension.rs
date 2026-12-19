//! One chat's suspension owner. Durable records remain the store's; observers,
//! pending requests and provider lifetime belong to this host incarnation.
use super::{
    gate_wait::{GateWait, PendingGatePark},
    landing_wait::{LandingReports, LandingWait, PendingLandingPark},
    release_check_wait::ReleaseCheckWait,
    restart_wait::RestartWait,
};
use crate::host::wake::{DeliveryDeferral, WakeCause};
use crate::{
    ChatStore, PublicationDurability, PublicationOutcome, WaitKind, WaitRecord, WaitRecovery,
};
use anyhow::{ensure, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

/// Identifies one live foreground turn of one provider launch, without
/// depending on `completed_turns` (which Gemini increments across steered
/// prompt yields while keeping the same `turn_epoch`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LiveTurnKey {
    provider_starts: u64,
    turn_epoch: u64,
}

impl LiveTurnKey {
    pub(super) const fn new(provider_starts: u64, turn_epoch: u64) -> Self {
        Self {
            provider_starts,
            turn_epoch,
        }
    }
}

/// The chat notice saying the Mutator stopped ending waits that gave the
/// agent nothing new.
const WAKES_WITHOUT_NEWS_NOTICE: &str = "wakes-without-news";

enum ActiveWait {
    Gate(GateWait),
    Landing(LandingWait),
    Restart(RestartWait),
    ReleaseCheck(ReleaseCheckWait),
}

struct IoRetry {
    next: Instant,
    failures: u32,
    problem: String,
}

#[derive(Default)]
pub struct SuspensionController {
    active: Option<ActiveWait>,
    pending_landing: Option<PendingLandingPark>,
    prepared_landing: Option<crate::landing_wait::DurableLandingWait>,
    pending_gate: Option<PendingGatePark>,
    reports: LandingReports,
    /// A read failure or conflicting records never become an idle provider.
    /// Retry reads existing evidence; it neither selects nor deletes a record.
    recovery_problem: Option<String>,
    recovery_retryable: bool,
    next_recovery: Option<Instant>,
    recovery_failures: u32,
    pending_publication: Option<WaitRecord>,
    pending_retirement: Option<(WaitKind, String)>,
    cancelling: bool,
    io_retry: Option<IoRetry>,
    reported_problem: Option<String>,
    /// Linked-chat messages delivered into an already-running turn (steered
    /// or queued into `runner.pending` without opening a new turn), keyed by
    /// sender chat identity.
    mid_turn_chat_messages: BTreeMap<String, (LiveTurnKey, String)>,
    /// Informational coordinator messages that satisfied a
    /// `park_until_coordinator` check while still in `pending_parent_messages`,
    /// so routing delivers them immediately instead of shelving them as passive
    /// updates.
    promoted_coordinator_messages: BTreeSet<String>,
}

impl SuspensionController {
    pub(super) fn recover(store: &ChatStore, identity: &str) -> Self {
        let mut controller = Self::default();
        controller.apply_recovery(store.recover_wait(identity));
        controller
    }

    fn apply_recovery(&mut self, recovery: WaitRecovery) {
        match recovery {
            WaitRecovery::None => self.recovery_problem = None,
            WaitRecovery::Recovered(record) => {
                self.active = Some(match *record {
                    WaitRecord::Gate(wait) => ActiveWait::Gate(GateWait::recovered(wait)),
                    WaitRecord::Landing(wait) => ActiveWait::Landing(LandingWait::recovered(wait)),
                    WaitRecord::Restart(wait) => ActiveWait::Restart(RestartWait::recovered(wait)),
                    WaitRecord::ReleaseCheck(wait) => {
                        ActiveWait::ReleaseCheck(ReleaseCheckWait::recovered(wait))
                    }
                });
                self.recovery_problem = None;
            }
            WaitRecovery::Retryable(problem) => {
                self.recovery_retryable = true;
                self.recovery_problem = Some(problem);
            }
            WaitRecovery::Blocked(problem) => {
                self.recovery_retryable = false;
                self.recovery_problem = Some(problem);
            }
        }
    }

    pub(super) fn retry_recovery(&mut self, store: &ChatStore, identity: &str) {
        let now = seeddesk_core::clock::behaviour();
        self.retry_recovery_using(now, || store.recover_wait(identity));
    }

    fn retry_recovery_using(&mut self, now: Instant, read: impl FnOnce() -> WaitRecovery) {
        if self.recovery_retryable
            && self.recovery_problem.is_some()
            && self.next_recovery.is_none_or(|at| now >= at)
        {
            self.apply_recovery(read());
            self.recovery_failures = self.recovery_failures.saturating_add(1);
            self.next_recovery = Some(
                now + super::provider::host_transcript_recovery_retry_delay(self.recovery_failures),
            );
        }
    }

    pub(super) fn recovery_problem(&self) -> Option<&str> {
        self.recovery_problem.as_deref()
    }

    pub(super) fn owns_provider(&self) -> bool {
        self.active.is_some()
            || self.pending_gate.is_some()
            || self.pending_landing.is_some()
            || self.prepared_landing.is_some()
            || self.recovery_problem.is_some()
            || self.cancelling
            || self.pending_publication.is_some()
            || self.pending_retirement.is_some()
    }

    pub(super) fn begin_stop(&mut self) {
        if !self.cancelling {
            self.io_retry = None;
        }
        self.cancelling = true;
    }
    pub(super) fn stop_confirmed(&mut self) {
        self.cancelling = false;
        self.recovery_problem = None;
        self.pending_publication = None;
        self.pending_retirement = None;
        self.io_retry = None;
    }

    pub(super) fn automatic_actions_allowed(&self) -> bool {
        !self.cancelling && self.recovery_problem.is_none()
    }

    pub(super) fn publish(
        &mut self,
        store: &ChatStore,
        identity: &str,
        record: WaitRecord,
    ) -> Result<()> {
        self.io_ready()?;
        let result = self.publish_inner(store, identity, record);
        self.observe_io(&result);
        result
    }

    pub(super) fn retry_deadline(&self) -> Option<Instant> {
        self.io_retry.as_ref().map(|retry| retry.next)
    }

    fn io_ready(&self) -> Result<()> {
        if let Some(retry) = &self.io_retry {
            if seeddesk_core::clock::behaviour() < retry.next {
                anyhow::bail!("{}", retry.problem);
            }
        }
        Ok(())
    }

    fn observe_io(&mut self, result: &Result<()>) {
        match result {
            Ok(()) => {
                self.io_retry = None;
                self.reported_problem = None;
            }
            Err(error) => {
                let failures = self
                    .io_retry
                    .as_ref()
                    .map_or(1, |retry| retry.failures.saturating_add(1));
                self.io_retry = Some(IoRetry {
                    next: seeddesk_core::clock::behaviour()
                        + super::provider::host_transcript_recovery_retry_delay(failures),
                    failures,
                    problem: format!("{error:#}"),
                });
            }
        }
    }

    fn publish_inner(
        &mut self,
        store: &ChatStore,
        identity: &str,
        record: WaitRecord,
    ) -> Result<()> {
        let (kind, id) = record.key();
        if self
            .pending_retirement
            .as_ref()
            .is_some_and(|(pending_kind, pending_id)| *pending_kind == kind && pending_id == id)
        {
            return Ok(());
        }
        if self.pending_publication.as_ref() == Some(&record) {
            store.ensure_sidecars_durable()?;
            self.pending_publication = None;
            return Ok(());
        }
        match store.publish_wait(identity, &record) {
            PublicationOutcome::NotCommitted(error) => Err(error),
            PublicationOutcome::Committed(PublicationDurability::Fenced) => {
                self.pending_publication = None;
                Ok(())
            }
            PublicationOutcome::Committed(PublicationDurability::Pending(problem)) => {
                self.pending_publication = Some(record);
                anyhow::bail!("{problem}")
            }
        }
    }

    pub(super) fn retire(
        &mut self,
        store: &ChatStore,
        identity: &str,
        kind: WaitKind,
        id: &str,
    ) -> Result<()> {
        self.io_ready()?;
        let result = self.retire_inner(store, identity, kind, id);
        self.observe_io(&result);
        result
    }

    fn retire_inner(
        &mut self,
        store: &ChatStore,
        identity: &str,
        kind: WaitKind,
        id: &str,
    ) -> Result<()> {
        if self
            .pending_retirement
            .as_ref()
            .is_some_and(|(pending_kind, pending_id)| *pending_kind == kind && pending_id == id)
        {
            store.ensure_sidecars_durable()?;
            self.pending_retirement = None;
            self.pending_publication = None;
            return Ok(());
        }
        match store.retire_wait(identity, kind) {
            PublicationOutcome::NotCommitted(error) => Err(error),
            PublicationOutcome::Committed(PublicationDurability::Fenced) => {
                self.pending_publication = None;
                Ok(())
            }
            PublicationOutcome::Committed(PublicationDurability::Pending(problem)) => {
                self.pending_retirement = Some((kind, id.to_owned()));
                anyhow::bail!("{problem}")
            }
        }
    }

    pub(super) fn gate(&self) -> Option<&GateWait> {
        match &self.active {
            Some(ActiveWait::Gate(wait)) => Some(wait),
            _ => None,
        }
    }

    pub(super) fn gate_mut(&mut self) -> Option<&mut GateWait> {
        match &mut self.active {
            Some(ActiveWait::Gate(wait)) => Some(wait),
            _ => None,
        }
    }

    pub(super) fn landing(&self) -> Option<&LandingWait> {
        match &self.active {
            Some(ActiveWait::Landing(wait)) => Some(wait),
            _ => None,
        }
    }

    pub(super) fn landing_mut(&mut self) -> Option<&mut LandingWait> {
        match &mut self.active {
            Some(ActiveWait::Landing(wait)) => Some(wait),
            _ => None,
        }
    }

    pub(super) fn restart(&self) -> Option<&RestartWait> {
        match &self.active {
            Some(ActiveWait::Restart(wait)) => Some(wait),
            _ => None,
        }
    }

    pub(super) fn restart_mut(&mut self) -> Option<&mut RestartWait> {
        match &mut self.active {
            Some(ActiveWait::Restart(wait)) => Some(wait),
            _ => None,
        }
    }

    pub(super) fn release_check(&self) -> Option<&ReleaseCheckWait> {
        match &self.active {
            Some(ActiveWait::ReleaseCheck(wait)) => Some(wait),
            _ => None,
        }
    }

    pub(super) fn release_check_mut(&mut self) -> Option<&mut ReleaseCheckWait> {
        match &mut self.active {
            Some(ActiveWait::ReleaseCheck(wait)) => Some(wait),
            _ => None,
        }
    }

    pub(super) fn set_gate(&mut self, wait: Option<GateWait>) -> Result<()> {
        ensure!(
            self.active.is_none() || self.gate().is_some(),
            "another wait owns this chat's provider"
        );
        self.active = wait.map(ActiveWait::Gate);
        self.mid_turn_chat_messages.clear();
        Ok(())
    }

    pub(super) fn set_landing(&mut self, wait: Option<LandingWait>) -> Result<()> {
        ensure!(
            self.active.is_none() || self.landing().is_some(),
            "another wait owns this chat's provider"
        );
        self.active = wait.map(ActiveWait::Landing);
        self.mid_turn_chat_messages.clear();
        Ok(())
    }

    pub(super) fn set_restart(&mut self, wait: Option<RestartWait>) -> Result<()> {
        ensure!(
            self.active.is_none() || self.restart().is_some(),
            "another wait owns this chat's provider"
        );
        self.active = wait.map(ActiveWait::Restart);
        self.mid_turn_chat_messages.clear();
        Ok(())
    }

    pub(super) fn set_release_check(&mut self, wait: Option<ReleaseCheckWait>) -> Result<()> {
        ensure!(
            self.active.is_none() || self.release_check().is_some(),
            "another wait owns this chat's provider"
        );
        self.active = wait.map(ActiveWait::ReleaseCheck);
        self.mid_turn_chat_messages.clear();
        Ok(())
    }

    pub(super) fn pending_landing(&self) -> Option<&PendingLandingPark> {
        self.pending_landing.as_ref()
    }

    pub(super) fn pending_gate(&self) -> Option<&PendingGatePark> {
        self.pending_gate.as_ref()
    }
    pub(super) fn pending_gate_mut(&mut self) -> Option<&mut PendingGatePark> {
        self.pending_gate.as_mut()
    }
    pub(super) fn set_pending_gate(&mut self, pending: PendingGatePark) -> Result<()> {
        ensure!(
            self.active.is_none() && self.pending_gate.is_none() && self.pending_landing.is_none(),
            "another wait owns this chat's provider"
        );
        self.pending_gate = Some(pending);
        Ok(())
    }
    pub(super) fn take_pending_gate(&mut self) -> Option<PendingGatePark> {
        self.pending_gate.take()
    }

    pub(super) fn set_pending_landing(&mut self, pending: Option<PendingLandingPark>) {
        self.pending_landing = pending;
    }

    pub(super) fn take_pending_landing(&mut self) -> Option<PendingLandingPark> {
        self.prepared_landing = None;
        self.pending_landing.take()
    }

    pub(super) fn prepared_landing(&self) -> Option<&crate::landing_wait::DurableLandingWait> {
        self.prepared_landing.as_ref()
    }
    pub(super) fn prepare_landing(&mut self, record: crate::landing_wait::DurableLandingWait) {
        self.prepared_landing = Some(record);
    }

    pub(super) fn reports(&self) -> &LandingReports {
        &self.reports
    }
    pub(super) fn reports_mut(&mut self) -> &mut LandingReports {
        &mut self.reports
    }

    pub(super) fn note_mid_turn_chat_message(&mut self, turn: LiveTurnKey, from: &str, item: &str) {
        self.mid_turn_chat_messages
            .retain(|_, (entry_turn, _)| *entry_turn == turn);
        self.mid_turn_chat_messages
            .insert(from.to_owned(), (turn, item.to_owned()));
    }

    pub(super) fn mid_turn_chat_message_item(&self, turn: LiveTurnKey, from: &str) -> Option<&str> {
        self.mid_turn_chat_messages
            .get(from)
            .filter(|(entry_turn, _)| *entry_turn == turn)
            .map(|(_, item)| item.as_str())
    }

    pub(super) fn clear_mid_turn_chat_message(&mut self, from: &str) {
        self.mid_turn_chat_messages.remove(from);
    }

    pub(super) fn promote_coordinator_message(&mut self, id: &str) {
        self.promoted_coordinator_messages.insert(id.to_owned());
    }

    pub(super) fn is_promoted_coordinator_message(&self, id: &str) -> bool {
        self.promoted_coordinator_messages.contains(id)
    }

    pub(super) fn forget_promoted_coordinator_message(&mut self, id: &str) {
        self.promoted_coordinator_messages.remove(id);
    }

    pub(super) fn retain_promoted_coordinator_messages(
        &mut self,
        pending: &[crate::question_routing::ParentMessage],
    ) {
        self.promoted_coordinator_messages
            .retain(|id| pending.iter().any(|message| &message.id == id));
    }
}

impl super::ChatHostRuntime {
    pub(super) fn live_turn_key(&self) -> Option<LiveTurnKey> {
        let runner = self.host.session.runner.as_ref()?;
        (runner.turn_epoch != 0 && !runner.stream_ended)
            .then(|| LiveTurnKey::new(self.host.session.provider_starts.total(), runner.turn_epoch))
    }

    pub(super) fn runner_has_pending_item(&self, item: &str) -> bool {
        self.host.session.runner.as_ref().is_some_and(|runner| {
            runner
                .delivery_in_flight
                .as_ref()
                .is_some_and(|delivery| delivery.outbox_id == item)
                || runner
                    .pending
                    .iter()
                    .any(|pending| pending.outbox_id() == Some(item))
        })
    }

    /// Storage failure is not evidence that the asking provider ended its
    /// turn. Keep that lifecycle fact intact while reporting a retryable park.
    pub(super) fn report_suspension_problem(&mut self, detail: String) {
        if self.suspension.reported_problem.as_ref() == Some(&detail)
            || matches!(&self.core.status, crate::ChatStatus::Failed(previous) if previous == &detail)
        {
            return;
        }
        self.suspension.reported_problem = Some(detail.clone());
        if self.requesting_turn_is_running() {
            self.core
                .upsert_system_notice("suspension-storage-problem".to_owned(), detail);
        } else {
            self.core.fail(detail);
        }
        self.revision = self.revision.wrapping_add(1).max(1);
    }

    /// Reuse a published instruction before recomputing a continuation whose
    /// explanatory child counts can change. The normal queue helper still
    /// verifies its exact transcript/outbox identity, text and feed boundary.
    pub(super) fn saved_wait_instruction(&self, item: &str) -> Result<Option<String>> {
        let store = &self.host.session.ownership.store;
        let identity = &self.host.session.workspace.identity;
        if let Some(crate::QueuedMessageRecord::Instruction { text, .. }) = store
            .read_chat_queued(identity)?
            .into_iter()
            .find(|record| record.item() == Some(item))
        {
            return Ok(Some(text));
        }
        crate::durable_host_instruction_text(&store.log_path(identity), identity, item)
    }

    pub(super) fn wake_suspension_for_input(&mut self, cause: WakeCause) -> Result<()> {
        if self.end_suspension_for_input(cause)?.is_some() {
            self.resume_provider_after_wake()?;
        }
        Ok(())
    }

    pub(super) fn resume_provider_after_wake(&mut self) -> Result<()> {
        self.provider_recovery_retry.reset();
        self.recover_pending_provider_if_due();
        ensure!(
            self.host.session.runner.is_some(),
            DeliveryDeferral::AgentResuming
        );
        Ok(())
    }

    /// The kind of wait the agent is parked in, as journal lines name it.
    pub(super) fn parked_wait_kind(&self) -> Option<&'static str> {
        if let Some(wait) = self.suspension.gate() {
            return Some(if wait.durable.diagnostic.is_some() {
                "diagnostic"
            } else {
                "gate"
            });
        }
        if let Some(wait) = self.suspension.landing() {
            return Some(if wait.durable.children {
                "children"
            } else if wait.durable.coordinator {
                "coordinator"
            } else {
                "landing"
            });
        }
        if self.suspension.release_check().is_some() {
            return Some("release_check");
        }
        self.suspension.restart().map(|wait| {
            if wait.durable.timer.is_some() {
                "timer"
            } else {
                "restart"
            }
        })
    }

    pub(super) fn parked_wait_model(&self) -> Option<crate::AgentModel> {
        self.suspension
            .gate()
            .map(|wait| wait.durable.model)
            .or_else(|| self.suspension.landing().map(|wait| wait.durable.model))
            .or_else(|| self.suspension.restart().map(|wait| wait.durable.model))
            .or_else(|| {
                self.suspension
                    .release_check()
                    .map(|wait| wait.durable.model)
            })
    }

    /// Ends the parked wait and queues its resume without starting the provider so input can still
    /// join it; refusals leave the wait intact.
    /// After WAKES_WITHOUT_NEWS_LIMIT consecutive fruitless Mutator wakes, the next wait stays
    /// standing with a chat notice.
    pub(super) fn end_suspension_for_input(
        &mut self,
        cause: WakeCause,
    ) -> Result<Option<&'static str>> {
        let writer = match cause {
            WakeCause::Person => super::gate_wait::GateWaitWaker::Person,
            _ => super::gate_wait::GateWaitWaker::Mutator,
        };
        // A deliberate input can retry a repaired record. Automatic ticks do
        // not reinterpret a conflict or an unsupported format as an idle chat.
        if self.suspension.recovery_problem().is_some() {
            let recovery = self
                .host
                .session
                .ownership
                .store
                .recover_wait(&self.host.session.workspace.identity);
            self.suspension.apply_recovery(recovery);
        }
        if let Some(problem) = self.suspension.recovery_problem() {
            anyhow::bail!("The saved wait still needs recovery: {problem}");
        }
        ensure!(!self.suspension.cancelling, DeliveryDeferral::Stopping);
        ensure!(
            self.suspension.pending_gate().is_none() && self.suspension.pending_landing().is_none(),
            DeliveryDeferral::ProviderParking
        );
        let Some(wait) = self.parked_wait_kind() else {
            if cause == WakeCause::Person {
                self.wakes.forget_repark();
            }
            return Ok(None);
        };
        let now = seeddesk_core::clock::behaviour();
        if !cause.brings_news() {
            ensure!(
                !self.wakes.suppresses_mutator_wakes(),
                DeliveryDeferral::WakesWithoutNews
            );
            if let Some(streak) = self.wakes.before_mutator_wake(now) {
                self.report_wakes_without_news(streak);
                ensure!(
                    !self.wakes.suppresses_mutator_wakes(),
                    DeliveryDeferral::WakesWithoutNews
                );
            }
        }
        self.end_gate_wait_for_input(writer)?;
        self.end_landing_wait_for_input(writer)?;
        self.end_restart_wait_for_input(writer)?;
        self.end_release_check_wait_for_input(writer)?;
        let since = self.wakes.ended(cause, wait, now);
        self.wakes
            .resumed_turn(cause, wait, now, self.core.completed_turns);
        let _ = crate::diagnostic_line(format!(
            "mutator_wait_ended elapsed_ms={} outcome={} wait={wait} chat={}\n",
            since.as_millis(),
            cause.as_str(),
            self.host.session.workspace.identity,
        ));
        Ok(Some(wait))
    }

    /// Say in the journal, and once the run is long enough in the chat
    /// itself, that the Mutator keeps ending this chat's wait for nothing.
    fn report_wakes_without_news(&mut self, streak: crate::host::wake::WakesWithoutNews) {
        let _ = crate::diagnostic_line(format!(
            "mutator_wait_ended_without_news elapsed_ms={} outcome={} wait={} repeats={} chat={}\n",
            streak.lasted.as_millis(),
            streak.cause.as_str(),
            streak.wait,
            streak.repeats,
            self.host.session.workspace.identity,
        ));
        if streak.repeats >= crate::host::wake::WAKES_WITHOUT_NEWS_LIMIT {
            self.core.upsert_system_notice(
                WAKES_WITHOUT_NEWS_NOTICE.to_owned(),
                format!(
                    "The Mutator ended this chat's wait {} times in a row without giving the agent \
                     anything new, so it has stopped doing that. Messages for the agent now wait \
                     until its next turn. Writing to the chat resumes it as usual.",
                    streak.repeats
                ),
            );
            self.revision = self.revision.wrapping_add(1).max(1);
        }
    }

    /// Read every record before changing one: an explicit Stop can cancel
    /// conflicting valid waits, but cannot guess an attempt from damaged data.
    pub(super) fn abandon_recovery_waits(&mut self) -> Result<()> {
        if self.suspension.recovery_problem().is_none() {
            return Ok(());
        }
        // A previous Stop may already have unlinked the last record. Its
        // identity still owns the final directory fence even when reads below
        // find absence.
        if let Some((kind, id)) = self.suspension.pending_retirement.clone() {
            self.retire_suspension(kind, &id)?;
        }
        let store = &self.host.session.ownership.store;
        let identity = &self.host.session.workspace.identity;
        let records = [
            store.read_gate_wait(identity)?.map(WaitRecord::Gate),
            store.read_landing_wait(identity)?.map(WaitRecord::Landing),
            store.read_restart_wait(identity)?.map(WaitRecord::Restart),
            store
                .read_release_check_wait(identity)?
                .map(WaitRecord::ReleaseCheck),
        ];
        for record in records.into_iter().flatten() {
            if let WaitRecord::Gate(wait) = &record {
                let inspector = self
                    .host
                    .session
                    .build_broker
                    .vm_gateway()
                    .gate_inspector
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("gate cancellation is unavailable"))?;
                let reply = inspector.cancel(&wait.attempt_id);
                ensure!(
                    matches!(
                        reply.outcome,
                        crate::vm_bridge::VmPortalOutcome::Ok
                            | crate::vm_bridge::VmPortalOutcome::Refused
                    ),
                    "The parked gate could not be cancelled; its subscription is still retained."
                );
            }
            let (kind, id) = record.key();
            self.retire_suspension(kind, id)?;
        }
        Ok(())
    }

    pub(super) fn note_result_resume(&mut self, cause: WakeCause, wait: &'static str) {
        let now = seeddesk_core::clock::behaviour();
        let elapsed = self.wakes.ended(cause, wait, now);
        self.wakes.news_delivered();
        self.wakes
            .resumed_turn(cause, wait, now, self.core.completed_turns);
        let _ = crate::diagnostic_line(format!(
            "mutator_wait_ended elapsed_ms={} outcome={} wait={wait}\n",
            elapsed.as_millis(),
            cause.as_str()
        ));
    }

    fn note_repark(&mut self) {
        if let Some((cause, wait, elapsed, turns)) = self
            .wakes
            .reparked(seeddesk_core::clock::behaviour(), self.core.completed_turns)
        {
            let _ = crate::diagnostic_line(format!(
                "mutator_wake_repark elapsed_ms={} outcome={} wait={wait} records={turns}\n",
                elapsed.as_millis(),
                cause.as_str()
            ));
        }
    }

    pub(super) fn persist_gate_wait(
        &mut self,
        record: &crate::gate::parking::DurableGateWait,
    ) -> Result<()> {
        let fresh = self
            .suspension
            .gate()
            .is_none_or(|wait| wait.durable.id != record.id);
        self.suspension.publish(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
            WaitRecord::Gate(record.clone()),
        )?;
        if fresh {
            self.note_repark();
        }
        Ok(())
    }

    pub(super) fn persist_landing_wait(
        &mut self,
        record: &crate::landing_wait::DurableLandingWait,
    ) -> Result<()> {
        let fresh = self
            .suspension
            .landing()
            .is_none_or(|wait| wait.durable.id != record.id);
        self.suspension.publish(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
            WaitRecord::Landing(record.clone()),
        )?;
        if fresh {
            self.note_repark();
        }
        Ok(())
    }

    pub(super) fn persist_restart_wait(
        &mut self,
        record: &crate::restart_wait::DurableRestartWait,
    ) -> Result<()> {
        let fresh = self
            .suspension
            .restart()
            .is_none_or(|wait| wait.durable.id != record.id);
        self.suspension.publish(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
            WaitRecord::Restart(record.clone()),
        )?;
        if fresh {
            self.note_repark();
        }
        Ok(())
    }

    pub(super) fn persist_release_check_wait(
        &mut self,
        record: &crate::release_check_wait::DurableReleaseCheckWait,
    ) -> Result<()> {
        let fresh = self
            .suspension
            .release_check()
            .is_none_or(|wait| wait.durable.id != record.id);
        self.suspension.publish(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
            WaitRecord::ReleaseCheck(record.clone()),
        )?;
        if fresh {
            self.note_repark();
        }
        Ok(())
    }

    pub(super) fn retire_suspension(&mut self, kind: WaitKind, id: &str) -> Result<()> {
        self.suspension.retire(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
            kind,
            id,
        )
    }

    pub(super) fn poll_suspension(&mut self) {
        self.suspension.retry_recovery(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
        );
        if let Some(problem) = self.suspension.recovery_problem() {
            let detail = format!("Could not recover this chat's saved wait: {problem}");
            if !matches!(&self.core.status, crate::ChatStatus::Failed(previous) if previous == &detail)
            {
                self.core.fail(detail);
                self.revision = self.revision.wrapping_add(1).max(1);
            }
            return;
        }
        if self.suspension.automatic_actions_allowed() {
            if self.suspension.io_ready().is_err() {
                return;
            }
            // A saved person handover wins over a result observed after its
            // outbox commit, including after a host or SeedDesk restart.
            if let Err(error) = self.finish_parked_handover() {
                if self.suspension.io_retry.is_none() {
                    self.suspension
                        .observe_io(&Err(anyhow::anyhow!("{error:#}")));
                }
                let detail = format!(
                    "Could not finish this chat's saved model handover; it will retry: {error:#}"
                );
                if !matches!(&self.core.status, crate::ChatStatus::Failed(previous) if previous == &detail)
                {
                    self.core.fail(detail);
                    self.revision = self.revision.wrapping_add(1).max(1);
                }
                return;
            }
            self.suspension.io_retry = None;
            self.poll_gate_wait();
            self.poll_landing_wait();
            self.poll_restart_wait();
            self.poll_release_check_wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{test_saved_gate_wait, test_saved_landing_wait};
    use crate::tests_prelude::*;
    use std::{cell::Cell, time::Duration};

    const CHAT: &str = "11111111111111111111111111111111";

    #[test]
    fn one_wait_owns_the_provider_and_a_second_kind_cannot_replace_it() {
        let (_temporary, store) = test_chat_store();
        store
            .write_gate_wait(CHAT, &test_saved_gate_wait())
            .unwrap();
        let mut owner = SuspensionController::recover(&store, CHAT);
        assert!(owner.owns_provider());
        assert!(owner
            .set_landing(Some(LandingWait::recovered(test_saved_landing_wait())))
            .is_err());
        assert_eq!(owner.gate().unwrap().durable, test_saved_gate_wait());
        assert!(owner.landing().is_none());
    }

    #[test]
    fn cleanup_failure_retries_its_fence_without_republishing_a_retired_wait() {
        let (temporary, store) = test_chat_store();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        let record = test_saved_gate_wait();
        store.write_gate_wait(CHAT, &record).unwrap();
        let mut owner = SuspensionController::recover(&store, CHAT);
        store.fail_next_gate_wait_clear_for_test(CHAT);
        assert!(owner
            .retire(&store, CHAT, WaitKind::Gate, &record.id)
            .is_err());
        assert!(store.read_gate_wait(CHAT).unwrap().is_none());
        assert!(owner.owns_provider());
        clock.advance(Duration::from_secs(1));
        owner
            .publish(&store, CHAT, WaitRecord::Gate(record.clone()))
            .unwrap();
        assert!(
            store.read_gate_wait(CHAT).unwrap().is_none(),
            "cleanup does not recreate its source record"
        );
        owner
            .retire(&store, CHAT, WaitKind::Gate, &record.id)
            .unwrap();
        owner.set_gate(None).unwrap();
        assert!(!owner.owns_provider());
    }

    #[test]
    fn a_stop_cleanup_failure_retains_ownership_and_inhibits_automatic_wakes() {
        let (temporary, store) = test_chat_store();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        let record = test_saved_gate_wait();
        store.write_gate_wait(CHAT, &record).unwrap();
        let mut owner = SuspensionController::recover(&store, CHAT);
        owner.begin_stop();
        store.fail_next_gate_wait_clear_for_test(CHAT);
        assert!(owner
            .retire(&store, CHAT, WaitKind::Gate, &record.id)
            .is_err());
        assert_eq!(owner.gate().unwrap().durable, record);
        assert!(!owner.automatic_actions_allowed());
        clock.advance(Duration::from_secs(1));
        owner
            .retire(&store, CHAT, WaitKind::Gate, &record.id)
            .unwrap();
        owner.set_gate(None).unwrap();
        assert!(
            owner.owns_provider(),
            "the rest of the explicit Stop still has to settle"
        );
        owner.stop_confirmed();
        assert!(!owner.owns_provider());
    }

    #[test]
    fn stopping_conflicting_records_retries_the_unlinked_records_fence() {
        let (temporary, host, chat) = test_hosted_single_chat(1900);
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        let store = host.session.ownership.store.clone();
        let identity = host.session.workspace.identity.clone();
        store
            .write_gate_wait(&identity, &test_saved_gate_wait())
            .unwrap();
        store
            .write_landing_wait(&identity, &test_saved_landing_wait())
            .unwrap();
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            "11111111-2222-4333-8444-555555555555",
            "0123456789abcdef0123456789abcdef",
            "i-45-09abcdef.sock",
        );
        runtime.suspension = SuspensionController::recover(&store, &identity);
        runtime.poll_suspension();
        assert!(runtime.provider_parked());
        assert!(runtime
            .wake_suspension_for_input(WakeCause::Person)
            .is_err());
        assert!(!runtime.recover_pending_provider_if_due());
        assert!(store.read_gate_wait(&identity).unwrap().is_some());
        assert!(store.read_landing_wait(&identity).unwrap().is_some());
        runtime.suspension.begin_stop();
        store.fail_next_gate_wait_clear_for_test(&identity);
        assert!(runtime.abandon_recovery_waits().is_err());
        assert!(store.read_gate_wait(&identity).unwrap().is_none());
        assert!(runtime.suspension.pending_retirement.is_some());
        assert!(!runtime.suspension.automatic_actions_allowed());
        clock.advance(Duration::from_secs(1));
        runtime.abandon_recovery_waits().unwrap();
        assert!(runtime.suspension.pending_retirement.is_none());
        assert!(store.read_landing_wait(&identity).unwrap().is_none());
        runtime.suspension.stop_confirmed();
        assert!(!runtime.provider_parked());
        assert!(store.read_chat_queued(&identity).unwrap().is_empty());
    }

    #[test]
    fn landing_and_restart_cancellation_keep_the_wait_when_unlink_refuses() {
        use crate::restart_wait::{DurableRestartWait, RunningSession};
        let restart = DurableRestartWait {
            id: "7".repeat(32),
            model: crate::AgentModel::CodexSol,
            commit: None,
            called_session: "earlier-session".to_owned(),
            timer: None,
            woke: None,
            running: RunningSession {
                session: "current-session".to_owned(),
                ..Default::default()
            },
        };
        let release_check = crate::release_check_wait::DurableReleaseCheckWait {
            id: "8".repeat(32),
            model: crate::AgentModel::CodexSol,
            wake_on: crate::landing_wait::WakeOn::All,
            runs: vec![crate::release_check_wait::WatchedReleaseCheck {
                run_id: "20261216T210000Z-all-tests-a1b2c3".to_owned(),
                check: "all-tests".to_owned(),
                check_name: Some("All tests".to_owned()),
                commit: "1".repeat(40),
                state: crate::release_check_wait::ObservedRunState::Running,
                detail: None,
            }],
            started_unix_ms: 1_000,
            ended_unix_ms: None,
            trigger_run_id: None,
            woke: None,
        };
        for (record, suffix) in [
            (WaitRecord::Landing(test_saved_landing_wait()), "landing"),
            (WaitRecord::Restart(restart), "restart"),
            (WaitRecord::ReleaseCheck(release_check), "release-check"),
        ] {
            let (temporary, host, chat) = test_hosted_single_chat(1901);
            let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
            let store = host.session.ownership.store.clone();
            let identity = host.session.workspace.identity.clone();
            store
                .publish_wait(&identity, &record)
                .require_durable()
                .unwrap();
            let mut runtime = test_chat_host_runtime(
                host,
                chat,
                "11111111-2222-4333-8444-555555555555",
                "0123456789abcdef0123456789abcdef",
                "i-45-09abcdef.sock",
            );
            runtime.suspension = SuspensionController::recover(&store, &identity);
            let path = store.directory.join(format!("{identity}.{suffix}-wait-v1"));
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
            runtime.suspension.begin_stop();
            let (kind, id) = record.key();
            let abandon = |runtime: &mut super::super::ChatHostRuntime| match kind {
                WaitKind::Landing => runtime.abandon_landing_wait(),
                WaitKind::Restart => runtime.abandon_restart_wait(),
                WaitKind::ReleaseCheck => runtime.abandon_release_check_wait(),
                WaitKind::Gate => unreachable!(),
            };
            assert!(abandon(&mut runtime).is_err());
            assert!(runtime.provider_parked());
            assert!(!runtime.suspension.automatic_actions_allowed());
            let retained = match kind {
                WaitKind::Landing => &runtime.suspension.landing().unwrap().durable.id,
                WaitKind::Restart => &runtime.suspension.restart().unwrap().durable.id,
                WaitKind::ReleaseCheck => &runtime.suspension.release_check().unwrap().durable.id,
                WaitKind::Gate => unreachable!(),
            };
            assert_eq!(retained, id);
            assert!(store.read_chat_queued(&identity).unwrap().is_empty());
            std::fs::remove_dir(&path).unwrap();
            clock.advance(Duration::from_secs(1));
            abandon(&mut runtime).unwrap();
            runtime.suspension.stop_confirmed();
            assert!(!runtime.provider_parked());
        }
    }

    #[test]
    fn recovery_backoff_reads_only_when_due_and_never_selects_a_conflict() {
        let mut owner = SuspensionController::default();
        let now = seeddesk_core::clock::behaviour();
        owner.apply_recovery(WaitRecovery::Retryable("injected read failure".to_owned()));
        let reads = Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            WaitRecovery::Retryable("injected read failure".to_owned())
        };
        owner.retry_recovery_using(now, read);
        for _ in 0..100 {
            owner.retry_recovery_using(now, read);
        }
        assert_eq!(reads.get(), 1);
        owner.retry_recovery_using(now + Duration::from_secs(1), || {
            WaitRecovery::Blocked("conflicting saved waits".to_owned())
        });
        assert!(!owner.automatic_actions_allowed());
        owner.retry_recovery_using(now + Duration::from_secs(60), || {
            panic!("a conflict must remain evidence, not an automatic selection")
        });
        assert!(owner.owns_provider());
    }

    #[test]
    fn pending_landing_owns_provider_and_defers_input_until_cleared() {
        seeddesk_test_seal::seal_test!();
        let mut rig = crate::host::runtime::test_support::HostTestRig::single_socket(
            1902,
            "i-46-pending-landing.sock",
        );
        let (reply, _answer) = crate::events::mpsc::sync_channel(1);
        rig.runtime
            .suspension
            .set_pending_landing(Some(PendingLandingPark::for_test(
                true,
                vec![CHAT.to_owned()],
                reply,
            )));
        assert!(rig.runtime.suspension.owns_provider());
        assert!(rig.runtime.provider_parked());
        let error = rig
            .runtime
            .end_suspension_for_input(WakeCause::ChatMessage)
            .unwrap_err();
        assert_eq!(DeliveryDeferral::class_of(&error), "provider_parking");
        assert!(rig.runtime.suspension.take_pending_landing().is_some());
        assert!(!rig.runtime.provider_parked());
        assert_eq!(
            rig.runtime
                .end_suspension_for_input(WakeCause::ChatMessage)
                .unwrap(),
            None
        );
    }
}

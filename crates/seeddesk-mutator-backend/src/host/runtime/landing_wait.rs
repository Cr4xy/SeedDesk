//! Chat host side of waiting for other chats to land: saves and answers the request, reaps the
//! provider once the asking turn ends, and resumes it once.
//! See `crate::landing_wait` for landed semantics and fact sources.

#[path = "children_wait.rs"]
mod children;
pub(in crate::host::runtime) use children::CHILDREN_RESUME_ITEM_PREFIX;
#[path = "coordinator_wait.rs"]
mod coordinator;

use super::{gate_wait::GateWaitWaker, ChatHostRuntime};
use crate::events::mpsc::SyncSender;
use crate::landing_wait::{
    self, continuation, notice, settled_reply, standing, DurableLandingWait, LandingParkRequest,
    LandingWaitWire, LandingWake, ManagerLandingRecord, StoredChatFacts, WaitedChat, WakeOn,
    NOTICE_ITEM_PREFIX, RESUME_ITEM_PREFIX,
};
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use crate::{diagnostic_line, TranscriptRecord};
use anyhow::{Context, Result};
use serde_json::json;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Max wait for a window's chat report (usually a few seconds) before parking the agent without
/// one.
/// Chats without a window reading the merge manager still park and let the first subsequent report
/// decide.
pub(super) const LANDING_REPORT_WAIT: Duration = Duration::from_secs(30);

const MAX_LANDING_PARK_REQUESTS_PER_TICK: usize = 2;

/// A saved wait whose provider is finishing the turn that asked, or has
/// been reaped.
pub struct LandingWait {
    pub durable: DurableLandingWait,
    /// The moment the turn that asked is reaped by, while it still has its
    /// provider after the request was answered. A wait read back has none.
    pub(super) finish_by: Option<Instant>,
    pub(super) reaped: bool,
    /// The report this wait last read its standings from.
    read_serial: u64,
}

impl LandingWait {
    pub fn recovered(durable: DurableLandingWait) -> Self {
        Self {
            durable,
            finish_by: None,
            reaped: true,
            read_serial: 0,
        }
    }
}

/// A request the host has taken and not yet answered: it waits for a
/// window's report on its chats.
pub struct PendingLandingPark {
    submission: Option<landing_wait::Submission>,
    children: bool,
    pub(super) coordinator: bool,
    wake_on: WakeOn,
    until: landing_wait::Until,
    pub(super) chats: Vec<String>,
    reply: SyncSender<VmPortalReply>,
    asked_serial: u64,
    pub(super) asked_at: Instant,
}

#[cfg(test)]
impl PendingLandingPark {
    pub(super) fn for_test(
        coordinator: bool,
        chats: Vec<String>,
        reply: SyncSender<VmPortalReply>,
    ) -> Self {
        Self {
            submission: None,
            children: false,
            coordinator,
            wake_on: WakeOn::All,
            until: landing_wait::Until::Landed,
            chats,
            reply,
            asked_serial: 0,
            asked_at: seeddesk_core::clock::behaviour(),
        }
    }
}
#[derive(Default)]
pub struct LandingReports {
    serial: u64,
    records: BTreeMap<String, ManagerLandingRecord>,
}

impl LandingReports {
    /// Take one window's report. A record that is not one a window could
    /// have sent is left out rather than believed.
    pub fn receive(&mut self, records: &[ManagerLandingRecord]) {
        let mut received = false;
        for record in records {
            if record.validate().is_ok() {
                self.records.insert(record.chat.clone(), record.clone());
                received = true;
            }
        }
        if received {
            self.serial = self.serial.wrapping_add(1).max(1);
        }
    }

    /// Every named chat's record, once a report newer than `after` covered
    /// all of them.
    fn covering(&self, chats: &[String], after: u64) -> Option<Vec<&ManagerLandingRecord>> {
        (self.serial != after)
            .then(|| {
                chats
                    .iter()
                    .map(|chat| self.records.get(chat))
                    .collect::<Option<Vec<_>>>()
            })
            .flatten()
    }
}

impl ChatHostRuntime {
    /// Whether a saved gate or landing wait owns this turn with its provider reaped or being
    /// reaped.
    /// Callers that must not start, resume, or replace the provider meanwhile must check this.
    pub fn provider_parked(&self) -> bool {
        self.suspension.owns_provider()
    }

    /// Only a reaped self-landing wait permits offers. The provider cannot
    /// keep editing while the person or Auto merge submits its accepted work.
    pub(super) fn landing_wait_allows_merge(&self) -> bool {
        self.suspension.landing().is_some_and(|wait| {
            wait.reaped
                && wait.durable.submission().is_some_and(|submission| {
                    self.own_landing_submission().as_ref() == Ok(submission)
                })
        })
    }

    /// A refresh owed by the parking turn must still finish after that
    /// turn's provider is gone. It is what settles the merge offers.
    pub(super) fn self_landing_wait_needs_refresh(&self) -> bool {
        self.refresh_before_dispatch
            && self
                .suspension
                .landing()
                .is_some_and(|wait| wait.reaped && wait.durable.submission().is_some())
    }

    pub(super) fn waiting_for_named_child(&self, child: &str) -> bool {
        self.suspension
            .landing()
            .is_some_and(|wait| wait.durable.chats.iter().any(|chat| chat.chat == child))
            || self
                .suspension
                .pending_landing()
                .is_some_and(|wait| wait.chats.iter().any(|chat| chat == child))
    }

    pub fn landing_wait_wire(&self) -> Option<LandingWaitWire> {
        // The agent counts as parked once its provider is gone, not while
        // it is still writing its answer: until then its row shows it at
        // work, and no ring can form through it.
        if let Some(wait) = self.suspension.landing() {
            if wait.durable.children {
                return Some(self.children_wait_wire(wait.reaped));
            }
            return Some(LandingWaitWire {
                coordinator: wait.durable.coordinator,
                children: false,
                parked: wait.reaped,
                wake_on: wait.durable.wake_on,
                until: wait.durable.until,
                chats: wait.durable.chats.clone(),
            });
        }
        if self
            .suspension
            .pending_landing()
            .is_some_and(|pending| pending.children)
        {
            return Some(self.children_wait_wire(false));
        }
        self.suspension
            .pending_landing()
            .map(|pending| LandingWaitWire {
                coordinator: pending.coordinator,
                children: false,
                parked: false,
                wake_on: pending.wake_on,
                until: pending.until,
                chats: pending
                    .chats
                    .iter()
                    .map(|chat| {
                        let mut waited = WaitedChat::waiting(chat);
                        waited.submission = pending.submission.clone();
                        waited
                    })
                    .collect(),
            })
    }

    pub fn poll_landing_wait(&mut self) {
        if let Err(error) = self.advance_landing_wait() {
            let detail = format!("Could not keep the wait for other chats to land: {error:#}");
            self.report_suspension_problem(detail);
        }
    }

    /// Refuse every waiting request at once, while this chat cannot take
    /// one: its transcript is waiting to recover.
    pub fn refuse_landing_park_requests(&mut self, reason: &str) {
        let Some(parks) = self.landing_parks() else {
            return;
        };
        for _ in 0..MAX_LANDING_PARK_REQUESTS_PER_TICK {
            let Some(request) = parks.take() else {
                break;
            };
            let _ = request.reply.try_send(request.refused(reason));
        }
    }

    fn landing_parks(&self) -> Option<std::sync::Arc<landing_wait::LandingParks>> {
        self.host
            .session
            .build_broker
            .vm_gateway()
            .landing_parks
            .clone()
    }

    fn advance_landing_wait(&mut self) -> Result<()> {
        if let Some(parks) = self.landing_parks() {
            for _ in 0..MAX_LANDING_PARK_REQUESTS_PER_TICK {
                let Some(request) = parks.take() else {
                    break;
                };
                if let Err(reason) = self.admit_landing_park(&request) {
                    let _ = request.reply.try_send(request.refused(reason));
                    continue;
                }
                let submission = if request
                    .chats
                    .iter()
                    .any(|chat| chat == &self.own_identity())
                {
                    self.host.session.refresh_workspace();
                    match self.own_landing_submission() {
                        Ok(submission) => Some(submission),
                        Err(reason) => {
                            let _ = request.reply.try_send(request.refused(reason));
                            continue;
                        }
                    }
                } else {
                    None
                };
                let chats = if request.coordinator {
                    match self.message_coordinator() {
                        Ok(parent) => vec![parent],
                        Err(error) => {
                            let _ = request
                                .reply
                                .try_send(request.refused(format!("{error:#}")));
                            continue;
                        }
                    }
                } else {
                    request.chats
                };
                self.suspension
                    .set_pending_landing(Some(PendingLandingPark {
                        submission,
                        coordinator: request.coordinator,
                        children: request.children,
                        wake_on: request.wake_on,
                        until: request.until,
                        chats,
                        reply: request.reply,
                        asked_serial: self.suspension.reports().serial,
                        asked_at: seeddesk_core::clock::behaviour(),
                    }));
                // The window reads which chats to report on from the next
                // snapshot this revision makes it fetch.
                self.revision = self.revision.wrapping_add(1).max(1);
            }
        }
        self.answer_pending_landing_park()?;
        self.follow_landing_wait()
    }

    /// Returns whether the live runner holds a queued message still needing dispatch before the
    /// conversation can be saved (holding `pending_landing` behind it would livelock
    /// `conversation_is_saved` because `pending_landing` pauses ordinary outbox dispatch).
    pub(super) fn has_undispatched_runner_message(&self) -> bool {
        self.host.session.runner.as_ref().is_some_and(|runner| {
            !runner.pending.is_empty()
                && (runner.delivery_in_flight.is_none() || runner.pending.len() > 1)
        })
    }
    fn admit_landing_park(&self, request: &LandingParkRequest) -> Result<(), String> {
        if !self.requesting_turn_is_running() {
            return Err("The turn that asked is no longer running.".to_owned());
        }
        if self.provider_parked() {
            return Err(super::parked_turn::ALREADY_PARKED.to_owned());
        }
        if self.host.session.build_broker.build_in_progress() {
            return Err("This chat's own gate or diagnostic is still running, and it has a park of its own: park on it with inspect_gate and park true, and call park_until_landed once it has ended.".to_owned());
        }
        if let Some(refusal) = self.background_subagents_refuse_parking() {
            return Err(refusal);
        }
        if self.suspension.pending_landing().is_some()
            || self.pending_prepared_chat.is_some()
            || self.pending_diagnostic.is_some()
            || self.pending_soak.is_some()
        {
            return Err(
                "Finish other agent work and pending requests before parking until other chats land."
                    .to_owned(),
            );
        }
        if !request.coordinator && self.has_undispatched_runner_message() {
            return Err(
                "A message to this chat is waiting to be delivered. Wait for it before parking."
                    .to_owned(),
            );
        }
        if request.coordinator {
            return self
                .message_coordinator()
                .map(|_| ())
                .map_err(|error| format!("{error:#}"));
        }
        if request.children {
            return crate::coordination::coordinator_authority(
                &self.host.session.ownership.store,
                &self.own_identity(),
            )
            .map(|_| ())
            .ok_or_else(|| "This chat is not a coordinator now.".to_owned());
        }
        let own = &self.host.session.workspace.identity;
        if request.chats.iter().any(|chat| chat == own) {
            if request.chats.len() != 1 || request.until != landing_wait::Until::Landed {
                return Err(
                    "Wait for this chat's own landing by naming only this chat, with until landed."
                        .to_owned(),
                );
            }
            if self.host.session.workspace.parent_chat().is_some()
                || self.core.merge_repair_state().is_some()
                || self.carries_delegated_conflict()
            {
                return Err("This chat hands its work to its coordinator or a merge repair; it cannot wait for a canonical submission of its own.".to_owned());
            }
        }
        let store = &self.host.session.ownership.store;
        let unknown: Vec<&str> = request
            .chats
            .iter()
            .filter(|chat| !StoredChatFacts::read(store, chat).present)
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            return Err(format!(
                "This repository has no chat {}. Copy each identity from the chat's chat: link or its transcript's file name.",
                unknown.join(", ")
            ));
        }
        Ok(())
    }

    fn own_landing_submission(&self) -> Result<landing_wait::Submission, String> {
        let session = &self.host.session;
        let assessment = &session.workspace_assessment;
        let state = session.build_broker.build_state();
        let receipt = state.attestation.as_ref().filter(|receipt| {
            !assessment.uncommitted()
                && session.build_readiness == crate::BuildReadiness::Ready
                && receipt.head_oid == assessment.head_oid
                && receipt.repositories == assessment.app_heads()
        }).ok_or_else(|| "Run make check on this chat's final clean commit before waiting for its own work to land.".to_owned())?;
        Ok(landing_wait::Submission {
            commit: receipt.head_oid.clone(),
            repositories: receipt
                .repositories
                .iter()
                .map(|(name, commit)| landing_wait::LandedRepository {
                    name: name.clone(),
                    commit: commit.clone(),
                })
                .collect(),
        })
    }

    fn landing_standings(
        &self,
        chats: &[String],
        records: &[&ManagerLandingRecord],
        until: landing_wait::Until,
        submission: Option<&landing_wait::Submission>,
    ) -> Result<Vec<WaitedChat>> {
        let store = &self.host.session.ownership.store;
        chats
            .iter()
            .zip(records)
            .map(|(chat, record)| {
                let retained = if let Some(submission) = submission {
                    store.read_landed_submission(chat, submission)?
                } else {
                    None
                };
                let record = if record.stopped.is_none() {
                    retained.as_ref().unwrap_or(record)
                } else {
                    record
                };
                let mut waited = WaitedChat::from_record(
                    chat,
                    &if let Some(submission) = submission {
                        if record.submission.as_ref() != Some(submission) {
                            landing_wait::Standing::Waiting
                        } else {
                            // A general landing marker may name an earlier part.
                            let mut facts = StoredChatFacts::read(store, chat);
                            facts.merged = None;
                            standing(&facts, record, until)
                        }
                    } else {
                        standing(&StoredChatFacts::read(store, chat), record, until)
                    },
                    record,
                );
                waited.submission = submission.cloned();
                Ok(waited)
            })
            .collect()
    }

    /// Answer the request once a window has reported on its chats: at once
    /// when they have all settled, otherwise by parking. A request no window
    /// answers in time is parked without a report.
    fn answer_pending_landing_park(&mut self) -> Result<()> {
        let Some(pending) = self.suspension.pending_landing() else {
            return Ok(());
        };
        if !self.requesting_turn_is_running() {
            self.clear_parked_turn();
            if let Some(durable) = self.suspension.prepared_landing().cloned() {
                self.retire_suspension(crate::WaitKind::Landing, &durable.id)?;
            }
            let pending = self.suspension.take_pending_landing().unwrap();
            let _ = pending.reply.try_send(landing_wait::refused(
                "The turn that asked is no longer running.",
            ));
            self.revision = self.revision.wrapping_add(1).max(1);
            return Ok(());
        }
        if let Some(durable) = self.suspension.prepared_landing().cloned() {
            return self.commit_landing_admission(durable);
        }
        if pending.coordinator {
            return self.answer_coordinator_park();
        }
        if self.has_undispatched_runner_message() {
            let pending = self.suspension.take_pending_landing().unwrap();
            let mut reply = landing_wait::refused(
                "A message to this chat is waiting to be delivered. Wait for it before parking.",
            );
            if pending.children {
                reply.data["tool"] = json!(crate::coordinator_tools::CHILDREN_WAIT_TOOL);
            }
            let _ = pending.reply.try_send(reply);
            self.revision = self.revision.wrapping_add(1).max(1);
            return Ok(());
        }
        if pending.children {
            return self.answer_children_park();
        }
        let chats = match self
            .suspension
            .reports()
            .covering(&pending.chats, pending.asked_serial)
        {
            Some(records) => self.landing_standings(
                &pending.chats,
                &records,
                pending.until,
                pending.submission.as_ref(),
            )?,
            None if seeddesk_core::clock::behaviour_since(pending.asked_at)
                >= LANDING_REPORT_WAIT =>
            {
                pending
                    .chats
                    .iter()
                    .map(|chat| {
                        let mut waited = WaitedChat::waiting(chat);
                        waited.submission = pending.submission.clone();
                        waited
                    })
                    .collect()
            }
            None => return Ok(()),
        };
        let model = self
            .host
            .session
            .runner
            .as_ref()
            .context("no requesting provider")?
            .identity
            .model;
        let mut durable = DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            id: uuid::Uuid::new_v4().simple().to_string(),
            model,
            wake_on: pending.wake_on,
            until: pending.until,
            chats,
            woke: None,
            restarted: false,
        };
        let store = self.host.session.ownership.store.clone();
        let transcripts = |chat: &str| landing_wait::transcript_path(&store, chat);
        if let Some(wake) = durable.settled() {
            let mut has_child_report = false;
            for chat in &durable.chats {
                if chat.reported.is_none() && !chat.reviewed {
                    continue;
                }
                let Some(setting) = store.read_child_setting(&chat.chat)? else {
                    continue;
                };
                let Some(report) = store.read_child_report(&chat.chat)? else {
                    continue;
                };
                has_child_report |= setting.parent == self.host.session.workspace.identity
                    && setting.acknowledged != Some(report.reported_unix_ms);
            }
            if has_child_report {
                // A child's full report needs the durable delivery receipt,
                // even when it arrived before the request was answered.
                durable.woke = Some(wake);
            } else {
                let pending = self.suspension.take_pending_landing().unwrap();
                let _ = pending
                    .reply
                    .try_send(settled_reply(&durable, &transcripts));
                self.revision = self.revision.wrapping_add(1).max(1);
                return Ok(());
            }
        }
        if !self.conversation_is_saved()? {
            // Wait until the provider finishes saving pre-call output so resuming does not rewind
            // past it.
            return Ok(());
        }
        self.commit_landing_admission(durable)
    }

    pub(super) fn commit_landing_admission(&mut self, durable: DurableLandingWait) -> Result<()> {
        if !self
            .host
            .session
            .build_broker
            .begin_parked_turn_without_build()
        {
            if let Some(prepared) = self.suspension.prepared_landing().cloned() {
                self.retire_suspension(crate::WaitKind::Landing, &prepared.id)?;
            }
            if let Some(pending) = self.suspension.take_pending_landing() {
                let mut reply = landing_wait::refused(
                    "This chat's own gate or diagnostic is still running, and it has a park of its own: park on it with inspect_gate and park true, and call park_until_landed once it has ended.",
                );
                if pending.coordinator {
                    reply.data["tool"] = json!(crate::coordinator_tools::COORDINATOR_WAIT_TOOL);
                } else if pending.children {
                    reply.data["tool"] = json!(crate::coordinator_tools::CHILDREN_WAIT_TOOL);
                }
                let _ = pending.reply.try_send(reply);
            }
            self.revision = self.revision.wrapping_add(1).max(1);
            return Ok(());
        }
        let identity = self.host.session.workspace.identity.clone();
        self.suspension.prepare_landing(durable.clone());
        // Build every fallible part before publishing or consuming the
        // request, so a count-read failure cannot cause repeated rewrites.
        let reply = if let Some(submission) = durable.submission() {
            VmPortalReply::new(VmPortalOutcome::Ok,
                format!("Parked until this chat's accepted submission {} lands on canonical, or it cannot land without action. Manual merge and Auto merge remain available. {}", submission.commit, super::parked_turn::FINISH_THE_TURN),
                json!({"tool": landing_wait::TOOL_NAME, "parked": true, "wait": durable.id, "submission": submission}))
        } else if durable.coordinator {
            let parent = &durable.chats[0].chat;
            VmPortalReply::new(VmPortalOutcome::Ok,
                format!("Parked until a message from [your coordinator](chat:{parent}) or someone writes to this chat. {}", super::parked_turn::FINISH_THE_TURN),
                json!({"tool": crate::coordinator_tools::COORDINATOR_WAIT_TOOL, "parked": true, "coordinator": parent, "wait": durable.id}))
        } else if durable.children {
            VmPortalReply::new(VmPortalOutcome::Ok,
                format!("Parked until there is news from this chat's children or someone writes to this chat. {}\n{}", super::parked_turn::FINISH_THE_TURN, crate::children_wait::Counts::read(&self.host.session.ownership.store, &identity)?.line()),
                json!({"tool": crate::coordinator_tools::CHILDREN_WAIT_TOOL, "parked": true, "wait": durable.id}))
        } else {
            let when = match (durable.wake_on, durable.until) {
                (WakeOn::All, landing_wait::Until::Landed) => "once these chats have landed, earlier when one can no longer land without someone acting",
                (WakeOn::Any, landing_wait::Until::Landed) => "as soon as the first named chat lands or can no longer land without someone acting",
                (WakeOn::All, landing_wait::Until::Done) => "once these chats are done with nothing left to land, earlier when one can no longer be done without someone acting",
                (WakeOn::Any, landing_wait::Until::Done) => "as soon as the first named chat is done or can no longer be done without someone acting",
            };
            VmPortalReply::new(
                VmPortalOutcome::Ok,
                format!(
                    "Parked. Mutator resumes you {when} or when someone writes to this chat. {}",
                    super::parked_turn::FINISH_THE_TURN
                ),
                json!({"tool": landing_wait::TOOL_NAME, "parked": true, "wake_on": durable.wake_on, "until": durable.until, "wait": durable.id}),
            )
        };
        self.persist_landing_wait(&durable)?;
        let _ = diagnostic_line(format!(
            "mutator_landing_wait_parked chat={identity} chats={} landed={}\n",
            durable.chats.len(),
            durable.landed()
        ));
        let read_serial = self.suspension.reports().serial;
        let wait_id = durable.id.clone();
        self.suspension.set_landing(Some(LandingWait {
            durable,
            finish_by: Some(super::parked_turn::finish_deadline()),
            reaped: false,
            read_serial,
        }))?;
        let pending = self
            .suspension
            .take_pending_landing()
            .context("no pending landing request")?;
        self.arm_parked_turn(&wait_id);
        let _ = pending.reply.try_send(reply);
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    fn landing_notice(&self, wait: &DurableLandingWait) -> String {
        let store = &self.host.session.ownership.store;
        if wait.coordinator {
            return format!("Agent parked until a message from [its coordinator](chat:{}). Write to this chat to end the wait early.", wait.chats[0].chat);
        }
        if wait.children {
            return format!("Agent parked until there is news from its children. Write to this chat to end the wait early.\n{}", crate::children_wait::Counts::read(store, &self.own_identity()).map(|counts| counts.line()).unwrap_or_default());
        }
        notice(wait, &|chat: &str| store.read_chat_name(chat))
    }

    fn follow_landing_wait(&mut self) -> Result<()> {
        let Some(wait) = self.suspension.landing() else {
            return Ok(());
        };
        if !wait.reaped {
            let wait_id = wait.durable.id.clone();
            let finish_by = wait.finish_by;
            self.poll_parked_turn_yield(&wait_id);
            if !self.parked_turn_is_over(finish_by) || !self.stop_portal_requester()? {
                return Ok(());
            }
            self.clear_parked_turn();
            let wait = self.suspension.landing_mut().unwrap();
            wait.reaped = true;
            wait.finish_by = None;
            // Only here, before any hand-over was attempted: a recovered ending may already be
            // in the transcript, so its news must stay exactly what was saved.
            if wait.durable.children && wait.durable.woke == Some(LandingWake::Landed) {
                self.gather_ready_child_news()?;
            }
            let durable = self.suspension.landing().unwrap().durable.clone();
            let text = self.landing_notice(&durable);
            self.show_gate_wait_notice(format!("{NOTICE_ITEM_PREFIX}{}", durable.id), text);
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        let wait = self.suspension.landing().unwrap();
        if wait.durable.children && wait.durable.woke.is_none() {
            self.follow_children_wait()?;
        }
        let wait = self.suspension.landing().unwrap();
        if wait.durable.coordinator && wait.durable.woke.is_none() {
            self.follow_coordinator_wait()?;
        }
        let wait = self.suspension.landing().unwrap();
        if !wait.durable.children && !wait.durable.coordinator && wait.durable.woke.is_none() {
            let chats: Vec<String> = wait
                .durable
                .chats
                .iter()
                .map(|chat| chat.chat.clone())
                .collect();
            if let Some(records) = self.suspension.reports().covering(&chats, wait.read_serial) {
                let standings = self.landing_standings(
                    &chats,
                    &records,
                    wait.durable.until,
                    wait.durable.submission(),
                )?;
                let serial = self.suspension.reports().serial;
                let wait = self.suspension.landing_mut().unwrap();
                wait.read_serial = serial;
                if standings != wait.durable.chats {
                    wait.durable.chats = standings;
                    wait.durable.woke = wait.durable.settled();
                    let durable = wait.durable.clone();
                    self.persist_landing_wait(&durable)?;
                    let text = self.landing_notice(&durable);
                    self.show_gate_wait_notice(format!("{NOTICE_ITEM_PREFIX}{}", durable.id), text);
                    self.revision = self.revision.wrapping_add(1).max(1);
                }
            }
        }
        if self
            .suspension
            .landing()
            .is_some_and(|wait| wait.reaped && wait.durable.woke.is_some())
        {
            self.finish_landing_wait()?;
        }
        Ok(())
    }

    /// Resumes the agent with the wait's ending; persists the ending and any restart before
    /// delivery.
    /// The continuation carries the wait's identity so a restarting host re-queues the exact same
    /// message and the outbox deduplicates it.
    fn finish_landing_wait(&mut self) -> Result<()> {
        let restart_noted = self.restart_notice.is_some();
        let wait = self
            .suspension
            .landing_mut()
            .context("no wait for other chats")?;
        if restart_noted {
            wait.durable.restarted = true;
        }
        let durable = wait.durable.clone();
        let store = self.host.session.ownership.store.clone();
        let identity = self.host.session.workspace.identity.clone();
        self.persist_landing_wait(&durable)?;
        if restart_noted {
            self.retire_restart_notice();
        }
        // The saved ending keeps the report even if delivery is interrupted.
        // Record its handoff before reading counts or allowing ordinary reports.
        for change in durable.all_child_changes() {
            change.acknowledge(&store)?;
        }
        let continuation = if durable.children {
            Some(self.children_continuation(&durable)?)
        } else {
            let item = format!("{RESUME_ITEM_PREFIX}{}", durable.id);
            let saved = self.saved_wait_instruction(&item)?;
            let text = if durable.coordinator {
                saved.or_else(|| Some(self.coordinator_continuation(&durable)))
            } else {
                // Complete report delivery and acknowledgements even when a
                // previous handoff already committed this summary. Its text
                // and feed remain authoritative across a later restart.
                let generated = self.named_children_continuation(&durable)?;
                saved.or(generated)
            };
            text.map(|text| (item, text))
        };
        if let Some((item, text)) = continuation {
            self.queue_trusted_portal_continuation(durable.model, &item, &text, "landing wait")?;
        }
        self.retire_suspension(crate::WaitKind::Landing, &durable.id)?;
        let _ = diagnostic_line(format!(
            "mutator_landing_wait_resumed chat={identity} woke={} landed={} of={}\n",
            serde_json::to_string(&durable.woke).unwrap_or_default(),
            durable.landed(),
            durable.chats.len()
        ));
        self.core.apply_and_record(TranscriptRecord::NoticeUpdate {
            item: format!("{NOTICE_ITEM_PREFIX}{}", durable.id),
            text: if durable.coordinator {
                "The agent is resuming after its wait for a coordinator message."
            } else if durable.children {
                "The agent is resuming after its wait for children."
            } else {
                "The agent is resuming after its wait for other chats to land."
            }
            .to_owned(),
        });
        self.suspension.set_landing(None)?;
        if !matches!(
            durable.woke,
            Some(LandingWake::Person | LandingWake::Mutator)
        ) {
            self.note_result_resume(
                if durable.children {
                    crate::host::wake::WakeCause::ChildrenResult
                } else {
                    crate::host::wake::WakeCause::LandingResult
                },
                if durable.children {
                    "children"
                } else {
                    "landing"
                },
            );
        }
        self.provider_queue_recovery_needed = true;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    /// Ends a landing wait early for incoming input, leaving its resume queued for
    /// [`Self::wake_suspension_for_input`] so the turn takes the continuation along.
    pub fn end_landing_wait_for_input(&mut self, writer: GateWaitWaker) -> Result<()> {
        let Some(wait) = self.suspension.landing_mut() else {
            return Ok(());
        };
        anyhow::ensure!(
            wait.reaped,
            crate::host::wake::DeliveryDeferral::ProviderParking
        );
        wait.durable.woke.get_or_insert(match writer {
            GateWaitWaker::Person => LandingWake::Person,
            GateWaitWaker::Mutator => LandingWake::Mutator,
        });
        self.finish_landing_wait()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn wake_landing_wait_for_input(&mut self, writer: GateWaitWaker) -> Result<()> {
        let parked = self.suspension.landing().is_some();
        self.end_landing_wait_for_input(writer)?;
        if parked {
            self.resume_provider_after_wake()?;
        }
        Ok(())
    }

    /// Give a wait up without resuming the agent: the person stopped the
    /// chat. A request still being answered is refused.
    pub fn abandon_landing_wait(&mut self) -> Result<()> {
        self.clear_parked_turn();
        if let Some(durable) = self.suspension.prepared_landing().cloned() {
            self.retire_suspension(crate::WaitKind::Landing, &durable.id)?;
        }
        if let Some(pending) = self.suspension.take_pending_landing() {
            let mut reply = landing_wait::refused("The person stopped this chat.");
            if pending.coordinator {
                reply.data["tool"] = json!(crate::coordinator_tools::COORDINATOR_WAIT_TOOL);
            } else if pending.children {
                reply.data["tool"] = json!(crate::coordinator_tools::CHILDREN_WAIT_TOOL);
            }
            let _ = pending.reply.try_send(reply);
        }
        if let Some(wait) = self.suspension.landing() {
            let durable = wait.durable.clone();
            self.retire_suspension(crate::WaitKind::Landing, &durable.id)?;
            self.core.apply_and_record(TranscriptRecord::NoticeUpdate {
                item: format!("{NOTICE_ITEM_PREFIX}{}", durable.id),
                text: "The wait for other chats to land was stopped.".to_owned(),
            });
            self.suspension.set_landing(None)?;
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::runtime::test_support::*;
    use crate::landing_wait::{Standing, MAX_STOP_REASON_BYTES};
    use crate::tests_prelude::*;
    use crate::*;

    const FIRST: &str = "1111111111111111111111111111111a";
    const SECOND: &str = "2222222222222222222222222222222b";
    const RESUMED: &str =
        "Mutator resumed this conversation from its wait for other chats to land.";

    #[track_caller]
    fn waiting_host(chat_id: u64) -> HostTestRig {
        let rig = HostTestRig::single_socket(chat_id, "i-49-09abcdef.sock");
        for waited in [FIRST, SECOND] {
            drop(
                rig.store
                    .create_recorder(&test_created_record(waited, now_unix_ms()))
                    .unwrap(),
            );
        }
        rig
    }

    fn record(chat: &str, landed: Option<char>, pending: bool) -> ManagerLandingRecord {
        ManagerLandingRecord {
            submission: None,
            chat: chat.to_owned(),
            landed_oid: landed.map(|oid| oid.to_string().repeat(40)),
            pending,
            done: false,
            stopped: None,
            landed_repositories: Vec::new(),
        }
    }

    #[track_caller]
    fn install_landing_wait(rig: &mut HostTestRig, durable: &DurableLandingWait) {
        rig.store
            .write_landing_wait(&rig.identity, durable)
            .unwrap();
        rig.runtime
            .suspension
            .set_landing(Some(LandingWait::recovered(
                rig.store.read_landing_wait(&rig.identity).unwrap().unwrap(),
            )))
            .unwrap();
    }

    #[track_caller]
    fn parked(rig: &mut HostTestRig) -> DurableLandingWait {
        let durable = DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            id: "a".repeat(32),
            model: AgentModel::ClaudeOpus,
            wake_on: crate::landing_wait::WakeOn::All,
            until: crate::landing_wait::Until::Landed,
            chats: vec![WaitedChat::waiting(FIRST), WaitedChat::waiting(SECOND)],
            woke: None,
            restarted: false,
        };
        install_landing_wait(rig, &durable);
        durable
    }

    #[test]
    fn a_recovered_self_wait_preserves_exact_acceptance_and_wakes_once() {
        let mut rig = waiting_host(1968);
        assert!(rig.runtime.own_landing_submission().is_err());
        commit_file(rig.worktree(), "WAIT.md", "first part\n", "First part");
        let head = rig
            .runtime
            .host
            .session
            .workspace
            .inspect()
            .unwrap()
            .head_oid;
        rig.runtime
            .host
            .session
            .build_broker
            .build_state
            .lock()
            .unwrap()
            .attestation = Some(BuildReceipt::documentation(&head, &head));
        rig.runtime.host.session.refresh_workspace();
        let submission = rig.runtime.own_landing_submission().unwrap();
        let own = rig.identity.clone();
        let mut durable = parked(&mut rig);
        let mut target = WaitedChat::waiting(&own);
        target.submission = Some(submission.clone());
        durable.chats = vec![target];
        install_landing_wait(&mut rig, &durable);
        rig.runtime.core.status = ChatStatus::Ready;
        rig.runtime.refresh_before_dispatch = true;
        // An ordinary status request must finish the post-turn inspection
        // even after reaping invalidated the old provider's observation.
        rig.runtime.workspace_observation_pending =
            Some(super::super::workspace::HostWorkspaceObservationPending {
                serial: 1,
                workspace_epoch: rig.runtime.host.session.workspace_observation_epoch,
                provider_turn_epoch: rig.runtime.provider_turn_epoch(),
                required_before_dispatch: false,
            });
        assert!(!rig.runtime.request_workspace_observation(false));
        assert!(
            rig.runtime
                .workspace_observation_pending
                .unwrap()
                .required_before_dispatch
        );
        rig.runtime.workspace_observation_pending = None;
        rig.runtime.refresh_before_dispatch = false;
        assert!(rig.runtime.landing_wait_allows_merge());
        assert_eq!(
            rig.runtime.snapshot(None).candidate_action,
            Some(CandidateAction::MergeDocumentation)
        );
        rig.runtime.suspension.landing_mut().unwrap().reaped = false;
        assert!(!rig.runtime.landing_wait_allows_merge());
        assert!(rig.runtime.snapshot(None).candidate_action.is_none());
        rig.runtime.suspension.landing_mut().unwrap().reaped = true;

        // Both manual and automatic merge presses reach the command path;
        // the missing manager socket is the first thing that refuses them.
        rig.store.write_chat_auto_merge(&own, true).unwrap();
        for (id, request) in [
            (
                "11111111-1111-4111-8111-111111111111",
                CandidateRequest::Ordinary,
            ),
            (
                "22222222-2222-4222-8222-222222222222",
                CandidateRequest::AutomaticMerge,
            ),
        ] {
            let reply = rig.answer(
                id,
                ChatHostWireCommand::Candidate {
                    action: CandidateAction::MergeDocumentation,
                    merge_manager_socket: None,
                    request,
                    repair_operation: None,
                },
            );
            assert!(
                !reply.ok
                    && reply.error.as_deref().is_some_and(
                        |error| error.contains("merge-manager interface is unavailable")
                    ),
                "{reply:?}"
            );
        }

        // A marker and delayed general report from an earlier part cannot wake it.
        rig.store.write_chat_merged(&own, &"d".repeat(40)).unwrap();
        rig.runtime
            .suspension
            .reports_mut()
            .receive(&[record(&own, Some('d'), false)]);
        rig.runtime.poll_landing_wait();
        assert!(rig.runtime.provider_parked());
        assert!(rig.queued().is_empty());
        let mut exact = record(&own, Some('e'), false);
        exact.submission = Some(submission.clone());
        rig.store.write_landed_submission(&exact).unwrap();
        // The proposal has been archived before this host takes its next report.
        exact.landed_oid = None;
        rig.runtime.suspension.reports_mut().receive(&[exact]);
        rig.runtime.poll_landing_wait();
        assert!(!rig.runtime.provider_parked());
        let queued = rig.queued();
        assert_eq!(queued.len(), 1);
        let text = serde_json::to_string(&queued).unwrap();
        assert!(
            text.contains(&submission.commit) && text.contains(&"e".repeat(40)),
            "{text}"
        );
        rig.runtime.poll_landing_wait();
        assert_eq!(rig.queued(), queued);

        // New source does not inherit permission to merge from the saved wait.
        commit_file(rig.worktree(), "WAIT.md", "second part\n", "Second part");
        rig.runtime.host.session.refresh_workspace();
        assert!(rig.runtime.own_landing_submission().is_err());
    }

    #[test]
    fn completing_the_park_invalidates_the_windows_retained_wait_projection() {
        let mut rig = waiting_host(1948);
        parked(&mut rig);
        rig.runtime.suspension.landing_mut().unwrap().reaped = false;
        let before = super::super::readiness::Projection::of(&rig.runtime);
        let attention = rig.runtime.attention_inputs();
        rig.runtime.suspension.landing_mut().unwrap().reaped = true;
        assert_eq!(
            rig.runtime.attention_inputs(),
            attention,
            "reaping the already resting turn changes no attention boolean"
        );
        assert!(
            before != super::super::readiness::Projection::of(&rig.runtime),
            "the final parked state must publish even without new attention or transcript output"
        );
    }

    #[test]
    fn a_recovered_any_wait_keeps_its_mode_and_wakes_on_one_final_report() {
        let mut rig = waiting_host(1949);
        let mut durable = parked(&mut rig);
        durable.wake_on = WakeOn::Any;
        install_landing_wait(&mut rig, &durable);
        assert_eq!(
            rig.runtime.landing_wait_wire().unwrap().wake_on,
            WakeOn::Any
        );
        rig.runtime
            .suspension
            .reports_mut()
            .receive(&[record(FIRST, None, true), record(SECOND, Some('e'), false)]);
        rig.runtime.poll_landing_wait();
        assert!(rig.runtime.suspension.landing().is_none());
        assert!(rig
            .store
            .read_landing_wait(&rig.identity)
            .unwrap()
            .is_none());
        let queued = rig.queued();
        assert_eq!(queued.len(), 1);
        let text = serde_json::to_string(&queued).unwrap();
        assert!(
            text.contains(&format!(
                "The wait ended for [chat {SECOND}](chat:{SECOND}): landed on canonical in"
            )),
            "{text}"
        );
        rig.runtime.poll_landing_wait();
        assert_eq!(rig.queued(), queued);
    }

    /// Verifies a wait recovered after host exit tracks reports to completion and delivers one
    /// continuation naming every chat, landed commit, transcript, and restart notice.
    /// Also guards against duplicate queuing if the host exits after queuing the continuation but
    /// before clearing the wait.
    #[test]
    fn a_recovered_wait_follows_the_reports_and_resumes_its_agent_exactly_once() {
        let mut rig = waiting_host(1950);
        let durable = parked(&mut rig);
        assert!(rig.runtime.provider_parked());

        rig.runtime.poll_landing_wait();
        assert_eq!(
            rig.store.read_landing_wait(&rig.identity).unwrap(),
            Some(durable.clone())
        );

        rig.runtime
            .suspension
            .reports_mut()
            .receive(&[record(FIRST, Some('d'), false), record(SECOND, None, true)]);
        rig.runtime.poll_landing_wait();
        let noted = rig.store.read_landing_wait(&rig.identity).unwrap().unwrap();
        assert_eq!(noted.landed(), 1);
        assert_eq!(noted.woke, None);
        assert!(rig.queued().is_empty());
        let wire = rig.runtime.landing_wait_wire().unwrap();
        assert!(wire.parked);
        assert_eq!(
            crate::localization::landing_wait_status(&wire),
            "Waiting for 2 chats' work to land · 1 of 2 landed"
        );
        assert!(rig.runtime.core.messages.iter().any(|message| {
            message.item_id.as_deref() == Some(&format!("{NOTICE_ITEM_PREFIX}{}", durable.id))
                && message
                    .text
                    .contains(&format!("(chat:{FIRST}) · landed in dddddddddd"))
        }));

        let notice = DurableRestartNotice::new("the-session-that-was-restarted", durable.model);
        rig.store
            .write_restart_notice(&rig.identity, &notice)
            .unwrap();
        rig.runtime.restart_notice = Some(notice);
        // The restart is carried by the wait's own resumption, not told
        // beside it.
        rig.runtime.merge_indicator_observed = true;
        rig.runtime.poll_restart_notice();
        assert!(rig.queued().is_empty());

        rig.runtime.suspension.reports_mut().receive(&[
            record(FIRST, Some('d'), false),
            record(SECOND, Some('e'), false),
        ]);
        rig.runtime.poll_landing_wait();
        assert!(rig.runtime.suspension.landing().is_none());
        assert!(rig.runtime.provider_queue_recovery_needed);
        assert_eq!(rig.store.read_landing_wait(&rig.identity).unwrap(), None);
        assert_eq!(rig.store.read_restart_notice(&rig.identity).unwrap(), None);
        let queued = rig.queued();
        assert_eq!(queued.len(), 1, "{queued:?}");
        let text = serde_json::to_string(&queued).unwrap();
        assert!(text.contains(RESUMED), "{text}");
        assert!(
            text.contains("SeedDesk was restarted while you were waiting for other chats to land."),
            "{text}"
        );
        assert!(
            text.contains("Every chat you waited for has landed on canonical."),
            "{text}"
        );
        assert!(
            text.contains(&format!("landed on canonical in {}", "e".repeat(40))),
            "{text}"
        );
        assert!(
            text.contains(&rig.store.log_path(SECOND).display().to_string()),
            "{text}"
        );

        // What a host that went away between the two leaves its successor.
        let mut ended = noted;
        ended.chats[1] = WaitedChat::with_standing(SECOND, &Standing::Landed("e".repeat(40)));
        ended.woke = Some(LandingWake::Landed);
        ended.restarted = true;
        install_landing_wait(&mut rig, &ended);
        rig.runtime.poll_landing_wait();
        assert_eq!(rig.queued().len(), 1);
        assert_eq!(rig.store.read_landing_wait(&rig.identity).unwrap(), None);
    }

    #[test]
    fn a_chat_that_cannot_land_ends_the_wait_early_and_says_why() {
        let mut rig = waiting_host(1951);
        parked(&mut rig);
        let mut blocked = record(SECOND, None, false);
        blocked.stopped = Some(
            "the Merge Manager stopped its proposal: it touches the restart handoff".to_owned(),
        );
        rig.runtime
            .suspension
            .reports_mut()
            .receive(&[record(FIRST, None, true), blocked]);
        rig.runtime.poll_landing_wait();
        let text = serde_json::to_string(&rig.queued()).unwrap();
        assert!(
            text.contains("can no longer land without someone acting"),
            "{text}"
        );
        assert!(text.contains(&format!("(chat:{SECOND}) has not landed: the Merge Manager stopped its proposal: it touches the restart handoff")), "{text}");
        assert!(
            text.contains(&format!("(chat:{FIRST}) has not landed yet")),
            "{text}"
        );
        assert_eq!(rig.store.read_landing_wait(&rig.identity).unwrap(), None);
    }

    #[test]
    fn a_report_counts_only_when_it_is_well_formed_new_and_covers_every_chat() {
        let mut reports = LandingReports::default();
        let chats = [FIRST.to_owned(), SECOND.to_owned()];
        let mut forged = record(SECOND, None, false);
        forged.stopped = Some("x".repeat(MAX_STOP_REASON_BYTES + 1));
        reports.receive(&[forged]);
        assert_eq!(reports.serial, 0, "nothing believable was reported");
        reports.receive(&[record(FIRST, None, true)]);
        assert!(
            reports.covering(&chats, 0).is_none(),
            "the second chat is unreported"
        );
        reports.receive(&[record(SECOND, Some('e'), false)]);
        let serial = reports.serial;
        assert_eq!(
            reports.covering(&chats, 0).map(|records| records.len()),
            Some(2)
        );
        assert!(
            reports.covering(&chats, serial).is_none(),
            "nothing new since"
        );
    }

    #[test]
    fn stop_gives_the_wait_up_without_resuming_its_agent() {
        let mut rig = waiting_host(1952);
        parked(&mut rig);
        rig.runtime.abandon_landing_wait().unwrap();
        assert!(rig.runtime.suspension.landing().is_none() && !rig.runtime.provider_parked());
        assert_eq!(rig.store.read_landing_wait(&rig.identity).unwrap(), None);
        assert!(rig.queued().is_empty());
        assert!(!rig.runtime.provider_queue_recovery_needed);
    }

    /// What a host refuses before it asks any window anything: a wait while
    /// this chat's own gate runs, which has a park of its own, a chat this
    /// repository does not have, and unaccepted work of this chat itself.
    #[test]
    fn a_request_is_refused_for_a_running_gate_an_unknown_chat_and_unaccepted_own_work() {
        let mut rig = waiting_host(1953);
        rig.install_claude_runner(9);
        rig.runtime.core.status = ChatStatus::Streaming;
        let parks = rig
            .runtime
            .host
            .session
            .build_broker
            .vm_gateway()
            .landing_parks
            .clone()
            .unwrap();
        let ask = |runtime: &mut ChatHostRuntime, chats: &[&str]| {
            let chats: Vec<String> = chats.iter().map(|chat| (*chat).to_owned()).collect();
            let answer = parks
                .submit(&chats, WakeOn::All, landing_wait::Until::Landed)
                .unwrap();
            runtime.poll_landing_wait();
            answer.try_recv().ok()
        };

        let active = rig.begin_active_build();
        let refused = ask(&mut rig.runtime, &[FIRST]).expect("an answer at once");
        assert_eq!(refused.outcome, VmPortalOutcome::Refused);
        assert!(
            refused.summary.starts_with("Nothing was parked."),
            "{}",
            refused.summary
        );
        assert!(
            refused.summary.contains("inspect_gate"),
            "{}",
            refused.summary
        );
        drop(active);

        let unknown = "3333333333333333333333333333333c";
        let refused = ask(&mut rig.runtime, &[FIRST, unknown]).expect("an answer at once");
        assert_eq!(refused.outcome, VmPortalOutcome::Refused);
        assert!(
            refused.summary.contains(&format!("no chat {unknown}")),
            "{}",
            refused.summary
        );

        let refused = ask(&mut rig.runtime, &[&rig.identity]).expect("an answer at once");
        assert_eq!(refused.outcome, VmPortalOutcome::Refused);
        assert!(
            refused.summary.contains("Run make check"),
            "{}",
            refused.summary
        );
        assert!(
            rig.runtime.suspension.pending_landing().is_none()
                && rig.runtime.suspension.landing().is_none()
        );

        assert!(
            ask(&mut rig.runtime, &[FIRST, SECOND]).is_none(),
            "nothing is answered before a report"
        );
        let wire = rig.runtime.landing_wait_wire().unwrap();
        assert!(!wire.parked);
        assert_eq!(
            wire.chats,
            vec![WaitedChat::waiting(FIRST), WaitedChat::waiting(SECOND)]
        );
        rig.runtime.abandon_landing_wait().unwrap();
        assert!(rig.runtime.landing_wait_wire().is_none());
    }
}

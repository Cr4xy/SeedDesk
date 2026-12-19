use super::ChatHostRuntime;
use crate::{
    diagnostic_line,
    gate::{
        parking::{
            completion_wake, DurableGateWait, GateWaitObserver, ParkRequest, ParkableAttempt,
        },
        DiagnosticOperation, GateInspector,
    },
    vm_bridge::{VmPortalOutcome, VmPortalReply},
    BuildRequestKind, ChatMergeIndicator, TranscriptRecord,
};
use anyhow::{Context, Result};
use serde_json::json;
use std::{sync::Arc, time::Instant};

/// The one sentence a resumed agent has to be able to act on, spelled the same
/// way whatever the evidence was. Rewording the surrounding explanation never
/// changes whether the agent is being told to start another gate.
const RERUN_REQUIRED: &str = "Rerun required: yes";
const RERUN_NOT_REQUIRED: &str = "Rerun required: no";

/// The transcript item of the continuation a gate wait leaves when it ends,
/// before the wait's own identity.
pub const RESUME_ITEM_PREFIX: &str = "gate-wait-resume:";

const GATE_RERUN_NOTICE: &str = "The gate stopped before it finished, so Mutator started it again on the same commit. The agent stays parked until it has a result.";

const MERGED_CHAT_NOT_RESUMED: &str = "Mutator did not resume the agent after its gate wait, because this chat's work is already merged. Write to this chat to continue it.";

const IMPLICIT_WAIT_NOTICE: &str = "The agent's turn ended while its gate was still running, so Mutator parked the gate and will resume the agent when it finishes.";

const IMPLICIT_WAIT_CONTINUATION: &str = "Your previous turn ended while this gate was still running and nothing was parked on it, so Mutator parked it for you and reaped that turn's provider with its background shell commands and monitors. It never does that while background subagents still work. ";

fn diagnostic_wait_notice(diagnostic: &DiagnosticOperation, implicit: bool) -> String {
    if implicit {
        format!(
            "The agent's turn ended while its {} was still running, so Mutator parked it and will resume the agent when it finishes.",
            diagnostic.noun()
        )
    } else {
        format!(
            "Agent parked while its {} runs. Mutator is watching its progress.",
            diagnostic.noun()
        )
    }
}

const DIAGNOSTIC_RERUN_NOTICE: &str = "The focused command stopped before it finished, so Mutator started it again. The agent stays parked until it has a result.";

fn recorded_outcome(wake: &str) -> String {
    crate::bounded_chat_control_text(
        &crate::collapse_control_runs(wake, true),
        crate::gate::RECORDED_GATE_OUTCOME_BYTES,
    )
}

/// How the transcript line begins that says a parked wait ended because the
/// chat could not start. `scripts/chat_status.py` reads it, so a status never
/// calls such a chat parked again.
pub const PARKED_WAIT_ENDED_PREFIX: &str = "Parked wait ended: ";

fn parked_noun(durable: &DurableGateWait) -> &'static str {
    match &durable.diagnostic {
        Some(diagnostic) => diagnostic.noun(),
        None if durable.flake_gate => "Flake Gate",
        None => "gate",
    }
}

/// End a parked wait when its host cannot start; otherwise it reads as parked forever because only
/// a running host watches it. Rewrites the parked notice, logs a failure line, and saves the
/// outcome so a later start wakes the agent directly; idempotent if an outcome exists or start
/// refusal repeats.
pub fn end_gate_wait_for_refused_start(
    store: &crate::ChatStore,
    recorder: &mut crate::TranscriptRecorder,
    identity: &str,
    reason: crate::ChatStartupRefusalReason,
) -> Result<bool> {
    let Some(mut durable) = store.read_gate_wait(identity)? else {
        return Ok(false);
    };
    if durable.outcome.is_some() {
        return Ok(false);
    }
    let noun = parked_noun(&durable);
    durable.outcome = Some(recorded_outcome(&format!(
        "Your {noun} ended without a result: SeedDesk restarted, and this chat could not start \
         again because {reason}. Nothing ran it again. Check where your worktree stands and run \
         it again if you still need it."
    )));
    store
        .publish_wait(identity, &crate::WaitRecord::Gate(durable.clone()))
        .require_durable()
        .context("save the ended wait of a chat that could not start")?;
    recorder.record(&TranscriptRecord::NoticeUpdate {
        item: format!("gate-wait:{}", durable.id),
        text: format!(
            "The {noun} this agent was parked on ended without a result: SeedDesk restarted, \
             and this chat could not start again because {reason}."
        ),
    })?;
    recorder.record(&TranscriptRecord::Failure {
        text: format!(
            "{PARKED_WAIT_ENDED_PREFIX}the {noun} this agent was parked on stopped when SeedDesk \
             restarted, and this chat could not start again because {reason}. Nothing will run \
             it again on its own; the agent is told once the chat starts."
        ),
        at_unix_ms: Some(crate::now_unix_ms()),
    })?;
    let _ = diagnostic_line(format!(
        "mutator_gate_wait_ended_by_refused_start chat={identity} attempt={} reason={reason}\n",
        durable.attempt_id
    ));
    Ok(true)
}

#[test]
fn recorded_gate_outcomes_keep_all_bounded_failure_excerpts() {
    let wake = format!("The parked gate failed.\n{}\nsecond failure at fixture.rs:9:4: launch refused\nComplete test log: /fixture/output.log", "first failure detail\n".repeat(100));
    let recorded = recorded_outcome(&wake);
    assert!(recorded.contains("second failure at fixture.rs:9:4: launch refused"));
    assert!(recorded.contains("/fixture/output.log"));
    let oversized = recorded_outcome(&"雪".repeat(20_000));
    assert!(oversized.len() <= crate::gate::RECORDED_GATE_OUTCOME_BYTES);
    assert!(oversized.contains("response truncated"));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateWaitWaker {
    Person,
    Mutator,
}

impl GateWaitWaker {
    fn woke(self) -> &'static str {
        match self {
            Self::Person => "The person sent new input.",
            Self::Mutator => "The Mutator wrote to you.",
        }
    }
}

/// Delivery policy for a completed gate, Flake Gate, or diagnostic wait:
/// - Diagnostics always resume (and never stall awaiting a merge stage), because an agent
///   explicitly runs them for ongoing or dirty work even while an earlier commit is merged.
/// - Gates and Flake Gates wait for the sidebar's merge-stage report, withhold only when `Merged`
///   applies to that exact gated commit (`merge_accepted_revision`), and resume for newer commits
///   or any other stage (Conflict, queued, previewed, landed, or none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateResultDelivery {
    Resume,
    /// No frontend has reported the merge stage yet (e.g., on a newly recovered host's first tick),
    /// so an unknown stage never permits resuming a gate or Flake Gate.
    AwaitMergeStage,
    Withhold,
}

impl GateResultDelivery {
    pub fn for_stage(
        merge_indicator_observed: bool,
        merge_indicator: Option<ChatMergeIndicator>,
        merge_accepted_revision: Option<&str>,
        is_diagnostic: bool,
        revision_oid: Option<&str>,
    ) -> Self {
        if is_diagnostic {
            return Self::Resume;
        }
        if !merge_indicator_observed {
            return Self::AwaitMergeStage;
        }
        let revision_merged = merge_indicator == Some(ChatMergeIndicator::Merged)
            && revision_oid.is_some_and(|revision| {
                !revision.is_empty() && merge_accepted_revision == Some(revision)
            });
        if revision_merged {
            Self::Withhold
        } else {
            Self::Resume
        }
    }
}

/// Evidence-based recovery summary (attempt completion or durable broker proof); never claims a
/// restart and reports absent evidence as absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveredGateOutcome {
    Recorded {
        succeeded: bool,
        wake: String,
    },
    HostUnusable {
        wake: String,
    },
    /// No verdict for the attempt survived, but durable acceptance still names
    /// its exact commit. Only an authoritative gate can leave that proof.
    AcceptanceStands,
    /// Nothing recorded a verdict and nothing accepted the commit, so the work
    /// really is unfinished. The phase is what the wait last observed.
    Fenced {
        phase: Option<String>,
    },
}

impl RecoveredGateOutcome {
    pub fn rerun_required(&self) -> bool {
        !matches!(
            self,
            Self::Recorded {
                succeeded: true,
                ..
            } | Self::AcceptanceStands
        )
    }

    pub fn text(&self, durable: &DurableGateWait) -> String {
        let commit = &durable.revision_oid;
        if let Some(diagnostic) = &durable.diagnostic {
            // Diagnostics leave no durable acceptance proof, so recovery never checks acceptance or
            // demands a gate rerun: its own result answers, and the agent restarts an interrupted
            // one if still needed.
            let text = match self {
                Self::Recorded { wake, .. } | Self::HostUnusable { wake } => format!(
                    "{wake}\nContinue the original task. Only the final clean-commit make check can accept the work."
                ),
                Self::AcceptanceStands | Self::Fenced { .. } => format!(
                    "The parked {} recorded no result and is not running now; it was last observed {}. Run it again if you still need its answer. It is a diagnostic: nothing it did accepts commit {commit}.",
                    diagnostic.describe(),
                    observed_phase(match self {
                        Self::Fenced { phase } => phase.as_deref(),
                        _ => None,
                    })
                ),
            };
            return crate::bounded_chat_control_text(
                &crate::collapse_control_runs(&text, true),
                2000,
            );
        }
        if durable.flake_gate {
            return match self {
                Self::Recorded { succeeded: true, wake } => format!("{wake} The Flake Gate passed for {commit}; continue with make check."),
                Self::Recorded { wake, .. } | Self::HostUnusable { wake } => format!("{wake} Repair the cause and run make flake-gate again; runs that passed stay recorded, and the test that failed starts its five runs again."),
                _ => format!("The interrupted Flake Gate has no final verdict. Run make flake-gate on clean commit {commit} to resume it; runs that already passed stay recorded. Then run make check."),
            };
        }
        // The directive is derived from the classification rather than written
        // out beside it, so no rewording can leave the two disagreeing.
        let directive = if self.rerun_required() {
            RERUN_REQUIRED
        } else {
            RERUN_NOT_REQUIRED
        };
        let text = match self {
            Self::Recorded {
                succeeded: true,
                wake,
            } => format!(
                "{wake}\n{directive}. Commit {commit} already passed its authoritative gate, so do not start make check for it again. Report that result and continue the original task."
            ),
            Self::Recorded {
                succeeded: false,
                wake,
            } => format!(
                "{wake}\n{directive}. Repair the diagnosed cause, commit, and run make check again on the repaired clean commit."
            ),
            Self::HostUnusable { wake } => format!(
                "{wake}\n{directive}. The candidate was not judged. Free disk space and run ordinary make check on the same clean commit; jobs that already passed keep their proofs and do not run again."
            ),
            Self::AcceptanceStands => format!(
                "No verdict for the parked attempt survived, but this chat's broker still holds durable acceptance for commit {commit}.\n{directive}. That exact clean commit is already accepted, and another make check would only repeat accepted work. Call inspect_gate with that commit to read the same proof, then continue the original task."
            ),
            Self::Fenced { phase } => format!(
                "The parked attempt recorded no verdict and nothing accepted commit {commit}; it was last observed {}, and it is not running now.\n{directive}. Run ordinary make check on the same clean commit; jobs that already passed keep their proofs and do not run again. Partial progress is not acceptance.",
                observed_phase(phase.as_deref())
            ),
        };
        crate::bounded_chat_control_text(&crate::collapse_control_runs(&text, true), 2000)
    }
}

fn observed_phase(phase: Option<&str>) -> String {
    match phase {
        Some("queued") => "waiting for the host to start its jobs".to_owned(),
        Some("running") => "running its jobs".to_owned(),
        Some(phase) => format!("in its {phase} phase"),
        None => "before it recorded any phase".to_owned(),
    }
}

pub struct GateWait {
    pub durable: DurableGateWait,
    /// The moment the turn that asked is reaped by, while it still has its
    /// provider after its own park was answered: that turn finishes first.
    /// A wait the Mutator parked, or read back, has none.
    pub(super) finish_by: Option<Instant>,
    observer: Option<GateWaitObserver>,
    pub(super) reaped: bool,
    /// A wait adopted from a durable record rather than from a live handoff.
    /// Its outcome is resolved from evidence on the first poll, where the
    /// broker's completion record and retained proof are both reachable.
    recovered: bool,
    held_outcome_saved: bool,
    /// The recovered attempt ended without a verdict, so the host may start
    /// the same gate again itself rather than wake the agent to type it.
    rerun: bool,
    takeover_persisted: bool,
}

/// A park owns its original identity before it is acknowledged. A failed
/// fence retries that publication; a rejected adoption retries only cleanup.
pub(super) struct PendingGatePark {
    durable: DurableGateWait,
    request: Option<ParkRequest>,
    refusal: Option<String>,
}

impl GateWait {
    pub fn recovered(durable: DurableGateWait) -> Self {
        Self {
            durable,
            finish_by: None,
            observer: None,
            reaped: true,
            recovered: true,
            held_outcome_saved: false,
            rerun: false,
            takeover_persisted: true,
        }
    }

    /// What the evidence supports about a recovered wait, in the order that
    /// evidence is exact: this attempt's own recorded verdict first, then the
    /// durable proof, and only then the absence of both.
    pub fn resolve_recovered(
        durable: &DurableGateWait,
        completion: Option<&crate::gate::parking::GateCompletion>,
        acceptance: Option<&crate::BuildReceipt>,
    ) -> RecoveredGateOutcome {
        if let Some(end) = completion.filter(|end| end.attempt_id == durable.attempt_id) {
            if end.host_unusable {
                return RecoveredGateOutcome::HostUnusable {
                    wake: completion_wake(end),
                };
            }
            return RecoveredGateOutcome::Recorded {
                succeeded: end.succeeded,
                wake: completion_wake(end),
            };
        }
        if acceptance.is_some_and(|receipt| {
            !durable.flake_gate
                && durable.diagnostic.is_none()
                && receipt.head_oid == durable.revision_oid
        }) {
            return RecoveredGateOutcome::AcceptanceStands;
        }
        RecoveredGateOutcome::Fenced {
            phase: durable.phase.clone(),
        }
    }
}

impl ChatHostRuntime {
    pub fn poll_gate_wait(&mut self) {
        if let Err(error) = self.advance_gate_wait() {
            let detail = format!("Could not finish the gate handoff: {error:#}");
            self.report_suspension_problem(detail);
        }
    }

    fn advance_gate_wait(&mut self) -> Result<()> {
        let inspector = self
            .host
            .session
            .build_broker
            .vm_gateway()
            .gate_inspector
            .clone();
        let Some(inspector) = inspector else {
            anyhow::ensure!(
                self.suspension.gate().is_none(),
                "gate observer unavailable"
            );
            return Ok(());
        };
        // Turn-start messages save shortly after dispatch, so an agent parking immediately (e.g.,
        // on wake) can ask during that window. Hold the request until saved within its handoff
        // deadline rather than refusing it.
        let request = inspector.take_park_request().and_then(|request| {
            let saving = !request.expired()
                && !self.other_work_holds_parking()
                && !self.conversation_is_saved().unwrap_or(true);
            if saving {
                inspector.hold_park_request(request)
            } else {
                Some(request)
            }
        });
        if let Some(request) = request {
            let admission = (|| -> Result<DurableGateWait> {
                anyhow::ensure!(!self.provider_parked(), super::parked_turn::ALREADY_PARKED);
                if let Some(refusal) = self.background_subagents_refuse_parking() {
                    anyhow::bail!(refusal);
                }
                anyhow::ensure!(
                    !self.other_work_holds_parking(),
                    "Finish other agent work and pending requests before parking for the gate."
                );
                anyhow::ensure!(self.conversation_is_saved()?, "Wait for the conversation and its message delivery to be saved before parking.");
                self.gate_wait_record(&request.attempt(), false)
            })();
            match admission {
                Ok(durable) => self.suspension.set_pending_gate(PendingGatePark {
                    durable,
                    request: Some(request),
                    refusal: None,
                })?,
                Err(error) => {
                    let _ = request.reply.try_send(VmPortalReply::new(
                        VmPortalOutcome::Refused,
                        error.to_string(),
                        json!({"attempt_id": request.attempt_id}),
                    ));
                }
            }
        }
        self.advance_gate_admission(&inspector)?;
        if self.suspension.gate().is_none() && self.suspension.pending_gate().is_none() {
            self.park_the_gate_a_turn_left_running(&inspector)?;
        }
        if self.suspension.gate().is_none() && self.suspension.pending_gate().is_none() {
            self.deliver_owed_completion_a_turn_missed(&inspector)?;
        }
        let Some(_) = self.suspension.gate() else {
            return Ok(());
        };
        // Capture this exact attempt's verdict as soon as the broker records
        // it, including while the turn that parked is still running and before
        // any later attempt starts or finishes.
        if self
            .suspension
            .gate()
            .is_some_and(|wait| !wait.recovered && wait.durable.outcome.is_none())
        {
            let attempt = self.suspension.gate().unwrap().durable.attempt_id.clone();
            if let Some(end) = inspector.completion(&attempt) {
                let wait = self.suspension.gate_mut().unwrap();
                wait.durable.outcome = Some(recorded_outcome(&completion_wake(&end)));
                // The commit the verdict is about: a merge of canonical the
                // gate went on with, when it took one.
                if let Some(revision) = end.revision_oid {
                    wait.durable.revision_oid = revision;
                }
                wait.held_outcome_saved = false;
            }
        }
        if !self.suspension.gate().unwrap().reaped {
            // Persist a verdict captured while the turn still runs so a host
            // restart before reaping preserves the exact outcome.
            if self
                .suspension
                .gate()
                .is_some_and(|wait| wait.durable.outcome.is_some() && !wait.held_outcome_saved)
            {
                let durable = self.suspension.gate().unwrap().durable.clone();
                self.persist_gate_wait(&durable)?;
                self.suspension.gate_mut().unwrap().held_outcome_saved = true;
            }
            let (wait_id, finish_by) = {
                let wait = self.suspension.gate().unwrap();
                (wait.durable.id.clone(), wait.finish_by)
            };
            self.poll_parked_turn_yield(&wait_id);
            if !self.parked_turn_is_over(finish_by) {
                return Ok(());
            }
            if !self.take_over_later_attempt_before_reap(&inspector)? {
                return Ok(());
            }
            if !self.stop_portal_requester()? {
                return Ok(());
            }
            self.clear_parked_turn();
            let wait = self.suspension.gate_mut().unwrap();
            wait.reaped = true;
            wait.finish_by = None;
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        if self
            .suspension
            .gate()
            .is_some_and(|wait| wait.recovered && wait.durable.outcome.is_none())
        {
            let durable = self.suspension.gate().unwrap().durable.clone();
            let outcome = GateWait::resolve_recovered(
                &durable,
                inspector.completion(&durable.attempt_id).as_ref(),
                self.host
                    .session
                    .build_broker
                    .build_state()
                    .attestation
                    .as_ref(),
            );
            let wait = self.suspension.gate_mut().unwrap();
            wait.durable.outcome = Some(outcome.text(&durable));
            wait.rerun = matches!(outcome, RecoveredGateOutcome::Fenced { .. });
            wait.recovered = false;
        }
        // Re-check completion after reaping in case the attempt retired during
        // reaping or takeover.
        if self
            .suspension
            .gate()
            .is_some_and(|wait| wait.durable.outcome.is_none())
        {
            let attempt = self.suspension.gate().unwrap().durable.attempt_id.clone();
            if let Some(end) = inspector.completion(&attempt) {
                let wait = self.suspension.gate_mut().unwrap();
                wait.durable.outcome = Some(recorded_outcome(&completion_wake(&end)));
                if let Some(revision) = end.revision_oid {
                    wait.durable.revision_oid = revision;
                }
            }
        }
        let wait = self.suspension.gate_mut().unwrap();
        if wait.durable.outcome.is_none() && wait.observer.is_none() {
            wait.observer = Some(GateWaitObserver::start(
                Arc::clone(&inspector),
                wait.durable.attempt_id.clone(),
            )?);
        }
        let observation = wait.observer.as_ref().and_then(GateWaitObserver::take);
        if let Some(observation) = observation {
            let item = format!("gate-wait:{}", wait.durable.id);
            let text = format!(
                "{}\n\n{}",
                match &wait.durable.diagnostic {
                    Some(diagnostic) => diagnostic_wait_notice(diagnostic, wait.durable.implicit),
                    None if wait.durable.implicit => IMPLICIT_WAIT_NOTICE.to_owned(),
                    None => "Agent parked while the gate runs. Mutator is watching its progress."
                        .to_owned(),
                },
                observation.display
            );
            self.show_gate_wait_notice(item, text);
            // Remember where the attempt actually was. A wait that never
            // reaches a verdict is recovered by naming this phase, so the
            // record has to follow the gate rather than its handoff moment.
            if observation.phase.is_some()
                && observation.phase != self.suspension.gate().unwrap().durable.phase
            {
                let wait = self.suspension.gate_mut().unwrap();
                wait.durable.phase = observation.phase;
                let durable = wait.durable.clone();
                self.persist_gate_wait(&durable)?;
            }
            // So does the commit it gates: a gate that took a clean merge of
            // canonical while it ran goes on with that merge, which is what a
            // wait recovered after a restart looks for and starts again.
            let attempt = &self.suspension.gate().unwrap().durable.attempt_id;
            if let Some(revision) = inspector
                .parkable_attempt()
                .filter(|parkable| &parkable.attempt_id == attempt)
                .map(|parkable| parkable.revision_oid)
            {
                let wait = self.suspension.gate_mut().unwrap();
                if wait.durable.revision_oid != revision {
                    wait.durable.revision_oid = revision;
                    let durable = wait.durable.clone();
                    self.persist_gate_wait(&durable)?;
                }
            }
            // Observer samples can predate an attempt's retirement; a broker-recorded verdict
            // always wins and is never overwritten by evidence sampled while running.
            if let Some(wake) = observation
                .wake
                .filter(|_| self.suspension.gate().unwrap().durable.outcome.is_none())
            {
                let wait = self.suspension.gate_mut().unwrap();
                if let Some(end) = inspector.completion(&wait.durable.attempt_id) {
                    wait.durable.outcome = Some(recorded_outcome(&completion_wake(&end)));
                    if let Some(revision) = end.revision_oid {
                        wait.durable.revision_oid = revision;
                    }
                } else if wait.durable.implicit
                    && self
                        .host
                        .session
                        .build_broker
                        .active_gate()
                        .is_some_and(|gate| gate.attempt_id == wait.durable.attempt_id)
                {
                    // Implicit waits report only the attempt's end and leave diagnostic evidence in
                    // the notice; waking on it would loop-poll the model. Drop the observer at this
                    // wake so the next tick starts a fresh one.
                    wait.observer.take();
                    let _ = diagnostic_line(format!(
                        "mutator_gate_wait_diagnostic_withheld chat={} attempt={}\n",
                        self.host.session.workspace.identity, wait.durable.attempt_id
                    ));
                } else {
                    wait.durable.outcome = Some(recorded_outcome(&wake));
                }
            }
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        if self
            .suspension
            .gate()
            .is_some_and(|wait| wait.durable.outcome.is_some())
        {
            let (is_diagnostic, revision_oid) = {
                let wait = self.suspension.gate().unwrap();
                (
                    wait.durable.diagnostic.is_some(),
                    wait.durable.revision_oid.as_str(),
                )
            };
            match GateResultDelivery::for_stage(
                self.merge_indicator_observed,
                self.merge_indicator,
                self.merge_accepted_revision.as_deref(),
                is_diagnostic,
                Some(revision_oid),
            ) {
                GateResultDelivery::Resume => {
                    if !self.rerun_interrupted_gate()? {
                        self.finish_gate_wait(false)?;
                    }
                }
                GateResultDelivery::AwaitMergeStage => self.hold_gate_result()?,
                GateResultDelivery::Withhold => self.withhold_gate_result()?,
            }
        }
        Ok(())
    }

    fn other_work_holds_parking(&self) -> bool {
        self.provider_parked()
            || self.suspension.pending_landing().is_some()
            || self.pending_prepared_chat.is_some()
            || self.pending_diagnostic.is_some()
            || self.pending_soak.is_some()
            || !self.requesting_turn_is_running()
            || self.working_subagents() != 0
    }

    pub(super) fn conversation_is_saved(&self) -> Result<bool> {
        let Some(runner) = self.host.session.runner.as_ref() else {
            return Ok(false);
        };
        let Some(source_session) = runner.client.session() else {
            return Ok(false);
        };
        let recorded = if self.core.agent.is_mixed() {
            self.host
                .session
                .roster
                .as_ref()
                .and_then(|roster| roster.session(runner.identity.model))
        } else {
            self.host
                .session
                .ownership
                .store
                .read_agent_session(&self.host.session.workspace.identity)?
        };
        Ok(recorded.as_ref() == Some(&source_session)
            && runner.delivery_in_flight.is_none()
            && runner.pending.is_empty()
            && self.host.session.durable_pending_message_count() == 0)
    }

    fn gate_wait_record(
        &self,
        attempt: &ParkableAttempt,
        implicit: bool,
    ) -> Result<DurableGateWait> {
        let model = self
            .host
            .session
            .runner
            .as_ref()
            .context("no requesting provider")?
            .identity
            .model;
        Ok(DurableGateWait {
            flake_gate: attempt.flake_gate,
            id: uuid::Uuid::new_v4().simple().to_string(),
            attempt_id: attempt.attempt_id.clone(),
            revision_oid: attempt.revision_oid.clone(),
            model,
            phase: attempt.phase.clone(),
            outcome: None,
            implicit,
            interrupted_attempt: None,
            diagnostic: attempt.diagnostic.clone(),
            earlier_outcome: None,
        })
    }

    /// Before reaping a parked turn's provider, adopt and persist any other active gate/Flake
    /// Gate/diagnostic (carrying the earlier verdict) so reaping its client cannot kill it; returns
    /// whether reaping may proceed.
    fn take_over_later_attempt_before_reap(&mut self, inspector: &GateInspector) -> Result<bool> {
        if !self.suspension.gate().unwrap().takeover_persisted {
            let durable = self.suspension.gate().unwrap().durable.clone();
            self.persist_gate_wait(&durable)?;
            self.suspension.gate_mut().unwrap().takeover_persisted = true;
        }
        let current_attempt = self.suspension.gate().unwrap().durable.attempt_id.clone();
        let Some(running) = self.host.session.build_broker.active_gate() else {
            return Ok(true);
        };
        if running.attempt_id == current_attempt {
            return Ok(true);
        }
        if running
            .diagnostic
            .as_ref()
            .and_then(DiagnosticOperation::kind)
            == Some(BuildRequestKind::PreviewBuild)
        {
            return Ok(true);
        }
        let Some(other) = inspector
            .parkable_attempt()
            .filter(|attempt| attempt.attempt_id == running.attempt_id)
        else {
            // Another non-preview attempt is mid-transition (preparing head or
            // finalizing/cancelling) and not yet parkable; wait for the broker activity event
            // instead of killing its client.
            return Ok(false);
        };
        if self
            .suspension
            .gate()
            .is_some_and(|wait| wait.durable.outcome.is_none())
        {
            if let Some(end) = inspector.completion(&current_attempt) {
                let wait = self.suspension.gate_mut().unwrap();
                wait.durable.outcome = Some(recorded_outcome(&completion_wake(&end)));
                if let Some(revision) = end.revision_oid {
                    wait.durable.revision_oid = revision;
                }
            }
        }
        let previous = self.suspension.gate().unwrap().durable.clone();
        let earlier = previous.earlier_outcome.clone().unwrap_or_else(|| {
            Box::new(crate::gate::parking::EarlierParkedOutcome {
                flake_gate: previous.flake_gate,
                attempt_id: previous.attempt_id.clone(),
                revision_oid: previous.revision_oid.clone(),
                outcome: previous.outcome.clone().unwrap_or_else(|| {
                    "The earlier parked attempt ended before its verdict was recorded.".to_owned()
                }),
                diagnostic_noun: previous
                    .diagnostic
                    .as_ref()
                    .map(|diagnostic| diagnostic.noun().to_owned()),
            })
        });
        match inspector.adopt_exact(&other.attempt_id, &other.revision_oid) {
            Ok(()) => {
                let next_durable = DurableGateWait {
                    flake_gate: other.flake_gate,
                    id: previous.id.clone(),
                    attempt_id: other.attempt_id.clone(),
                    revision_oid: other.revision_oid.clone(),
                    model: previous.model,
                    phase: other.phase.clone(),
                    outcome: None,
                    interrupted_attempt: None,
                    implicit: true,
                    diagnostic: other.diagnostic.clone(),
                    earlier_outcome: Some(earlier),
                };
                let wait = self.suspension.gate_mut().unwrap();
                wait.durable = next_durable.clone();
                wait.observer.take();
                wait.held_outcome_saved = false;
                wait.takeover_persisted = false;
                self.persist_gate_wait(&next_durable)?;
                self.suspension.gate_mut().unwrap().takeover_persisted = true;
                let _ = diagnostic_line(format!(
                    "mutator_gate_wait_takeover chat={} earlier_attempt={} attempt={} flake_gate={}\n",
                    self.host.session.workspace.identity,
                    previous.attempt_id,
                    other.attempt_id,
                    other.flake_gate
                ));
                self.show_gate_wait_notice(
                    format!("gate-wait:{}", next_durable.id),
                    match &next_durable.diagnostic {
                        Some(diagnostic) => diagnostic_wait_notice(diagnostic, true),
                        None => IMPLICIT_WAIT_NOTICE.to_owned(),
                    },
                );
                self.revision = self.revision.wrapping_add(1).max(1);
                Ok(true)
            }
            Err(_) => {
                // Later attempt finished or started cancelling before adoption: carry both verdicts
                // if completion is already recorded, otherwise wait for it to finish dropping.
                if let Some(end) = inspector.completion(&other.attempt_id) {
                    let next_durable = DurableGateWait {
                        flake_gate: other.flake_gate,
                        id: previous.id.clone(),
                        attempt_id: other.attempt_id.clone(),
                        revision_oid: end.revision_oid.clone().unwrap_or(other.revision_oid),
                        model: previous.model,
                        phase: other.phase.clone(),
                        outcome: Some(recorded_outcome(&completion_wake(&end))),
                        interrupted_attempt: None,
                        implicit: true,
                        diagnostic: other.diagnostic.clone(),
                        earlier_outcome: Some(earlier),
                    };
                    let wait = self.suspension.gate_mut().unwrap();
                    wait.durable = next_durable.clone();
                    wait.observer.take();
                    wait.held_outcome_saved = false;
                    wait.takeover_persisted = false;
                    self.persist_gate_wait(&next_durable)?;
                    let wait = self.suspension.gate_mut().unwrap();
                    wait.takeover_persisted = true;
                    wait.held_outcome_saved = true;
                    self.revision = self.revision.wrapping_add(1).max(1);
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
        }
    }

    fn advance_gate_admission(&mut self, inspector: &GateInspector) -> Result<()> {
        let Some(pending) = self.suspension.pending_gate() else {
            return Ok(());
        };
        let durable = pending.durable.clone();
        if pending.refusal.is_none() {
            let expired = pending.request.as_ref().is_some_and(ParkRequest::expired);
            if expired {
                self.suspension.pending_gate_mut().unwrap().refusal =
                    Some("The park request ended before its wait could be saved.".to_owned());
            } else {
                self.persist_gate_wait(&durable)?;
                let pending = self.suspension.pending_gate().unwrap();
                let adoption = match &pending.request {
                    Some(request) => inspector.adopt(request),
                    None => inspector.adopt_exact(&durable.attempt_id, &durable.revision_oid),
                };
                if let Err(error) = adoption {
                    self.suspension.pending_gate_mut().unwrap().refusal =
                        Some(format!("{error:#}"));
                } else {
                    let pending = self.suspension.take_pending_gate().unwrap();
                    self.suspension.set_gate(Some(GateWait {
                        durable: durable.clone(),
                        finish_by: pending
                            .request
                            .as_ref()
                            .map(|_| super::parked_turn::finish_deadline()),
                        observer: None,
                        reaped: false,
                        recovered: false,
                        held_outcome_saved: false,
                        rerun: false,
                        takeover_persisted: true,
                    }))?;
                    if let Some(request) = pending.request {
                        self.arm_parked_turn(&durable.id);
                        let _ = request.reply.try_send(VmPortalReply::new(VmPortalOutcome::Ok,
                            format!("Parked. Mutator owns the wait for this {} and resumes you once it ends, earlier when someone writes to this chat or its evidence needs your attention. {}", durable.diagnostic.as_ref().map_or("gate", DiagnosticOperation::noun), super::parked_turn::FINISH_THE_TURN),
                            json!({"attempt_id": durable.attempt_id, "parked": true})));
                    } else {
                        let _ = diagnostic_line(format!(
                            "mutator_gate_wait_implicit chat={} attempt={} flake_gate={}\n",
                            self.host.session.workspace.identity,
                            durable.attempt_id,
                            durable.flake_gate
                        ));
                        self.core.upsert_system_notice(
                            format!("gate-wait:{}", durable.id),
                            match &durable.diagnostic {
                                Some(diagnostic) => diagnostic_wait_notice(diagnostic, true),
                                None => IMPLICIT_WAIT_NOTICE.to_owned(),
                            },
                        );
                    }
                    self.revision = self.revision.wrapping_add(1).max(1);
                    return Ok(());
                }
            }
        }
        self.retire_suspension(crate::WaitKind::Gate, &durable.id)?;
        let pending = self.suspension.take_pending_gate().unwrap();
        if let Some(request) = pending.request {
            let _ = request.reply.try_send(VmPortalReply::new(
                VmPortalOutcome::Refused,
                pending.refusal.unwrap(),
                json!({"attempt_id": durable.attempt_id}),
            ));
        }
        Ok(())
    }

    /// Idle live provider with nothing pending; excludes person-stopped or crashed providers
    /// (handled by provider recovery) and providers with active background subagents (reaping would
    /// kill them mid-task). Background shell commands and monitors do not block takeover since they
    /// are usually the gate's own client.
    fn turn_ended_with_nothing_pending(&self) -> bool {
        !self.provider_parked()
            && self.suspension.pending_landing().is_none()
            && self.pending_prepared_chat.is_none()
            && self.pending_diagnostic.is_none()
            && self.pending_soak.is_none()
            && self.handover_preparation.is_none()
            && self.retarget_preparation.is_none()
            && self.shutdown_requested_at.is_none()
            && self.automatic_sync_pending.is_none()
            && !self.provider_queue_recovery_needed
            && matches!(self.core.status, crate::ChatStatus::Ready)
            && self.working_subagents() == 0
            && !self.core.questions.cards.iter().any(|card| {
                matches!(
                    card.state,
                    crate::questions::QuestionState::Pending
                        | crate::questions::QuestionState::Sending
                )
            })
            && self.host.session.runner.as_ref().is_some_and(|runner| {
                runner.turn_epoch != 0
                    && !runner.stream_ended
                    && !runner.termination_started()
                    && runner.pending_event.is_none()
            })
    }

    /// Implicitly park an unparked running gate when a turn ends, since the idle provider's shell
    /// client dies on reap and nothing else would deliver the verdict; adopts it into broker
    /// ownership and reaps the provider.
    fn park_the_gate_a_turn_left_running(&mut self, inspector: &GateInspector) -> Result<()> {
        if !self.turn_ended_with_nothing_pending() {
            return Ok(());
        }
        let Some(attempt) = inspector.parkable_attempt() else {
            return Ok(());
        };
        if !self.conversation_is_saved()? {
            return Ok(());
        }
        let durable = self.gate_wait_record(&attempt, true)?;
        self.suspension.set_pending_gate(PendingGatePark {
            durable,
            request: None,
            refusal: None,
        })?;
        self.advance_gate_admission(inspector)?;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    /// Deliver an unacknowledged detached broker completion at turn-end when its shell client
    /// exited mid-turn; cleared earlier if acknowledged via `inspect_gate`, `mark_done`, a newer
    /// attempt, or explicit Stop.
    fn deliver_owed_completion_a_turn_missed(&mut self, inspector: &GateInspector) -> Result<()> {
        if !self.turn_ended_with_nothing_pending()
            || self.core.usage_limit.is_some()
            || self.host.session.scripted_turn.is_some()
        {
            return Ok(());
        }
        let Some(completion) = inspector.peek_owed_completion() else {
            return Ok(());
        };
        if !self.conversation_is_saved()? {
            return Ok(());
        }
        let identity = self.own_identity();
        let store = self.host.session.ownership.store.clone();
        let delivery = GateResultDelivery::for_stage(
            self.merge_indicator_observed,
            self.merge_indicator,
            self.merge_accepted_revision.as_deref(),
            completion.diagnostic.is_some(),
            completion.revision_oid.as_deref(),
        );
        if delivery == GateResultDelivery::Withhold
            || store.read_chat_done(&identity).is_some()
            || store.read_chat_archived(&identity)
            || store.read_chat_deleting(&identity)
            || self.person_stopped()
        {
            inspector.clear_owed_completion(Some(&completion.attempt_id));
            return Ok(());
        }
        if !self.core.has_agent_input() {
            return Ok(());
        }
        let output_path = completion
            .output_log
            .clone()
            .or_else(|| match &completion.diagnostic {
                None => crate::retained_gate_log(
                    &store.shared_state_directory,
                    &identity,
                    &completion.attempt_id,
                ),
                Some(_) => crate::retained_diagnostic_log(
                    &self.host.session.workspace.path,
                    &completion.attempt_id,
                ),
            });
        let output = output_path.map_or_else(String::new, |log| {
            format!("Output (complete, retained): {}\n", log.display())
        });
        let outcome = recorded_outcome(&completion_wake(&completion));
        let revision = completion.revision_oid.as_deref().unwrap_or("unknown");
        let text = match &completion.diagnostic {
            None => format!(
                "Mutator is delivering the result of the {} whose shell client exited while your previous turn continued.\nAttempt: {}\nCommit: {revision}\n{output}{outcome}\nContinue the original task. Inspect and repair when needed; only the final clean-commit make check can accept the work.",
                if completion.flake_gate { "Flake Gate" } else { "gate" },
                completion.attempt_id,
            ),
            Some(diagnostic) => format!(
                "Mutator is delivering the result of the {} whose shell client exited while your previous turn continued.\nAttempt: {}\nRequest commit: {revision} (dirty inputs may be included)\n{output}{outcome}\nIt is a diagnostic: it accepts nothing, and only the final clean-commit make check can accept the work.",
                diagnostic.noun(),
                completion.attempt_id,
            ),
        };
        let item = format!("{RESUME_ITEM_PREFIX}owed-{}", completion.attempt_id);
        let cause = if completion.diagnostic.is_some() {
            crate::host::wake::WakeCause::DiagnosticResult
        } else {
            crate::host::wake::WakeCause::GateResult
        };
        match self.hand_own_agent(cause, &item, &text) {
            Ok(()) => {
                inspector.clear_owed_completion(Some(&completion.attempt_id));
                self.wakes.news_delivered();
                let _ = diagnostic_line(format!(
                    "mutator_gate_owed_result_delivered chat={} attempt={} diagnostic={}\n",
                    identity,
                    completion.attempt_id,
                    completion.diagnostic.is_some()
                ));
                self.revision = self.revision.wrapping_add(1).max(1);
                Ok(())
            }
            Err(error)
                if error
                    .chain()
                    .any(|cause| cause.is::<crate::host::wake::DeliveryDeferral>()) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    pub(in crate::host::runtime) fn has_owed_gate_completion(&self) -> bool {
        self.host
            .session
            .build_broker
            .vm_gateway()
            .gate_inspector
            .as_ref()
            .is_some_and(|inspector| inspector.has_owed_completion())
    }

    /// Explicitly cancel unparked non-preview attempts on unexpected provider exit because they
    /// outlive their shell client; parked waits and person-triggered `PreviewBuild` runs are
    /// unaffected.
    pub(in crate::host::runtime) fn cancel_unparked_gate_for_dead_provider(&mut self) {
        if self.provider_parked() || self.suspension.pending_gate().is_some() {
            return;
        }
        let Some(inspector) = self
            .host
            .session
            .build_broker
            .vm_gateway()
            .gate_inspector
            .clone()
        else {
            return;
        };
        inspector.clear_owed_completion(None);
        let Some(running) = self.host.session.build_broker.active_gate() else {
            return;
        };
        let is_preview = running
            .diagnostic
            .as_ref()
            .and_then(DiagnosticOperation::kind)
            == Some(BuildRequestKind::PreviewBuild);
        if is_preview {
            return;
        }
        let _ = inspector.cancel(&running.attempt_id);
        let _ = diagnostic_line(format!(
            "mutator_gate_cancelled_on_provider_exit chat={} attempt={}\n",
            self.host.session.workspace.identity, running.attempt_id
        ));
    }

    pub(super) fn show_gate_wait_notice(&mut self, item: String, text: String) {
        if !self
            .core
            .messages
            .iter()
            .any(|m| m.item_id.as_deref() == Some(&item))
        {
            self.core.upsert_system_notice(item, text);
        } else {
            self.core
                .apply_and_record(TranscriptRecord::NoticeUpdate { item, text });
        }
    }

    /// Rerun an interrupted gate (same clean commit, keeping passed job proofs) or focused command
    /// (same HEAD, uncommitted changes allowed because only the person edits a parked worktree)
    /// without waking the agent, preserving its Test Worker Pool slot from the chat; returns
    /// `false` if uncertain, and never reruns other diagnostics.
    fn rerun_interrupted_gate(&mut self) -> Result<bool> {
        let Some(wait) = self.suspension.gate_mut().filter(|wait| wait.rerun) else {
            return Ok(false);
        };
        wait.rerun = false;
        let durable = wait.durable.clone();
        let identity = self.host.session.workspace.identity.clone();
        // Where the interrupted attempt ran: the chat's SeedDesk worktree, or
        // its gate checkout while it has none.
        let request = match &durable.diagnostic {
            None => Ok(crate::AuthenticatedBuildRequest::plain(
                if durable.flake_gate {
                    BuildRequestKind::FlakeGate
                } else {
                    BuildRequestKind::Acceptance
                },
            )),
            Some(diagnostic) => diagnostic.request().and_then(|request| {
                anyhow::ensure!(
                    request.kind == BuildRequestKind::FocusedCommand,
                    "only a focused command is started again without its agent"
                );
                Ok(request)
            }),
        };
        let unchanged = request.and_then(|request| {
            let git = self
                .host
                .session
                .workspace
                .gated_checkout()?
                .context("this chat has no checkout its gate ran in")?
                .chat_git()?;
            let head = git.head()?;
            let clean = durable.diagnostic.is_some()
                || git
                    .stdout(
                        git.tree()
                            .status(&["--porcelain=v1", "-z", "--untracked-files=all"]),
                        "inspect the parked gate's worktree",
                    )?
                    .is_empty();
            Ok((head.trim() == durable.revision_oid && clean).then_some(request))
        });
        let started = match unchanged {
            Ok(Some(request)) => self.host.session.build_broker.start_unattended(request),
            Ok(None) if durable.diagnostic.is_some() => Err(anyhow::anyhow!(
                "the worktree's HEAD is no longer the commit the command started at"
            )),
            Ok(None) => Err(anyhow::anyhow!(
                "the worktree is no longer that clean commit"
            )),
            Err(error) => Err(error),
        };
        let attempt_id = match started {
            Ok(attempt_id) => attempt_id,
            Err(error) => {
                let _ = crate::diagnostic_line(format!(
                    "mutator_gate_rerun_skipped chat={identity} reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                return Ok(false);
            }
        };
        let _ = crate::diagnostic_line(format!(
            "mutator_gate_rerun_started chat={identity} attempt={attempt_id} replaces={}\n",
            durable.attempt_id
        ));
        let wait = self.suspension.gate_mut().unwrap();
        wait.durable = DurableGateWait {
            interrupted_attempt: Some(durable.attempt_id.clone()),
            attempt_id,
            phase: None,
            outcome: None,
            ..durable
        };
        wait.observer.take();
        wait.held_outcome_saved = false;
        let saved = wait.durable.clone();
        // Saved first: a host that goes away from here on leaves its successor
        // the attempt that is really running rather than the one that ended.
        self.revision = self.revision.wrapping_add(1).max(1);
        self.persist_gate_wait(&saved)?;
        self.show_gate_wait_notice(
            format!("gate-wait:{}", saved.id),
            if saved.diagnostic.is_some() {
                DIAGNOSTIC_RERUN_NOTICE
            } else {
                GATE_RERUN_NOTICE
            }
            .to_owned(),
        );
        Ok(true)
    }

    /// Keep an outcome until a frontend reports this chat's merge stage. It is
    /// saved first, so a host that goes away meanwhile leaves its successor
    /// this verdict instead of an attempt that recorded none.
    fn hold_gate_result(&mut self) -> Result<()> {
        let wait = self.suspension.gate_mut().context("no parked gate")?;
        if !wait.held_outcome_saved {
            wait.observer.take();
            let durable = wait.durable.clone();
            self.persist_gate_wait(&durable)?;
            self.suspension.gate_mut().unwrap().held_outcome_saved = true;
        }
        Ok(())
    }

    /// Retire a merged chat's wait without a continuation. The gate itself is
    /// left exactly as it is, and its own lifecycle notices are unaffected;
    /// this one tells the person why the agent stays stopped.
    fn withhold_gate_result(&mut self) -> Result<()> {
        let wait = self.suspension.gate_mut().context("no parked gate")?;
        wait.observer.take();
        let durable = wait.durable.clone();
        let item = format!("gate-wait:{}", durable.id);
        self.retire_suspension(crate::WaitKind::Gate, &durable.id)?;
        self.core
            .upsert_system_notice(item, MERGED_CHAT_NOT_RESUMED.to_owned());
        self.suspension.set_gate(None)?;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    fn finish_gate_wait(&mut self, input: bool) -> Result<()> {
        // Fold any parked-through restart notice into the outcome text before persisting so
        // crash-retry resumes with the exact recorded message.
        let restart_noted = self.restart_notice.is_some();
        let wait = self.suspension.gate_mut().context("no parked gate")?;
        // Joining precedes dispatch, including a user-input wake. There can
        // never be an abandoned observer for the earlier subscription.
        wait.observer.take();
        if restart_noted {
            super::note_the_restart_above(
                &mut wait.durable.outcome,
                wait.durable.diagnostic.as_ref(),
            );
        }
        let durable = wait.durable.clone();
        let store = self.host.session.ownership.store.clone();
        let identity = self.host.session.workspace.identity.clone();
        self.persist_gate_wait(&durable)?;
        if restart_noted {
            self.retire_restart_notice();
        }
        // Reaping closed the gate's client, so point the resumed agent to the broker's retained log
        // (even for restart-truncated attempts) or the worktree log for diagnostics.
        let output = self
            .host
            .session
            .build_broker
            .vm_gateway()
            .gate_inspector
            .as_ref()
            .and_then(|inspector| inspector.completion(&durable.attempt_id))
            .and_then(|completion| completion.output_log)
            .or_else(|| match &durable.diagnostic {
                None => crate::retained_gate_log(
                    &store.shared_state_directory,
                    &identity,
                    &durable.attempt_id,
                ),
                Some(_) => crate::retained_diagnostic_log(
                    &self.host.session.workspace.path,
                    &durable.attempt_id,
                ),
            })
            .map_or_else(String::new, |log| {
                format!("Output (complete, retained): {}\n", log.display())
            });
        let earlier_section = durable
            .earlier_outcome
            .as_ref()
            .map_or_else(String::new, |earlier| {
                let earlier_output = match &earlier.diagnostic_noun {
                    None => crate::retained_gate_log(
                        &store.shared_state_directory,
                        &identity,
                        &earlier.attempt_id,
                    ),
                    Some(_) => crate::retained_diagnostic_log(
                        &self.host.session.workspace.path,
                        &earlier.attempt_id,
                    ),
                }
                .map_or_else(String::new, |log| {
                    format!("Output (complete, retained): {}\n", log.display())
                });
                let commit_line = if earlier.diagnostic_noun.is_some() {
                    format!(
                        "Request commit: {} (dirty inputs may be included)",
                        earlier.revision_oid
                    )
                } else {
                    format!("Commit: {}", earlier.revision_oid)
                };
                format!(
                    "Earlier parked attempt (finished before the parking turn ended):\nAttempt: {}\n{commit_line}\n{earlier_output}{}\n\nTaken-over attempt (still running when that turn ended):\n",
                    earlier.attempt_id, earlier.outcome
                )
            });
        let text = match &durable.diagnostic {
            None => {
                let rerun = durable.interrupted_attempt.as_deref().map_or_else(String::new, |interrupted| {
                    format!("Attempt {interrupted} ended without a verdict, so Mutator started the same gate again on this commit as the attempt above, without waking you.\n")
                });
                let parked_for_you = if durable.implicit {
                    IMPLICIT_WAIT_CONTINUATION
                } else {
                    ""
                };
                format!("Mutator resumed this conversation from its broker-owned gate wait.\n{earlier_section}Attempt: {}\nCommit: {}\n{output}{rerun}{}\n{parked_for_you}Continue the original task. The previous gate client and its watcher were reaped when parking; do not poll their old tool handles or start a duplicate gate. A diagnostic wake does not cancel the gate or accept the revision. Inspect and repair when needed; only the final clean-commit make check can accept the work.",
                    durable.attempt_id, durable.revision_oid, durable.outcome.as_deref().unwrap_or("The person sent new input; the same gate may still be running."))
            }
            Some(diagnostic) => {
                let noun = diagnostic.noun();
                let rerun = durable.interrupted_attempt.as_deref().map_or_else(String::new, |interrupted| {
                    format!("Attempt {interrupted} ended without a result, so Mutator started the same {noun} again as the attempt above, without waking you.\n")
                });
                let parked_for_you = if durable.implicit {
                    format!("Your previous turn ended while this {noun} was still running and nothing was parked on it, so Mutator parked it for you and reaped that turn's provider with its background shell commands and monitors. It never does that while background subagents still work. ")
                } else {
                    String::new()
                };
                format!("Mutator resumed this conversation from its broker-owned wait for your {noun}.\n{earlier_section}Attempt: {}\nRequest commit: {} (dirty inputs may be included)\n{output}{rerun}{}\n{parked_for_you}The client that started it and its watcher were reaped when parking; do not poll their old tool handles, and do not start the same command again while it still runs. It is a diagnostic: it accepts nothing, and only the final clean-commit make check can accept the work.",
                    durable.attempt_id, durable.revision_oid, durable.outcome.as_deref().unwrap_or("The person sent new input; the same command may still be running. inspect_gate shows it, and parking on it again with inspect_gate park true resumes you when it ends."))
            }
        };
        self.queue_trusted_portal_continuation(
            durable.model,
            &format!("{RESUME_ITEM_PREFIX}{}", durable.id),
            &text,
            "gate wait",
        )?;
        if let Some(inspector) = self
            .host
            .session
            .build_broker
            .vm_gateway()
            .gate_inspector
            .as_ref()
        {
            inspector.clear_owed_completion(Some(&durable.attempt_id));
        }
        self.retire_suspension(crate::WaitKind::Gate, &durable.id)?;
        self.core.apply_and_record(TranscriptRecord::NoticeUpdate {
            item: format!("gate-wait:{}", durable.id),
            text: "The agent is resuming after its gate wait.".to_owned(),
        });
        self.suspension.set_gate(None)?;
        if !input {
            let diagnostic = durable.diagnostic.is_some();
            self.note_result_resume(
                if diagnostic {
                    crate::host::wake::WakeCause::DiagnosticResult
                } else {
                    crate::host::wake::WakeCause::GateResult
                },
                if diagnostic { "diagnostic" } else { "gate" },
            );
        }
        self.provider_queue_recovery_needed = true;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    /// Retire the wait early on incoming user/Mutator input, queuing the resume notice ahead of the
    /// message so `wake_suspension_for_input` delivers both in one turn.
    pub fn end_gate_wait_for_input(&mut self, writer: GateWaitWaker) -> Result<()> {
        if let Some(wait) = self.suspension.gate_mut() {
            anyhow::ensure!(
                wait.reaped,
                crate::host::wake::DeliveryDeferral::ProviderParking
            );
            // A result held for the merge stage is still the exact thing to
            // report; the message only takes its wait's place.
            let continues = match &wait.durable.diagnostic {
                Some(diagnostic) => format!(
                    "Your {} continues under the broker; inspect it before deciding the next action, and park on it again with inspect_gate and park true once nothing else is left to do.",
                    diagnostic.noun()
                ),
                None => "The exact gate continues under the broker; inspect it before deciding the next action.".to_owned(),
            };
            wait.durable
                .outcome
                .get_or_insert_with(|| format!("{} {continues}", writer.woke()));
            self.finish_gate_wait(true)?;
        }
        Ok(())
    }

    pub fn abandon_gate_wait(&mut self) -> Result<()> {
        let inspector = self
            .host
            .session
            .build_broker
            .vm_gateway()
            .gate_inspector
            .clone();
        let durable = self
            .suspension
            .gate()
            .map(|wait| wait.durable.clone())
            .or_else(|| {
                self.suspension
                    .pending_gate()
                    .map(|pending| pending.durable.clone())
            });
        let mut cancelled_attempt = None;
        if let Some(durable) = durable {
            let inspector = inspector
                .as_ref()
                .context("gate cancellation is unavailable")?;
            let reply = inspector.cancel(&durable.attempt_id);
            anyhow::ensure!(
                matches!(
                    reply.outcome,
                    VmPortalOutcome::Ok | VmPortalOutcome::Refused
                ),
                "The parked gate could not be cancelled; its subscription is still retained."
            );
            cancelled_attempt = Some(durable.attempt_id.clone());
            self.clear_parked_turn();
            self.retire_suspension(crate::WaitKind::Gate, &durable.id)?;
            self.suspension.set_gate(None)?;
            if let Some(pending) = self.suspension.take_pending_gate() {
                if let Some(request) = pending.request {
                    let _ = request.reply.try_send(VmPortalReply::new(
                        VmPortalOutcome::Refused,
                        "The person stopped this chat.".to_owned(),
                        json!({"attempt_id": durable.attempt_id}),
                    ));
                }
            }
        }
        // Unparked broker attempts outlive their shell client, so Stop must explicitly cancel
        // active non-preview attempts and clear owed completions rather than relying on the reaped
        // provider's socket closing.
        if let Some(inspector) = inspector.as_ref() {
            inspector.clear_owed_completion(None);
            if let Some(running) = self.host.session.build_broker.active_gate() {
                let is_preview = running
                    .diagnostic
                    .as_ref()
                    .and_then(DiagnosticOperation::kind)
                    == Some(BuildRequestKind::PreviewBuild);
                if !is_preview && cancelled_attempt.as_deref() != Some(running.attempt_id.as_str())
                {
                    let reply = inspector.cancel(&running.attempt_id);
                    anyhow::ensure!(
                        matches!(
                            reply.outcome,
                            VmPortalOutcome::Ok | VmPortalOutcome::Refused
                        ),
                        "The running gate could not be cancelled."
                    );
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::runtime::test_support::{
        answer_ipc_command, begin_active_build, claude_client_mut, gate_inspector,
        reap_portal_requester, step_until, test_agent_runner, test_claude_client,
        test_durable_gate_wait, test_runtime_default, write_executable_script,
        write_runner_session, HostTestRig, ReapedChild, TEST_REQUEST_ID,
    };
    use crate::tests_prelude::*;
    use crate::*;
    use std::{process::Command, sync::atomic::Ordering, time::Duration};

    fn test_gate_wait(durable: DurableGateWait) -> GateWait {
        GateWait {
            durable,
            finish_by: None,
            observer: None,
            reaped: true,
            recovered: false,
            held_outcome_saved: false,
            rerun: false,
            takeover_persisted: true,
        }
    }

    fn test_gate_completion(
        attempt_id: &str,
        revision_oid: &str,
        succeeded: bool,
    ) -> crate::gate::parking::GateCompletion {
        crate::gate::parking::GateCompletion {
            flake_gate: false,
            attempt_id: attempt_id.to_owned(),
            revision_oid: Some(revision_oid.to_owned()),
            succeeded,
            host_unusable: false,
            elapsed_seconds: 42,
            output_tail: String::new(),
            source_attribution: None,
            preparation_refusal: None,
            canonical_collision: None,
            canonical_collision_source: None,
            canonical_merge: None,
            diagnostic: None,
            exit_code: None,
            offer: None,
            output_log: None,
        }
    }

    #[track_caller]
    fn poll_until_tool_done(
        runtime: &mut ChatHostRuntime,
        tool: std::thread::JoinHandle<VmPortalReply>,
        deadline: std::time::Instant,
    ) -> VmPortalReply {
        assert!(
            step_until(runtime, deadline, ChatHostRuntime::poll_gate_wait, |_| {
                tool.is_finished()
            }),
            "the park was not answered: {:?}",
            runtime.core.status
        );
        tool.join().unwrap()
    }

    #[track_caller]
    fn poll_until_gate_cleared(
        runtime: &mut ChatHostRuntime,
        deadline: std::time::Instant,
        context: &str,
    ) {
        assert!(
            step_until(
                runtime,
                deadline,
                ChatHostRuntime::poll_gate_wait,
                |runtime| runtime.suspension.gate().is_none()
            ),
            "{context}: {:?}",
            runtime.core.status
        );
    }

    #[track_caller]
    fn begin_running_authoritative_gate(
        runtime: &ChatHostRuntime,
        revision: &str,
    ) -> ActiveBrokerBuild {
        let active = begin_active_build(runtime);
        active
            .bind_preview(seeddesk_core::repository_apps::PreviewScope::Bundle)
            .unwrap();
        active.note_phase("running", Some(revision));
        active.note_process(
            std::process::id(),
            seeddesk_core::application_performance_protocol::ApplicationProcessRole::AuthoritativeGate,
        );
        active
    }

    #[track_caller]
    fn install_recovered_gate(
        runtime: &mut ChatHostRuntime,
        store: &ChatStore,
        identity: &str,
        durable: &DurableGateWait,
    ) {
        store.write_gate_wait(identity, durable).unwrap();
        runtime
            .suspension
            .set_gate(Some(GateWait::recovered(
                store.read_gate_wait(identity).unwrap().unwrap(),
            )))
            .unwrap();
    }

    #[test]
    fn parking_user_input_resumes_a_provider_without_restarting_or_cancelling_the_gate() {
        wake_a_parked_gate_with(
            1885,
            ChatHostWireCommand::Submit {
                text: "While that gate runs, explain the change.".to_owned(),
                agent: None,
            },
            "The person sent new input.",
            "=== The user now writes ===\nWhile that gate runs, explain the change.",
        );
    }

    #[test]
    fn a_mutator_instruction_wakes_a_parked_gate_as_one_turn_that_names_its_writer() {
        wake_a_parked_gate_with(
            1887,
            ChatHostWireCommand::Instruction {
                text: "Resolve the conflicts the merge left.".to_owned(),
            },
            "The Mutator wrote to you.",
            "=== The Mutator now writes ===\nResolve the conflicts the merge left.",
        );
    }

    #[track_caller]
    fn wake_a_parked_gate_with(
        chat_id: u64,
        command: ChatHostWireCommand,
        writer: &str,
        words: &str,
    ) {
        let mut rig = HostTestRig::single(chat_id);
        rig.runtime.executables.claude = write_executable_script(
            rig.worktree(),
            "fake-provider.sh",
            "#!/bin/sh\nexec /bin/cat\n",
        );
        let active = rig.begin_active_build();
        let durable = test_durable_gate_wait(&active.attempt_id);
        rig.store.write_gate_wait(&rig.identity, &durable).unwrap();
        rig.runtime
            .suspension
            .set_gate(Some(test_gate_wait(durable)))
            .unwrap();
        let response = rig.answer_default(command);
        assert!(response.ok, "{response:?}");
        assert!(rig.runtime.host.session.runner.is_some());
        assert!(rig.runtime.suspension.gate().is_none());
        // One outbox entry, so one message and one turn: the resume first,
        // then what woke the agent. Two entries would open the turn on the
        // resume alone and hand the words over only once it was under way.
        let queued = rig.queued();
        assert_eq!(queued.len(), 1, "{queued:?}");
        let pending = &rig.runtime.host.session.runner.as_ref().unwrap().pending;
        assert_eq!(pending.len(), 1, "{pending:?}");
        let given = pending[0].text();
        let resume = given
            .find("Mutator resumed this conversation from its broker-owned gate wait.")
            .expect("the agent is given the resume");
        let woke = given.find(writer).expect("the resume names who wrote");
        let message = given.find(words).expect("the agent is given the message");
        assert!(resume < woke && woke < message, "{given}");
        assert!(given.ends_with(words), "{given}");
        assert_eq!(active.cancellation.load(Ordering::Acquire), 0);
        assert_eq!(
            rig.runtime
                .host
                .session
                .build_broker
                .active_gate()
                .unwrap()
                .attempt_id,
            active.attempt_id
        );
        reap_portal_requester(&mut rig.runtime);
    }

    #[test]
    fn parking_repeated_real_sleeping_process_evidence_resumes_with_bounded_context() {
        let mut rig = HostTestRig::single(1886);
        let mut child = ReapedChild::sleep_infinity();
        let active = rig.begin_active_build();
        active.note_phase("running", Some(&"d".repeat(40)));
        active.note_process(
            child.0.id(),
            seeddesk_core::application_performance_protocol::ApplicationProcessRole::AuthoritativeGate,
        );
        let observer = GateWaitObserver::start_with_interval(
            rig.gate_inspector(),
            active.attempt_id.clone(),
            Duration::from_millis(20),
        )
        .unwrap();
        let durable = test_durable_gate_wait(&active.attempt_id);
        rig.runtime
            .suspension
            .set_gate(Some(GateWait {
                observer: Some(observer),
                ..test_gate_wait(durable)
            }))
            .unwrap();
        rig.runtime.merge_indicator_observed = true;
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        let _ = step_until(
            &mut rig.runtime,
            deadline,
            ChatHostRuntime::poll_gate_wait,
            |runtime| runtime.suspension.gate().is_none(),
        );
        let still_alive = child.0.try_wait().unwrap().is_none();
        let _ = child.0.kill();
        child.0.wait().unwrap();
        assert!(still_alive, "a diagnostic wake must not kill the helper");
        assert!(
            rig.runtime.suspension.gate().is_none(),
            "the repeated wait did not wake the provider"
        );
        assert_eq!(active.cancellation.load(Ordering::Acquire), 0);
        let queued = serde_json::to_string(&rig.queued()).unwrap();
        assert!(queued.contains("same sleeping work processes"), "{queued}");
        assert!(queued.contains(&active.attempt_id));
        assert!(queued.len() < 4096);
    }

    /// The park is answered while the turn that asked still runs, and the
    /// provider is reaped only once that turn is over, so the agent ends it
    /// with what it has to say rather than having the call be its last act.
    #[test]
    fn rejected_adoption_retains_unacknowledged_park_until_cleanup_is_fenced() {
        let (mut rig, clock) = HostTestRig::single_clocked(1899);
        let inspector = rig.gate_inspector();
        let durable = crate::store::test_saved_gate_wait();
        rig.runtime
            .suspension
            .set_pending_gate(PendingGatePark {
                durable: durable.clone(),
                request: None,
                refusal: None,
            })
            .unwrap();
        // No matching broker attempt can adopt this request. Cleanup itself
        // commits the unlink, then fails its final durability fence.
        rig.store.fail_next_gate_wait_clear_for_test(&rig.identity);
        assert!(rig.runtime.advance_gate_admission(&inspector).is_err());
        assert!(rig.runtime.suspension.gate().is_none());
        let pending = rig.runtime.suspension.pending_gate().unwrap();
        assert_eq!(pending.durable, durable);
        assert!(pending.refusal.is_some());
        assert!(rig.runtime.provider_parked());
        assert!(rig.store.read_gate_wait(&rig.identity).unwrap().is_none());
        assert!(rig.queued().is_empty());
        clock.advance(Duration::from_secs(1));
        rig.runtime.advance_gate_admission(&inspector).unwrap();
        assert!(!rig.runtime.provider_parked());
        assert!(rig.runtime.suspension.pending_gate().is_none());
        assert!(rig.store.read_gate_wait(&rig.identity).unwrap().is_none());
        assert!(rig.queued().is_empty());
    }

    #[test]
    fn parking_answers_at_once_and_reaps_the_provider_once_its_turn_is_over() {
        let mut rig = HostTestRig::single(1882);
        rig.install_claude_runner(9);
        rig.runtime.core.status = ChatStatus::Streaming;
        rig.runtime.merge_indicator_observed = true;
        rig.write_runner_session();
        let active = begin_running_authoritative_gate(&rig.runtime, &"b".repeat(40));
        let caller = rig.gate_inspector();
        let attempt = active.attempt_id.clone();
        let tool = std::thread::spawn(move || caller.park(&attempt));
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        let answer = poll_until_tool_done(&mut rig.runtime, tool, deadline);
        assert_eq!(answer.outcome, VmPortalOutcome::Ok, "{answer:?}");
        assert_eq!(answer.data["parked"], true, "{answer:?}");
        assert!(
            answer.summary.contains("then end your turn"),
            "{}",
            answer.summary
        );
        assert!(active.broker_owns_wait());
        assert!(rig.store.read_gate_wait(&rig.identity).unwrap().is_some());
        for _ in 0..16 {
            rig.runtime.poll_gate_wait();
        }
        assert!(rig
            .runtime
            .suspension
            .gate()
            .is_some_and(|wait| !wait.reaped));
        assert!(rig.runtime.host.session.runner.is_some());

        rig.runtime.core.status = ChatStatus::Ready;
        assert!(
            step_until(
                &mut rig.runtime,
                deadline,
                ChatHostRuntime::poll_gate_wait,
                |runtime| runtime.suspension.gate().is_some_and(|wait| wait.reaped)
            ),
            "provider did not park: {:?}",
            rig.runtime.core.status
        );
        assert!(
            rig.runtime.host.session.runner.is_none(),
            "the actual cat provider must be reaped"
        );
        // Each tick also tries the ordinary automatic recovery path. A healthy
        // wait must suppress it even if a stale recovery flag is present.
        rig.runtime.provider_queue_recovery_needed = true;
        for _ in 0..480 {
            rig.runtime.poll_gate_wait();
            assert!(!rig.runtime.recover_pending_provider_if_due());
            assert!(rig.runtime.host.session.runner.is_none());
            assert!(rig.queued().is_empty());
        }
        assert_eq!(active.cancellation.load(Ordering::Acquire), 0);
        active.note_succeeded();
        drop(active);
        // Force the next scheduled observation without a wall-clock sleep.
        rig.runtime.suspension.gate_mut().unwrap().observer.take();
        poll_until_gate_cleared(&mut rig.runtime, deadline, "gate wait did not clear");
        let queued = rig.queued();
        assert_eq!(queued.len(), 1);
        let rendered = serde_json::to_string(&queued).unwrap();
        assert!(
            rendered.contains("Authoritative result: passed"),
            "{rendered}"
        );
        assert!(rendered.contains(&"b".repeat(40)));
        assert!(rig.store.read_gate_wait(&rig.identity).unwrap().is_none());
        rig.runtime.poll_gate_wait();
        assert_eq!(rig.queued().len(), 1);
    }

    #[test]
    fn parking_charges_unreported_usage_and_the_spend_store_retains_it() {
        let (temporary, mut host, chat) = test_hosted_single_chat(1888);
        let identity = host.session.workspace.identity.clone();
        let agent_identity = AgentIdentity::of_chat(chat.agent, &identity)
            .unwrap()
            .unwrap();
        // Stream one Opus 5 call (2,000 input, 40,000 output, 1M cache reads, 100k 1h cache writes)
        // and hang before the result frame so parking's turn timeout cuts it short before normal
        // cost reporting.
        let call = claude_call(
            "msg_parked",
            claude_usage(2_000, 40_000, 1_000_000, 0, 100_000),
        )
        .to_string();
        let turn_usd = 0.01 + 1.00 + 0.50 + 1.00;
        let thought = "The gate is running; parking preserves this whole thought.";
        let answer = "The checks are running. I will return with the result.";
        let event = |event: Value| json!({"type": "stream_event", "event": event});
        let mut frames = vec![event(
            json!({"type": "message_start", "message": {"id": "buffered"}}),
        )];
        frames.push(event(json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "thinking", "thinking": ""}})));
        // More frames than the reader channel can hold: the park request
        // arrives independently while the queue and pipe still own output.
        for word in thought.split_inclusive(' ') {
            frames.push(event(json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "thinking_delta", "thinking": word}})));
        }
        frames.push(event(json!({"type": "content_block_start", "index": 1,
            "content_block": {"type": "text", "text": ""}})));
        frames.push(event(json!({"type": "content_block_delta", "index": 1,
            "delta": {"type": "text_delta", "text": answer}})));
        frames.push(
            json!({"type": "assistant", "message": {"id": "buffered", "content": [
                {"type": "thinking", "thinking": thought}, {"type": "text", "text": answer}
            ]}}),
        );
        frames.push(serde_json::from_str(&call).unwrap());
        assert!(frames.len() > crate::agents::MAX_QUEUED_AGENT_EVENTS);
        let output = frames
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        // All output fits even a single minimum-sized Linux pipe buffer, so
        // the child can publish its marker without the host draining it.
        assert!(output.len() < 4096);
        let written = temporary.path().join("provider-output-written");
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "printf '%s\\n' \"$1\"; printf '{'; : > \"$2\"; exec /bin/cat",
                "fake-claude",
                &output,
            ])
            .arg(&written);
        let process = AgentProcess::start(command, Backend::Claude).unwrap();
        let client = AgentClient::Claude(ClaudeClient {
            stream: ClaudeStream::for_process(agent_identity.model, false),
            ..test_claude_client(&agent_identity, process)
        });
        host.session.runner = Some(AgentRunner {
            turn_epoch: 9,
            ..test_agent_runner(agent_identity, client)
        });
        let mut runtime = test_runtime_default(host, chat);
        runtime.core.status = ChatStatus::Streaming;
        runtime.merge_indicator_observed = true;
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        assert!(
            seeddesk_wait::Changes::of(written.parent().unwrap())
                .unwrap()
                .wait_until(
                    &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                    || written.exists()
                )
                .unwrap(),
            "the provider did not flush its output"
        );
        // Only the start of the thought reaches the UI before parking. The
        // remainder, answer, and usage all still belong to the output reader.
        runtime
            .host
            .session
            .poll_agent(
                &mut runtime.core,
                &mut AgentPollBudget {
                    remaining: 3,
                    deadline,
                },
                false,
            )
            .unwrap();
        assert!(!runtime
            .core
            .messages
            .iter()
            .any(|message| message.text == thought));
        assert!(
            !runtime.core.spend.recorded(),
            "a running turn is charged when it reports or ends, not before"
        );

        let store = runtime.host.session.ownership.store.clone();
        write_runner_session(&runtime);
        let active = begin_running_authoritative_gate(&runtime, &"c".repeat(40));
        let caller = gate_inspector(&runtime);
        let attempt = active.attempt_id.clone();
        let tool = std::thread::spawn(move || caller.park(&attempt));
        let revision_before_park = runtime.revision;
        assert!(
            step_until(
                &mut runtime,
                deadline,
                ChatHostRuntime::poll_gate_wait,
                |_| { tool.is_finished() }
            ),
            "the park was not answered: {:?}",
            runtime.core.status
        );
        assert!(runtime.host.session.runner.is_some());
        runtime.suspension.gate_mut().unwrap().finish_by =
            Some(crate::host::runtime::PARKED_TURN.now());
        assert!(
            step_until(
                &mut runtime,
                deadline,
                ChatHostRuntime::poll_gate_wait,
                |runtime| runtime.suspension.gate().is_some_and(|wait| wait.reaped)
            ),
            "provider did not park: {:?}",
            runtime.core.status
        );
        assert_eq!(tool.join().unwrap().outcome, VmPortalOutcome::Ok);
        assert!(
            runtime.host.session.runner.is_none(),
            "the parked provider must be reaped"
        );
        for text in [thought, answer] {
            assert_eq!(
                runtime
                    .core
                    .messages
                    .iter()
                    .filter(|message| message.text == text)
                    .count(),
                1,
                "parking must retain the complete output once: {text}"
            );
        }
        let saved = open_chat_log(&store.log_path(&identity)).unwrap().unwrap();
        for text in [thought, answer] {
            assert_eq!(
                saved
                    .messages
                    .iter()
                    .filter(|message| message.text == text)
                    .count(),
                1,
                "the complete output must survive reopening the transcript: {text}"
            );
        }
        assert!(
            !runtime
                .core
                .messages
                .iter()
                .any(|message| message.text.contains("read Claude stream")),
            "a partial frame cut by parking is not a provider failure"
        );
        assert!(
            (runtime.core.spend.claude_usd - turn_usd).abs() < 1e-9,
            "the turn parking cut short is charged what it streamed: {:?}",
            runtime.core.spend
        );

        // Exercise the host-owned spend-store writer with the parked turn's
        // figure. This test does not drive workspace observation. The window
        // only reads; its merged figure never contributes fresh charges.
        assert_ne!(runtime.revision, revision_before_park);
        let snapshot = runtime.snapshot(None);
        assert_eq!(snapshot.spend, runtime.core.spend);
        let persisted = store
            .reconcile_chat_spend_with_provider_baselines(
                &identity,
                &runtime.core.spend,
                &runtime.core.spend_persisted,
                &runtime.core.spend_availability,
                &runtime.core.spend_provider_baselines,
            )
            .unwrap();
        assert_eq!(persisted.spend, runtime.core.spend);
        let cost_bytes = std::fs::read(store.spend_path(&identity)).unwrap();
        let mut frontend_spend = store.read_chat_spend(&identity).loaded_or_missing();
        frontend_spend.absorb(&snapshot.spend);
        let observed = super::super::workspace::inspect_chat_sidecar(
            &store,
            ChatSidecarQuery {
                identity: identity.clone(),
                revision: 1,
                transcript_publication_pending: false,
                workspace_path: runtime.host.session.workspace.path.clone(),
                workspace_present: true,
                worktrees_on_demand: false,
                owner_socket: None,
                custom_name: None,
                archived: false,
                deleting: false,
                excuse: None,
                high_priority: false,
                side_queue: false,
                auto_merge: false,
                keep_worktree: false,
                done: None,
                coordinator: None,
                keep_going: crate::KeepGoingSetting::default(),
                path_access: crate::ChatPathAccess::default(),
                child: None,
                subtree_collapsed: false,
                merged: None,
                order: None,
                group: None,
                spend_persisted: store.read_chat_spend(&identity).loaded_or_missing(),
                spend_availability: crate::SpendAvailability::Readable,
                spend: frontend_spend,
                fleet: PreparedFleet::default(),
                start_accounts: crate::StartAccounts::default(),
                pending_diagnostic: None,
                pending_prepared_chat: None,
            },
        );
        assert_eq!(observed.spend, runtime.core.spend);
        assert_eq!(
            std::fs::read(store.spend_path(&identity)).unwrap(),
            cost_bytes
        );
        assert!(
            (store
                .read_chat_spend(&identity)
                .loaded_or_missing()
                .claude_usd
                - turn_usd)
                .abs()
                < 1e-9,
            "the chat's spend sidecar records the parked turn: {:?}",
            store.read_chat_spend(&identity).loaded_or_missing()
        );

        active.note_succeeded();
        drop(active);
        runtime.suspension.gate_mut().unwrap().observer.take();
        poll_until_gate_cleared(&mut runtime, deadline, "gate wait did not clear");
        assert!(
            (runtime.core.spend.claude_usd - turn_usd).abs() < 1e-9,
            "resuming after the wait charges nothing twice"
        );
    }

    #[test]
    fn parking_recovery_preserves_one_exact_bounded_continuation() {
        let mut rig = HostTestRig::single(1883);
        let durable = test_durable_gate_wait("c".repeat(32));
        rig.runtime.merge_indicator_observed = true;
        install_recovered_gate(&mut rig.runtime, &rig.store, &rig.identity, &durable);
        rig.runtime.poll_gate_wait();
        assert!(rig.runtime.suspension.gate().is_none());
        let queued = rig.queued();
        let text = serde_json::to_string(&queued).unwrap();
        assert_eq!(queued.len(), 1);
        assert!(text.contains(RERUN_REQUIRED));
        assert!(text.contains(&durable.attempt_id));
        assert!(text.len() < 4096);
        // A crash after queue publication but before sidecar retirement retries
        // the same stable item and cannot deliver a second continuation.
        rig.runtime
            .suspension
            .set_gate(Some(GateWait::recovered(durable)))
            .unwrap();
        rig.runtime.poll_gate_wait();
        assert!(rig.runtime.suspension.gate().is_none());
        assert_eq!(rig.queued().len(), 1);
    }

    /// Diagnostic arguments (like a job selector cohort) that nearly fill a 4 KiB small sidecar
    /// must still allow writing the outcome and resuming the agent.
    #[test]
    fn parking_recovery_resumes_a_diagnostic_whose_arguments_fill_a_small_sidecar() {
        let mut rig = HostTestRig::single(1897);
        let parked_on = |jobs: &[String]| DurableGateWait {
            diagnostic: Some(DiagnosticOperation {
                inputs: None,
                operation: "fresh_install".to_owned(),
                vm_case: None,
                vm_selection: None,
                command: None,
                fresh_install: Some(
                    crate::gate::fresh_install::FreshInstallArguments::parse(vec![
                        "develop".to_owned(),
                        "--distribution".to_owned(),
                        "arch".to_owned(),
                        format!("--diagnostic-job={}", jobs.join(",")),
                    ])
                    .unwrap(),
                ),
            }),
            ..test_durable_gate_wait("c".repeat(32))
        };
        let size = |wait: &DurableGateWait| serde_json::to_vec(wait).unwrap().len() as u64;
        let mut jobs = Vec::new();
        while size(&parked_on(&jobs)) < crate::MAX_CHAT_SIDECAR_BYTES - 64 {
            jobs.push(format!("tests-fixture-cohort-{:03}", jobs.len()));
        }
        let durable = parked_on(&jobs);
        let mut ended = durable.clone();
        ended.outcome = Some(
            RecoveredGateOutcome::Fenced {
                phase: durable.phase.clone(),
            }
            .text(&durable),
        );
        assert!(size(&durable) < crate::MAX_CHAT_SIDECAR_BYTES);
        assert!(size(&ended) > crate::MAX_CHAT_SIDECAR_BYTES);
        rig.runtime.merge_indicator_observed = true;
        install_recovered_gate(&mut rig.runtime, &rig.store, &rig.identity, &durable);
        rig.runtime.poll_gate_wait();
        assert!(
            rig.runtime.suspension.gate().is_none(),
            "{:?}",
            rig.runtime.core.status
        );
        assert!(rig.store.read_gate_wait(&rig.identity).unwrap().is_none());
        let queued = rig.queued();
        assert_eq!(queued.len(), 1);
        let text = serde_json::to_string(&queued).unwrap();
        assert!(text.contains("fresh-install diagnostic"), "{text}");
        assert!(text.contains(&durable.attempt_id), "{text}");
    }

    #[test]
    fn mixed_gate_cleanup_failure_retries_the_saved_handover_and_dispatches_once() {
        let (mut rig, _clock) = HostTestRig::mixed_clocked(1889);
        let durable = DurableGateWait {
            outcome: Some("Authoritative result: passed".to_owned()),
            ..test_durable_gate_wait("c".repeat(32))
        };
        rig.runtime.merge_indicator_observed = true;
        rig.store.write_gate_wait(&rig.identity, &durable).unwrap();
        rig.runtime
            .suspension
            .set_gate(Some(GateWait::recovered(durable.clone())))
            .unwrap();
        rig.store.fail_next_gate_wait_clear_for_test(&rig.identity);
        rig.runtime.poll_gate_wait();
        assert!(rig.runtime.suspension.gate().is_some());
        assert!(matches!(&rig.runtime.core.status, ChatStatus::Failed(error)
            if error.contains("injected parked-gate cleanup durability failure")));
        let queued = rig.queued();
        let [QueuedMessageRecord::Handover {
            item,
            text,
            model,
            fed,
            ..
        }] = queued.as_slice()
        else {
            panic!("one durable mixed continuation: {queued:?}");
        };
        let (item, text, model, fed) = (item.clone(), text.clone(), *model, *fed);
        let log = open_chat_log(&rig.store.log_path(&rig.identity))
            .unwrap()
            .unwrap();
        assert!(
            fed < log.transcript_messages_total,
            "the real poll error extends the transcript"
        );
        assert_eq!(
            rig.runtime.core.transcript_messages_total,
            log.transcript_messages_total
        );
        let continuation_item = format!("gate-wait-resume:{}", durable.id);
        assert_eq!(
            log.messages
                .iter()
                .filter(|message| message.item_id.as_deref() == Some(continuation_item.as_str()))
                .count(),
            1
        );
        let continuation = &log
            .messages
            .iter()
            .find(|message| message.item_id.as_deref() == Some(continuation_item.as_str()))
            .unwrap()
            .text;

        // A replacement host sees a retained record, while the old host's
        // process-local cleanup receipt is gone. The saved feed remains exact.
        rig.store.write_gate_wait(&rig.identity, &durable).unwrap();
        rig.runtime.suspension =
            super::super::suspension::SuspensionController::recover(&rig.store, &rig.identity);
        rig.runtime.poll_gate_wait();
        assert!(
            rig.runtime.suspension.gate().is_none(),
            "{:?}",
            rig.runtime.core.status
        );
        assert!(rig.store.read_gate_wait(&rig.identity).unwrap().is_none());
        assert_eq!(rig.queued(), queued);
        assert_eq!(
            chat_host_queue_recovery(
                &rig.store,
                &rig.identity,
                ChatAgent::Mixed,
                log.transcript_messages_total
            )
            .unwrap(),
            ChatHostQueueRecovery::Mixed(model)
        );

        let executable = rig.worktree().join("parked-provider");
        seeddesk_test_seal::descriptors::write_executable(
            &executable,
            b"#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
        )
        .unwrap();
        rig.runtime.executables.claude = executable;
        assert!(rig.runtime.recover_pending_provider_if_due());
        let runner = rig
            .runtime
            .host
            .session
            .runner
            .as_mut()
            .expect("recovery starts the saved model");
        assert_eq!(runner.identity.model, model);
        assert_eq!(runner.pending.len(), 1);
        assert!(
            matches!(runner.pending.front(), Some(PendingMessage::Handover {
            item: saved_item, text: saved_text, fed: saved_fed, ..
        }) if saved_item == &item && saved_text == &text && *saved_fed == fed)
        );
        let AgentClient::Claude(client) = &mut runner.client else {
            panic!("the saved continuation runs on Claude");
        };
        client.ready = true;
        rig.runtime.core.status = ChatStatus::Ready;
        assert!(rig
            .runtime
            .host
            .session
            .dispatch_waiting_message(&mut rig.runtime.core)
            .unwrap());
        assert!(rig
            .runtime
            .host
            .session
            .runner
            .as_ref()
            .unwrap()
            .delivery_in_flight
            .is_some());
        assert!(!rig
            .runtime
            .host
            .session
            .dispatch_waiting_message(&mut rig.runtime.core)
            .unwrap());
        let dispatched = rig.queued();
        assert!(
            matches!(dispatched.as_slice(), [QueuedMessageRecord::Handover {
            fed: saved_fed, dispatch_unknown: ProviderDispatchState::Unknown, ..
        }] if *saved_fed == fed)
        );
        // Retrying the continuation never turns uncertain delivery back into
        // permission to submit it again.
        rig.runtime
            .queue_trusted_portal_continuation(model, &continuation_item, continuation, "gate wait")
            .unwrap();
        assert_eq!(rig.queued(), dispatched);
        assert!(!rig
            .runtime
            .host
            .session
            .dispatch_waiting_message(&mut rig.runtime.core)
            .unwrap());
    }

    #[test]
    fn mixed_continuation_retry_preserves_its_identity_prompt_model_and_feed_guards() {
        let mut rig = HostTestRig::mixed(1890);
        let item = "gate-wait-resume:stable";
        let model = AgentModel::ClaudeOpus;
        let text = "Continue the original task.";
        rig.runtime
            .queue_trusted_portal_continuation(model, item, text, "gate wait")
            .unwrap();
        let queued = rig.queued();
        rig.runtime
            .core
            .fail("cleanup failed after publishing the handover");
        rig.runtime
            .queue_trusted_portal_continuation(model, item, text, "gate wait")
            .unwrap();
        assert_eq!(rig.queued(), queued);
        // Another of the Mutator's messages in the very same words is one
        // the queued handover already gives its model.
        rig.runtime
            .queue_trusted_portal_continuation(
                model,
                "gate-wait-resume:different",
                text,
                "gate wait",
            )
            .unwrap();
        assert_eq!(rig.queued(), queued);
        for (changed_model, changed_item, changed_text) in [
            (AgentModel::CodexSol, item, text),
            (model, item, "A different continuation."),
        ] {
            assert!(rig
                .runtime
                .queue_trusted_portal_continuation(
                    changed_model,
                    changed_item,
                    changed_text,
                    "gate wait"
                )
                .is_err());
            assert_eq!(rig.queued(), queued);
        }
        let mut future = queued.clone();
        let QueuedMessageRecord::Handover { fed, .. } = &mut future[0] else {
            unreachable!()
        };
        *fed = rig.runtime.core.transcript_messages_total + 1;
        rig.store.write_chat_queued(&rig.identity, &future).unwrap();
        assert!(rig
            .runtime
            .queue_trusted_portal_continuation(model, item, text, "gate wait")
            .is_err());
        assert_eq!(rig.queued(), future);
        rig.store.write_chat_queued(&rig.identity, &queued).unwrap();
        let QueuedMessageRecord::Handover {
            item: handover,
            fed,
            ..
        } = &queued[0]
        else {
            unreachable!()
        };
        rig.runtime
            .host
            .session
            .note_fed(model, *fed, handover)
            .unwrap();
        rig.store.write_chat_queued(&rig.identity, &[]).unwrap();
        rig.runtime
            .queue_trusted_portal_continuation(model, item, text, "gate wait")
            .unwrap();
        assert!(
            rig.queued().is_empty(),
            "committed delivery is never requeued"
        );
    }

    /// Reaping and restart leave the broker's retained log as the resumed agent's only copy of gate
    /// output, so recovery must name it regardless of other evidence.
    #[test]
    fn parking_recovery_names_the_attempts_retained_output() {
        let mut retained = None;
        let text = recovered_continuation(1933, Some("running"), |runtime, revision| {
            let shared = runtime
                .host
                .session
                .ownership
                .store
                .shared_state_directory
                .clone();
            let chat = runtime.host.session.workspace.identity.clone();
            let log = crate::GateOutputLog::create(
                &shared,
                &crate::GateLogHeader {
                    flake_gate: false,
                    chat: &chat,
                    attempt: &"c".repeat(32),
                    commit: revision,
                    expected_repositories: &[],
                    preview: Some(&seeddesk_core::repository_apps::PreviewScope::Bundle),
                    worktree: Path::new("/worktrees/chat"),
                    started_unix_ms: 1,
                },
                None,
            )
            .unwrap();
            log.append(crate::GateLogStream::Stdout, b"why the gate stopped\n");
            retained = Some(log.agent_path().display().to_string());
        });
        let retained = retained.unwrap();
        assert!(
            text.contains(&format!("Output (complete, retained): {retained}")),
            "{text}"
        );
        assert!(text.contains(RERUN_REQUIRED), "{text}");
        let without = recovered_continuation(1934, Some("running"), |_, _| {});
        assert!(
            !without.contains("Output (complete, retained)"),
            "{without}"
        );
    }

    /// A chat host taking up a parked Flake Gate whose attempt ended without
    /// a verdict, in a worktree whose clean HEAD is the gated commit. The
    /// fixture gate runs until the test writes to its FIFO `target/rerun-release`.
    #[track_caller]
    fn recovered_unfinished_flake_gate(
        chat_id: u64,
    ) -> (TempDir, ChatHostRuntime, DurableGateWait) {
        let mut rig = HostTestRig::single(chat_id);
        let worktree = rig.worktree().to_path_buf();
        write_executable_script(
            &worktree,
            "fake-flake-gate.sh",
            "#!/bin/sh\nset -eu\nmkdir -p target\nmkfifo target/rerun-release\necho rerun-gate-ready\ncat target/rerun-release >/dev/null\necho rerun-fixture-completed\n",
        );
        seeddesk_atomic_file::write(
            worktree.join("Makefile"),
            "flake-gate:\n\t./fake-flake-gate.sh\n",
        )
        .unwrap();
        run_git(&worktree, &["add", "Makefile", "fake-flake-gate.sh"]);
        run_git(&worktree, &["commit", "-q", "-m", "rerun fixture"]);
        let revision = test_git_stdout(&worktree, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_owned();
        rig.runtime.merge_indicator_observed = true;
        let durable = DurableGateWait {
            flake_gate: true,
            revision_oid: revision,
            ..test_durable_gate_wait("c".repeat(32))
        };
        install_recovered_gate(&mut rig.runtime, &rig.store, &rig.identity, &durable);
        (rig.temporary, rig.runtime, durable)
    }

    /// A restart-interrupted gate on the same clean commit must rerun automatically while keeping
    /// the agent parked, instead of waking the agent just to re-run it.
    #[test]
    fn parking_recovery_reruns_an_unfinished_gate_without_waking_the_agent() {
        let (_temporary, mut runtime, interrupted) = recovered_unfinished_flake_gate(1895);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        runtime.poll_gate_wait();
        let wait = runtime
            .suspension
            .gate()
            .expect("the rerun keeps the agent parked");
        let attempt = wait.durable.attempt_id.clone();
        assert_ne!(attempt, interrupted.attempt_id);
        assert_eq!(
            wait.durable.interrupted_attempt.as_deref(),
            Some(interrupted.attempt_id.as_str())
        );
        assert!(wait.durable.outcome.is_none(), "{:?}", wait.durable);
        assert_eq!(
            runtime
                .host
                .session
                .build_broker
                .active_gate()
                .unwrap()
                .attempt_id,
            attempt
        );
        // Saved before anything else, so a host that goes away now leaves its
        // successor the attempt that is really running.
        assert_eq!(
            store.read_gate_wait(&identity).unwrap().unwrap().attempt_id,
            attempt
        );
        assert!(store.read_chat_queued(&identity).unwrap().is_empty());
        assert!(!runtime.recover_pending_provider_if_due());
        assert!(runtime.host.session.runner.is_none());
        let item = format!("gate-wait:{}", interrupted.id);
        assert!(runtime
            .core
            .messages
            .iter()
            .any(|m| m.item_id.as_deref() == Some(item.as_str()) && m.text == GATE_RERUN_NOTICE));

        let release = runtime
            .host
            .session
            .workspace
            .path
            .join("target/rerun-release");
        let deadline =
            seeddesk_test_seal::hang_guard::deadline(test_budget(TEST_LOADED_PROCESS_DEADLINE));
        // The stand-in gate made its FIFO before it said it was ready.
        crate::gate::await_gate_activity(
            deadline,
            || {
                runtime
                    .host
                    .session
                    .build_broker
                    .vm_gateway()
                    .gate_inspector
                    .as_ref()
                    .unwrap()
                    .inspect(&crate::gate::GateInspectionRequest::PROCESSES)
                    .data["output_tail"]
                    .as_str()
                    .is_some_and(|tail| tail.contains("rerun-gate-ready"))
            },
            || "the rerun gate never started".to_owned(),
        );
        drop(
            std::fs::OpenOptions::new()
                .write(true)
                .open(&release)
                .unwrap(),
        );
        crate::gate::await_gate_activity(
            deadline,
            || !runtime.host.session.build_broker.build_in_progress(),
            || "the rerun gate never finished".to_owned(),
        );
        assert!(
            step_until(
                &mut runtime,
                deadline,
                ChatHostRuntime::poll_gate_wait,
                |runtime| { runtime.suspension.gate().is_none() }
            ),
            "the rerun gate never reported: {:?}",
            runtime.core.status
        );
        assert!(store.read_gate_wait(&identity).unwrap().is_none());
        let queued = store.read_chat_queued(&identity).unwrap();
        assert_eq!(queued.len(), 1);
        let text = serde_json::to_string(&queued).unwrap();
        assert!(text.contains(&attempt), "{text}");
        assert!(text.contains(&interrupted.attempt_id), "{text}");
        assert!(text.contains("started the same gate again"), "{text}");
        assert!(text.contains("Flake Gate finished"), "{text}");
        assert!(text.contains("passed"), "{text}");
        assert!(
            !text.contains("Run make flake-gate on clean commit"),
            "{text}"
        );
    }

    #[test]
    fn parking_recovery_wakes_the_agent_when_the_worktree_changed() {
        let (_temporary, mut runtime, interrupted) = recovered_unfinished_flake_gate(1896);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        seeddesk_atomic_file::write(
            runtime.host.session.workspace.path.join("unsaved.txt"),
            "edited after the gate started\n",
        )
        .unwrap();
        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_none());
        assert!(runtime.host.session.build_broker.active_gate().is_none());
        assert!(!runtime.host.session.build_broker.build_in_progress());
        let text = serde_json::to_string(&store.read_chat_queued(&identity).unwrap()).unwrap();
        assert!(
            text.contains("Run make flake-gate on clean commit"),
            "{text}"
        );
        assert!(text.contains(&interrupted.attempt_id), "{text}");
        assert!(!text.contains("started the same gate again"), "{text}");
    }

    #[track_caller]
    fn recovered_continuation(
        port: u64,
        phase: Option<&str>,
        install: impl FnOnce(&mut ChatHostRuntime, &str),
    ) -> String {
        let mut rig = HostTestRig::single(port);
        let durable = DurableGateWait {
            phase: phase.map(str::to_owned),
            ..test_durable_gate_wait("c".repeat(32))
        };
        rig.runtime.merge_indicator_observed = true;
        install(&mut rig.runtime, &durable.revision_oid);
        install_recovered_gate(&mut rig.runtime, &rig.store, &rig.identity, &durable);
        rig.runtime.poll_gate_wait();
        assert!(
            rig.runtime.suspension.gate().is_none(),
            "{:?}",
            rig.runtime.core.status
        );
        let queued = rig.queued();
        assert_eq!(queued.len(), 1);
        serde_json::to_string(&queued).unwrap()
    }

    /// The recovery has to answer from the recorded verdict, because the two
    /// cases need opposite actions: an accepted commit must not be gated again,
    /// and an unfinished one must. Neither may claim a restart as a fact.
    #[test]
    fn parking_recovery_reports_retained_acceptance_instead_of_demanding_a_rerun() {
        let accepted = recovered_continuation(1887, Some("running"), |runtime, revision| {
            runtime
                .host
                .session
                .build_broker
                .build_state
                .lock()
                .unwrap()
                .attestation = Some(BuildReceipt::gated(
                revision,
                GateScope::apps(["file-explorer".to_owned()]).unwrap(),
            ));
        });
        assert!(accepted.contains(RERUN_NOT_REQUIRED), "{accepted}");
        assert!(!accepted.contains(RERUN_REQUIRED), "{accepted}");
        assert!(accepted.contains("durable acceptance"), "{accepted}");
        assert!(accepted.contains(&"d".repeat(40)), "{accepted}");
        assert!(!accepted.to_lowercase().contains("restart"), "{accepted}");

        let fenced = recovered_continuation(1888, Some("validating output"), |_, _| {});
        assert!(fenced.contains(RERUN_REQUIRED), "{fenced}");
        assert!(!fenced.contains(RERUN_NOT_REQUIRED), "{fenced}");
        assert!(fenced.contains("validating output"), "{fenced}");
        assert!(!fenced.to_lowercase().contains("restart"), "{fenced}");

        let unrelated = recovered_continuation(1889, Some("running"), |runtime, _| {
            runtime
                .host
                .session
                .build_broker
                .build_state
                .lock()
                .unwrap()
                .attestation = Some(BuildReceipt::gated("e".repeat(40), GateScope::Full));
        });
        assert!(unrelated.contains(RERUN_REQUIRED), "{unrelated}");
        assert!(!unrelated.contains(RERUN_NOT_REQUIRED), "{unrelated}");
    }

    #[test]
    fn parking_recovery_prefers_the_exact_attempt_verdict_over_older_acceptance() {
        let durable = test_durable_gate_wait("c".repeat(32));
        let receipt = BuildReceipt::gated("d".repeat(40), GateScope::Mutator);
        let completion = |succeeded, attempt: &str| crate::gate::parking::GateCompletion {
            output_tail: "lane output".to_owned(),
            ..test_gate_completion(attempt, &"d".repeat(40), succeeded)
        };
        let failed = GateWait::resolve_recovered(
            &durable,
            Some(&completion(false, &durable.attempt_id)),
            Some(&receipt),
        );
        assert!(failed.rerun_required());
        assert!(failed.text(&durable).contains("did not pass"));
        // A failure's own output is the evidence to repair from; a pass has
        // nothing to read, so its verdict travels alone.
        assert!(failed.text(&durable).contains("lane output"));
        let passed = GateWait::resolve_recovered(
            &durable,
            Some(&completion(true, &durable.attempt_id)),
            None,
        );
        assert!(!passed.rerun_required());
        assert!(!passed.text(&durable).contains("lane output"));
        let mut host_end = completion(false, &durable.attempt_id);
        host_end.host_unusable = true;
        let host = GateWait::resolve_recovered(&durable, Some(&host_end), Some(&receipt));
        assert!(host.rerun_required());
        assert!(host.text(&durable).contains("host unusable"));
        assert!(!host.text(&durable).contains("did not pass"));
        assert_eq!(
            GateWait::resolve_recovered(&durable, Some(&completion(true, &"f".repeat(32))), None),
            RecoveredGateOutcome::Fenced {
                phase: Some("running".to_owned()),
            }
        );
    }

    #[test]
    fn diagnostic_recovery_reports_its_own_result_and_never_acceptance() {
        let durable = DurableGateWait {
            revision_oid: "c".repeat(40),
            phase: Some("queued".into()),
            diagnostic: Some(DiagnosticOperation {
                inputs: None,
                operation: "focused_command".to_owned(),
                vm_case: None,
                vm_selection: None,
                command: Some("./scripts/cargo.sh check -p seeddesk-mutator".to_owned()),
                fresh_install: None,
            }),
            ..test_durable_gate_wait("b".repeat(32))
        };
        let receipt = BuildReceipt::gated(durable.revision_oid.clone(), GateScope::Mutator);
        let missing = GateWait::resolve_recovered(&durable, None, Some(&receipt));
        let RecoveredGateOutcome::Fenced { phase } = &missing else {
            panic!("{missing:?}");
        };
        assert_eq!(phase.as_deref(), Some("queued"));
        let text = missing.text(&durable);
        assert!(
            text.contains("focused command `./scripts/cargo.sh check"),
            "{text}"
        );
        assert!(
            text.contains("waiting for the host to start its jobs"),
            "{text}"
        );
        assert!(text.contains("Run it again"), "{text}");
        assert!(!text.contains("Rerun required"), "{text}");
        assert!(!text.contains("make check on the same"), "{text}");
        let completion = crate::gate::parking::GateCompletion {
            elapsed_seconds: 4 * 60 * 60,
            output_tail: "error[E0308]: mismatched types".to_owned(),
            diagnostic: durable.diagnostic.clone(),
            exit_code: Some(101),
            ..test_gate_completion(&durable.attempt_id, &durable.revision_oid, false)
        };
        let recorded = GateWait::resolve_recovered(&durable, Some(&completion), Some(&receipt));
        assert!(matches!(
            recorded,
            RecoveredGateOutcome::Recorded {
                succeeded: false,
                ..
            }
        ));
        let text = recorded.text(&durable);
        assert!(text.contains("exit status 101"), "{text}");
        assert!(text.contains("error[E0308]: mismatched types"), "{text}");
        assert!(text.contains("accepts nothing"), "{text}");
    }

    #[test]
    fn flake_gate_recovery_never_confuses_qualification_with_acceptance() {
        let durable = DurableGateWait {
            flake_gate: true,
            revision_oid: "c".repeat(40),
            ..test_durable_gate_wait("b".repeat(32))
        };
        let receipt = BuildReceipt::gated(durable.revision_oid.clone(), GateScope::Mutator);
        let missing = GateWait::resolve_recovered(&durable, None, Some(&receipt));
        assert!(matches!(missing, RecoveredGateOutcome::Fenced { .. }));
        assert!(missing.text(&durable).contains("make flake-gate"));
        let completion = crate::gate::parking::GateCompletion {
            flake_gate: true,
            elapsed_seconds: 18_000,
            ..test_gate_completion(&durable.attempt_id, &durable.revision_oid, true)
        };
        let passed = GateWait::resolve_recovered(&durable, Some(&completion), None);
        let text = passed.text(&durable);
        assert!(text.contains("continue with make check"));
        assert!(!text.contains("already passed its authoritative gate"));
    }

    #[test]
    fn parking_stop_retires_subscription_without_an_automatic_continuation() {
        let mut rig = HostTestRig::single(1884);
        let active = rig.begin_active_build();
        let durable = test_durable_gate_wait(&active.attempt_id);
        rig.store.write_gate_wait(&rig.identity, &durable).unwrap();
        rig.runtime
            .suspension
            .set_gate(Some(GateWait::recovered(durable)))
            .unwrap();
        rig.runtime.abandon_gate_wait().unwrap();
        assert!(
            active.cancelled(),
            "Stop must still cancel the exact parked build"
        );
        rig.runtime.poll_gate_wait();
        assert!(rig.store.read_gate_wait(&rig.identity).unwrap().is_none());
        assert!(rig.queued().is_empty());
    }

    /// When a parked gate ends on an otherwise idle host, the host must stay alive until its wait
    /// reports the outcome rather than exiting and dropping the observer.
    #[test]
    fn parking_a_finished_gate_never_lets_its_host_exit_before_reporting() {
        let mut rig = HostTestRig::single(1890);
        let active = rig.begin_active_build();
        active.note_phase("running", Some(&"d".repeat(40)));
        let durable = test_durable_gate_wait(&active.attempt_id);
        rig.store.write_gate_wait(&rig.identity, &durable).unwrap();
        rig.runtime
            .suspension
            .set_gate(Some(test_gate_wait(durable)))
            .unwrap();
        assert!(
            !rig.runtime.ready_to_exit().unwrap(),
            "a running gate keeps its host alive"
        );

        active.note_failed();
        drop(active);
        // Ensure provider and build guard are gone so only the unanswered wait keeps the host
        // alive, making `ready_to_exit` non-vacuous.
        assert!(!rig.runtime.host.session.build_broker.build_in_progress());
        assert!(rig.runtime.host.session.terminal_single_agent_host());
        assert_eq!(rig.runtime.host.session.durable_pending_message_count(), 0);
        assert_eq!(rig.runtime.core.background_tasks, 0);
        assert_eq!(rig.runtime.core.live_subordinate_agents, 0);
        assert!(!rig.runtime.provider_queue_recovery_needed);
        assert!(rig.runtime.pending_diagnostic.is_none());
        assert!(rig.runtime.pending_prepared_chat.is_none());
        assert!(rig.runtime.pending_soak.is_none());
        assert!(
            !rig.runtime.ready_to_exit().unwrap(),
            "the host exited one tick after its own parked gate ended, before \
             the wait could report the result"
        );
        assert!(rig.store.read_gate_wait(&rig.identity).unwrap().is_some());

        // Releasing the wait is the only thing that frees the host, so the
        // fix cannot strand one: the same chat retires as soon as nothing is
        // owed an answer.
        rig.runtime.suspension.set_gate(None).unwrap();
        assert!(rig.runtime.ready_to_exit().unwrap());
    }

    /// A parked chat looks perfectly idle from outside: no provider, no
    /// queue, no background work. Retirement reaches Stop without cancelling
    /// the subscription, so accepting it would strand the gate.
    #[test]
    fn parking_refuses_detached_retirement_while_a_wait_is_owed_an_answer() {
        let mut rig = HostTestRig::single(1891);
        let active = rig.begin_active_build();
        let durable = test_durable_gate_wait(&active.attempt_id);
        rig.store.write_gate_wait(&rig.identity, &durable).unwrap();
        rig.runtime
            .suspension
            .set_gate(Some(test_gate_wait(durable)))
            .unwrap();
        rig.runtime.core.status = ChatStatus::Ready;
        let cancellation = Arc::clone(&active.cancellation);
        active.note_failed();
        drop(active);
        let revision = rig.runtime.revision;
        let response = rig.answer_default(ChatHostWireCommand::Retire {
            expected_revision: revision,
        });
        assert!(
            matches!(
                response.payload,
                Some(ChatHostWirePayload::Command {
                    accepted: false,
                    ..
                })
            ),
            "{response:?}"
        );
        assert!(rig.runtime.shutdown_requested_at.is_none());
        assert!(rig.runtime.suspension.gate().is_some());
        assert_eq!(cancellation.load(Ordering::Acquire), 0);
        assert!(rig.store.read_gate_wait(&rig.identity).unwrap().is_some());

        // The identical request is accepted the moment nothing is owed an
        // answer, so the refusal above is the parked wait and not some other
        // part of this chat's state.
        rig.runtime.suspension.set_gate(None).unwrap();
        let revision = rig.runtime.revision;
        let response = rig.answer(
            "33333333-2222-4333-8444-555555555555",
            ChatHostWireCommand::Retire {
                expected_revision: revision,
            },
        );
        assert!(
            matches!(
                response.payload,
                Some(ChatHostWirePayload::Command { accepted: true, .. })
            ),
            "{response:?}"
        );
    }

    #[test]
    fn parking_resumes_at_every_known_stage_except_merged() {
        use ChatMergeIndicator::*;
        let merged_commit = "a".repeat(40);
        let newer_commit = "b".repeat(40);
        assert_eq!(
            GateResultDelivery::for_stage(false, None, None, false, Some(&merged_commit)),
            GateResultDelivery::AwaitMergeStage
        );
        assert_eq!(
            GateResultDelivery::for_stage(
                true,
                Some(Merged),
                Some(&merged_commit),
                false,
                Some(&merged_commit),
            ),
            GateResultDelivery::Withhold
        );
        assert_eq!(
            GateResultDelivery::for_stage(true, Some(Merged), None, false, Some(&newer_commit)),
            GateResultDelivery::Resume
        );
        assert_eq!(
            GateResultDelivery::for_stage(
                true,
                Some(Merged),
                Some(&merged_commit),
                false,
                Some(&newer_commit),
            ),
            GateResultDelivery::Resume
        );
        assert_eq!(
            GateResultDelivery::for_stage(true, Some(Merged), Some(""), false, Some("")),
            GateResultDelivery::Resume
        );
        assert_eq!(
            GateResultDelivery::for_stage(true, Some(Merged), Some(&merged_commit), false, None),
            GateResultDelivery::Resume
        );
        for stage in [
            None,
            Some(Conflict),
            Some(Queued),
            Some(Active),
            Some(Canon),
        ] {
            assert_eq!(
                GateResultDelivery::for_stage(
                    true,
                    stage,
                    Some(&merged_commit),
                    false,
                    Some(&merged_commit),
                ),
                GateResultDelivery::Resume,
                "{stage:?}"
            );
        }
        // Diagnostics never stall waiting for the merge stage or withhold due to an earlier merged
        // commit, even when HEAD is still that merged commit (dirty work atop it).
        assert_eq!(
            GateResultDelivery::for_stage(false, None, None, true, Some(&merged_commit)),
            GateResultDelivery::Resume
        );
        assert_eq!(
            GateResultDelivery::for_stage(
                true,
                Some(Merged),
                Some(&merged_commit),
                true,
                Some(&merged_commit),
            ),
            GateResultDelivery::Resume
        );
        assert_eq!(
            GateResultDelivery::for_stage(true, Some(Merged), None, true, Some(&newer_commit)),
            GateResultDelivery::Resume
        );
    }

    #[track_caller]
    fn freshly_recovered_wait(chat_id: u64) -> (TempDir, ChatHostRuntime, DurableGateWait) {
        let mut rig = HostTestRig::single(chat_id);
        let durable = test_durable_gate_wait("c".repeat(32));
        rig.store.write_gate_wait(&rig.identity, &durable).unwrap();
        rig.runtime.core.upsert_system_notice(
            format!("gate-wait:{}", durable.id),
            "Agent parked while the gate runs.".to_owned(),
        );
        rig.runtime
            .suspension
            .set_gate(Some(GateWait::recovered(
                rig.store.read_gate_wait(&rig.identity).unwrap().unwrap(),
            )))
            .unwrap();
        (rig.temporary, rig.runtime, durable)
    }

    /// On a newly recovered host whose first tick precedes the window's first merge-stage report,
    /// hold the outcome until the stage arrives and retire without waking a Merged chat.
    #[test]
    fn parking_a_merged_chat_is_never_resumed_by_its_gate() {
        let (_temporary, mut runtime, durable) = freshly_recovered_wait(1892);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        for _ in 0..8 {
            runtime.poll_gate_wait();
            assert!(!runtime.recover_pending_provider_if_due());
        }
        assert!(
            runtime.suspension.gate().is_some(),
            "a stage nobody has reported yet resumed the agent"
        );
        assert!(store.read_chat_queued(&identity).unwrap().is_empty());
        // The held result is already saved, so a host that goes away now still
        // leaves its successor this verdict rather than none.
        let saved = store.read_gate_wait(&identity).unwrap().unwrap();
        assert!(
            saved
                .outcome
                .as_deref()
                .is_some_and(|outcome| outcome.contains(RERUN_REQUIRED)),
            "{saved:?}"
        );

        let response = answer_ipc_command(
            &mut runtime,
            TEST_REQUEST_ID,
            ChatHostWireCommand::Snapshot {
                since_revision: None,
                after_transcript_ordinal: None,
                merge_manager_hold: Some(MergeManagerHold {
                    accepted_revision: Some(durable.revision_oid.clone()),
                    merge_indicator: Some(ChatMergeIndicator::Merged),
                    waited_chats: Vec::new(),
                }),
                question_routing: None,
                merge_manager_socket: None,
            },
        );
        assert!(response.ok, "{response:?}");
        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_none());
        assert!(store.read_gate_wait(&identity).unwrap().is_none());
        assert!(store.read_chat_queued(&identity).unwrap().is_empty());
        assert!(!runtime.recover_pending_provider_if_due());
        assert!(runtime.host.session.runner.is_none());
        let item = format!("gate-wait:{}", durable.id);
        let notices: Vec<_> = runtime
            .core
            .messages
            .iter()
            .filter(|message| message.item_id.as_deref() == Some(item.as_str()))
            .collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].text, MERGED_CHAT_NOT_RESUMED);
    }

    #[test]
    fn parking_resumes_a_held_result_once_its_stage_is_known() {
        let (_temporary, mut runtime, durable) = freshly_recovered_wait(1893);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_some());
        runtime.merge_indicator_observed = true;
        runtime.merge_indicator = Some(ChatMergeIndicator::Conflict);
        runtime.poll_gate_wait();
        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_none());
        let queued = store.read_chat_queued(&identity).unwrap();
        assert_eq!(queued.len(), 1);
        let text = serde_json::to_string(&queued).unwrap();
        assert!(text.contains(RERUN_REQUIRED), "{text}");
        assert!(text.contains(&durable.attempt_id), "{text}");
    }

    /// Writing to the chat still resumes a held wait, and it carries the
    /// verdict it was holding instead of guessing that the gate still runs.
    #[test]
    fn parking_person_input_delivers_the_held_result() {
        let (_temporary, mut runtime, _durable) = freshly_recovered_wait(1894);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        runtime.executables.claude = write_executable_script(
            &runtime.host.session.workspace.path,
            "fake-provider.sh",
            "#!/bin/sh\nexec /bin/cat\n",
        );
        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_some());
        let response = answer_ipc_command(
            &mut runtime,
            TEST_REQUEST_ID,
            ChatHostWireCommand::Submit {
                text: "Carry on from that gate.".to_owned(),
                agent: None,
            },
        );
        assert!(response.ok, "{response:?}");
        assert!(runtime.suspension.gate().is_none());
        assert!(runtime.host.session.runner.is_some());
        let queued = serde_json::to_string(&store.read_chat_queued(&identity).unwrap()).unwrap();
        assert!(queued.contains(RERUN_REQUIRED), "{queued}");
        assert!(!queued.contains("person sent new input"), "{queued}");
        assert!(queued.contains("Carry on from that gate."), "{queued}");
        reap_portal_requester(&mut runtime);
    }

    #[track_caller]
    fn idle_provider_beside_a_running_gate(
        chat_id: u64,
    ) -> (TempDir, ChatHostRuntime, ActiveBrokerBuild) {
        idle_provider_beside_a_running_attempt(chat_id, BuildRequestKind::Acceptance)
    }

    #[track_caller]
    fn idle_provider_beside_a_running_attempt(
        chat_id: u64,
        kind: BuildRequestKind,
    ) -> (TempDir, ChatHostRuntime, ActiveBrokerBuild) {
        provider_beside_a_running_attempt(
            chat_id,
            AgentModel::ClaudeOpus,
            9,
            kind,
            |agent_identity| {
                let process =
                    AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap();
                AgentClient::Claude(ClaudeClient {
                    turn_active: false,
                    ..test_claude_client(agent_identity, process)
                })
            },
        )
    }

    const RESUMED_THREAD: &str = "thread-with-a-goal";

    /// Fresh resumed Codex provider at epoch 0 beside a running gate; uses `/bin/cat` so test
    /// writes are read back as app-server output.
    fn resumed_codex_beside_a_running_gate(
        chat_id: u64,
    ) -> (TempDir, ChatHostRuntime, ActiveBrokerBuild) {
        provider_beside_a_running_attempt(
            chat_id,
            AgentModel::CodexSol,
            0,
            BuildRequestKind::Acceptance,
            |_| AgentClient::Codex(CodexClient::resumed_test_client(RESUMED_THREAD)),
        )
    }

    fn codex_says(
        runtime: &mut ChatHostRuntime,
        message: serde_json::Value,
        read: impl Fn(&AgentClient) -> bool,
    ) {
        let Some(AgentClient::Codex(client)) = runtime
            .host
            .session
            .runner
            .as_mut()
            .map(|runner| &mut runner.client)
        else {
            panic!("the chat runs no Codex provider");
        };
        let mut line = serde_json::to_vec(&message).unwrap();
        line.push(b'\n');
        client.process.input.send(line, false).unwrap();
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        while !read(&runtime.host.session.runner.as_ref().unwrap().client) {
            assert!(
                seeddesk_test_seal::hang_guard::now() < deadline,
                "the host never read {message}"
            );
            runtime
                .host
                .session
                .poll_agent(
                    &mut runtime.core,
                    &mut AgentPollBudget::for_ui_turn(),
                    false,
                )
                .unwrap();
            std::thread::yield_now();
        }
    }

    fn send_picture(runtime: &mut ChatHostRuntime) -> PicturePortalWireResponse {
        use std::io::{Read, Write};
        let access = runtime.host.session.build_broker.access().clone();
        let client = std::thread::spawn(move || {
            let request = picture_portal_request(&access.picture_credential, SCREEN_PNG).unwrap();
            let mut stream =
                std::os::unix::net::UnixStream::connect(&access.picture_socket_path).unwrap();
            stream.write_all(&request).unwrap();
            stream.shutdown(std::net::Shutdown::Write).unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).unwrap();
            serde_json::from_slice::<PicturePortalWireResponse>(&response).unwrap()
        });
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        while !client.is_finished() {
            assert!(
                seeddesk_test_seal::hang_guard::now() < deadline,
                "the picture was never answered"
            );
            runtime.poll_picture_portal();
            std::thread::yield_now();
        }
        client.join().unwrap()
    }

    #[track_caller]
    fn provider_beside_a_running_attempt(
        chat_id: u64,
        model: AgentModel,
        turn_epoch: u64,
        kind: BuildRequestKind,
        client: impl FnOnce(&AgentIdentity) -> AgentClient,
    ) -> (TempDir, ChatHostRuntime, ActiveBrokerBuild) {
        let (temporary, mut host, chat) = test_hosted_single_chat_for(chat_id, model);
        let identity = host.session.workspace.identity.clone();
        let agent_identity = AgentIdentity::of_chat(chat.agent, &identity)
            .unwrap()
            .unwrap();
        let client = client(&agent_identity);
        host.session.runner = Some(AgentRunner {
            turn_epoch,
            ..test_agent_runner(agent_identity, client)
        });
        let mut runtime = test_runtime_default(host, chat);
        runtime.core.status = ChatStatus::Ready;
        runtime.merge_indicator_observed = true;
        write_runner_session(&runtime);
        let active = begin_active_build(&runtime);
        // A focused command's record carries its command line; one without
        // it is malformed and could never be saved as a wait.
        let command = (kind == BuildRequestKind::FocusedCommand)
            .then(|| crate::gate::FocusedCommand::parse("make -C apps/notes unit").unwrap());
        let role = if let Some(diagnostic) =
            DiagnosticOperation::new(kind, None, None, command.as_ref())
        {
            active.mark_diagnostic(diagnostic);
            active.detached.store(true, Ordering::Release);
            seeddesk_core::application_performance_protocol::ApplicationProcessRole::DiagnosticGate
        } else {
            active
                .bind_preview(seeddesk_core::repository_apps::PreviewScope::Bundle)
                .unwrap();
            seeddesk_core::application_performance_protocol::ApplicationProcessRole::AuthoritativeGate
        };
        active.note_phase("running", Some(&"b".repeat(40)));
        active.note_process(std::process::id(), role);
        (temporary, runtime, active)
    }

    #[track_caller]
    fn tick_until_reaped(runtime: &mut ChatHostRuntime) {
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        assert!(
            step_until(
                runtime,
                deadline,
                ChatHostRuntime::poll_gate_wait,
                |runtime| runtime.suspension.gate().is_some_and(|wait| wait.reaped)
            ),
            "the provider was not reaped: {:?}",
            runtime.core.status
        );
    }

    #[track_caller]
    fn answered_then_reaped_once_the_turn_ends(
        runtime: &mut ChatHostRuntime,
        tool: std::thread::JoinHandle<VmPortalReply>,
    ) -> VmPortalReply {
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        let answer = poll_until_tool_done(runtime, tool, deadline);
        assert!(
            runtime.suspension.gate().is_some_and(|wait| !wait.reaped),
            "{answer:?}"
        );
        assert!(
            runtime.host.session.runner.is_some(),
            "the turn that asked lost its provider before it ended"
        );
        runtime.core.status = ChatStatus::Ready;
        tick_until_reaped(runtime);
        answer
    }

    fn inspection(park: bool) -> crate::vm_bridge::VmToolRequest {
        crate::vm_bridge::VmToolRequest::InspectGate {
            process_id: None,
            commit: None,
            view: crate::vm_bridge::GateInspectionView::Summary,
            park,
        }
    }

    #[test]
    fn parking_from_one_inspection_parks_the_attempt_it_reports() {
        let (_temporary, mut runtime, active) = idle_provider_beside_a_running_gate(1899);
        runtime.core.status = ChatStatus::Streaming;
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        let gateway = Arc::clone(runtime.host.session.build_broker.vm_gateway());
        let plain = gateway.answer(&inspection(false));
        assert_eq!(plain.outcome, VmPortalOutcome::Ok);
        assert_eq!(plain.data["attempt_id"], json!(active.attempt_id));

        runtime.core.live_subordinate_agents = 1;
        let caller = Arc::clone(&gateway);
        let tool = std::thread::spawn(move || caller.answer(&inspection(true)));
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        let refused = poll_until_tool_done(&mut runtime, tool, deadline);
        assert_eq!(refused.outcome, VmPortalOutcome::Refused, "{refused:?}");
        assert!(
            refused
                .summary
                .starts_with("Nothing was parked. 1 background subagent of this chat is still working. A park ends this turn's provider"),
            "{}",
            refused.summary
        );
        assert_eq!(refused.data["parked"], false);
        assert_eq!(refused.data["attempt_id"], plain.data["attempt_id"]);
        // The refusal keeps the evidence of the gate it did not park on: the
        // process tree, which holds this test's own process, and the host's
        // pressure.
        assert!(
            refused.data["process_summary"]["observed"]
                .as_u64()
                .is_some_and(|observed| observed >= 1),
            "{refused:?}"
        );
        assert!(refused.data["host_pressure"].is_object(), "{refused:?}");
        assert!(runtime.suspension.gate().is_none());
        assert!(store.read_gate_wait(&identity).unwrap().is_none());
        assert!(runtime.host.session.runner.is_some());
        assert!(!active.broker_owns_wait());

        runtime.core.live_subordinate_agents = 0;
        let caller = Arc::clone(&gateway);
        let tool = std::thread::spawn(move || caller.answer(&inspection(true)));
        let parked = answered_then_reaped_once_the_turn_ends(&mut runtime, tool);
        assert_eq!(parked.outcome, VmPortalOutcome::Ok, "{parked:?}");
        assert_eq!(parked.data["parked"], true);
        assert_eq!(parked.data["attempt_id"], plain.data["attempt_id"]);
        // An accepted park is the host's instruction to end the turn and a
        // short confirmation of the attempt, never the inspection: the agent
        // reads it once, and the wake carries the verdict and the output.
        assert!(
            parked.summary.starts_with("Parked.")
                && parked
                    .summary
                    .ends_with(super::super::parked_turn::FINISH_THE_TURN),
            "{}",
            parked.summary
        );
        assert_eq!(parked.data["gate"], "Authoritative gate");
        assert_eq!(parked.data["revision_oid"], "b".repeat(40));
        assert_eq!(parked.data["phase"], "running");
        for evidence in ["process_summary", "host_pressure", "retained_acceptance"] {
            assert!(
                parked.data.get(evidence).is_none(),
                "{evidence}: {parked:?}"
            );
        }
        let answered = parked.summary.len() + serde_json::to_vec(&parked.data).unwrap().len();
        assert!(answered <= 1024, "{answered} bytes: {parked:?}");
        assert!(runtime.host.session.runner.is_none());
        assert!(active.broker_owns_wait());
        let saved = store.read_gate_wait(&identity).unwrap().unwrap();
        assert!(!saved.implicit, "the agent asked for this park");
        assert_eq!(saved.attempt_id, active.attempt_id);
        assert_eq!(saved.revision_oid, "b".repeat(40));
        for _ in 0..64 {
            runtime.poll_gate_wait();
            assert!(store.read_chat_queued(&identity).unwrap().is_empty());
        }
        active.note_succeeded();
        drop(active);
        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_none());
        let queued = store.read_chat_queued(&identity).unwrap();
        assert_eq!(queued.len(), 1, "{queued:?}");
        let rendered = serde_json::to_string(&queued).unwrap();
        assert!(
            rendered.contains("Authoritative result: passed"),
            "{rendered}"
        );
        assert!(
            !rendered.contains(IMPLICIT_WAIT_CONTINUATION.trim_end()),
            "{rendered}"
        );
    }

    fn finish_requesting_test_turn(runtime: &mut ChatHostRuntime) {
        let chat_id = runtime.host.session.id;
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner
            .client
            .handle_message(
                json!({"type": "result", "subtype": "success", "result": "The final answer.", "total_cost_usd": 0.0}),
                &mut runtime.core,
                chat_id,
                runner.turn_epoch,
            )
            .unwrap();
        assert!(matches!(runtime.core.status, ChatStatus::Ready));
        assert!(runtime.parked_turn_is_over(Some(super::super::parked_turn::finish_deadline())));
    }

    #[test]
    fn a_gate_publication_fence_retry_does_not_finish_the_asking_turn() {
        let (temporary, mut runtime, active) = idle_provider_beside_a_running_gate(1904);
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        runtime.core.status = ChatStatus::Streaming;
        claude_client_mut(&mut runtime).turn_active = true;

        let inspector = gate_inspector(&runtime);
        let attempt = inspector.parkable_attempt().unwrap();
        let durable = runtime.gate_wait_record(&attempt, false).unwrap();
        let (reply, answer) = crate::events::mpsc::sync_channel(1);
        runtime
            .suspension
            .set_pending_gate(PendingGatePark {
                durable: durable.clone(),
                request: Some(ParkRequest::for_test(attempt, reply)),
                refusal: None,
            })
            .unwrap();
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.own_identity();
        store.fail_next_wait_fence_for_test(&identity, crate::WaitKind::Gate, false);
        runtime.poll_gate_wait();
        assert!(answer.try_recv().is_err());
        assert!(matches!(runtime.core.status, ChatStatus::Streaming));
        assert!(runtime.host.session.runner.is_some());
        assert!(!active.broker_owns_wait());
        assert_eq!(
            store.read_gate_wait(&identity).unwrap(),
            Some(durable.clone())
        );
        clock.advance(Duration::from_secs(1));
        runtime.poll_gate_wait();
        assert_eq!(answer.try_recv().unwrap().outcome, VmPortalOutcome::Ok);
        assert!(active.broker_owns_wait());
        for _ in 0..16 {
            runtime.poll_gate_wait();
        }
        assert!(runtime.host.session.runner.is_some());
        assert!(!runtime.suspension.gate().unwrap().reaped);
        assert!(!runtime.parked_turn_is_over(Some(super::super::parked_turn::finish_deadline())));
        finish_requesting_test_turn(&mut runtime);
    }

    #[test]
    fn a_landing_publication_fence_retry_keeps_its_live_request_and_final_answer() {
        let (temporary, mut runtime, active) = idle_provider_beside_a_running_gate(1905);
        drop(active);
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        runtime.core.status = ChatStatus::Streaming;
        claude_client_mut(&mut runtime).turn_active = true;

        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.own_identity();
        let other = "6".repeat(32);
        drop(
            store
                .create_recorder(&test_created_record(&other, 1))
                .unwrap(),
        );
        let parks = runtime
            .host
            .session
            .build_broker
            .vm_gateway()
            .landing_parks
            .clone()
            .unwrap();
        let answer = parks
            .submit(
                &[other],
                crate::landing_wait::WakeOn::All,
                crate::landing_wait::Until::Landed,
            )
            .unwrap();
        runtime.poll_landing_wait();
        clock.advance(Duration::from_secs(31));
        store.fail_next_wait_fence_for_test(&identity, crate::WaitKind::Landing, false);
        runtime.poll_landing_wait();
        assert!(answer.try_recv().is_err());
        assert!(matches!(runtime.core.status, ChatStatus::Streaming));
        let saved = store.read_landing_wait(&identity).unwrap().unwrap();
        clock.advance(Duration::from_secs(1));
        runtime.poll_landing_wait();
        assert_eq!(answer.try_recv().unwrap().outcome, VmPortalOutcome::Ok);
        assert_eq!(store.read_landing_wait(&identity).unwrap(), Some(saved));
        assert!(runtime.host.session.runner.is_some());
        assert!(!runtime.landing_wait_wire().unwrap().parked);
        assert!(!runtime.parked_turn_is_over(Some(super::super::parked_turn::finish_deadline())));
        finish_requesting_test_turn(&mut runtime);
    }

    /// A park requested while the turn-start message is still saving (e.g., immediate re-park on
    /// wake) must be held until saved rather than refused and leaving the agent unparked.
    #[test]
    fn a_park_asked_while_the_turns_message_is_saved_waits_for_it() {
        let (_temporary, mut runtime, active) = idle_provider_beside_a_running_gate(1903);
        runtime.core.status = ChatStatus::Streaming;
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        runtime
            .host
            .session
            .runner
            .as_mut()
            .unwrap()
            .delivery_in_flight = Some(super::super::messages::PendingDelivery {
            id: 7,
            outbox_id: "outbox-7".to_owned(),
            disposition: MessageDisposition::Submit,
            writer_written: true,
            provider_evidence: false,
            problem_reported: false,
        });
        assert!(!runtime.conversation_is_saved().unwrap());
        let gateway = Arc::clone(runtime.host.session.build_broker.vm_gateway());
        let inspector = gateway.gate_inspector.clone().unwrap();
        let caller = Arc::clone(&gateway);
        let tool = std::thread::spawn(move || caller.answer(&inspection(true)));
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        while !inspector.holds_park_request() {
            assert!(seeddesk_test_seal::hang_guard::now() < deadline);
            std::thread::yield_now();
        }
        for _ in 0..64 {
            runtime.poll_gate_wait();
            assert!(
                inspector.holds_park_request(),
                "the request was decided early"
            );
            assert!(runtime.suspension.gate().is_none());
            assert!(
                !tool.is_finished(),
                "the call was answered before the delivery was saved"
            );
        }
        assert!(store.read_gate_wait(&identity).unwrap().is_none());

        runtime
            .host
            .session
            .runner
            .as_mut()
            .unwrap()
            .delivery_in_flight = None;
        assert!(runtime.conversation_is_saved().unwrap());
        let parked = answered_then_reaped_once_the_turn_ends(&mut runtime, tool);
        assert_eq!(parked.outcome, VmPortalOutcome::Ok, "{parked:?}");
        assert_eq!(parked.data["parked"], true);
        assert!(active.broker_owns_wait());
        let saved = store.read_gate_wait(&identity).unwrap().unwrap();
        assert!(!saved.implicit, "the agent asked for this park");
        assert_eq!(saved.attempt_id, active.attempt_id);
        active.note_succeeded();
        drop(active);
        runtime.poll_gate_wait();
    }

    #[test]
    fn parking_a_gate_a_finished_turn_left_running_resumes_the_agent_once() {
        let (_temporary, mut runtime, active) = idle_provider_beside_a_running_gate(1895);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        tick_until_reaped(&mut runtime);
        assert!(runtime.host.session.runner.is_none());
        assert!(
            active.broker_owns_wait(),
            "the gate would die with its client"
        );
        let saved = store.read_gate_wait(&identity).unwrap().unwrap();
        assert!(saved.implicit);
        assert_eq!(saved.attempt_id, active.attempt_id);
        assert_eq!(saved.revision_oid, "b".repeat(40));
        assert!(runtime
            .core
            .messages
            .iter()
            .any(|message| message.text.starts_with(IMPLICIT_WAIT_NOTICE)));
        for _ in 0..64 {
            runtime.poll_gate_wait();
            assert!(store.read_chat_queued(&identity).unwrap().is_empty());
        }
        active.note_succeeded();
        drop(active);
        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_none());
        let queued = serde_json::to_string(&store.read_chat_queued(&identity).unwrap()).unwrap();
        assert!(queued.contains("Authoritative result: passed"), "{queued}");
        assert!(
            queued.contains(IMPLICIT_WAIT_CONTINUATION.trim_end()),
            "{queued}"
        );
        assert_eq!(store.read_chat_queued(&identity).unwrap().len(), 1);
        assert!(store.read_gate_wait(&identity).unwrap().is_none());
        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_none());
        assert_eq!(store.read_chat_queued(&identity).unwrap().len(), 1);
    }

    fn claude_reports_background_tasks(runtime: &mut ChatHostRuntime, tasks: serde_json::Value) {
        let chat_id = runtime.host.session.id;
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner
            .client
            .handle_message(
                json!({"type": "system", "subtype": "background_tasks_changed", "tasks": tasks}),
                &mut runtime.core,
                chat_id,
                runner.turn_epoch,
            )
            .unwrap();
    }

    #[test]
    fn a_turn_ending_beside_a_focused_command_keeps_its_working_background_subagent() {
        let (_temporary, mut runtime, active) =
            idle_provider_beside_a_running_attempt(1911, BuildRequestKind::FocusedCommand);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        claude_reports_background_tasks(
            &mut runtime,
            json!([
                {"task_id": "a1", "task_type": "local_agent", "description": "Repair the parser and run its focused tests"},
                {"task_id": "b1", "task_type": "local_bash", "description": "Follow the focused log"}
            ]),
        );
        assert!(matches!(runtime.core.status, ChatStatus::Ready));
        assert_eq!(runtime.core.background_subagents(), 1);

        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_none());
        assert!(runtime.suspension.pending_gate().is_none());
        assert!(store.read_gate_wait(&identity).unwrap().is_none());
        let runner = runtime
            .host
            .session
            .runner
            .as_ref()
            .expect("the subagent's provider was reaped");
        assert!(!runner.stream_ended && !runner.termination_started());
        assert!(!runtime
            .core
            .messages
            .iter()
            .any(|message| message.text.contains("so Mutator parked it")));

        claude_reports_background_tasks(
            &mut runtime,
            json!([{"task_id": "b1", "task_type": "local_bash", "description": "Follow the focused log"}]),
        );
        tick_until_reaped(&mut runtime);
        assert!(runtime.host.session.runner.is_none());
        let saved = store.read_gate_wait(&identity).unwrap().unwrap();
        assert!(saved.implicit);
        assert_eq!(saved.attempt_id, active.attempt_id);
        assert!(saved.diagnostic.is_some());
        active.note_succeeded();
        drop(active);
        runtime.poll_gate_wait();
        let queued = serde_json::to_string(&store.read_chat_queued(&identity).unwrap()).unwrap();
        assert!(
            queued.contains("It never does that while background subagents still work."),
            "{queued}"
        );
    }

    #[test]
    fn parking_is_refused_while_a_background_subagent_still_works() {
        let (_temporary, mut runtime, active) = idle_provider_beside_a_running_gate(1912);
        runtime.core.status = ChatStatus::Streaming;
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        let gateway = Arc::clone(runtime.host.session.build_broker.vm_gateway());
        claude_reports_background_tasks(
            &mut runtime,
            json!([
                {"task_id": "a1", "task_type": "local_agent", "description": "Draft the Settings card"},
                {"task_id": "a2", "task_type": "local_agent", "description": "Review the parser"},
                {"task_id": "b1", "task_type": "local_bash", "description": "make check"}
            ]),
        );
        runtime.core.status = ChatStatus::Streaming;
        let caller = Arc::clone(&gateway);
        let tool = std::thread::spawn(move || caller.answer(&inspection(true)));
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        let refused = poll_until_tool_done(&mut runtime, tool, deadline);
        assert_eq!(refused.outcome, VmPortalOutcome::Refused, "{refused:?}");
        assert!(
            refused.summary.starts_with(
                "Nothing was parked. 2 background subagents of this chat are still working, \
                 among them “Draft the Settings card”, “Review the parser”. A park ends this \
                 turn's provider and every background task with it once the turn is over, so \
                 they would stop mid-task. Wait for them to finish, or stop them, then park."
            ),
            "{}",
            refused.summary
        );
        assert_eq!(refused.data["parked"], false);
        assert!(runtime.suspension.gate().is_none());
        assert!(store.read_gate_wait(&identity).unwrap().is_none());
        assert!(runtime.host.session.runner.is_some());
        assert!(!active.broker_owns_wait());

        claude_reports_background_tasks(
            &mut runtime,
            json!([{"task_id": "b1", "task_type": "local_bash", "description": "make check"}]),
        );
        runtime.core.status = ChatStatus::Streaming;
        let caller = Arc::clone(&gateway);
        let tool = std::thread::spawn(move || caller.answer(&inspection(true)));
        let parked = answered_then_reaped_once_the_turn_ends(&mut runtime, tool);
        assert_eq!(parked.outcome, VmPortalOutcome::Ok, "{parked:?}");
        assert_eq!(parked.data["parked"], true);
        assert!(runtime.host.session.runner.is_none());
        assert!(active.broker_owns_wait());
        assert!(!store.read_gate_wait(&identity).unwrap().unwrap().implicit);
    }

    #[test]
    fn a_preview_build_keeps_an_idle_chat_usable_without_a_gate_handoff() {
        let (_temporary, mut runtime, active) =
            idle_provider_beside_a_running_attempt(1910, BuildRequestKind::PreviewBuild);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        assert!(runtime.turn_ended_with_nothing_pending());
        assert!(runtime.conversation_is_saved().unwrap());

        runtime.poll_gate_wait();
        assert!(matches!(runtime.core.status, ChatStatus::Ready));
        assert!(runtime.suspension.gate().is_none());
        assert!(store.read_gate_wait(&identity).unwrap().is_none());
        assert!(runtime.host.session.runner.is_some());
        assert!(active.broker_owns_wait());
        let snapshot = runtime.snapshot(None);
        assert!(!snapshot.provider_parked);
        assert!(!snapshot.submission_fenced);

        let response = answer_ipc_command(
            &mut runtime,
            TEST_REQUEST_ID,
            ChatHostWireCommand::Submit {
                text: "Explain this change while the preview builds.".to_owned(),
                agent: None,
            },
        );
        assert!(response.ok, "{response:?}");
        assert!(matches!(
            response.payload,
            Some(ChatHostWirePayload::Command { accepted: true, .. })
        ));
        assert!(runtime.suspension.gate().is_none());
        let queued_before = store.read_chat_queued(&identity).unwrap();
        assert!(matches!(
            queued_before.as_slice(),
            [QueuedMessageRecord::User { text, .. }]
                if text == "Explain this change while the preview builds."
        ));
        assert!(runtime
            .snapshot(None)
            .queued_messages
            .iter()
            .any(|message| { message.text == "Explain this change while the preview builds." }));
        assert!(!active.cancelled());

        active.note_succeeded();
        drop(active);
        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_none());
        assert!(store.read_gate_wait(&identity).unwrap().is_none());
        assert!(runtime.host.session.runner.is_some());
        assert_eq!(
            serde_json::to_value(store.read_chat_queued(&identity).unwrap()).unwrap(),
            serde_json::to_value(queued_before).unwrap(),
            "preview completion must not queue an agent wake"
        );
    }

    #[test]
    fn parking_for_the_agent_waits_for_its_turn_and_never_follows_a_stop() {
        let (_temporary, mut runtime, active) = idle_provider_beside_a_running_gate(1896);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        runtime.core.status = ChatStatus::Streaming;
        for _ in 0..16 {
            runtime.poll_gate_wait();
        }
        assert!(
            runtime.suspension.gate().is_none(),
            "a running turn was parked"
        );
        assert!(!active.broker_owns_wait());
        // Stopping the provider ends its turn too, and is still no turn that
        // ended by itself.
        runtime.core.status = ChatStatus::Ready;
        runtime
            .host
            .session
            .runner
            .as_mut()
            .unwrap()
            .terminate(&mut runtime.core);
        runtime.core.status = ChatStatus::Ready;
        for _ in 0..16 {
            runtime.poll_gate_wait();
        }
        assert!(
            runtime.suspension.gate().is_none(),
            "a stopped provider was parked"
        );
        runtime.host.session.wait_for_terminated_runner().unwrap();
        runtime.host.session.runner = None;
        for _ in 0..16 {
            runtime.poll_gate_wait();
        }
        assert!(
            runtime.suspension.gate().is_none(),
            "a chat with no provider was parked"
        );
        assert!(store.read_gate_wait(&identity).unwrap().is_none());
        assert!(!active.broker_owns_wait());
    }

    #[test]
    fn parking_for_the_agent_never_wakes_it_on_diagnostic_evidence() {
        let (_temporary, mut runtime, active) = idle_provider_beside_a_running_gate(1897);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        // Each observer meets a stall of its own: a stall already reported
        // for unchanged evidence wakes nobody again, parked or not.
        let mut children = Vec::new();
        let stall = |children: &mut Vec<ReapedChild>| {
            let child = ReapedChild::sleep_infinity();
            active.note_process(
                child.0.id(),
                seeddesk_core::application_performance_protocol::ApplicationProcessRole::AuthoritativeGate,
            );
            children.push(child);
        };
        stall(&mut children);
        tick_until_reaped(&mut runtime);
        let inspector = gate_inspector(&runtime);
        // Two observers in turn reach their diagnostic wake, each for its
        // own stall. A wait drops its observer only when it withholds that
        // observer's wake.
        let mut withheld = 0;
        let mut observe = true;
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        while withheld < 2 {
            if observe {
                if withheld > 0 {
                    stall(&mut children);
                }
                runtime.suspension.gate_mut().unwrap().observer = Some(
                    GateWaitObserver::start_with_interval(
                        Arc::clone(&inspector),
                        active.attempt_id.clone(),
                        Duration::from_millis(20),
                    )
                    .unwrap(),
                );
                observe = false;
            }
            runtime.poll_gate_wait();
            let wait = runtime
                .suspension
                .gate()
                .expect("the agent was woken on evidence");
            assert!(wait.durable.outcome.is_none());
            assert!(store.read_chat_queued(&identity).unwrap().is_empty());
            if wait.observer.is_none() {
                withheld += 1;
                observe = true;
            }
            assert!(
                seeddesk_test_seal::hang_guard::now() < deadline,
                "the observer reached no diagnostic wake"
            );
            std::thread::yield_now();
        }
        active.note_succeeded();
        drop(active);
        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_none());
        let queued = serde_json::to_string(&store.read_chat_queued(&identity).unwrap()).unwrap();
        assert!(queued.contains("Authoritative result: passed"), "{queued}");
        assert!(!queued.contains("same sleeping work processes"), "{queued}");
        drop(children);
    }

    #[test]
    fn parking_for_the_agent_resumes_with_the_verdict_over_evidence_sampled_before_it() {
        let (_temporary, mut runtime, active) = idle_provider_beside_a_running_gate(1898);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        let child = ReapedChild::sleep_infinity();
        active.note_process(
            child.0.id(),
            seeddesk_core::application_performance_protocol::ApplicationProcessRole::AuthoritativeGate,
        );
        tick_until_reaped(&mut runtime);
        let inspector = gate_inspector(&runtime);
        let observer = GateWaitObserver::start_with_interval(
            inspector,
            active.attempt_id.clone(),
            Duration::from_millis(20),
        )
        .unwrap();
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        assert!(
            observer.await_stopped(&|| seeddesk_test_seal::hang_guard::remaining(deadline)),
            "the observer reached no diagnostic wake"
        );
        runtime.suspension.gate_mut().unwrap().observer = Some(observer);
        active.note_succeeded();
        drop(active);
        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_none());
        let queued = serde_json::to_string(&store.read_chat_queued(&identity).unwrap()).unwrap();
        assert!(queued.contains("Authoritative result: passed"), "{queued}");
        assert!(!queued.contains("Repeated"), "{queued}");
        assert_eq!(store.read_chat_queued(&identity).unwrap().len(), 1);
        drop(child);
    }

    fn goal_turn(status: Option<&str>) -> serde_json::Value {
        match status {
            None => json!({"method": "turn/started", "params": {"threadId": RESUMED_THREAD,
                "turn": {"id": "goal-turn", "status": "inProgress", "items": []}}}),
            Some(status) => {
                json!({"method": "turn/completed", "params": {"threadId": RESUMED_THREAD,
                "turn": {"id": "goal-turn", "status": status, "items": []}}})
            }
        }
    }

    fn pictures_in(runtime: &ChatHostRuntime) -> usize {
        runtime
            .core
            .messages
            .iter()
            .filter(|message| message.text.contains("agent-picture-"))
            .count()
    }

    /// A resumed Codex thread starting its own turn must advance past epoch 0 (otherwise it reads
    /// as no turn and blocks pictures, parks, and prepared chats) and allow implicit parking on
    /// turn end.
    #[test]
    fn a_turn_a_resumed_codex_thread_begins_itself_sends_pictures_and_ends_into_a_park() {
        let (_temporary, mut runtime, active) = resumed_codex_beside_a_running_gate(1902);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        assert!(!runtime.requesting_turn_is_running());
        assert!(
            matches!(send_picture(&mut runtime), PicturePortalWireResponse::Rejected { reason }
                if reason.contains("no longer active")),
            "a fresh process runs no turn that could have sent it"
        );

        codex_says(&mut runtime, goal_turn(None), AgentClient::turn_active);
        assert_eq!(runtime.provider_turn_epoch(), 1);
        assert_eq!(runtime.core.status, ChatStatus::Waiting);
        assert!(runtime.requesting_turn_is_running());
        assert!(matches!(
            send_picture(&mut runtime),
            PicturePortalWireResponse::Sent
        ));
        assert_eq!(pictures_in(&runtime), 1);
        assert!(
            runtime.suspension.gate().is_none(),
            "a running turn answers for its own gate"
        );

        codex_says(&mut runtime, goal_turn(Some("completed")), |client| {
            !client.turn_active()
        });
        assert!(!runtime.requesting_turn_is_running());
        assert!(matches!(
            send_picture(&mut runtime),
            PicturePortalWireResponse::Rejected { .. }
        ));
        assert_eq!(pictures_in(&runtime), 1);
        tick_until_reaped(&mut runtime);
        let saved = store.read_gate_wait(&identity).unwrap().unwrap();
        assert!(saved.implicit);
        assert_eq!(saved.attempt_id, active.attempt_id);
    }

    #[test]
    fn a_turn_a_resumed_codex_thread_begins_itself_parks_on_its_gate() {
        let (_temporary, mut runtime, active) = resumed_codex_beside_a_running_gate(1903);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        codex_says(&mut runtime, goal_turn(None), AgentClient::turn_active);
        let gateway = Arc::clone(runtime.host.session.build_broker.vm_gateway());
        let tool = std::thread::spawn(move || gateway.answer(&inspection(true)));
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        let parked = poll_until_tool_done(&mut runtime, tool, deadline);
        assert_eq!(parked.outcome, VmPortalOutcome::Ok, "{parked:?}");
        assert_eq!(parked.data["parked"], true);
        let saved = store.read_gate_wait(&identity).unwrap().unwrap();
        assert!(!saved.implicit, "the agent asked for this park");
        assert_eq!(saved.attempt_id, active.attempt_id);
        for _ in 0..16 {
            runtime.poll_gate_wait();
        }
        assert!(
            runtime.host.session.runner.is_some(),
            "the turn that parked lost its provider before it ended"
        );
        codex_says(&mut runtime, goal_turn(Some("completed")), |client| {
            !client.turn_active()
        });
        tick_until_reaped(&mut runtime);
        assert!(runtime.host.session.runner.is_none());
    }

    /// A parked Flake Gate failure while its turn still runs must keep its exact failure and output
    /// tail even if a second attempt runs before turn end, never degrading to 'no longer
    /// observable'.
    #[test]
    fn parked_attempt_failure_survives_later_attempt_while_turn_keeps_running() {
        let (temporary, mut runtime, first) = idle_provider_beside_a_running_gate(1911);
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        first.mark_flake_gate();
        runtime.core.status = ChatStatus::Streaming;
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        let caller = Arc::clone(runtime.host.session.build_broker.vm_gateway());

        let tool = std::thread::spawn(move || caller.answer(&inspection(true)));
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        let parked = poll_until_tool_done(&mut runtime, tool, deadline);
        assert_eq!(parked.outcome, VmPortalOutcome::Ok, "{parked:?}");
        assert_eq!(parked.data["parked"], true);
        assert!(first.broker_owns_wait());
        assert!(runtime.suspension.gate().is_some_and(|wait| !wait.reaped));

        let first_attempt = first.attempt_id.clone();
        first.retain_broker_detail(
            "Flake Gate: Planning probe sandbox failed (status 1): fatal: not a tree object\n",
        );
        first.note_failed();
        drop(first);

        // Even if a second attempt starts and finishes before the host next
        // polls, the broker retains the parked attempt's completion alongside
        // `last_finished`.
        clock.advance(Duration::from_secs(5));
        let second = begin_active_build(&runtime);
        second.mark_flake_gate();
        second.note_phase("running", Some(&"b".repeat(40)));
        second.note_succeeded();
        drop(second);

        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_some_and(|wait| !wait.reaped));
        assert!(store.read_chat_queued(&identity).unwrap().is_empty());
        let saved = store.read_gate_wait(&identity).unwrap().unwrap();
        assert_eq!(saved.attempt_id, first_attempt);
        let saved_outcome = saved.outcome.as_deref().expect("verdict persisted early");
        assert!(saved_outcome.contains("did not pass"), "{saved_outcome}");
        assert!(
            saved_outcome.contains("Planning probe sandbox failed"),
            "{saved_outcome}"
        );

        runtime.core.status = ChatStatus::Ready;
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        poll_until_gate_cleared(&mut runtime, deadline, "parked wait did not reap and wake");
        assert!(runtime.host.session.runner.is_none());
        assert!(runtime.suspension.gate().is_none());
        let queued = store.read_chat_queued(&identity).unwrap();
        assert_eq!(queued.len(), 1, "{queued:?}");
        let rendered = serde_json::to_string(&queued).unwrap();
        assert!(rendered.contains(&first_attempt), "{rendered}");
        assert!(
            rendered.contains("Flake Gate finished") && rendered.contains("did not pass"),
            "{rendered}"
        );
        assert!(rendered.contains("fatal: not a tree object"), "{rendered}");
        assert!(
            !rendered.contains("no longer observable")
                && !rendered.contains("Repeated inspections could not cover"),
            "{rendered}"
        );
    }

    #[test]
    fn parked_turn_ending_while_later_attempt_runs_takes_over_without_killing_it() {
        let (temporary, mut runtime, first) = idle_provider_beside_a_running_gate(1912);
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        first.mark_flake_gate();
        runtime.core.status = ChatStatus::Streaming;
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        let caller = Arc::clone(runtime.host.session.build_broker.vm_gateway());

        let tool = std::thread::spawn(move || caller.answer(&inspection(true)));
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        assert_eq!(
            poll_until_tool_done(&mut runtime, tool, deadline).outcome,
            VmPortalOutcome::Ok
        );

        let first_attempt = first.attempt_id.clone();
        first.retain_broker_detail(
            "Flake Gate: Planning probe sandbox failed (status 1): fatal: not a tree object\n",
        );
        first.note_failed();
        drop(first);
        runtime.poll_gate_wait();

        clock.advance(Duration::from_secs(10));
        let second = begin_running_authoritative_gate(&runtime, &"b".repeat(40));
        let second_attempt = second.attempt_id.clone();
        assert!(!second.broker_owns_wait());

        runtime.core.status = ChatStatus::Ready;
        tick_until_reaped(&mut runtime);
        assert!(runtime.host.session.runner.is_none());
        assert!(
            second.broker_owns_wait(),
            "Mutator must adopt the running later attempt before reaping the turn"
        );
        assert_eq!(
            second.cancellation.load(Ordering::Acquire),
            0,
            "reaping the parked turn must not cancel the later running attempt"
        );
        assert!(store.read_chat_queued(&identity).unwrap().is_empty());
        let saved = store.read_gate_wait(&identity).unwrap().unwrap();
        assert!(saved.implicit);
        assert_eq!(saved.attempt_id, second_attempt);
        let earlier = saved
            .earlier_outcome
            .as_ref()
            .expect("earlier parked verdict must be preserved durably");
        assert_eq!(earlier.attempt_id, first_attempt);
        assert!(
            earlier.outcome.contains("Planning probe sandbox failed"),
            "{:?}",
            earlier.outcome
        );

        clock.advance(Duration::from_secs(15));
        second.note_succeeded();
        drop(second);
        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_none());
        assert!(store.read_gate_wait(&identity).unwrap().is_none());
        let queued = store.read_chat_queued(&identity).unwrap();
        assert_eq!(queued.len(), 1, "{queued:?}");
        let rendered = serde_json::to_string(&queued).unwrap();
        assert!(rendered.contains(&first_attempt), "{rendered}");
        assert!(rendered.contains("fatal: not a tree object"), "{rendered}");
        assert!(rendered.contains(&second_attempt), "{rendered}");
        assert!(
            rendered.contains("Authoritative result: passed"),
            "{rendered}"
        );
        assert!(!rendered.contains("no longer observable"), "{rendered}");
    }

    /// While an accepted park waits for turn end, both the build broker socket and MCP gateway must
    /// refuse new builds/tools for all providers (including Codex, which lacks a `PreToolUse` hook)
    /// until reaped.
    #[test]
    fn accepted_park_refuses_client_builds_and_mcp_tools_until_reaped() {
        use std::io::{Read as _, Write as _};
        use std::os::unix::net::UnixStream;

        let (_temporary, mut runtime, active) = resumed_codex_beside_a_running_gate(1913);
        codex_says(&mut runtime, goal_turn(None), AgentClient::turn_active);
        let gateway = Arc::clone(runtime.host.session.build_broker.vm_gateway());

        let caller = Arc::clone(&gateway);
        let tool = std::thread::spawn(move || caller.answer(&inspection(true)));
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        assert_eq!(
            poll_until_tool_done(&mut runtime, tool, deadline).outcome,
            VmPortalOutcome::Ok
        );
        assert!(runtime.suspension.gate().is_some_and(|wait| !wait.reaped));

        // Even after the parked attempt finishes while the turn is still open,
        // the broker refuses every new client gate/Flake Gate/diagnostic and
        // the gateway refuses every MCP tool call.
        active.note_failed();
        drop(active);
        runtime.poll_gate_wait();

        for request in [
            crate::vm_bridge::VmToolRequest::Status,
            inspection(false),
            inspection(true),
        ] {
            let reply = gateway.answer(&request);
            assert_eq!(reply.outcome, VmPortalOutcome::Refused, "{reply:?}");
            assert_eq!(reply.summary, super::super::parked_turn::ALREADY_PARKED);
        }

        let access = runtime.host.session.build_broker.access().clone();
        let requests = [
            (
                "acceptance",
                crate::gate::build_broker_request(&access.credential, BuildRequestKind::Acceptance),
            ),
            (
                "flake_gate",
                crate::gate::build_broker_request(&access.credential, BuildRequestKind::FlakeGate),
            ),
            (
                "focused_command",
                crate::gate::build_broker_request_for(
                    &access.credential,
                    &crate::AuthenticatedBuildRequest::focused(
                        crate::gate::FocusedCommand::parse("echo parked-test").unwrap(),
                    ),
                ),
            ),
        ];
        for (label, wire) in requests {
            let mut client = UnixStream::connect(&access.socket_path).unwrap();
            client.write_all(&wire).unwrap();
            client.shutdown(std::net::Shutdown::Write).unwrap();
            let mut reply = Vec::new();
            client.read_to_end(&mut reply).unwrap();
            let text = String::from_utf8_lossy(&reply);
            assert!(
                text.contains(super::super::parked_turn::PARKED_TURN_BUILD_REFUSAL),
                "{label}: {text}"
            );
        }

        codex_says(&mut runtime, goal_turn(Some("completed")), |client| {
            !client.turn_active()
        });
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        poll_until_gate_cleared(&mut runtime, deadline, "parked wait did not reap and wake");
        assert!(runtime.host.session.runner.is_none());
        assert!(
            !runtime
                .host
                .session
                .build_broker
                .build_state()
                .parked_turn_finishing
        );
        assert_eq!(
            gateway.answer(&inspection(false)).outcome,
            VmPortalOutcome::Ok
        );
    }

    #[test]
    fn detached_attempt_finishing_before_turn_end_delivers_owed_result_once_and_respects_acknowledgements(
    ) {
        let (_temporary, mut runtime, first) =
            idle_provider_beside_a_running_attempt(1914, BuildRequestKind::FocusedCommand);
        let identity = runtime.host.session.workspace.identity.clone();
        assert!(runtime
            .core
            .push_user_message("Record the scene and continue."));
        runtime.core.status = ChatStatus::Streaming;

        let first_attempt = first.attempt_id.clone();
        let diagnostic_log = runtime
            .host
            .session
            .workspace
            .path
            .join(format!(".artifacts/diagnostic-output/{first_attempt}.log"));
        runtime
            .host
            .session
            .build_broker
            .build_state
            .lock()
            .unwrap()
            .active
            .as_mut()
            .unwrap()
            .output_log = Some(diagnostic_log.clone());
        // `idle_provider_beside_a_running_attempt` pre-detaches diagnostics;
        // start this test from an unparked client-owned attempt.
        first.detached.store(false, Ordering::Release);
        first.note_client_disconnected();
        first.retain_broker_detail("scene rendered cleanly\n");
        first.note_exit_status(
            <std::process::ExitStatus as std::os::unix::process::ExitStatusExt>::from_raw(0),
        );
        first.note_succeeded();
        drop(first);

        assert!(runtime.has_owed_gate_completion());
        runtime.poll_gate_wait();
        assert!(runtime.has_owed_gate_completion());

        runtime.core.status = ChatStatus::Ready;
        let expected_revision = runtime.revision;
        let retire = answer_ipc_command(
            &mut runtime,
            "11111111-2222-4333-8444-555555551914",
            ChatHostWireCommand::Retire { expected_revision },
        );
        assert!(
            matches!(
                retire.payload,
                Some(ChatHostWirePayload::Command {
                    accepted: false,
                    ..
                })
            ),
            "detached retirement must defer while an owed completion stands: {retire:?}"
        );

        let messages_before = runtime.core.messages.len();
        runtime.poll_gate_wait();
        assert!(!runtime.has_owed_gate_completion());
        assert_eq!(runtime.core.messages.len(), messages_before + 1);
        let delivered = runtime.core.messages.last().unwrap().text.clone();
        assert!(delivered.contains(&first_attempt), "{delivered}");
        assert!(
            delivered.contains(&diagnostic_log.display().to_string()),
            "{delivered}"
        );
        assert!(delivered.contains("shell client exited"), "{delivered}");

        runtime.core.status = ChatStatus::Ready;
        if let Some(runner) = runtime.host.session.runner.as_mut() {
            runner.delivery_in_flight = None;
            runner.pending.clear();
        }
        runtime
            .host
            .session
            .ownership
            .store
            .write_chat_queued(&identity, &[])
            .unwrap();
        let messages_after_first = runtime.core.messages.len();
        runtime.poll_gate_wait();
        assert_eq!(runtime.core.messages.len(), messages_after_first);

        runtime.core.status = ChatStatus::Streaming;
        let second = begin_active_build(&runtime);
        let second_attempt = second.attempt_id.clone();
        second.note_phase("running", Some(&"b".repeat(40)));
        second.note_client_disconnected();
        second.note_succeeded();
        drop(second);
        assert!(runtime.has_owed_gate_completion());
        let gateway = Arc::clone(runtime.host.session.build_broker.vm_gateway());
        let idle = gateway.answer(&inspection(false));
        assert_eq!(idle.outcome, VmPortalOutcome::Ok, "{idle:?}");
        assert_eq!(idle.data["last_attempt"]["attempt_id"], second_attempt);
        assert!(!runtime.has_owed_gate_completion());
        runtime.core.status = ChatStatus::Ready;
        runtime.poll_gate_wait();
        assert_eq!(runtime.core.messages.len(), messages_after_first);

        // Case C: `mark_done(true)` also clears any owed completion so ending
        // the turn does not re-wake a finished chat.
        runtime.core.status = ChatStatus::Streaming;
        let third = begin_active_build(&runtime);
        third.note_phase("running", Some(&"c".repeat(40)));
        third.note_client_disconnected();
        third.note_succeeded();
        drop(third);
        assert!(runtime.has_owed_gate_completion());
        let marked = runtime.mark_done(true).unwrap();
        assert_eq!(marked.outcome, VmPortalOutcome::Ok, "{marked:?}");
        assert!(!runtime.has_owed_gate_completion());
        runtime.core.status = ChatStatus::Ready;
        runtime.poll_gate_wait();
        assert_eq!(runtime.core.messages.len(), messages_after_first);
        reap_portal_requester(&mut runtime);
    }

    #[test]
    fn explicit_stop_cancels_unparked_attempt_and_clears_owed_completion_but_keeps_preview_build() {
        let mut rig = HostTestRig::single(1915);
        let owed = rig.begin_active_build();
        owed.note_phase("running", Some(&"a".repeat(40)));
        owed.note_client_disconnected();
        owed.note_succeeded();
        drop(owed);
        assert!(rig.runtime.has_owed_gate_completion());

        let active = rig.begin_active_build();
        active.note_phase("running", Some(&"b".repeat(40)));
        active.note_client_disconnected();
        // Starting a new client build already cleared the earlier owed result;
        // set up `abandon_gate_wait` on the live unparked build.
        rig.runtime.abandon_gate_wait().unwrap();
        assert!(
            active.cancelled(),
            "explicit Stop via abandon_gate_wait must cancel an active unparked attempt"
        );
        drop(active);

        let direct = rig.begin_active_build();
        direct.note_phase("running", Some(&"c".repeat(40)));
        direct.note_client_disconnected();
        rig.runtime.host.session.stop(&mut rig.runtime.core, true);
        assert!(
            direct.cancelled(),
            "explicit Stop via stop_with_claim must cancel an active unparked attempt"
        );
        drop(direct);

        let preview = rig.begin_active_build();
        preview.mark_diagnostic(DiagnosticOperation {
            operation: "preview_build".to_owned(),
            vm_case: None,
            vm_selection: None,
            command: None,
            inputs: None,
            fresh_install: None,
        });
        rig.runtime.abandon_gate_wait().unwrap();
        rig.runtime.host.session.stop(&mut rig.runtime.core, true);
        assert!(
            !preview.cancelled(),
            "Stop must not cancel a person-triggered PreviewBuild"
        );
        drop(preview);
    }

    #[test]
    fn unexpected_provider_exit_cancels_unparked_attempt_without_affecting_parked_wait() {
        let (_temporary, mut runtime, unparked) = idle_provider_beside_a_running_gate(1916);
        runtime.core.status = ChatStatus::Streaming;
        unparked.note_client_disconnected();
        // Kill the mock `/bin/cat` child directly so the provider process exits
        // unexpectedly without `runner.terminate(...)` being called.
        claude_client_mut(&mut runtime)
            .process
            .child
            .kill()
            .unwrap();
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        assert!(
            step_until(
                &mut runtime,
                deadline,
                |rt| rt.tick(),
                |_| unparked.cancelled(),
            ),
            "unexpected provider exit did not cancel the unparked gate"
        );
        drop(unparked);

        let (_temporary, mut parked_runtime, parked) = idle_provider_beside_a_running_gate(1917);
        parked_runtime.core.status = ChatStatus::Streaming;
        let durable = test_durable_gate_wait(&parked.attempt_id);
        parked_runtime
            .host
            .session
            .ownership
            .store
            .write_gate_wait(&parked_runtime.host.session.workspace.identity, &durable)
            .unwrap();
        parked_runtime
            .suspension
            .set_gate(Some(GateWait {
                reaped: false,
                ..test_gate_wait(durable)
            }))
            .unwrap();
        claude_client_mut(&mut parked_runtime)
            .process
            .child
            .kill()
            .unwrap();
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        assert!(
            step_until(
                &mut parked_runtime,
                deadline,
                |rt| rt.tick(),
                |rt| {
                    rt.host
                        .session
                        .runner
                        .as_ref()
                        .is_none_or(|runner| runner.stream_ended)
                },
            ),
            "parked provider did not observe exit"
        );
        assert!(
            !parked.cancelled(),
            "a parked gate must survive provider exit"
        );
        drop(parked);
    }

    #[test]
    fn explicitly_parked_focused_diagnostic_resumes_while_earlier_commit_is_merged() {
        for (chat_id, accepted_revision) in [(1940, Some("b".repeat(40))), (1941, None)] {
            let (_temporary, mut runtime, active) =
                idle_provider_beside_a_running_attempt(chat_id, BuildRequestKind::FocusedCommand);
            runtime.core.status = ChatStatus::Streaming;
            runtime.merge_indicator_observed = true;
            runtime.merge_indicator = Some(ChatMergeIndicator::Merged);
            runtime.merge_accepted_revision = accepted_revision;
            let identity = runtime.host.session.workspace.identity.clone();
            let store = runtime.host.session.ownership.store.clone();
            let caller = Arc::clone(runtime.host.session.build_broker.vm_gateway());

            let tool = std::thread::spawn(move || caller.answer(&inspection(true)));
            let parked = answered_then_reaped_once_the_turn_ends(&mut runtime, tool);
            assert_eq!(parked.outcome, VmPortalOutcome::Ok, "{parked:?}");
            assert_eq!(parked.data["parked"], true);

            let attempt_id = active.attempt_id.clone();
            active.note_exit_status(
                <std::process::ExitStatus as std::os::unix::process::ExitStatusExt>::from_raw(0),
            );
            active.note_succeeded();
            drop(active);

            runtime.poll_gate_wait();
            assert!(runtime.suspension.gate().is_none());
            assert!(store.read_gate_wait(&identity).unwrap().is_none());
            let queued = store.read_chat_queued(&identity).unwrap();
            assert_eq!(queued.len(), 1, "chat {chat_id}: {queued:?}");
            let rendered = serde_json::to_string(&queued).unwrap();
            assert!(rendered.contains(&attempt_id), "{rendered}");
            assert!(rendered.contains("focused command"), "{rendered}");
            assert!(!runtime
                .core
                .messages
                .iter()
                .any(|message| message.text == MERGED_CHAT_NOT_RESUMED));
        }

        // A recovered diagnostic wait also resumes without waiting on the merge stage report.
        let mut rig = HostTestRig::single(1942);
        let durable = DurableGateWait {
            diagnostic: Some(DiagnosticOperation {
                inputs: None,
                operation: "focused_command".to_owned(),
                vm_case: None,
                vm_selection: None,
                command: Some("make -C apps/notes unit".to_owned()),
                fresh_install: None,
            }),
            ..test_durable_gate_wait("c".repeat(32))
        };
        assert!(!rig.runtime.merge_indicator_observed);
        install_recovered_gate(&mut rig.runtime, &rig.store, &rig.identity, &durable);
        rig.runtime.poll_gate_wait();
        assert!(rig.runtime.suspension.gate().is_none());
        let queued = rig.queued();
        assert_eq!(queued.len(), 1, "{queued:?}");
        assert!(serde_json::to_string(&queued)
            .unwrap()
            .contains(&durable.attempt_id));
    }

    #[test]
    fn implicitly_parked_and_owed_focused_diagnostics_resume_while_earlier_commit_is_merged() {
        // Case A: implicitly parked focused command resumes even when Merged matches HEAD (dirty
        // edits atop the earlier integrated commit).
        let (_temporary, mut runtime, active) =
            idle_provider_beside_a_running_attempt(1943, BuildRequestKind::FocusedCommand);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        runtime.merge_indicator_observed = true;
        runtime.merge_indicator = Some(ChatMergeIndicator::Merged);
        runtime.merge_accepted_revision = Some("b".repeat(40));
        tick_until_reaped(&mut runtime);
        let saved = store.read_gate_wait(&identity).unwrap().unwrap();
        assert!(saved.implicit);
        assert!(saved.diagnostic.is_some());
        let attempt_id = active.attempt_id.clone();
        active.note_exit_status(
            <std::process::ExitStatus as std::os::unix::process::ExitStatusExt>::from_raw(0),
        );
        active.note_succeeded();
        drop(active);
        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_none());
        assert!(store.read_gate_wait(&identity).unwrap().is_none());
        let queued = store.read_chat_queued(&identity).unwrap();
        assert_eq!(queued.len(), 1, "{queued:?}");
        let rendered = serde_json::to_string(&queued).unwrap();
        assert!(rendered.contains(&attempt_id), "{rendered}");
        assert!(rendered.contains("focused command"), "{rendered}");
        assert!(!runtime
            .core
            .messages
            .iter()
            .any(|message| message.text == MERGED_CHAT_NOT_RESUMED));

        // Case B: owed completion for a detached focused diagnostic delivers while Merged matches
        // HEAD, whereas an owed authoritative gate delivers for a newer commit and still withholds
        // for the exact merged commit.
        let (_temporary, mut runtime, first) =
            idle_provider_beside_a_running_attempt(1944, BuildRequestKind::FocusedCommand);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        assert!(runtime
            .core
            .push_user_message("Validate the next change with a focused test."));
        runtime.merge_indicator_observed = true;
        runtime.merge_indicator = Some(ChatMergeIndicator::Merged);
        runtime.merge_accepted_revision = Some("b".repeat(40));
        runtime.core.status = ChatStatus::Streaming;

        let first_attempt = first.attempt_id.clone();
        first.detached.store(false, Ordering::Release);
        first.note_client_disconnected();
        first.note_exit_status(
            <std::process::ExitStatus as std::os::unix::process::ExitStatusExt>::from_raw(0),
        );
        first.note_succeeded();
        drop(first);
        assert!(runtime.has_owed_gate_completion());

        runtime.core.status = ChatStatus::Ready;
        let messages_before = runtime.core.messages.len();
        runtime.poll_gate_wait();
        assert!(!runtime.has_owed_gate_completion());
        assert_eq!(runtime.core.messages.len(), messages_before + 1);
        let delivered = runtime.core.messages.last().unwrap().text.clone();
        assert!(delivered.contains(&first_attempt), "{delivered}");
        assert!(delivered.contains("focused command"), "{delivered}");

        let clear_delivery = |rt: &mut ChatHostRuntime| {
            rt.core.status = ChatStatus::Ready;
            if let Some(runner) = rt.host.session.runner.as_mut() {
                runner.delivery_in_flight = None;
                runner.pending.clear();
            }
            store.write_chat_queued(&identity, &[]).unwrap();
        };
        clear_delivery(&mut runtime);

        // Owed authoritative gate on a newer commit while an earlier commit is Merged delivers.
        runtime.merge_accepted_revision = None;
        runtime.core.status = ChatStatus::Streaming;
        let second = begin_active_build(&runtime);
        let second_attempt = second.attempt_id.clone();
        second.note_phase("running", Some(&"c".repeat(40)));
        second.note_client_disconnected();
        second.note_succeeded();
        drop(second);
        assert!(runtime.has_owed_gate_completion());
        runtime.core.status = ChatStatus::Ready;
        let messages_before = runtime.core.messages.len();
        runtime.poll_gate_wait();
        assert!(!runtime.has_owed_gate_completion());
        assert_eq!(runtime.core.messages.len(), messages_before + 1);
        assert!(runtime
            .core
            .messages
            .last()
            .unwrap()
            .text
            .contains(&second_attempt));

        clear_delivery(&mut runtime);

        // Owed authoritative gate on the exact merged commit is withheld and cleared.
        let exact_merged = "d".repeat(40);
        runtime.merge_accepted_revision = Some(exact_merged.clone());
        runtime.core.status = ChatStatus::Streaming;
        let third = begin_active_build(&runtime);
        third.note_phase("running", Some(&exact_merged));
        third.note_client_disconnected();
        third.note_succeeded();
        drop(third);
        assert!(runtime.has_owed_gate_completion());
        runtime.core.status = ChatStatus::Ready;
        let messages_before = runtime.core.messages.len();
        runtime.poll_gate_wait();
        assert!(!runtime.has_owed_gate_completion());
        assert_eq!(runtime.core.messages.len(), messages_before);
        reap_portal_requester(&mut runtime);
    }

    #[test]
    fn authoritative_and_flake_gates_resume_for_newer_commit_and_withhold_exact_merged_commit() {
        let gated_commit = "b".repeat(40);

        // Authoritative gates on a newer commit resume whether the frontend cleared
        // accepted_revision (None) or still reports the earlier merged commit, and Flake Gates on
        // a newer commit resume as well.
        for (chat_id, flake_gate, accepted_revision) in [
            (1945, false, None),
            (1946, false, Some("a".repeat(40))),
            (1947, true, None),
        ] {
            let (_temporary, mut runtime, active) = idle_provider_beside_a_running_gate(chat_id);
            if flake_gate {
                active.mark_flake_gate();
            }
            runtime.core.status = ChatStatus::Streaming;
            runtime.merge_indicator_observed = true;
            runtime.merge_indicator = Some(ChatMergeIndicator::Merged);
            runtime.merge_accepted_revision = accepted_revision;
            let identity = runtime.host.session.workspace.identity.clone();
            let store = runtime.host.session.ownership.store.clone();
            let caller = Arc::clone(runtime.host.session.build_broker.vm_gateway());

            let tool = std::thread::spawn(move || caller.answer(&inspection(true)));
            let parked = answered_then_reaped_once_the_turn_ends(&mut runtime, tool);
            assert_eq!(parked.outcome, VmPortalOutcome::Ok, "{parked:?}");

            let attempt_id = active.attempt_id.clone();
            active.note_succeeded();
            drop(active);

            runtime.poll_gate_wait();
            assert!(runtime.suspension.gate().is_none());
            assert!(store.read_gate_wait(&identity).unwrap().is_none());
            let queued = store.read_chat_queued(&identity).unwrap();
            assert_eq!(queued.len(), 1, "chat {chat_id}: {queued:?}");
            let rendered = serde_json::to_string(&queued).unwrap();
            assert!(rendered.contains(&attempt_id), "{rendered}");
            assert!(rendered.contains(&gated_commit), "{rendered}");
            if flake_gate {
                assert!(rendered.contains("Flake Gate finished"), "{rendered}");
            } else {
                assert!(
                    rendered.contains("Authoritative result: passed"),
                    "{rendered}"
                );
            }
            assert!(!runtime
                .core
                .messages
                .iter()
                .any(|message| message.text == MERGED_CHAT_NOT_RESUMED));
        }

        // Authoritative gate on the exact commit that is Merged still withholds with
        // MERGED_CHAT_NOT_RESUMED.
        let (_temporary, mut runtime, active) = idle_provider_beside_a_running_gate(1948);
        runtime.core.status = ChatStatus::Streaming;
        runtime.merge_indicator_observed = true;
        runtime.merge_indicator = Some(ChatMergeIndicator::Merged);
        runtime.merge_accepted_revision = Some(gated_commit);
        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        let caller = Arc::clone(runtime.host.session.build_broker.vm_gateway());

        let tool = std::thread::spawn(move || caller.answer(&inspection(true)));
        let parked = answered_then_reaped_once_the_turn_ends(&mut runtime, tool);
        assert_eq!(parked.outcome, VmPortalOutcome::Ok, "{parked:?}");
        let wait_id = store.read_gate_wait(&identity).unwrap().unwrap().id;

        active.note_succeeded();
        drop(active);

        runtime.poll_gate_wait();
        assert!(runtime.suspension.gate().is_none());
        assert!(store.read_gate_wait(&identity).unwrap().is_none());
        assert!(store.read_chat_queued(&identity).unwrap().is_empty());
        assert!(!runtime.recover_pending_provider_if_due());
        assert!(runtime.host.session.runner.is_none());
        let item = format!("gate-wait:{wait_id}");
        let notice = runtime
            .core
            .messages
            .iter()
            .find(|message| message.item_id.as_deref() == Some(item.as_str()))
            .expect("merged notice");
        assert_eq!(notice.text, MERGED_CHAT_NOT_RESUMED);
    }
}

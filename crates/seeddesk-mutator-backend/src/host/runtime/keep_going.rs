//! A chat host carrying out Keep Going (`crate::keep_going`): reminding an
//! agent that came to rest of its goal, its brake, the agent's way out, and
//! the accepted work an agent that never rests hands the Merge Manager.

use super::ChatHostRuntime;
use crate::host::wake::WakeCause;
use crate::keep_going::{
    brake_notice, left_notice, reminder_text, KeepGoingMergeStep, LEAVE_TOOL_NAME, QUICK_REMINDER,
    QUICK_REMINDERS_LIMIT, SUBMIT_TOOL_NAME,
};
use crate::landing_wait::{LandedRepository, Submission};
use crate::question_routing::QuestionToolRequest;
use crate::questions::QuestionState;
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use crate::{
    diagnostic_line, CandidateAction, CandidateApprovalAuthorization, CandidateApprovalRequest,
    CandidateRequest, HotReloadEligibility, KeepGoingChange, KeepGoingSetting, KeptApproval,
    KeptSubmission, TranscriptRecord,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

/// The transcript items Keep Going reminders are recorded under; each one is
/// new, because every reminder is a message of its own.
pub(in crate::host::runtime) const KEEP_GOING_REMINDER_ITEM_PREFIX: &str = "keep-going-reminder:";

const REMINDER_RETRY: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
struct LastReminder {
    at: Instant,
    heads: (String, Vec<(String, String)>),
    /// The transcript position right after the reminder: a message of the
    /// person's beyond it means they took part, which is no idle reminder.
    transcript_end: usize,
}

#[derive(Default)]
pub struct KeepGoingRuntime {
    /// The setting as last read, or `None` until a store change asks for a
    /// read: an agent at work makes many ticks, and the sidecar changes
    /// rarely.
    setting: Option<KeepGoingSetting>,
    pub dirty: bool,
    last_reminder: Option<LastReminder>,
    quick_reminders: u32,
    /// The questions of this chat's agent still waiting for an answer that a
    /// reminder already named: each set of them is named once.
    reminded_questions: BTreeSet<String>,
    retry_at: Option<Instant>,
    /// Where the Merge Manager is, as the last window that asked for this
    /// chat's snapshot named it.
    pub manager_socket: Option<std::path::PathBuf>,
    /// The accepted work this chat submitted that waits for the person's
    /// press, as last read or written. Only this chat's host writes it.
    pub kept: Option<KeptSubmission>,
    kept_read: bool,
}

impl KeepGoingRuntime {
    pub fn new() -> Self {
        Self {
            dirty: true,
            ..Self::default()
        }
    }
}

impl ChatHostRuntime {
    fn keep_going_setting(&mut self) -> KeepGoingSetting {
        if self.keep_going.dirty || self.keep_going.setting.is_none() {
            self.keep_going.dirty = false;
            let store = &self.host.session.ownership.store;
            let identity = &self.host.session.workspace.identity;
            // An unreadable setting is off.
            self.keep_going.setting = Some(store.read_keep_going(identity).unwrap_or_default());
        }
        self.keep_going.setting.clone().unwrap_or_default()
    }

    pub(in crate::host::runtime) fn kept_submission(&mut self) -> Option<KeptSubmission> {
        if !self.keep_going.kept_read {
            self.keep_going.kept_read = true;
            let store = &self.host.session.ownership.store;
            let identity = &self.host.session.workspace.identity;
            self.keep_going.kept = store.read_kept_submission(identity).ok().flatten();
        }
        self.keep_going.kept.clone()
    }

    /// Whether the agent has come to rest with nothing about to start
    /// another turn: not parked, no card or message waiting on it, no gate
    /// or diagnostic of its own running, and not stopped by the person.
    fn keep_going_agent_rests(&self) -> bool {
        self.agent_rests()
            && !self.refresh_before_dispatch
            && !self.provider_parked()
            && self.suspension.pending_landing().is_none()
            && self.pending_prepared_chat.is_none()
            && self.pending_diagnostic.is_none()
            && self.pending_soak.is_none()
            && self.retarget_preparation.is_none()
            && self.shutdown_requested_at.is_none()
            && self.automatic_sync_pending.is_none()
            && self.core.usage_limit.is_none()
            && self.host.session.scripted_turn.is_none()
            && !self.host.session.build_broker.build_in_progress()
            && self.core.has_agent_input()
            && !self.person_stopped()
    }

    fn keep_going_heads(&self) -> (String, Vec<(String, String)>) {
        let assessment = &self.host.session.workspace_assessment;
        (assessment.head_oid.clone(), assessment.app_heads())
    }

    /// Remind the agent of its Keep Going goal once it comes to rest, or
    /// switch Keep Going off when the agent keeps stopping straight after
    /// each reminder without changing anything.
    pub(in crate::host::runtime) fn watch_keep_going(&mut self) {
        if let Err(error) = self.watch_keep_going_steps() {
            let _ = diagnostic_line(format!(
                "mutator_keep_going_failed chat={} reason={}\n",
                self.host.session.workspace.identity,
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
    }

    fn watch_keep_going_steps(&mut self) -> Result<()> {
        // Read once, so every snapshot after the first tick can show it.
        self.kept_submission();
        let setting = self.keep_going_setting();
        if !setting.enabled {
            self.keep_going.last_reminder = None;
            self.keep_going.quick_reminders = 0;
            self.keep_going.reminded_questions.clear();
            return Ok(());
        }
        if !self.keep_going_agent_rests() {
            return Ok(());
        }
        let now = seeddesk_core::clock::behaviour();
        if self.keep_going.retry_at.is_some_and(|at| now < at) {
            return Ok(());
        }
        let store = self.host.session.ownership.store.clone();
        let identity = self.own_identity();
        // Read now, not from the cached setting: archiving is the one thing
        // that must never be missed.
        if store.read_chat_archived(&identity)
            || store.read_chat_deleting(&identity)
            || crate::coordination::quarantine_refusal(&store, &identity).is_some()
        {
            return Ok(());
        }
        let open_questions = self
            .core
            .questions
            .cards
            .iter()
            .filter(|card| card.state == QuestionState::Pending)
            .map(|card| card.key.clone())
            .collect::<BTreeSet<_>>();
        if !open_questions.is_empty()
            && open_questions.is_subset(&self.keep_going.reminded_questions)
        {
            // The agent was reminded once while these questions waited, and
            // came to rest again: it waits for their answers, which wake it.
            return Ok(());
        }
        let heads = self.keep_going_heads();
        if let Some(last) = &self.keep_going.last_reminder {
            let person_wrote = self
                .core
                .messages
                .iter()
                .skip(
                    last.transcript_end
                        .saturating_sub(self.core.transcript_base),
                )
                .any(|message| message.speaker == crate::Speaker::User);
            let quick = !person_wrote
                && now.saturating_duration_since(last.at) < QUICK_REMINDER
                && last.heads == heads;
            if quick {
                self.keep_going.quick_reminders += 1;
            } else {
                self.keep_going.quick_reminders = 0;
            }
        }
        if self.keep_going.quick_reminders >= QUICK_REMINDERS_LIMIT {
            store.change_keep_going(&identity, &KeepGoingChange::SwitchOff)?;
            self.keep_going.setting = Some(KeepGoingSetting {
                enabled: false,
                goal: setting.goal.clone(),
            });
            self.keep_going.last_reminder = None;
            self.keep_going.quick_reminders = 0;
            self.core.apply_and_record(TranscriptRecord::Failure {
                text: brake_notice(),
                at_unix_ms: Some(crate::now_unix_ms()),
            });
            self.revision = self.revision.wrapping_add(1).max(1);
            let _ = diagnostic_line(format!("mutator_keep_going_braked chat={identity}\n"));
            return Ok(());
        }
        let item = format!(
            "{KEEP_GOING_REMINDER_ITEM_PREFIX}{}",
            uuid::Uuid::new_v4().simple()
        );
        let text = reminder_text(setting.goal_text(), open_questions.len());
        match self.hand_own_agent(WakeCause::KeepGoing, &item, &text) {
            Ok(()) => {
                self.keep_going.retry_at = None;
                self.keep_going.reminded_questions = open_questions;
                self.keep_going.last_reminder = Some(LastReminder {
                    at: now,
                    heads,
                    transcript_end: self.core.transcript_base + self.core.messages.len(),
                });
                self.revision = self.revision.wrapping_add(1).max(1);
                let _ = diagnostic_line(format!("mutator_keep_going_reminded chat={identity}\n"));
            }
            Err(error) => {
                self.keep_going.retry_at = Some(now + REMINDER_RETRY);
                let _ = diagnostic_line(format!(
                    "mutator_keep_going_deferred chat={identity} reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
        Ok(())
    }

    pub(in crate::host::runtime) fn leave_keep_going(
        &mut self,
        reason: &str,
    ) -> Result<VmPortalReply> {
        let store = self.host.session.ownership.store.clone();
        let identity = self.own_identity();
        ensure!(
            store.keep_going_enabled(&identity),
            "Keep Going is not on for this chat, so there is nothing to leave"
        );
        let changed = store.change_keep_going(&identity, &KeepGoingChange::SwitchOff)?;
        self.keep_going.setting = Some(changed);
        self.keep_going.last_reminder = None;
        self.keep_going.quick_reminders = 0;
        self.core.apply_and_record(TranscriptRecord::Failure {
            text: left_notice(reason),
            at_unix_ms: Some(crate::now_unix_ms()),
        });
        self.revision = self.revision.wrapping_add(1).max(1);
        let _ = diagnostic_line(format!("mutator_keep_going_left chat={identity}\n"));
        Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            "Keep Going is off, and the person can read your reason in this chat. Nothing will remind you any more: end your turn with your report of what blocks you.",
            json!({"tool": LEAVE_TOOL_NAME, "keep_going": false}),
        ))
    }

    /// Take up an agent's `submit_accepted_work` call: check that the exact
    /// clean commit is accepted and may be merged, then hold the call until
    /// a window hands the work to the Merge Manager.
    pub(in crate::host::runtime) fn answer_keep_going_submission(
        &mut self,
        request: QuestionToolRequest,
    ) {
        let outcome = self.submit_keep_going_work();
        let _ = diagnostic_line(format!(
            "mutator_keep_going_submission chat={} outcome={}\n",
            self.host.session.workspace.identity,
            match &outcome {
                Ok(_) => "submitted",
                Err(_) => "refused",
            }
        ));
        let reply = match outcome {
            Ok((text, automatic)) => VmPortalReply::new(
                VmPortalOutcome::Ok,
                text,
                json!({"tool": SUBMIT_TOOL_NAME, "submitted": true, "automatic": automatic}),
            ),
            Err(error) => VmPortalReply::new(
                VmPortalOutcome::Refused,
                crate::bounded_chat_control_text(
                    &format!("Nothing was submitted: {error:#}"),
                    crate::MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
                ),
                json!({"tool": SUBMIT_TOOL_NAME}),
            ),
        };
        let _ = request.reply.try_send(reply);
    }

    /// What the agent's submission would hand over, or `None` when exactly
    /// that is already kept for the person's press.
    fn keep_going_submission_for_request(
        &mut self,
    ) -> Result<Option<(Submission, KeptApproval, bool)>> {
        ensure!(
            self.requesting_turn_is_running(),
            "the turn that made the call is no longer running"
        );
        let store = self.host.session.ownership.store.clone();
        let identity = self.own_identity();
        if let Some(reason) = crate::coordination::quarantine_refusal(&store, &identity) {
            bail!(reason);
        }
        ensure!(
            store.keep_going_enabled(&identity),
            "Keep Going is not on for this chat. Finish your turn as usual; the person merges what the gate accepted."
        );
        ensure!(
            self.host.session.workspace.parent_chat().is_none(),
            "a coordinator's child hands its work to its coordinator, never to the Merge Manager"
        );
        ensure!(
            self.host.session.subagent_handoff.is_none() && !self.carries_delegated_conflict(),
            "the Merge Manager already waits for this chat to resolve a conflict it returned; resolve it, gate the result, and it goes back by itself"
        );
        self.host.session.refresh_workspace();
        let assessment = self.host.session.workspace_assessment.clone();
        ensure!(
            !assessment.uncommitted()
                && !matches!(assessment.eligibility, HotReloadEligibility::CommitRequired),
            "a worktree of this chat holds uncommitted changes; commit them and gate the clean commit first"
        );
        ensure!(
            !matches!(
                assessment.eligibility,
                HotReloadEligibility::NoWorktree | HotReloadEligibility::NoChanges
            ) || assessment.has_app_commits(),
            "this chat has no commits that canonical does not already hold"
        );
        let action = crate::candidate_action_for_state(
            true,
            &assessment,
            self.host.session.build_readiness,
            None,
            self.merge_accepted_revision.as_deref(),
            self.core.merge_repair_state(),
            CandidateRequest::UnreviewedMerge,
        )
        .context(
            "make check has not accepted this exact clean commit, or the Merge Manager already holds it; run make check on it first",
        )?;
        let approval = match action {
            CandidateAction::MergeDocumentation => KeptApproval::Documentation,
            CandidateAction::MergeUnreviewed => {
                if matches!(
                    assessment.eligibility,
                    HotReloadEligibility::PreviewIncompatible { .. }
                        | HotReloadEligibility::PreviewUnavailable { .. }
                        | HotReloadEligibility::HotReloadable
                ) {
                    KeptApproval::Unreviewed
                } else {
                    KeptApproval::Stable
                }
            }
            _ => bail!("this exact accepted commit cannot be merged without the person's press"),
        };
        let submission = Submission {
            commit: assessment.head_oid.clone(),
            repositories: assessment
                .app_heads()
                .into_iter()
                .map(|(name, commit)| LandedRepository { name, commit })
                .collect(),
        };
        let mut automatic = crate::coordination::auto_merge_in_effect(&store, &identity);
        if automatic {
            let stops = seeddesk_workflow::preview_closure::root_code_stops_automatic_merges(
                &store.shared_state_directory,
            );
            if let Some(reason) = assessment.root_code_changes.automatic_merge_refusal(stops) {
                // Exactly what Auto merge does for a chat at rest: the mode
                // ends with its reason, and the person merges by hand.
                store.write_chat_auto_merge(&identity, false)?;
                crate::flake_hunt::leave_automatic(
                    &store.shared_state_directory,
                    &identity,
                    Some(reason.clone()),
                )?;
                self.core.apply_and_record(TranscriptRecord::Failure {
                    text: format!("Auto merge stopped. {reason}"),
                    at_unix_ms: Some(crate::now_unix_ms()),
                });
                automatic = false;
            }
        }
        if !automatic
            && self
                .kept_submission()
                .is_some_and(|kept| kept.submission == submission)
        {
            return Ok(None);
        }
        Ok(Some((submission, approval, automatic)))
    }

    pub(in crate::host::runtime) fn keep_going_retry_at(&self) -> Option<Instant> {
        self.keep_going.retry_at
    }

    pub(in crate::host::runtime) fn execute_keep_going_merge(
        &mut self,
        step: &KeepGoingMergeStep,
        socket: Option<&Path>,
    ) -> Result<String> {
        let socket = socket.context("the merge-manager interface is unavailable")?;
        match step {
            KeepGoingMergeStep::ApproveKept { proposal_id } => {
                let kept = self
                    .kept_submission()
                    .filter(|kept| kept.proposal_id == *proposal_id)
                    .context("that submitted work is no longer offered")?;
                let approved = match kept.approval {
                    KeptApproval::Stable => crate::approve_stable_proposal(
                        socket,
                        &kept.proposal_id,
                        &kept.submission.commit,
                    ),
                    KeptApproval::Unreviewed => crate::approve_unreviewed_proposal(
                        socket,
                        &kept.proposal_id,
                        &kept.submission.commit,
                    ),
                    KeptApproval::Documentation => crate::approve_documentation_proposal(
                        socket,
                        &kept.proposal_id,
                        &kept.submission.commit,
                    ),
                };
                // Approved or not, the offer is spent: the manager either
                // queued it, or it no longer waits there, and the agent
                // submits its next accepted work anyway.
                self.forget_kept_submission()?;
                match approved {
                    Ok(()) => Ok(format!(
                        "Queued the submitted commit {} for integration.",
                        crate::short_oid(&kept.submission.commit)
                    )),
                    Err(error) => {
                        self.core.apply_and_record(TranscriptRecord::Failure {
                            text: format!(
                                "The submitted work could not be merged: {error:#}. The agent submits its next accepted work again."
                            ),
                            at_unix_ms: Some(crate::now_unix_ms()),
                        });
                        Err(error)
                    }
                }
            }
        }
    }

    /// Hand this chat's exact accepted work to the Merge Manager the last
    /// window named, answering what the agent is told and whether it merges
    /// automatically. The agent's call is open meanwhile, so the worktree
    /// stays on the commit checked here.
    fn submit_keep_going_work(&mut self) -> Result<(String, bool)> {
        let Some((submission, approval, automatic)) = self.keep_going_submission_for_request()?
        else {
            return Ok((
                "This exact accepted work is already submitted and waits for the person's Merge press. Continue working.".to_owned(),
                false,
            ));
        };
        let socket = self.keep_going.manager_socket.clone().context(
            "no Mutator window has told this chat where the Merge Manager is yet; continue, and call this again after your next accepted gate",
        )?;
        let socket = socket.as_path();
        let assessment = self.host.session.workspace_assessment.clone();
        let (candidate, authorization) = match approval {
            KeptApproval::Documentation => (
                crate::freeze_documentation_candidate(
                    &self.host.session.workspace,
                    &self.host.session.build_broker,
                    &assessment,
                )?,
                CandidateApprovalAuthorization::DocumentationAcceptance,
            ),
            KeptApproval::Unreviewed | KeptApproval::Stable => (
                crate::freeze_unreviewed_candidate(
                    &self.host.session.workspace,
                    &self.host.session.build_broker,
                    &assessment,
                    if automatic {
                        CandidateRequest::AutomaticMerge
                    } else {
                        CandidateRequest::UnreviewedMerge
                    },
                )?,
                if approval == KeptApproval::Unreviewed {
                    CandidateApprovalAuthorization::ForcedBuildAttestation
                } else {
                    CandidateApprovalAuthorization::BuildAttestation
                },
            ),
        };
        let approval_request = CandidateApprovalRequest {
            automatic,
            socket_path: socket.to_owned(),
            workspace: self.host.session.workspace.clone(),
            model: self
                .core
                .repair_model()
                .context("the chat has no recorded model author")?,
            title: self
                .core
                .spoken_title
                .clone()
                .unwrap_or_else(|| crate::UNNAMED_PROPOSAL_TITLE.to_owned()),
            candidate,
            authorization,
        };
        let short = crate::short_oid(&submission.commit).to_owned();
        if automatic {
            let approved = crate::complete_candidate_approval(approval_request);
            let merged = approved.proposal_id.clone();
            approved.outcome.map_err(|failure| match failure {
                crate::CandidateApprovalFailure::PreviewInactive(error)
                | crate::CandidateApprovalFailure::Submission(error) => {
                    anyhow::anyhow!("submit proposal: {error}")
                }
                crate::CandidateApprovalFailure::Approval(error) => {
                    anyhow::anyhow!("approve submitted proposal: {error}")
                }
            })?;
            // Everything an older kept offer named is part of this commit's
            // history, so that offer is spent.
            self.retire_kept_submission(socket, merged.as_deref())?;
            return Ok((
                format!(
                    "Auto merge queued the accepted commit {short} for integration. Continue working."
                ),
                true,
            ));
        }
        let hot_reloadable = approval == KeptApproval::Unreviewed;
        let documentation_only = approval == KeptApproval::Documentation;
        let proposal_id =
            crate::submit_proposal(&approval_request, hot_reloadable, documentation_only)?;
        let previous = self.kept_submission();
        let kept = KeptSubmission {
            proposal_id: proposal_id.clone(),
            submission,
            approval,
        };
        self.host
            .session
            .ownership
            .store
            .write_kept_submission(&self.own_identity(), &kept)?;
        self.keep_going.kept = Some(kept);
        self.keep_going.kept_read = true;
        if let Some(previous) = previous.filter(|previous| previous.proposal_id != proposal_id) {
            // The newer commit carries everything the older one did.
            let _ = crate::withdraw_proposal(socket, &previous.proposal_id);
        }
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok((
            format!(
                "The accepted commit {short} waits for the person's Merge press, which the chat offers as Merge submitted work while you continue. A newer submission replaces it. Continue working."
            ),
            false,
        ))
    }

    /// Repeated submissions return the existing proposal ID, so merged may equal the kept proposal
    /// and must not be withdrawn.
    pub(in crate::host::runtime) fn retire_kept_submission(
        &mut self,
        socket: &Path,
        merged: Option<&str>,
    ) -> Result<()> {
        if let Some(kept) = self.kept_submission() {
            if merged != Some(kept.proposal_id.as_str()) {
                let _ = crate::withdraw_proposal(socket, &kept.proposal_id);
            }
            self.forget_kept_submission()?;
        }
        Ok(())
    }

    fn forget_kept_submission(&mut self) -> Result<()> {
        self.host
            .session
            .ownership
            .store
            .clear_kept_submission(&self.own_identity())?;
        self.keep_going.kept = None;
        self.keep_going.kept_read = true;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::questions::{Question, QuestionCard, QuestionOption};
    use crate::tests_prelude::*;

    const EPOCH: &str = "11111111-2222-4333-8444-555555555555";
    const NONCE: &str = "0123456789abcdef0123456789abcdef";
    const GOAL: &str = "Make the app start faster.";

    fn resting_runtime(
        id: u64,
    ) -> (
        tempfile::TempDir,
        &'static seeddesk_core::clock::harness::HarnessClock,
        ChatHostRuntime,
    ) {
        let (temporary, host, chat) = test_hosted_single_chat(id);
        let clock = crate::hosted_hooks::harness_clock(temporary.path());
        let mut runtime = test_chat_host_runtime(host, chat, EPOCH, NONCE, &format!("i-{id}.sock"));
        assert!(runtime.core.apply_and_record(TranscriptRecord::User {
            item: None,
            text: "Make the app faster, and keep at it.".to_owned(),
            at_unix_ms: None,
        }));
        runtime.core.has_agent_input_ever = true;
        runtime.core.status = crate::ChatStatus::Ready;
        runtime.host.session.retains_dormant_build = false;
        switch_on(&runtime);
        (temporary, clock, runtime)
    }

    fn switch_on(runtime: &ChatHostRuntime) {
        runtime
            .host
            .session
            .ownership
            .store
            .change_keep_going(
                &runtime.own_identity(),
                &KeepGoingChange::SwitchOn {
                    goal: GOAL.to_owned(),
                },
            )
            .unwrap();
    }

    fn reminders(runtime: &ChatHostRuntime) -> Vec<String> {
        runtime
            .host
            .session
            .ownership
            .store
            .read_chat_queued(&runtime.own_identity())
            .unwrap()
            .into_iter()
            .filter_map(|record| match record {
                crate::QueuedMessageRecord::Instruction { item, text, .. }
                    if item.starts_with(KEEP_GOING_REMINDER_ITEM_PREFIX) =>
                {
                    Some(text)
                }
                _ => None,
            })
            .collect()
    }

    fn agent_takes_the_reminder_and_rests(
        runtime: &mut ChatHostRuntime,
        clock: &seeddesk_core::clock::harness::HarnessClock,
        worked: Duration,
    ) {
        let store = runtime.host.session.ownership.store.clone();
        store
            .write_chat_queued(&runtime.own_identity(), &[])
            .unwrap();
        runtime.provider_queue_recovery_needed = false;
        clock.advance(worked);
    }

    fn failures(runtime: &ChatHostRuntime) -> Vec<String> {
        runtime
            .core
            .messages
            .iter()
            .filter(|message| message.speaker == crate::Speaker::Failure)
            .map(|message| message.text.clone())
            .collect()
    }

    #[test]
    fn a_resting_agent_is_reminded_of_its_goal_once_and_only_while_keep_going_is_on() {
        let (_temporary, _clock, mut runtime) = resting_runtime(3101);
        runtime.watch_keep_going();
        let reminders = reminders(&runtime);
        assert_eq!(reminders.len(), 1, "{reminders:?}");
        assert!(
            reminders[0].contains(GOAL)
                && reminders[0].contains(LEAVE_TOOL_NAME)
                && reminders[0].contains(SUBMIT_TOOL_NAME),
            "{reminders:?}"
        );
        // The reminder waits to reach the agent: nothing more is added.
        runtime.watch_keep_going();
        assert_eq!(self::reminders(&runtime).len(), 1);

        let (_temporary, _clock, mut off) = resting_runtime(3102);
        off.host
            .session
            .ownership
            .store
            .change_keep_going(&off.own_identity(), &KeepGoingChange::SwitchOff)
            .unwrap();
        off.watch_keep_going();
        assert!(self::reminders(&off).is_empty());
    }

    #[test]
    fn an_archived_or_stopped_chat_is_never_reminded() {
        let (_temporary, _clock, mut runtime) = resting_runtime(3103);
        // The host read the setting while its agent was still at work...
        runtime.core.status = crate::ChatStatus::Streaming;
        runtime.watch_keep_going();
        runtime.core.status = crate::ChatStatus::Ready;
        // ...and the chat is archived before it rests, with no store change
        // reaching this host yet.
        runtime
            .host
            .session
            .ownership
            .store
            .write_chat_archived(&runtime.own_identity(), true)
            .unwrap();
        runtime.watch_keep_going();
        assert!(reminders(&runtime).is_empty());

        let (_temporary, _clock, mut stopped) = resting_runtime(3104);
        stopped.wakes.person_stopped_at =
            Some(stopped.core.transcript_base + stopped.core.messages.len());
        stopped.watch_keep_going();
        assert!(reminders(&stopped).is_empty());
    }

    #[test]
    fn keep_going_switches_itself_off_after_three_reminders_each_answered_by_stopping_at_once() {
        let (_temporary, clock, mut runtime) = resting_runtime(3105);
        runtime.watch_keep_going();
        assert_eq!(reminders(&runtime).len(), 1);
        // A reminder the agent works on for a while is no idle one.
        agent_takes_the_reminder_and_rests(&mut runtime, clock, QUICK_REMINDER * 2);
        runtime.watch_keep_going();
        assert_eq!(reminders(&runtime).len(), 1);
        for _ in 0..QUICK_REMINDERS_LIMIT - 1 {
            agent_takes_the_reminder_and_rests(&mut runtime, clock, Duration::from_secs(20));
            runtime.watch_keep_going();
            assert_eq!(reminders(&runtime).len(), 1);
            assert!(failures(&runtime).is_empty());
        }
        agent_takes_the_reminder_and_rests(&mut runtime, clock, Duration::from_secs(20));
        runtime.watch_keep_going();
        assert!(reminders(&runtime).is_empty());
        let store = runtime.host.session.ownership.store.clone();
        let setting = store.read_keep_going(&runtime.own_identity()).unwrap();
        assert!(!setting.enabled);
        assert_eq!(setting.goal, GOAL, "the goal stays for switching on again");
        let failures = failures(&runtime);
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures[0].contains("switched itself off"), "{failures:?}");
    }

    #[test]
    fn an_open_question_is_named_in_one_reminder_and_then_awaited() {
        let (_temporary, clock, mut runtime) = resting_runtime(3106);
        let card = QuestionCard::asked_with_tool(
            vec![Question {
                id: "speed".to_owned(),
                header: "Speed".to_owned(),
                text: "May I drop the splash screen?".to_owned(),
                options: vec![QuestionOption {
                    label: "Yes".to_owned(),
                    description: "Drop it.".to_owned(),
                }],
            }],
            false,
            None,
        )
        .unwrap();
        runtime.core.questions.insert(card).unwrap();
        runtime.watch_keep_going();
        let reminders = reminders(&runtime);
        assert_eq!(reminders.len(), 1, "{reminders:?}");
        assert!(
            reminders[0].contains("A question you asked"),
            "{reminders:?}"
        );
        agent_takes_the_reminder_and_rests(&mut runtime, clock, QUICK_REMINDER * 2);
        runtime.watch_keep_going();
        assert!(self::reminders(&runtime).is_empty(), "its answer wakes it");
    }

    #[test]
    fn the_agent_leaves_keep_going_with_a_reason_the_person_reads() {
        let (_temporary, _clock, mut runtime) = resting_runtime(3107);
        let reply = runtime
            .leave_keep_going("The test machine is gone.")
            .unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
        let store = runtime.host.session.ownership.store.clone();
        assert!(!store.keep_going_enabled(&runtime.own_identity()));
        let failures = failures(&runtime);
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(
            failures[0].contains("The test machine is gone."),
            "{failures:?}"
        );
        runtime.watch_keep_going();
        assert!(reminders(&runtime).is_empty());
        assert!(runtime.leave_keep_going("Again.").is_err());
    }

    #[test]
    fn mark_done_is_refused_while_keep_going_is_on() {
        let (_temporary, _clock, mut runtime) = resting_runtime(3108);
        let error = runtime.mark_done(true).unwrap_err();
        assert!(
            format!("{error:#}").contains("Keep Going is on"),
            "{error:#}"
        );
        runtime.leave_keep_going("Blocked.").unwrap();
        runtime.mark_done(true).unwrap();
    }

    fn merge_manager() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::sync::mpsc::Receiver<seeddesk_workflow::merge_manager_protocol::ManagerAction>,
    ) {
        use seeddesk_workflow::merge_manager_protocol::{ManagerRequest, ManagerResponse};
        use std::io::{BufRead as _, Write as _};
        let sockets = tempfile::tempdir().unwrap();
        let socket = sockets.path().join("manager.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let (asked, actions) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut line = String::new();
                let _ = std::io::BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                let Ok(ManagerRequest::Act { action }) = serde_json::from_str(&line) else {
                    continue;
                };
                let _ = serde_json::to_writer(
                    &mut stream,
                    &ManagerResponse::ActionAccepted {
                        proposal_id: None,
                        operation_id: None,
                        message: "accepted".to_owned(),
                    },
                );
                let _ = stream.write_all(b"\n");
                if asked.send(action).is_err() {
                    return;
                }
            }
        });
        (sockets, socket, actions)
    }

    fn keep(runtime: &mut ChatHostRuntime, proposal: &str) {
        let kept = KeptSubmission {
            proposal_id: proposal.to_owned(),
            submission: Submission {
                commit: "a".repeat(40),
                repositories: Vec::new(),
            },
            approval: KeptApproval::Unreviewed,
        };
        runtime
            .host
            .session
            .ownership
            .store
            .write_kept_submission(&runtime.own_identity(), &kept)
            .unwrap();
        runtime.keep_going = KeepGoingRuntime::new();
        assert_eq!(runtime.kept_submission(), Some(kept));
    }

    /// The Merge Manager answers a repeated submission of the kept commit
    /// with the kept proposal itself, so a merge of that commit merged it:
    /// it is forgotten, and withdrawn only when the merge was another one.
    #[test]
    fn a_kept_offer_a_merge_carries_is_forgotten_and_never_withdraws_that_merge() {
        use seeddesk_workflow::merge_manager_protocol::ManagerAction;
        let (_temporary, _clock, mut runtime) = resting_runtime(3109);
        let (_sockets, socket, actions) = merge_manager();
        let store = runtime.host.session.ownership.store.clone();

        keep(&mut runtime, "kept-proposal");
        runtime
            .retire_kept_submission(&socket, Some("kept-proposal"))
            .unwrap();
        assert_eq!(
            store.read_kept_submission(&runtime.own_identity()).unwrap(),
            None
        );
        assert!(runtime.kept_submission().is_none());

        keep(&mut runtime, "kept-proposal");
        runtime
            .retire_kept_submission(&socket, Some("later-proposal"))
            .unwrap();
        assert_eq!(
            store.read_kept_submission(&runtime.own_identity()).unwrap(),
            None
        );
        // The only action the manager was ever asked is withdrawing the older
        // kept proposal; the merge of the kept one itself withdrew nothing.
        assert_eq!(
            actions.recv_timeout(Duration::from_secs(60)).unwrap(),
            ManagerAction::WithdrawProposal {
                proposal_id: "kept-proposal".to_owned()
            }
        );
        assert!(actions.try_recv().is_err());
    }
}

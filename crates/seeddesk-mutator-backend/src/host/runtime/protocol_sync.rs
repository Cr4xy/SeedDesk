use super::{
    inspect_workspace_observation, ChatHostRuntime, WorkspaceObservation,
    WORKSPACE_REFRESH_INTERVAL,
};
use crate::events::mpsc::SyncSender;
use crate::{
    agent_is_working, automatic_merge_instruction, automatic_merge_notice,
    automatically_merge_worktree, diagnostic_line, mutator_panic_detail, resolve_merge_source,
    short_oid, BaseAdvance, BrokerBuildState, ChatStatus, ChatWorkspace, HostCommand,
    HostCommandReply, HostCommandRequest, HotReloadEligibility, IncomingMerge, MergeSource,
    Speaker, TranscriptRecord,
};
use anyhow::{ensure, Context, Result};
use std::{path::PathBuf, thread};

pub struct AutomaticProtocolSyncResult {
    pub serial: u64,
    pub workspace_path: PathBuf,
    pub workspace_epoch: u64,
    pub expected_head: String,
    pub outcome: Result<(IncomingMerge, WorkspaceObservation)>,
}

#[derive(Clone, Debug)]
pub struct AutomaticProtocolSyncPending {
    pub serial: u64,
    pub workspace_epoch: u64,
    pub expected_head: String,
    pub base_branch: String,
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_automatic_protocol_sync(
    serial: u64,
    workspace: ChatWorkspace,
    build_state: BrokerBuildState,
    workspace_epoch: u64,
    expected_head: String,
    proposal_base_oid: String,
    canonical_root: PathBuf,
    sender: SyncSender<AutomaticProtocolSyncResult>,
) -> Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    if super::external_completions_are_held() {
        return Ok(());
    }
    let workspace_path = workspace.path.clone();
    thread::Builder::new()
        .name("mutator-automatic-protocol-sync".to_owned())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let observed_head = workspace.chat_git()?.head()?;
                ensure!(
                    observed_head == expected_head,
                    "automatic protocol synchronization expected HEAD {}, found {}",
                    short_oid(&expected_head),
                    short_oid(&observed_head)
                );
                let incoming = resolve_merge_source(MergeSource::Canonical, &canonical_root)?;
                let described = format!("current {}", workspace.base_branch);
                let merge = automatically_merge_worktree(
                    &workspace.git_places(),
                    &proposal_base_oid,
                    &incoming,
                    &described,
                )
                .unwrap_or_else(|error| IncomingMerge::Refused {
                    incoming,
                    reason: format!("{error:#}"),
                });
                // The merge above moved HEAD, so no previous forecast can be
                // reused; a fresh one is measured with the new revision.
                let observation = inspect_workspace_observation(&workspace, &build_state, None);
                Ok((merge, observation))
            }))
            .unwrap_or_else(|payload| {
                Err(anyhow::anyhow!(
                    "automatic protocol synchronization panicked: {}",
                    mutator_panic_detail(payload.as_ref())
                ))
            });
            let _ = sender.send(AutomaticProtocolSyncResult {
                serial,
                workspace_path,
                workspace_epoch,
                expected_head,
                outcome,
            });
        })
        .map(|_| ())
        .context("start automatic protocol synchronization")
}

impl ChatHostRuntime {
    /// Schedule pre-extraction protocol sync off the event loop after queued user work and arrived
    /// IPC; concurrent mutations get retryable same-UUID answers, and resting chats stay asleep if
    /// already at base.
    pub fn schedule_automatic_protocol_sync_if_needed(&mut self) -> bool {
        if self.provider_parked() {
            return false;
        }
        // A child chat is never previewed, and canonical's work reaches it
        // only through its parent chat, which takes canonical in itself:
        // this update is never the child's to make.
        if self.host.session.workspace.parent_chat().is_some() {
            self.automatic_sync_requested = false;
            return false;
        }
        if !self.automatic_sync_requested
            || self.transcript_durability_frozen
            || self.shutdown_requested_at.is_some()
            || self.core.agent.is_mixed()
            || self.workspace_observation_pending.is_some()
            || self.automatic_sync_pending.is_some()
            || self.refresh_before_dispatch
            || self.host.session.message_is_waiting()
            || self.host.session.build_broker.build_in_progress()
            || agent_is_working(
                &self.core.status,
                self.core.background_tasks,
                self.core.live_subordinate_agents,
            )
        {
            return false;
        }
        let now = seeddesk_core::clock::behaviour();
        if now < self.next_automatic_sync_attempt {
            return false;
        }
        // Skip sync when resolving a manager-returned conflict: that revision integrates via the
        // manager's proposal, just like an already-queued revision.
        let handed_over = self.revision_left_this_chat() || self.carries_delegated_conflict();
        let assessment = &self.host.session.workspace_assessment;
        if !matches!(
            assessment.eligibility,
            HotReloadEligibility::PreviewIncompatible { .. }
        ) || assessment.dirty
            || handed_over
            || self.host.session.automatic_sync_attempt.as_deref() == Some(&assessment.head_oid)
        {
            if !matches!(
                assessment.eligibility,
                HotReloadEligibility::PreviewIncompatible { .. }
            ) {
                self.automatic_sync_requested = false;
                self.next_automatic_sync_attempt = now;
            }
            return false;
        }
        // Wake a dormant agent before Git touches the worktree when behind base so conflicts never
        // strand without an agent; at-base chats stay asleep unless later found to owe a gate.
        if assessment.base_advance != BaseAdvance::Commits(0) {
            if let Err(error) = self.ensure_dormant_agent_started() {
                let _ = diagnostic_line(format!(
                    "mutator_automatic_protocol_sync_start_failed chat={} reason={}\n",
                    self.host.session.workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                self.next_automatic_sync_attempt = now + WORKSPACE_REFRESH_INTERVAL;
                return false;
            }
        }
        if !matches!(self.core.status, ChatStatus::Ready) {
            return false;
        }
        let serial = self.next_workspace_observation_serial;
        self.next_workspace_observation_serial = self
            .next_workspace_observation_serial
            .wrapping_add(1)
            .max(1);
        let workspace_epoch = self
            .host
            .session
            .workspace_observation_epoch
            .wrapping_add(1)
            .max(1);
        let expected_head = self.host.session.workspace_assessment.head_oid.clone();
        let base_branch = self.host.session.workspace.base_branch.clone();
        let proposal_base_oid = self
            .host
            .session
            .workspace_assessment
            .proposal_base_oid
            .clone();
        let spawned = spawn_automatic_protocol_sync(
            serial,
            self.host.session.workspace.clone(),
            self.host.session.build_broker.build_state(),
            workspace_epoch,
            expected_head.clone(),
            proposal_base_oid,
            self.host.session.workspace.canonical_root.clone(),
            self.automatic_sync_sender.clone(),
        );
        match spawned {
            Ok(()) => {
                self.host.session.workspace_observation_epoch = workspace_epoch;
                self.host.session.automatic_sync_attempt = Some(expected_head.clone());
                self.automatic_sync_requested = false;
                self.next_automatic_sync_attempt = now;
                self.automatic_sync_pending = Some(AutomaticProtocolSyncPending {
                    serial,
                    workspace_epoch,
                    expected_head,
                    base_branch,
                });
                self.revision = self.revision.wrapping_add(1).max(1);
                true
            }
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_automatic_protocol_sync_start_failed chat={} reason={}\n",
                    self.host.session.workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                self.next_automatic_sync_attempt = now + WORKSPACE_REFRESH_INTERVAL;
                false
            }
        }
    }

    pub fn poll_automatic_protocol_sync_result(&mut self) -> bool {
        let Ok(result) = self.automatic_sync_receiver.try_recv() else {
            return false;
        };
        let Some(pending) = self.automatic_sync_pending.take() else {
            return false;
        };
        let valid = result.serial == pending.serial
            && result.workspace_path == self.host.session.workspace.path
            && result.workspace_epoch == pending.workspace_epoch
            && pending.workspace_epoch == self.host.session.workspace_observation_epoch
            && result.expected_head == pending.expected_head;
        if !valid {
            self.next_workspace_refresh = seeddesk_core::clock::behaviour();
            return true;
        }
        let (merge, observation) = match result.outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                self.core.apply_and_record(TranscriptRecord::System {
                    text: format!(
                        "Error: Mutator could not update this stale preview automatically: {error:#}"
                    ),
                    at_unix_ms: None,
                });
                self.next_workspace_refresh = seeddesk_core::clock::behaviour();
                return true;
            }
        };
        let _ = diagnostic_line(format!(
            "mutator_automatic_protocol_sync chat={} from={} onto={} outcome={}\n",
            self.host.session.workspace.identity,
            short_oid(&pending.expected_head),
            short_oid(merge.incoming()),
            merge.diagnostic_name()
        ));
        if let WorkspaceObservation::Local {
            assessment,
            build_input_stamp,
            build_readiness,
            build_state_revision,
            incoming_merge_forecast,
        } = observation
        {
            if self.host.session.build_broker.build_state().revision == build_state_revision {
                self.host.session.adopt_workspace_observation(
                    *assessment,
                    build_input_stamp,
                    build_readiness,
                    build_state_revision,
                );
                self.host.session.adopt_incoming_merge_forecast(
                    incoming_merge_forecast.map(|forecast| *forecast),
                );
            } else {
                self.next_workspace_refresh = seeddesk_core::clock::behaviour();
            }
        }
        if self.shutdown_requested_at.is_some() {
            return true;
        }
        // What a chat already holding its base is told, and by whom, turns on
        // what the commit is still missing, so it reads the readiness the
        // candidate control beside it is showing right now.
        let build_readiness = self.host.session.build_readiness;
        if let Some(notice) = automatic_merge_notice(&merge, &pending.base_branch, build_readiness)
        {
            // A host started again finds the same chat in the same state and
            // would say the same thing again; once in a row is enough.
            let already_said = self.core.messages.last().is_some_and(|message| {
                message.speaker == Speaker::System && message.text == notice
            });
            if !already_said {
                self.core.apply_and_record(TranscriptRecord::System {
                    text: notice,
                    at_unix_ms: None,
                });
            }
            if self.core.transcript_durability_problem().is_some() {
                self.next_workspace_refresh = seeddesk_core::clock::behaviour();
                return true;
            }
        }
        if let Some(instruction) =
            automatic_merge_instruction(&merge, &pending.base_branch, build_readiness)
        {
            // Chats already at base stayed asleep earlier; wake the dormant agent now that we know
            // the commit still owes its gate.
            if let Err(error) = self.ensure_dormant_agent_started() {
                let _ = diagnostic_line(format!(
                    "mutator_automatic_protocol_sync_start_failed chat={} reason={}\n",
                    self.host.session.workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                self.core.apply_and_record(TranscriptRecord::System {
                    text: format!(
                        "Error: the automatic protocol update could not start this chat's agent to finish it: {error:#}"
                    ),
                    at_unix_ms: None,
                });
                self.next_workspace_refresh = seeddesk_core::clock::behaviour();
                return true;
            }
            let request = HostCommandRequest::fresh(HostCommand::Instruction { text: instruction });
            let reply = self.host.apply(&mut self.core, request);
            if self.core.transcript_durability_problem().is_some() {
                self.next_workspace_refresh = seeddesk_core::clock::behaviour();
                return true;
            }
            match reply {
                HostCommandReply::Applied(_) | HostCommandReply::Replayed(_) => {}
                HostCommandReply::Rejected(error) | HostCommandReply::Retry(error) => {
                    self.core.apply_and_record(TranscriptRecord::System {
                        text: format!(
                            "Error: the automatic protocol update could not notify this chat's agent: {error}"
                        ),
                        at_unix_ms: None,
                    });
                }
            }
        }
        self.next_workspace_refresh = seeddesk_core::clock::behaviour();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::runtime::test_support::*;
    use crate::tests_prelude::*;

    #[test]
    fn automatic_sync_stops_before_queueing_after_its_notice_poisons_the_transcript() {
        let mut rig = HostTestRig::single_socket(812, "i-43-09abcdef.sock");
        rig.install_claude_runner(0);
        claude_client_mut(&mut rig.runtime).turn_active = false;
        rig.runtime.core.status = ChatStatus::Ready;
        // A completed merge first records its own notice, then asks the agent to
        // build. If the notice crosses an uncertain durability boundary, the
        // instruction must not become a new durable outbox operation.
        rig.runtime.core.recorder.as_mut().unwrap().fault =
            Some(TranscriptRecorderFault::SyncAfterCompleteWrite);
        assert!(deliver_protocol_sync(
            &mut rig.runtime,
            IncomingMerge::Merged {
                incoming: "f".repeat(40),
            },
        ));
        assert!(rig.runtime.core.transcript_durability_problem().is_some());
        assert_eq!(rig.runtime.host.session.durable_pending_message_count(), 0);
        assert!(rig
            .runtime
            .core
            .messages
            .iter()
            .all(|message| message.speaker != Speaker::Instruction));
        assert!(rig.runtime.freeze_poisoned_transcript());
    }

    /// A hosted chat resting without a provider, whose conversation has
    /// begun, that has gone quiet: the shape of a chat restored after a
    /// restart and waiting for its person to look at its accepted build.
    #[track_caller]
    fn resting_chat(chat_id: u64, ipc_name: &str) -> (TempDir, ChatHostRuntime) {
        let mut rig = HostTestRig::single_socket(chat_id, ipc_name);
        rig.runtime.host.session.retains_dormant_build = true;
        assert!(rig.runtime.core.apply_and_record(TranscriptRecord::User {
            item: None,
            text: "Implement the chat's work.".to_owned(),
            at_unix_ms: None,
        }));
        rig.runtime.core.status = ChatStatus::Ready;
        (rig.temporary, rig.runtime)
    }

    #[track_caller]
    fn deliver_protocol_sync(runtime: &mut ChatHostRuntime, merge: IncomingMerge) -> bool {
        let serial = 9;
        let workspace_epoch = runtime.host.session.workspace_observation_epoch;
        let expected_head = runtime.host.session.workspace_assessment.head_oid.clone();
        runtime.automatic_sync_pending = Some(AutomaticProtocolSyncPending {
            serial,
            workspace_epoch,
            expected_head: expected_head.clone(),
            base_branch: runtime.host.session.workspace.base_branch.clone(),
        });
        runtime
            .automatic_sync_sender
            .send(AutomaticProtocolSyncResult {
                serial,
                workspace_path: runtime.host.session.workspace.path.clone(),
                workspace_epoch,
                expected_head,
                outcome: Ok((
                    merge,
                    WorkspaceObservation::Local {
                        assessment: Box::new(runtime.host.session.workspace_assessment.clone()),
                        build_input_stamp: runtime.host.session.build_input_stamp.clone(),
                        build_readiness: runtime.host.session.build_readiness,
                        build_state_revision: runtime.host.session.build_state_revision,
                        incoming_merge_forecast: None,
                    },
                )),
            })
            .unwrap();
        runtime.poll_automatic_protocol_sync_result()
    }

    fn make_preview_incompatible(runtime: &mut ChatHostRuntime, base_advance: u64) {
        let assessment = &mut runtime.host.session.workspace_assessment;
        assessment.eligibility = HotReloadEligibility::PreviewIncompatible {
            candidate: DesktopProtocolCompatibility {
                contract_key: Some(seeddesk_desktop_contract::current()),
                api_version: 34,
                state_schema: 23,
            },
            running: DesktopProtocolCompatibility {
                contract_key: Some(seeddesk_desktop_contract::current()),
                api_version: 33,
                state_schema: 22,
            },
        };
        assessment.base_advance = BaseAdvance::Commits(base_advance);
        runtime.automatic_sync_requested = true;
    }

    /// Let a provider start for real: one that reads its input and answers
    /// nothing, so whatever starts it can be seen to have done so.
    #[track_caller]
    fn provide_a_silent_agent(runtime: &mut ChatHostRuntime) {
        let executable = write_executable_script(
            &runtime.host.session.workspace.path,
            "protocol-sync-provider",
            "#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
        );
        set_all_executables(runtime, executable);
    }

    #[test]
    fn the_automatic_protocol_update_leaves_a_current_resting_chat_at_rest() {
        let (_temporary, mut runtime) = resting_chat(818, "i-48-09abcdef.sock");
        provide_a_silent_agent(&mut runtime);
        make_preview_incompatible(&mut runtime, 0);

        assert!(runtime.schedule_automatic_protocol_sync_if_needed());

        assert!(runtime.automatic_sync_pending.is_some());
        assert!(
            runtime.host.session.runner.is_none(),
            "no provider is started before the update knows it needs one"
        );
        assert!(runtime.host.session.retains_dormant_build);
        let result = runtime.automatic_sync_receiver.recv().unwrap();
        assert!(
            matches!(
                result.outcome,
                Ok((IncomingMerge::AlreadyCurrent { .. }, _))
            ),
            "{:?}",
            result.outcome.map(|(merge, _)| merge)
        );
        assert!(runtime.host.session.runner.is_none());
    }

    /// A chat behind its base is about to have Git merge into its worktree,
    /// and a merge that stops needs the agent, so that agent is woken before
    /// Git touches anything.
    #[test]
    fn the_automatic_protocol_update_wakes_a_chat_behind_its_base_before_merging() {
        let (_temporary, mut runtime) = resting_chat(821, "i-51-09abcdef.sock");
        provide_a_silent_agent(&mut runtime);
        make_preview_incompatible(&mut runtime, 1);

        runtime.schedule_automatic_protocol_sync_if_needed();

        assert!(runtime.host.session.runner.is_some());
        assert!(!runtime.host.session.retains_dormant_build);
        if runtime.automatic_sync_pending.is_some() {
            runtime.automatic_sync_receiver.recv().unwrap();
        }
    }

    /// Guards against spending an agent turn to tell the person an accepted current chat needs
    /// restart/merge, which would clear the attention sign and wake a resting chat.
    #[test]
    fn an_accepted_chat_already_current_is_told_without_an_agent_turn() {
        let (_temporary, mut runtime) = resting_chat(819, "i-49-09abcdef.sock");
        runtime.host.session.build_readiness = BuildReadiness::Ready;
        let merge = IncomingMerge::AlreadyCurrent {
            incoming: "f".repeat(40),
        };

        assert!(deliver_protocol_sync(&mut runtime, merge.clone()));
        // A host started again for the same chat finds the same state, and
        // the transcript does not say the same thing twice in a row.
        assert!(deliver_protocol_sync(&mut runtime, merge));

        assert!(runtime.host.session.runner.is_none());
        assert!(runtime.host.session.retains_dormant_build);
        assert_eq!(runtime.host.session.durable_pending_message_count(), 0);
        assert!(runtime
            .core
            .messages
            .iter()
            .all(|message| message.speaker != Speaker::Instruction));
        let notices = runtime
            .core
            .messages
            .iter()
            .filter(|message| {
                message.speaker == Speaker::System && message.text.contains("Restart SeedDesk")
            })
            .count();
        assert_eq!(notices, 1);
        assert!(matches!(runtime.core.status, ChatStatus::Ready));
        assert!(!agent_is_working(
            &runtime.core.status,
            runtime.core.background_tasks,
            runtime.core.live_subordinate_agents,
        ));
    }

    /// A commit the gate has not accepted still owes its gate, which only its
    /// agent can run, so that agent is woken where the instruction is written
    /// and not before.
    #[test]
    fn an_unaccepted_chat_already_current_wakes_its_agent_for_the_gate() {
        let (_temporary, mut runtime) = resting_chat(820, "i-50-09abcdef.sock");
        provide_a_silent_agent(&mut runtime);
        runtime.host.session.build_readiness = BuildReadiness::Required;

        assert!(deliver_protocol_sync(
            &mut runtime,
            IncomingMerge::AlreadyCurrent {
                incoming: "f".repeat(40),
            },
        ));

        assert!(runtime.host.session.runner.is_some());
        assert!(!runtime.host.session.retains_dormant_build);
        assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
        assert!(runtime.core.messages.iter().any(|message| {
            message.speaker == Speaker::Instruction
                && message
                    .text
                    .contains("has not passed the authoritative check")
        }));
    }

    /// Guards against offering a separate merge (which would double-queue) or auto-updating while
    /// resolving a manager-returned conflict; the accepted resolution returns to that same
    /// proposal.
    #[test]
    fn a_chat_resolving_a_returned_conflict_offers_no_merge_of_its_own() {
        let (_temporary, mut runtime) = resting_chat(822, "i-52-09abcdef.sock");
        provide_a_silent_agent(&mut runtime);
        runtime.host.session.build_readiness = BuildReadiness::Ready;
        runtime.host.session.workspace_assessment.eligibility =
            HotReloadEligibility::MergeWithoutPreview {
                source_refusal: None,
                stable_paths: vec!["src/compositor.rs".to_owned()],
            };
        assert_eq!(
            runtime.candidate_action(CandidateRequest::Ordinary),
            Some(CandidateAction::MergeUnreviewed),
            "an accepted revision of a chat holding no conflict is offered as usual"
        );

        runtime.merge_indicator_observed = true;
        runtime.merge_indicator = Some(ChatMergeIndicator::Conflict);
        for request in [
            CandidateRequest::Ordinary,
            CandidateRequest::UnreviewedMerge,
            CandidateRequest::AutomaticMerge,
        ] {
            assert_eq!(runtime.candidate_action(request), None, "{request:?}");
        }
        let snapshot = runtime.snapshot(None);
        assert_eq!(snapshot.candidate_action, None);
        assert_eq!(snapshot.unreviewed_candidate_action, None);
        assert_eq!(snapshot.blocked_try_reason, None);
        assert!(
            snapshot
                .workspace_status
                .contains("returns to the merge queue"),
            "{}",
            snapshot.workspace_status
        );

        make_preview_incompatible(&mut runtime, 1);
        assert!(!runtime.schedule_automatic_protocol_sync_if_needed());
        assert!(runtime.automatic_sync_pending.is_none());
        assert!(runtime.host.session.runner.is_none());
    }

    /// Child chat work reaches canonical only via its parent, so no preview/merge variant
    /// (including held-Shift or disabled Try) is offered and automatic updates never merge
    /// canonical in.
    #[test]
    fn a_child_chat_offers_no_merge_and_takes_no_automatic_update() {
        let (_temporary, mut runtime) = resting_chat(823, "i-52-0abcdef0.sock");
        provide_a_silent_agent(&mut runtime);
        runtime.host.session.build_readiness = BuildReadiness::Ready;
        runtime.host.session.workspace_assessment.eligibility =
            HotReloadEligibility::MergeWithoutPreview {
                source_refusal: None,
                stable_paths: vec!["src/compositor.rs".to_owned()],
            };
        assert_eq!(
            runtime.candidate_action(CandidateRequest::Ordinary),
            Some(CandidateAction::MergeUnreviewed),
            "the same revision of an ordinary chat is offered as usual"
        );

        runtime.host.session.workspace.base_branch =
            "mutator/0123456789abcdef0123456789abcdef/chat-7".to_owned();
        assert!(runtime.host.session.workspace.parent_chat().is_some());
        for request in [
            CandidateRequest::Ordinary,
            CandidateRequest::UnreviewedMerge,
            CandidateRequest::AutomaticMerge,
        ] {
            assert_eq!(runtime.candidate_action(request), None, "{request:?}");
        }
        let snapshot = runtime.snapshot(None);
        assert_eq!(snapshot.candidate_action, None);
        assert_eq!(snapshot.unreviewed_candidate_action, None);
        assert_eq!(snapshot.blocked_try_reason, None);

        make_preview_incompatible(&mut runtime, 1);
        assert!(!runtime.schedule_automatic_protocol_sync_if_needed());
        assert!(runtime.automatic_sync_pending.is_none());
        assert!(!runtime.automatic_sync_requested);
        assert!(runtime.host.session.runner.is_none());
    }
}

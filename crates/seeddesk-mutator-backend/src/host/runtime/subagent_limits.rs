use super::ChatHostRuntime;
use crate::{
    ChatStatus, HostCommand, HostCommandReply, HostCommandRequest, QueuedMessageRecord,
    SubagentLimitHandoff, SubagentLimitPhase,
};
use anyhow::{ensure, Result};
use std::time::Duration;

impl super::ChatSession {
    pub(in crate::host::runtime) fn subagent_handoff_holds_message(
        &self,
        message: &super::PendingMessage,
    ) -> bool {
        if self.subagent_handoff_recovered {
            return true;
        }
        let Some(handoff) = &self.subagent_handoff else {
            return false;
        };
        match handoff.phase {
            SubagentLimitPhase::Fencing => true,
            SubagentLimitPhase::Resuming { .. } => false,
            SubagentLimitPhase::Waiting => {
                let pause = format!("subagent-limit:{}:pause", handoff.id);
                let Some(pending) = self.runner.as_ref().map(|runner| &runner.pending) else {
                    return true;
                };
                let pause_position = pending
                    .iter()
                    .position(|entry| entry.transcript_item() == Some(&pause));
                let message_position = pending
                    .iter()
                    .position(|entry| entry.outbox_id() == message.outbox_id());
                !matches!((message_position, pause_position), (Some(message), Some(pause)) if message <= pause)
            }
        }
    }
}

impl ChatHostRuntime {
    pub fn subagent_restart_fencing(&self) -> bool {
        self.host.session.subagent_handoff_recovered
            || self
                .host
                .session
                .subagent_handoff
                .as_ref()
                .is_some_and(|handoff| matches!(handoff.phase, SubagentLimitPhase::Fencing))
    }

    pub(super) fn subagent_limit_observation_blocked(&self) -> bool {
        self.shutdown_requested_at.is_some()
            || self.transcript_durability_frozen
            || self.provider_parked()
            || self.pending_diagnostic.is_some()
            || self.pending_prepared_chat.is_some()
            || self.core.usage_limit.is_some()
            || self.handover_preparation.is_some()
            || self.retarget_preparation.is_some()
    }

    pub fn poll_subagent_limit(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        if self.subagent_limit_observation_blocked()
            || now < self.host.session.next_subagent_limit_poll
        {
            return;
        }
        self.host.session.next_subagent_limit_poll = now + Duration::from_millis(200);
        let result = self.advance_subagent_limit();
        self.host.session.subagent_limit_retry = result.is_err();
        if let Err(error) = result {
            let detail = format!("Could not apply this chat's subagent limit: {error:#}");
            if self.core.status != ChatStatus::Failed(detail.clone()) {
                self.core.fail(detail);
            }
        }
    }

    fn advance_subagent_limit(&mut self) -> Result<()> {
        let store = self.host.session.ownership.store.clone();
        let identity = self.host.session.workspace.identity.clone();
        if store.read_chat_archived(&identity) {
            return Ok(());
        }
        let setting = store.read_subagent_limit(&identity)?;
        if self.host.session.subagent_handoff.is_none() {
            let Some(runner) = self.host.session.runner.as_ref() else {
                return Ok(());
            };
            // A mixed chat never pauses the turn a model was handed: the
            // model takes a changed limit, or changed tools, at its next
            // handover instead (`prepare_handover_from`).
            let Some(model) = self.core.agent.model() else {
                return Ok(());
            };
            if runner.stream_ended || runner.termination_started() {
                return Ok(());
            }
            let limit_changed = crate::model_takes_subagent_limit(model)
                && self.host.session.subagent_limit != setting;
            let roles = crate::coordination::tool_roles(&store, &identity);
            let models = crate::coordination::coordinator_models(
                &store,
                &identity,
                &self
                    .host
                    .session
                    .provider_settings
                    .load()?
                    .enabled_providers,
            );
            let path_access = store.effective_path_access(&identity).unwrap_or_default();
            let reason = if limit_changed {
                crate::ProviderRestartReason::SubagentLimit
            } else if roles != self.host.session.tool_roles
                || models != self.host.session.coordinator_models
            {
                crate::ProviderRestartReason::ToolRoles
            } else if self.host.session.unmounted_asset_repository.is_some() {
                crate::ProviderRestartReason::AssetRepositoryMounts
            } else if path_access != self.host.session.path_access {
                crate::ProviderRestartReason::PathAccess
            } else {
                return Ok(());
            };
            let busy = runner.client.turn_active()
                || self.core.live_subordinate_agents > 0
                || self.core.background_tasks > 0
                || !runner.pending.is_empty();
            // The opening's own answer asked the agent to end its turn and
            // wait to be resumed, so it is resumed even when that turn has
            // already ended by now.
            let continue_task =
                busy || reason == crate::ProviderRestartReason::AssetRepositoryMounts;
            let instruction = match reason {
                crate::ProviderRestartReason::SubagentLimit => format!("The operator changed this chat's concurrent subagent limit to {}. Finish your current safe step, stop or join your subagents, record any remaining work, and end this turn. Mutator will automatically resume this same conversation with the latest saved limit. Continue the task after resuming; this is a pause, not a request to finish or cancel the task.", setting.label()),
                crate::ProviderRestartReason::ToolRoles => "This chat's coordinator mode or allowed models changed, which changes the tools it has. Finish your current safe step, stop or join your subagents, record any remaining work, and end this turn. Mutator will automatically resume this same conversation with the tools and allowed models now saved. Continue the task after resuming; this is a pause, not a request to finish or cancel the task.".to_owned(),
                crate::ProviderRestartReason::AssetRepositoryMounts => format!("This chat opened a worktree in the asset repository {}, which was configured after this agent started, so its sandbox cannot show that repository's clone and Git does not work in the worktree. Finish your current safe step, stop or join your subagents, record any remaining work, and end this turn. Mutator will automatically resume this same conversation in a sandbox that shows the clone. Continue the task after resuming; this is a pause, not a request to finish or cancel the task.", self.host.session.unmounted_asset_repository.as_deref().unwrap_or_default()),
                crate::ProviderRestartReason::PathAccess => "The operator changed which extra files and folders this chat may read or write, which only a new sandbox can show. Finish your current safe step, stop or join your subagents, record any remaining work, and end this turn. Mutator will automatically resume this same conversation in a sandbox with the files and folders now saved. Continue the task after resuming; this is a pause, not a request to finish or cancel the task.".to_owned(),
            };
            let handoff = SubagentLimitHandoff {
                id: uuid::Uuid::new_v4().hyphenated().to_string(),
                model: runner.identity.model,
                instruction,
                continue_task,
                phase: if busy {
                    SubagentLimitPhase::Waiting
                } else {
                    SubagentLimitPhase::Fencing
                },
                reason,
            };
            store.write_subagent_handoff(&identity, &handoff)?;
            self.host.session.subagent_handoff = Some(handoff);
            // The durable handoff carries the restart from here.
            self.host.session.unmounted_asset_repository = None;
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        let mut handoff = self.host.session.subagent_handoff.clone().unwrap();
        if self.host.session.subagent_handoff_recovered {
            // A successor host may already have opened the provider, but has
            // not dispatched its outbox. Fence it before replaying the saved
            // continuation instead of giving it the predecessor's pause.
            handoff.phase = SubagentLimitPhase::Fencing;
            store.write_subagent_handoff(&identity, &handoff)?;
            self.host.session.subagent_handoff = Some(handoff.clone());
            self.host.session.subagent_handoff_recovered = false;
        }
        match &handoff.phase {
            SubagentLimitPhase::Waiting => {
                if self
                    .host
                    .session
                    .runner
                    .as_ref()
                    .is_none_or(|runner| runner.stream_ended)
                {
                    handoff.phase = SubagentLimitPhase::Fencing;
                    store.write_subagent_handoff(&identity, &handoff)?;
                    self.host.session.subagent_handoff = Some(handoff);
                    return Ok(());
                }
                let item = format!("subagent-limit:{}:pause", handoff.id);
                let mut request = HostCommandRequest::fresh(HostCommand::Instruction {
                    text: handoff.instruction.clone(),
                });
                request.request_id = handoff.id.clone();
                request.durable_item = Some(item.clone());
                let reply = self.host.apply(&mut self.core, request);
                ensure!(
                    matches!(reply, HostCommandReply::Applied(ref outcome)
                    | HostCommandReply::Replayed(ref outcome) if outcome.accepted()),
                    "The agent could not be asked to pause: {reply:?}"
                );
                let pause_pending = store.read_chat_queued(&identity)?.iter().any(|record| {
                    matches!(record, QueuedMessageRecord::Instruction { item: queued, .. } if queued == &item)
                });
                let resting = self.host.session.runner.as_ref().is_none_or(|runner| {
                    runner.stream_ended
                        || (!runner.client.turn_active()
                            && matches!(self.core.status, ChatStatus::Ready)
                            && self.core.live_subordinate_agents == 0
                            && self.core.background_tasks == 0)
                });
                if !pause_pending && resting {
                    handoff.phase = SubagentLimitPhase::Fencing;
                    store.write_subagent_handoff(&identity, &handoff)?;
                    self.host.session.subagent_handoff = Some(handoff);
                }
            }
            SubagentLimitPhase::Fencing => {
                if !self.host.session.release_runner(&mut self.core)? {
                    return Ok(());
                }
                self.host.session.runner = None;
                // Once its writer is proved gone, only this handoff's pause
                // may be retired. Every user message keeps its place.
                let pause = format!("subagent-limit:{}:pause", handoff.id);
                let mut queued = store.read_chat_queued(&identity)?;
                queued.retain(|record| {
                    !matches!(record,
                    QueuedMessageRecord::Instruction { item, .. } if item == &pause)
                });
                store.write_chat_queued(&identity, &queued)?;
                store.ensure_sidecars_durable()?;
                let text = match (handoff.continue_task, handoff.reason) {
                    (false, _) => String::new(),
                    (true, crate::ProviderRestartReason::SubagentLimit) => "Mutator resumed this same conversation using the operator’s latest saved concurrent subagent limit. The previous provider has exited. Continue the task from your saved progress and follow any newer messages from the operator. The limit change did not finish or cancel the task.".to_owned(),
                    (true, crate::ProviderRestartReason::ToolRoles) => "Mutator resumed this same conversation with this chat's current coordinator tools and allowed models; your instructions say what they are. The previous provider has exited. Continue the task from your saved progress and follow any newer messages from the operator. The settings change did not finish or cancel the task.".to_owned(),
                    (true, crate::ProviderRestartReason::AssetRepositoryMounts) => "Mutator resumed this same conversation in a fresh sandbox, which shows the clone of every asset repository this chat opened a worktree in, so Git now works in those worktrees. The previous provider has exited. Continue the task from your saved progress and follow any newer messages from the operator. The restart did not finish or cancel the task.".to_owned(),
                    (true, crate::ProviderRestartReason::PathAccess) => "Mutator resumed this same conversation in a fresh sandbox with this chat's current extra files and folders; your instructions list them. The previous provider has exited. Continue the task from your saved progress and follow any newer messages from the operator. The change did not finish or cancel the task.".to_owned(),
                };
                handoff.phase = SubagentLimitPhase::Resuming { setting, text };
                store.write_subagent_handoff(&identity, &handoff)?;
                self.host.session.subagent_handoff = Some(handoff);
            }
            SubagentLimitPhase::Resuming { text, .. } => {
                if !text.is_empty() {
                    self.queue_trusted_portal_continuation(
                        handoff.model,
                        &format!("subagent-limit:{}:resume", handoff.id),
                        text,
                        "subagent limit",
                    )?;
                    self.provider_queue_recovery_needed = true;
                }
                if self
                    .host
                    .session
                    .runner
                    .as_ref()
                    .is_some_and(|runner| !runner.stream_ended && !runner.termination_started())
                {
                    // Its outbox was loaded at launch. It may already be
                    // answering the continuation, so preserve its status.
                    store.clear_subagent_handoff(&identity)?;
                    self.host.session.subagent_handoff = None;
                    self.provider_queue_recovery_needed = false;
                    self.revision = self.revision.wrapping_add(1).max(1);
                } else if store.read_chat_queued(&identity)?.is_empty() {
                    self.host.session.retains_dormant_build = true;
                    self.core.status = ChatStatus::Ready;
                    store.clear_subagent_handoff(&identity)?;
                    self.host.session.subagent_handoff = None;
                    self.provider_queue_recovery_needed = false;
                    self.revision = self.revision.wrapping_add(1).max(1);
                } else {
                    self.provider_queue_recovery_needed = true;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::host::runtime::test_support::{
        step_until_assert, test_agent_runner, write_executable_script, HostTestRig,
    };
    use crate::tests_prelude::*;
    use crate::*;
    use serde_json::json;

    #[track_caller]
    fn fixture() -> (TempDir, ChatHostRuntime) {
        let mut rig =
            HostTestRig::single_for_socket(1970, AgentModel::CodexSol, "i-1970-09abcdef.sock");
        let agent_identity = AgentIdentity::of_chat(rig.runtime.core.agent, &rig.identity)
            .unwrap()
            .unwrap();
        rig.runtime.host.session.runner = Some(test_agent_runner(
            agent_identity,
            AgentClient::Codex(CodexClient::resumed_test_client("original-thread")),
        ));
        rig.runtime.core.status = ChatStatus::Ready;
        (rig.temporary, rig.runtime)
    }

    #[track_caller]
    fn advance_until(
        runtime: &mut ChatHostRuntime,
        done: impl Fn(&ChatHostRuntime) -> bool,
        context: &str,
    ) {
        let deadline = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
        step_until_assert(
            runtime,
            deadline,
            |runtime| runtime.advance_subagent_limit().unwrap(),
            done,
            context,
        );
    }

    #[track_caller]
    fn wait_for_file(path: &std::path::Path, context: &str) {
        let deadline = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
        while !path.exists() {
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "{context}"
            );
            std::thread::yield_now();
        }
    }

    fn waiting_handoff(runtime: &mut ChatHostRuntime) -> SubagentLimitHandoff {
        let handoff = SubagentLimitHandoff {
            id: uuid::Uuid::new_v4().to_string(),
            model: AgentModel::CodexSol,
            instruction: "Finish your safe step, then pause for the new subagent limit.".to_owned(),
            continue_task: true,
            phase: SubagentLimitPhase::Waiting,
            reason: ProviderRestartReason::SubagentLimit,
        };
        // The predecessor has already delivered and recorded the pause.
        assert!(runtime.core.push_instruction_message_with_item(
            Some(&format!("subagent-limit:{}:pause", handoff.id)),
            &handoff.instruction
        ));
        runtime
            .host
            .session
            .ownership
            .store
            .write_subagent_handoff(&runtime.host.session.workspace.identity, &handoff)
            .unwrap();
        runtime.host.session.subagent_handoff = Some(handoff.clone());
        handoff
    }

    #[test]
    fn handoff_waits_for_children_then_resumes_same_thread_with_latest_limit_and_user_queue() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.host.session.workspace.identity.clone();
        let handoff = waiting_handoff(&mut runtime);
        store
            .write_subagent_limit(&identity, &SubagentLimitSetting { limit: Some(20) })
            .unwrap();
        runtime.core.live_subordinate_agents = 1;
        runtime.advance_subagent_limit().unwrap();
        assert!(matches!(
            runtime
                .host
                .session
                .subagent_handoff
                .as_ref()
                .unwrap()
                .phase,
            SubagentLimitPhase::Waiting
        ));
        assert!(!runtime
            .host
            .session
            .runner
            .as_ref()
            .unwrap()
            .termination_started());
        runtime.core.live_subordinate_agents = 0;
        assert!(
            runtime.execute_to_mixed().is_err(),
            "conversion must wait for the handoff"
        );
        runtime.advance_subagent_limit().unwrap();
        assert!(runtime.subagent_restart_fencing());
        assert!(!runtime.host.session.terminal_single_agent_host());
        store
            .write_subagent_limit(&identity, &SubagentLimitSetting { limit: Some(40) })
            .unwrap();
        advance_until(
            &mut runtime,
            |runtime| runtime.host.session.runner.is_none(),
            "the predecessor never exited",
        );
        assert!(
            matches!(&runtime.host.session.subagent_handoff.as_ref().unwrap().phase,
            SubagentLimitPhase::Resuming { setting, .. } if setting.limit == Some(40))
        );
        let user = QueuedMessageRecord::User {
            item: "user:newer".to_owned(),
            text: "Preserve this new instruction".to_owned(),
            recorded: false,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        };
        store
            .write_chat_queued(&identity, std::slice::from_ref(&user))
            .unwrap();
        runtime.advance_subagent_limit().unwrap();
        runtime.advance_subagent_limit().unwrap();
        let queue = store.read_chat_queued(&identity).unwrap();
        assert_eq!(queue.len(), 2);
        assert!(
            matches!(&queue[0], QueuedMessageRecord::Instruction { item, .. } if item == &format!("subagent-limit:{}:resume", handoff.id))
        );
        assert_eq!(queue[1], user);
        store
            .write_agent_session(
                &identity,
                &AgentSession {
                    schema: CHAT_SIDECAR_SCHEMA,
                    backend: crate::RecordedBackend::Codex,
                    id: "original-thread".to_owned(),
                },
            )
            .unwrap();
        let arguments = runtime
            .host
            .session
            .workspace
            .path
            .join("provider-arguments.txt");
        runtime.executables.codex = write_executable_script(
            &runtime.host.session.workspace.path,
            "capture-codex",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{0}.tmp'\nmv '{0}.tmp' '{0}'\nwhile IFS= read -r line; do :; done\n",
                arguments.display()
            ),
        );
        assert!(runtime.recover_pending_provider_if_due());
        assert!(
            runtime.host.session.runner.is_some(),
            "{:?}",
            runtime.core.status
        );
        assert_eq!(runtime.host.session.subagent_limit.limit, Some(40));
        wait_for_file(&arguments, "the replacement never launched");
        let launch = fs::read_to_string(arguments).unwrap();
        assert!(launch
            .lines()
            .any(|line| line == "agents.max_concurrent_threads_per_session=40"));
        assert_eq!(
            store.read_agent_session(&identity).unwrap().unwrap().id,
            "original-thread"
        );
        runtime.host.session.runner.as_mut().unwrap().client.handle_message(
            json!({"method": "turn/started", "params": {"threadId": "original-thread", "turn": {"id": "resumed"}}}),
            &mut runtime.core, 1970, 1).unwrap();
        let answering = runtime.core.status.clone();
        runtime.advance_subagent_limit().unwrap();
        assert_eq!(
            runtime.core.status, answering,
            "clearing the handoff must preserve the resumed turn's status"
        );
        assert!(store.read_subagent_handoff(&identity).unwrap().is_none());
        assert!(!runtime.provider_queue_recovery_needed);
    }

    #[test]
    fn a_claude_chat_starts_with_claude_codes_limit_and_hands_off_on_a_change() {
        let mut rig =
            HostTestRig::single_for_socket(1971, AgentModel::ClaudeOpus, "i-1971-09abcdef.sock");
        rig.runtime.core.status = ChatStatus::Ready;
        let environment = rig.worktree().join("provider-environment.txt");
        rig.runtime.executables.claude = write_executable_script(
            rig.worktree(),
            "capture-claude",
            &format!(
                "#!/bin/sh\nenv > '{0}.tmp'\nmv '{0}.tmp' '{0}'\nexec /bin/cat\n",
                environment.display()
            ),
        );
        rig.store
            .write_subagent_limit(&rig.identity, &SubagentLimitSetting { limit: Some(5) })
            .unwrap();
        let agent = AgentIdentity::of_chat(rig.runtime.core.agent, &rig.identity)
            .unwrap()
            .unwrap();
        let executables = rig.runtime.executables.clone();
        rig.runtime
            .host
            .session
            .run_agent(agent, &executables, AgentLaunch::Start)
            .unwrap();
        assert_eq!(rig.runtime.host.session.subagent_limit.limit, Some(5));
        wait_for_file(&environment, "the Claude provider never launched");
        let launched = fs::read_to_string(&environment).unwrap();
        assert!(
            launched
                .lines()
                .any(|line| line == "CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS=5"),
            "{launched}"
        );

        rig.store
            .write_subagent_limit(&rig.identity, &SubagentLimitSetting { limit: Some(40) })
            .unwrap();
        rig.runtime.advance_subagent_limit().unwrap();
        let handoff = rig
            .store
            .read_subagent_handoff(&rig.identity)
            .unwrap()
            .unwrap();
        assert_eq!(handoff.model, AgentModel::ClaudeOpus);
        assert!(handoff.instruction.contains("40"));
        advance_until(
            &mut rig.runtime,
            |runtime| runtime.host.session.subagent_handoff.is_none(),
            "the idle Claude provider never exited",
        );
        assert!(rig.runtime.host.session.runner.is_none());
        assert_eq!(rig.runtime.core.status, ChatStatus::Ready);
    }

    #[test]
    fn a_mixed_chats_limit_change_never_pauses_its_model() {
        let mut rig = HostTestRig::mixed_socket(1972, "i-1972-09abcdef.sock");
        rig.runtime.host.session.runner = Some(test_agent_runner(
            AgentIdentity::of_mixed_member(AgentModel::CodexSol, &rig.identity).unwrap(),
            AgentClient::Codex(CodexClient::resumed_test_client("member-thread")),
        ));
        rig.runtime.core.live_subordinate_agents = 1;
        rig.store
            .write_subagent_limit(&rig.identity, &SubagentLimitSetting { limit: Some(20) })
            .unwrap();
        rig.runtime.advance_subagent_limit().unwrap();
        assert!(rig.runtime.host.session.subagent_handoff.is_none());
        assert!(rig
            .store
            .read_subagent_handoff(&rig.identity)
            .unwrap()
            .is_none());
        let runner = rig.runtime.host.session.runner.as_ref().unwrap();
        assert!(!runner.termination_started());
        assert!(runner.pending.is_empty());
        assert!(rig.queued().is_empty());
    }

    #[test]
    fn an_idle_limit_change_waits_for_future_input_without_starting_a_task() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.host.session.workspace.identity.clone();
        store
            .write_subagent_limit(&identity, &SubagentLimitSetting { limit: Some(20) })
            .unwrap();
        advance_until(
            &mut runtime,
            |runtime| runtime.host.session.subagent_handoff.is_none(),
            "the idle provider never exited",
        );
        assert!(runtime.host.session.runner.is_none());
        assert!(runtime.host.session.retains_dormant_build);
        assert_eq!(runtime.core.status, ChatStatus::Ready);
        assert!(store.read_chat_queued(&identity).unwrap().is_empty());
        assert!(!runtime.provider_queue_recovery_needed);
    }

    #[test]
    fn changing_an_active_turn_asks_to_pause_and_stop_cancels_the_handoff() {
        let (_temporary, mut runtime) = fixture();
        runtime.host.session.runner.as_mut().unwrap().client.handle_message(
            json!({"method": "turn/started", "params": {"threadId": "original-thread", "turn": {"id": "turn"}}}),
            &mut runtime.core, 1970, 1).unwrap();
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.host.session.workspace.identity.clone();
        store
            .write_subagent_limit(&identity, &SubagentLimitSetting { limit: Some(20) })
            .unwrap();
        runtime.advance_subagent_limit().unwrap();
        let handoff = store.read_subagent_handoff(&identity).unwrap().unwrap();
        assert!(handoff.instruction.contains("20"));
        assert!(matches!(handoff.phase, SubagentLimitPhase::Waiting));
        assert!(!runtime
            .host
            .session
            .runner
            .as_ref()
            .unwrap()
            .termination_started());
        runtime.host.session.stop(&mut runtime.core, true);
        assert!(store.read_subagent_handoff(&identity).unwrap().is_none());
        assert!(runtime.host.session.subagent_handoff.is_none());
        assert_eq!(
            store.read_subagent_limit(&identity).unwrap().limit,
            Some(20)
        );
        assert!(store.read_chat_queued(&identity).unwrap().is_empty());
    }

    #[test]
    fn messages_after_the_pause_wait_and_recovered_handoffs_fence_before_dispatch() {
        let (_temporary, mut runtime) = fixture();
        let handoff = waiting_handoff(&mut runtime);
        let pause = PendingMessage::Instruction {
            item: format!("subagent-limit:{}:pause", handoff.id),
            text: handoff.instruction,
            recorded: true,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        };
        runtime
            .host
            .session
            .queue_pending_message(pause.clone())
            .unwrap();
        let user = PendingMessage::User {
            item: "user:later".to_owned(),
            text: "Keep this user input".to_owned(),
            recorded: false,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        };
        runtime
            .host
            .session
            .queue_pending_message(user.clone())
            .unwrap();
        assert_eq!(
            runtime.host.session.runner.as_ref().unwrap().pending.len(),
            2,
            "the pause must not be coalesced into later input"
        );
        assert!(!runtime.host.session.subagent_handoff_holds_message(&pause));
        assert!(runtime.host.session.subagent_handoff_holds_message(&user));
        assert_eq!(
            runtime.host.session.send(&mut runtime.core, &user).unwrap(),
            MessageDisposition::Hold
        );
        runtime.host.session.subagent_handoff_recovered = true;
        assert!(runtime.subagent_restart_fencing());
        assert!(runtime.host.session.subagent_handoff_holds_message(&pause));
        runtime.advance_subagent_limit().unwrap();
        assert!(runtime.subagent_restart_fencing());
        assert!(!runtime.host.session.subagent_handoff_recovered);
    }
    #[test]
    fn changing_only_allowed_models_uses_the_tool_roles_restart_handoff() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.own_identity();
        runtime
            .host
            .session
            .provider_settings
            .set_provider_enabled(Backend::Codex, true)
            .unwrap();
        let initial = AgentModel::first_offered(Backend::Codex);
        store
            .write_coordinator_setting(
                &identity,
                &CoordinatorSetting {
                    enabled: true,
                    inherit_subagent_limits: false,
                    allowed: [PickerChoice::Single(initial).key().to_owned()].into(),
                    set_by: CoordinatorSetter::Person,
                },
            )
            .unwrap();
        runtime.host.session.tool_roles = crate::coordination::tool_roles(&store, &identity);
        runtime.host.session.coordinator_models = vec![initial.context_key().to_owned()];
        runtime.advance_subagent_limit().unwrap();
        assert!(runtime.host.session.subagent_handoff.is_none());
        store
            .change_coordinator_setting(
                &identity,
                &CoordinatorChange::Allow {
                    key: "mixed".to_owned(),
                },
            )
            .unwrap();
        runtime.advance_subagent_limit().unwrap();
        let handoff = store.read_subagent_handoff(&identity).unwrap().unwrap();
        assert_eq!(handoff.reason, ProviderRestartReason::ToolRoles);
        assert!(handoff.instruction.contains("allowed models changed"));
        assert_eq!(
            crate::coordination::tool_roles(&store, &identity),
            runtime.host.session.tool_roles
        );
        let latest = crate::coordination::coordinator_models(
            &store,
            &identity,
            &runtime
                .host
                .session
                .provider_settings
                .load()
                .unwrap()
                .enabled_providers,
        );
        assert_eq!(latest, [initial.context_key(), "mixed"]);
        // This saved schema is loaded at the next provider launch, never
        // inferred from the prior provider's roles.
        let declaration = runtime.host.session.build_broker.access().mcp_bridge(
            initial,
            runtime.host.session.tool_roles,
            &latest,
        );
        assert_eq!(
            serde_json::from_str::<Vec<String>>(
                &declaration.environment[crate::vm_bridge::COORDINATOR_MODELS_ENV]
            )
            .unwrap(),
            latest
        );
    }

    /// Giving the chat a folder restarts its provider on the same
    /// conversation in a new sandbox, and a provider started with the saved
    /// list is not restarted again.
    #[test]
    fn changed_files_and_folders_use_their_own_restart_handoff() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.own_identity();
        runtime.advance_subagent_limit().unwrap();
        assert!(runtime.host.session.subagent_handoff.is_none());
        store
            .change_path_access(
                &identity,
                &PathAccessChange::Add(PathGrant {
                    path: std::path::PathBuf::from("/data/notes"),
                    kind: PathKind::Directory,
                    access: PathAccess::ReadWrite,
                    granted_by: PathGrantSetter::Person,
                }),
            )
            .unwrap();
        runtime.advance_subagent_limit().unwrap();
        let handoff = store.read_subagent_handoff(&identity).unwrap().unwrap();
        assert_eq!(handoff.reason, ProviderRestartReason::PathAccess);
        assert!(handoff.instruction.contains("extra files and folders"));
        // A provider started with the saved list is restarted for nothing.
        store.clear_subagent_handoff(&identity).unwrap();
        runtime.host.session.subagent_handoff = None;
        runtime.host.session.path_access = store.effective_path_access(&identity).unwrap();
        runtime.advance_subagent_limit().unwrap();
        assert!(runtime.host.session.subagent_handoff.is_none());
    }
}

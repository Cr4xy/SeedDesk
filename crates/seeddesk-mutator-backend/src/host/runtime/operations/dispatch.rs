use super::super::{
    ChatHostRuntime, TO_MIXED_AGENT_STILL_WORKING, TO_SOLO_AGENT_STILL_WORKING,
    TO_SOLO_PROVIDER_EXIT_PENDING,
};
use crate::{
    agent_is_working, chat_became_mixed_message, chat_became_solo_message, diagnostic_line,
    duplicate_chat_attachments, now_unix_ms, record_duplicated_log, resumed_chat_diagnostic_line,
    AgentLaunch, AgentModel, ChatAgent, ChatStatus, ChatWorkspace, ProviderDispatchState,
    TranscriptRecord, CHAT_LOG_SCHEMA,
};
use anyhow::{anyhow, bail, ensure, Context, Result};

pub(in crate::host::runtime) fn disabled_provider_message(provider: &str) -> String {
    format!(
        "{provider} is disabled, so this chat's model cannot start, and your message was not \
         queued. Enable {provider} in Mutator Settings → Providers, or choose Switch to \
         mixed chat in this chat's menu so an enabled model answers, then send it again."
    )
}

pub(in crate::host::runtime) fn retired_provider_message(provider: &str) -> String {
    format!(
        "{provider} is no longer supported, so this chat's model cannot start, and your message \
         was not queued. Choose Switch to mixed chat in this chat's menu so an enabled model \
         answers, or duplicate this chat onto another model."
    )
}

impl ChatHostRuntime {
    pub(in crate::host::runtime) fn ensure_dormant_agent_started(&mut self) -> Result<()> {
        self.ensure_dormant_agent_started_for_item(None)
    }

    pub(in crate::host::runtime) fn ensure_dormant_agent_started_for_item(
        &mut self,
        item: Option<&str>,
    ) -> Result<()> {
        if !self.host.session.retains_dormant_build {
            return Ok(());
        }
        // Check scripted turn before starting a provider so a program opening never routes to a
        // model.
        if self.begin_scripted_turn_for_item(item)? {
            return Ok(());
        }
        self.start_deferred_provider()
    }

    /// Refuses before queueing because a queued message prevents converting to a mixed chat.
    /// Programs holding the turn need no provider, and unreadable settings fall through to ordinary
    /// start.
    pub(in crate::host::runtime) fn disabled_provider_refusal(&self) -> Option<String> {
        let session = &self.host.session;
        if session.runner.is_some()
            || session.a_program_holds_this_turn()
            || self
                .scripted_first_turn
                .as_ref()
                .is_some_and(|record| !record.finished && !record.recovery_ambiguous)
        {
            return None;
        }
        let ChatAgent::Single { model } = self.core.agent else {
            return None;
        };
        let Some(backend) = model.backend() else {
            return Some(retired_provider_message(model.backend_label()));
        };
        if !session.retains_dormant_build {
            return None;
        }
        let enabled = session.provider_settings.load().ok()?.enabled_providers;
        (!enabled.contains(&backend)).then(|| disabled_provider_message(backend.label()))
    }

    /// Starts a deferred provider (e.g. hosts holding a build, waiting on a card, or carrying
    /// repository work). Resumes any existing backend conversation, or starts fresh if no model has
    /// answered yet.
    pub(in crate::host::runtime) fn start_deferred_provider(&mut self) -> Result<()> {
        ensure!(
            !self.provider_parked(),
            "The chat's saved wait has not finished; the message remains pending."
        );
        if self.host.session.runner.is_some() {
            return Ok(());
        }
        let identity = self.host.session.workspace.identity.clone();
        let recorded = self
            .host
            .session
            .ownership
            .store
            .read_agent_session(&identity)?;
        // Refuses starting fresh if a model already answered without a recorded session, which
        // would silently drop its context. Chats with no model answers—including solo-program first
        // turns (`solo_conversation_unopened`)—have no context to lose.
        ensure!(
            recorded.is_some()
                || !self.core.has_answered()
                || self.core.solo_conversation_unopened(),
            "the dormant chat records no provider conversation"
        );
        let provider = self
            .core
            .single_agent_identity(&identity)?
            .context("a mixed chat cannot retain a dormant single-agent build")?;
        let launch = recorded
            .as_ref()
            .map_or(AgentLaunch::Start, AgentLaunch::Resume);
        if recorded.is_none() {
            // The context is queued durably, and a queued entry holds
            // Switch to mixed chat: never queue it for a provider that cannot
            // start.
            self.host
                .session
                .provider_settings
                .require_provider_enabled(provider.backend)?;
            self.prepare_scripted_model_context()?;
        }
        self.host
            .session
            .run_agent_for(&mut self.core, provider, &self.executables, launch)?;
        self.core.status = ChatStatus::Connecting;
        self.revision = self.revision.wrapping_add(1).max(1);
        if let Some(line) = resumed_chat_diagnostic_line(
            self.resuming_stored_chat,
            &identity,
            self.core.agent,
            recorded.as_ref(),
            &self.host.session.workspace.path,
            &self.host.session.workspace.branch,
        ) {
            let _ = diagnostic_line(line);
        }
        Ok(())
    }

    /// Converts to a mixed chat while deliberately leaving the last answering provider running with
    /// its process and context intact; the next handover replaces it like any model transition.
    pub(in crate::host::runtime) fn execute_to_mixed(&mut self) -> Result<String> {
        let ChatAgent::Single { model } = self.core.agent else {
            // Asked twice, or asked from two windows at once. The chat is in
            // the state that was wanted, so this is an answer rather than a
            // refusal — an unknown outcome must always be safe to retry.
            return Ok("This chat is already a mixed chat.".to_owned());
        };
        ensure!(
            self.core.background_tasks == 0
                && !agent_is_working(
                    &self.core.status,
                    self.core.background_tasks,
                    self.core.live_subordinate_agents,
                ),
            "{TO_MIXED_AGENT_STILL_WORKING}"
        );
        // Mixed-chat outboxes may only hold a single handover; converting over a queued
        // single-agent message would leave a durable queue no later host can load, making the chat
        // unopenable.
        ensure!(
            self.host.session.subagent_handoff.is_none()
                && !self.host.session.message_is_waiting()
                && self
                    .host
                    .session
                    .ownership
                    .store
                    .read_chat_queued(&self.host.session.workspace.identity)?
                    .is_empty(),
            "{TO_MIXED_AGENT_STILL_WORKING}"
        );
        let identity = self.host.session.workspace.identity.clone();
        let store = self.host.session.ownership.store.clone();
        // What the provider's context already holds, taken before the records
        // below are appended: the notice of the change is itself something the
        // model has not been told, so it belongs to the next handover.
        let fed = self.core.transcript_messages_total;
        // Only record a session in the roster when resuming it actually resumes this conversation:
        // backends name sessions after first answer, and a duplicate's copied prefix is not
        // delivered until its first new message.
        let carried = store
            .read_agent_session(&identity)?
            .filter(|_| self.core.pending_duplicate_prefix().is_none());
        // A chat that was mixed before keeps what every model held then: the
        // models that answered it come back to their own conversations and are
        // fed from their own marks, as if it had never stopped being mixed.
        let mut roster = store.read_mixed_roster(&identity)?;
        if let Some(session) = &carried {
            let member = roster.entry(model);
            member.session = Some(session.id.clone());
            // A solo model still owed the catch-up never read what the others
            // wrote before it became solo, so its mark stays where it was and
            // its next handover carries that span again.
            member.fed = match self.core.owed_solo_catch_up() {
                Some(solo) if solo.model == model => solo.fed,
                _ => fed,
            };
        }
        // Persist and fence the mixed roster before recording the transcript change: crashing in
        // the reverse order would leave a mixed chat with unknown models, whereas an unread roster
        // on a single-agent chat is harmless.
        store.write_mixed_roster(&identity, &roster)?;
        store
            .ensure_sidecars_durable()
            .context("fence the mixed roster before recording the change")?;
        ensure!(
            self.core
                .apply_and_record(TranscriptRecord::Mixed { from: model }),
            "the change could not be recorded durably, so this chat still has one agent"
        );
        self.host.session.roster = Some(roster);
        // A dormant host holds a build for a single agent it would start on
        // the next message. A mixed chat starts nobody, so that offer has to
        // go with the conversion rather than fail the first message after it.
        self.host.session.retains_dormant_build = false;
        self.core.voice = self
            .host
            .session
            .runner
            .as_ref()
            .map(|runner| runner.identity.model);
        // The one conversation a chat with one agent records is now one of
        // several, and the roster is where they all live. Failing here costs
        // nothing: a mixed chat never reads this file again.
        if let Err(error) = store.clear_agent_session(&identity) {
            let _ = diagnostic_line(format!(
                "mutator_chat_to_mixed_session_retained chat={identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
        self.core.apply_and_record(TranscriptRecord::System {
            text: chat_became_mixed_message(model, carried.is_some()),
            at_unix_ms: None,
        });
        let _ = diagnostic_line(format!(
            "mutator_chat_to_mixed chat={identity} from={} carried={} fed={fed}\n",
            model.context_key(),
            carried.is_some(),
        ));
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(if self.provider_parked() {
            "This chat is a mixed chat now. Its saved wait continues; handing a model the turn ends the wait."
        } else {
            "This chat is a mixed chat now; hand a model the turn to go on."
        }.to_owned())
    }

    pub(in crate::host::runtime) fn solo_keeps_runner(&self, model: AgentModel) -> bool {
        self.core.agent.is_mixed()
            && self
                .host
                .session
                .runner
                .as_ref()
                .is_some_and(|runner| !runner.stream_ended && runner.identity.model == model)
    }

    /// Converts a mixed chat to solo `model`, promoting its roster session and deferring catch-up
    /// of other models' messages until the first user message (leaving the roster on disk for mixed
    /// roundtrips). If another model's runner is still live, triggers non-blocking termination so
    /// the frontend retries until exited.
    pub(in crate::host::runtime) fn execute_to_solo(
        &mut self,
        model: AgentModel,
    ) -> Result<String> {
        if let ChatAgent::Single { model: current } = self.core.agent {
            // Asked twice, or from two windows at once: the chat is already
            // what was wanted, so this answers rather than refuses, and an
            // unknown outcome stays safe to retry.
            ensure!(
                current == model && self.core.solo.is_some(),
                "only a mixed chat can become a solo chat"
            );
            return Ok(format!(
                "This chat is already a solo chat with {}.",
                model.full_label()
            ));
        }
        // Keeping the model already answering changes only future routing.
        // Its turn, subordinate agents and background work keep the same
        // provider and worktree, so none of them needs to finish first.
        ensure!(
            self.solo_keeps_runner(model)
                || !agent_is_working(
                    &self.core.status,
                    self.core.background_tasks,
                    self.core.live_subordinate_agents,
                ),
            "{TO_SOLO_AGENT_STILL_WORKING}"
        );
        self.host
            .session
            .provider_settings
            .require_model_enabled(model)?;
        let live = self
            .host
            .session
            .runner
            .as_ref()
            .filter(|runner| !runner.stream_ended)
            .map(|runner| runner.identity.model);
        // A message still queued for the model whose process is running is
        // the reader steering its turn; it reaches that model first.
        ensure!(
            self.host.session.subagent_handoff.is_none()
                && (live.is_none() || !self.host.session.message_is_waiting()),
            "{TO_SOLO_AGENT_STILL_WORKING}"
        );
        if live != Some(model) {
            if !self.host.session.release_mixed_runner(&mut self.core)? {
                return Err(anyhow!("{TO_SOLO_PROVIDER_EXIT_PENDING}"));
            }
            // As for a handover: whatever the ended process never took was
            // the Mutator's handover to that one model, and the model taking
            // the chat over is given the transcript it was made of anyway.
            self.host.session.abandon_undeliverable_outbox()?;
            self.host.session.runner = None;
        }
        let identity = self.host.session.workspace.identity.clone();
        let store = self.host.session.ownership.store.clone();
        let roster = match self.host.session.roster.clone() {
            Some(roster) => roster,
            None => store.read_mixed_roster(&identity)?,
        };
        let session = roster.session(model);
        let fed = roster.fed(model);
        // Write the model's session before recording the solo transition: crashing in between
        // leaves a mixed chat with an unread session file rather than a solo chat missing its
        // conversation.
        store
            .clear_agent_session(&identity)
            .context("forget the conversation recorded before this chat was mixed")?;
        if let Some(session) = &session {
            store.write_agent_session(&identity, session)?;
        }
        store
            .ensure_sidecars_durable()
            .context("fence the solo model's conversation before recording the change")?;
        ensure!(
            self.core
                .apply_and_record(TranscriptRecord::Solo { model, fed }),
            "the change could not be recorded durably, so this chat is still a mixed chat"
        );
        self.host.session.roster = None;
        self.core.voice = None;
        // With the model's process still running, its next message goes
        // straight to it. Without one, the next message starts it, as it
        // starts any chat whose host has no agent running.
        self.host.session.retains_dormant_build = self.host.session.runner.is_none();
        if let Some(runner) = self.host.session.runner.as_mut() {
            // A conversation the model already holds was recorded in the
            // roster and copied into the chat's session above. One it has not
            // named yet is recorded where a solo chat keeps it.
            runner.session_recorded = session.is_some();
        }
        self.core.apply_and_record(TranscriptRecord::System {
            text: chat_became_solo_message(model, session.is_some()),
            at_unix_ms: None,
        });
        let _ = diagnostic_line(format!(
            "mutator_chat_to_solo chat={identity} model={} resumed={} fed={fed} kept_process={}\n",
            model.context_key(),
            session.is_some(),
            live == Some(model),
        ));
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(format!(
            "This chat is a solo chat with {} now.",
            model.full_label()
        ))
    }

    pub fn execute_dispatch(&mut self, text: &str) -> Result<String> {
        let command = text.trim();
        if command == "/dispatch inspect" {
            return self
                .host
                .session
                .unknown_dispatch_notice()
                .context("this chat has no unresolved provider dispatch");
        }
        let Some(message) = self.host.session.unknown_dispatch() else {
            // The exact decision may have committed before its response was
            // lost. Once the durable front item is gone, replay is complete.
            return Ok("The stored dispatch decision was already applied.".to_owned());
        };
        let item = message
            .outbox_id()
            .context("the unresolved dispatch has no durable item identity")?
            .to_owned();
        let state = message.dispatch_state();
        // Accept bare `/dispatch {verb}` without `{item}`: at most one operation pauses a chat at a
        // time, so requiring the user to retype ~100 opaque characters adds no precision.
        let names_it = |verb: &str| {
            command == format!("/dispatch {verb}") || command == format!("/dispatch {verb} {item}")
        };
        let outcome = if names_it("accept") && state == ProviderDispatchState::Unknown {
            self.host.session.accept_unknown_dispatch(&item)?;
            format!("Stored operation {item} was marked accepted and will not be replayed.")
        } else if names_it("resend") {
            self.host.session.authorize_unknown_dispatch_replay(&item)?;
            format!("Replay of stored operation {item} was explicitly authorized.")
        } else if names_it("drop") && state == ProviderDispatchState::Refused {
            self.host.session.drop_refused_dispatch(&item)?;
            format!("Provider-refused operation {item} was removed from the durable outbox.")
        } else {
            bail!(
                "the command does not exactly resolve the paused operation; {}",
                self.host
                    .session
                    .unknown_dispatch_notice()
                    .unwrap_or_else(|| "inspect the provider conversation first".to_owned())
            )
        };
        self.host.session.review_waits_for_person = false;
        let provider_ready = self
            .host
            .session
            .runner
            .as_ref()
            .is_some_and(|runner| runner.client.ready_for_input());
        self.core.status = if provider_ready {
            ChatStatus::Ready
        } else {
            ChatStatus::Connecting
        };
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(outcome)
    }

    pub(in crate::host::runtime) fn execute_duplicate(
        &mut self,
        request_id: &str,
        agent: ChatAgent,
        chat_id: u64,
    ) -> Result<String> {
        if let ChatAgent::Single { model } = agent {
            model.active_backend()?;
        }
        let source_identity = self.host.session.workspace.identity.clone();
        let store = self.host.session.ownership.store.clone();
        store.recover_chat_publication_intents()?;
        if let Some(identity) =
            store.completed_hosted_duplicate(request_id, &source_identity, agent, chat_id)?
        {
            self.revision = self.revision.wrapping_add(1).max(1);
            return Ok(identity);
        }
        ensure!(
            matches!(self.core.status, ChatStatus::Ready)
                && self.core.background_tasks == 0
                && self.core.live_subordinate_agents == 0
                && !self.host.session.message_is_waiting()
                && !self.host.session.build_broker.build_in_progress(),
            "the source host is not quiescent"
        );
        let workspace = ChatWorkspace::duplicate(&self.host.session.workspace, chat_id)?;
        let retained_path = workspace.directory.clone();
        for record in workspace.created_worktree_records()? {
            store.write_chat_worktree(&workspace.identity, &record)?;
        }
        let (source_attachments, destination_attachments, attachment_bundle) =
            duplicate_chat_attachments(
                &self.host.session.ownership.store,
                &source_identity,
                &workspace.identity,
            )
            .with_context(|| {
                format!(
                    "copy hosted chat attachments; the duplicate is retained at {}",
                    retained_path.display()
                )
            })?;
        let destination_identity = workspace.identity.clone();
        let mut recorder = store.create_staged_recorder(&TranscriptRecord::Created {
            schema: CHAT_LOG_SCHEMA,
            uuid: destination_identity.clone(),
            chat: chat_id,
            agent: Some(agent),
            backend: None,
            model: None,
            branch: workspace.branch.clone(),
            worktree: workspace.directory.clone(),
            base_branch: workspace.base_branch.clone(),
            base_oid: workspace.base_oid.clone(),
            workspace_deferred: false,
            worktrees_on_demand: workspace.layout == crate::WorkspaceLayout::Workspace,
            created_unix_ms: now_unix_ms(),
            repair: None,
            duplicated_from: Some(source_identity.clone()),
            duplicated_messages: Some(self.core.transcript_messages_total),
            duplicate_request_id: Some(request_id.to_owned()),
        })?;
        record_duplicated_log(
            &store.log_path(&source_identity),
            &mut recorder,
            &source_attachments,
            &destination_attachments,
            &destination_identity,
        )?;
        let recorder = store.publish_staged_recorder(&destination_identity, recorder)?;
        drop(recorder);
        store.ensure_chat_publications_durable()?;
        if let Err(error) = attachment_bundle.commit() {
            // The public bundle and transcript are already the logical
            // duplicate. This only failed to retire the bundle's hidden lock
            // name, which the ordinary janitor can finish later.
            let _ = diagnostic_line(format!(
                "mutator_attachment_bundle_retirement_deferred chat={destination_identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
        if let Some(name) = store.read_chat_name(&source_identity) {
            if let Err(error) = store.write_chat_name(&destination_identity, &name) {
                // A custom name is optional metadata. Losing it must not turn
                // a committed duplicate into an ambiguous failed operation.
                let _ = diagnostic_line(format!(
                    "mutator_chat_duplicate_name_failed chat={destination_identity} reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
        let _ = diagnostic_line(format!(
            "mutator_chat_host_duplicated from={} chat={} worktree={}\n",
            source_identity,
            destination_identity,
            retained_path.display()
        ));
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(destination_identity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::runtime::test_support::*;
    use crate::tests_prelude::*;

    #[test]
    fn a_mixed_chat_becomes_solo_on_its_models_own_conversation_and_mixed_again_on_all_of_them() {
        let mut rig = HostTestRig::mixed_socket(871, "i-871-09abcdef.sock");
        let mut roster = MixedRoster::empty();
        roster.entry(AgentModel::ClaudeOpus).session = Some("opus-conversation".to_owned());
        roster.entry(AgentModel::ClaudeOpus).fed = 1;
        roster.entry(AgentModel::CodexSol).session = Some("sol-conversation".to_owned());
        rig.store
            .write_mixed_roster(&rig.identity, &roster)
            .unwrap();
        rig.runtime.host.session.roster = Some(roster.clone());
        assert!(rig
            .runtime
            .core
            .push_user_message("Which of you takes this?"));

        // Nothing changes while a turn is under way; the frontend holds the
        // conversion by this exact sentence and offers it again.
        rig.runtime.core.status = ChatStatus::Streaming;
        let held = rig.answer(
            "87187187-0000-4000-8000-000000000001",
            ChatHostWireCommand::ToSolo {
                model: AgentModel::ClaudeOpus,
            },
        );
        assert!(!held.ok && held.retryable);
        assert_eq!(held.error.as_deref(), Some(TO_SOLO_AGENT_STILL_WORKING));
        assert_eq!(rig.runtime.core.agent, ChatAgent::Mixed);
        rig.runtime.core.status = ChatStatus::Ready;

        let solo = ChatHostWireCommand::ToSolo {
            model: AgentModel::ClaudeOpus,
        };
        let accepted = rig.answer("87187187-0000-4000-8000-000000000002", solo.clone());
        assert!(accepted.ok, "{:?}", accepted.error);
        assert_eq!(
            rig.runtime.core.agent,
            ChatAgent::chosen(AgentModel::ClaudeOpus)
        );
        assert_eq!(
            rig.store.read_agent_session(&rig.identity).unwrap(),
            Some(AgentSession {
                schema: CHAT_SIDECAR_SCHEMA,
                backend: crate::RecordedBackend::Claude,
                id: "opus-conversation".to_owned(),
            }),
            "the chat's one conversation is the one the model held in the mixed chat"
        );
        assert_eq!(
            rig.store.read_mixed_roster(&rig.identity).unwrap(),
            roster,
            "the roster stays for the chat to become mixed again"
        );
        assert!(rig.runtime.host.session.roster.is_none());
        assert!(
            rig.runtime.host.session.retains_dormant_build,
            "with no process running, the next message starts the model"
        );
        let (records, problem) = TranscriptTail::open(&rig.store.log_path(&rig.identity))
            .unwrap()
            .take_complete_lines();
        assert!(problem.is_none());
        assert!(records.contains(&TranscriptRecord::Solo {
            model: AgentModel::ClaudeOpus,
            fed: 1,
        }));

        let again = rig.answer("87187187-0000-4000-8000-000000000003", solo);
        assert!(again.ok, "{:?}", again.error);
        let other = rig.answer(
            "87187187-0000-4000-8000-000000000004",
            ChatHostWireCommand::ToSolo {
                model: AgentModel::CodexSol,
            },
        );
        assert!(!other.ok && !other.retryable);
        assert_eq!(
            rig.runtime.core.agent,
            ChatAgent::chosen(AgentModel::ClaudeOpus)
        );

        let mixed = rig.answer(
            "87187187-0000-4000-8000-000000000005",
            ChatHostWireCommand::ToMixed,
        );
        assert!(mixed.ok, "{:?}", mixed.error);
        assert_eq!(rig.runtime.core.agent, ChatAgent::Mixed);
        let back = rig.store.read_mixed_roster(&rig.identity).unwrap();
        assert_eq!(
            back.member(AgentModel::CodexSol),
            roster.member(AgentModel::CodexSol),
            "a model that was not solo keeps its conversation and its mark"
        );
        let opus = back.member(AgentModel::ClaudeOpus).unwrap();
        assert_eq!(opus.session.as_deref(), Some("opus-conversation"));
        assert_eq!(
            opus.fed, 1,
            "the solo model never read what the others wrote, so its mark did not move"
        );
    }
    #[test]
    fn duplicate_retry_waits_for_the_original_ready_transcript_after_store_reopen() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, mut host, chat) = test_hosted_single_chat(1461);
        let source = host.session.workspace.clone();
        let original_store = host.session.ownership.store.clone();
        let destination = ChatWorkspace::duplicate(&source, 1462).unwrap();
        let mut header = test_created_record(&destination.identity, 1);
        let request_id = "14621462-2323-4545-8787-515151515151";
        if let TranscriptRecord::Created {
            chat,
            branch,
            worktree,
            base_branch,
            base_oid,
            agent,
            duplicated_from,
            duplicated_messages,
            duplicate_request_id,
            ..
        } = &mut header
        {
            *chat = 1462;
            *branch = destination.branch.clone();
            *worktree = destination.path.clone();
            *base_branch = destination.base_branch.clone();
            *base_oid = destination.base_oid.clone();
            *agent = Some(chat_agent_for_duplicate());
            *duplicated_from = Some(source.identity.clone());
            *duplicated_messages = Some(0);
            *duplicate_request_id = Some(request_id.into());
        }
        let recorder = original_store.create_staged_recorder(&header).unwrap();
        let recorder = original_store
            .publish_staged_recorder_observed_and_sync(
                &destination.identity,
                recorder,
                |_| {},
                |_, _, _| Err(std::io::Error::from_raw_os_error(libc::ENOSPC).into()),
                |_| Ok(()),
            )
            .unwrap();
        let ready = recorder.path.clone();
        let inode = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&ready).unwrap().ino()
        };
        drop(recorder);
        host.session.ownership.store = independently_reopened_chat_store(&original_store);
        let store = host.session.ownership.store.clone();
        store.inject_ready_link_error(Some(libc::ENOSPC));
        let mut runtime = test_runtime_socket(host, chat, "i-1461-recovery.sock");
        let before = checkout_git_stdout(
            &source.canonical_root,
            &["worktree", "list", "--porcelain"],
            "read worktrees",
        )
        .unwrap();
        let command = ChatHostWireCommand::Duplicate {
            agent: chat_agent_for_duplicate(),
            chat_id: 1462,
        };
        let refused = answer_ipc_command(&mut runtime, request_id, command.clone());
        assert!(!refused.ok && refused.retryable, "{refused:?}");
        assert!(ready.exists());
        assert!(!store.log_path(&destination.identity).exists());
        assert_eq!(
            checkout_git_stdout(
                &source.canonical_root,
                &["worktree", "list", "--porcelain"],
                "read worktrees"
            )
            .unwrap(),
            before
        );
        store.inject_ready_link_error(None);
        let accepted = answer_ipc_command(&mut runtime, request_id, command);
        assert!(accepted.ok, "{accepted:?}");
        assert!(
            matches!(accepted.payload, Some(ChatHostWirePayload::Command { ref outcome, accepted: true }) if outcome == &format!("duplicated:{}", destination.identity))
        );
        assert_eq!(
            {
                use std::os::unix::fs::MetadataExt;
                fs::metadata(store.log_path(&destination.identity))
                    .unwrap()
                    .ino()
            },
            inode
        );
        assert!(!ready.exists());
        assert_eq!(
            checkout_git_stdout(
                &source.canonical_root,
                &["worktree", "list", "--porcelain"],
                "read worktrees"
            )
            .unwrap(),
            before
        );
    }

    fn chat_agent_for_duplicate() -> ChatAgent {
        ChatAgent::chosen(AgentModel::ClaudeOpus)
    }
}

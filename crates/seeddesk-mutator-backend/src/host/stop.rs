//! Resolve an explicit Stop whose exact host no longer answers. Socket
//! failure is only a reason to try; the two kernel locks supply authority.
use crate::{
    diagnostic_line, open_chat_log, ChatStore, ConversationCore, GuardianHostedChatDescriptor,
    HostCommand, HostCommandRequest, PreparedMessagesRead, QueuedMessageRecord,
};
use anyhow::{bail, ensure, Context, Result};

/// What the transcript says when an explicit Stop ends the chat's automatic
/// wait for its provider, whether the host still running it records the
/// Stop or a later one finishes the Stop for a host that is gone.
pub const STOPPED_PROVIDER_WAIT_MESSAGE: &str = "You cancelled this chat’s pending work.";

pub fn empty_durable_outbox(
    store: &ChatStore,
    identity: &str,
    chat: &mut ConversationCore,
    reason: &str,
) -> Result<usize> {
    empty_durable_outbox_with_claim(store, identity, chat, reason, None)
}

pub fn empty_durable_outbox_with_claim(
    store: &ChatStore,
    identity: &str,
    chat: &mut ConversationCore,
    reason: &str,
    claim: Option<&crate::WorkspaceLifecycleClaim>,
) -> Result<usize> {
    let queued = store.read_chat_queued(identity)?;
    if queued.is_empty() {
        return Ok(0);
    }
    let mut written_by_the_person = 0;
    for record in &queued {
        let recorded = match record {
            QueuedMessageRecord::User {
                item,
                text,
                recorded,
                ..
            } => {
                if !*recorded {
                    written_by_the_person += 1;
                }
                *recorded || chat.push_user_message_with_item(Some(item), text)
            }
            QueuedMessageRecord::Instruction {
                item,
                text,
                recorded,
                ..
            } => *recorded || chat.push_instruction_message_with_item(Some(item), text),
            QueuedMessageRecord::Handover { .. } => true,
        };
        ensure!(
            recorded,
            "the durable transcript refused a message no agent ever took"
        );
    }
    if let Some(claim) = claim {
        store.write_chat_queued_held(identity, &[], claim)?;
    } else {
        store.write_chat_queued(identity, &[])?;
    }
    store
        .ensure_sidecars_durable()
        .context("fence the outbox this chat gave up")?;
    let _ = diagnostic_line(format!(
            "mutator_retired_outbox chat={} reason={reason} entries={} written_by_the_person={written_by_the_person}\n",
            identity,
            queued.len(),
        ));
    Ok(written_by_the_person)
}

pub fn give_unsent_opening_back(store: &ChatStore, identity: &str) -> Result<()> {
    give_unsent_opening_back_with_claim(store, identity, None)
}

pub fn give_unsent_opening_back_with_claim(
    store: &ChatStore,
    identity: &str,
    claim: Option<&crate::WorkspaceLifecycleClaim>,
) -> Result<()> {
    let queued = store.read_chat_queued(identity)?;
    if queued.is_empty() {
        return Ok(());
    }
    let mut opening = queued
        .iter()
        .filter_map(|record| match record {
            // Only what the person wrote is theirs to have back. A chat
            // that has never spoken has no turn for anything else to have
            // been written into.
            QueuedMessageRecord::User { text, .. } => Some(text.clone()),
            QueuedMessageRecord::Instruction { .. } | QueuedMessageRecord::Handover { .. } => None,
        })
        .collect::<Vec<_>>();
    // Appends existing prepared messages after restored ones to preserve write order; if the
    // prepared sidecar cannot be read whole, abort with the outbox intact rather than overwriting
    // unread state.
    match store.read_chat_prepared_state(identity) {
        PreparedMessagesRead::Loaded(prepared) => opening.extend(prepared),
        PreparedMessagesRead::Deferred => bail!(
            "this chat's unsent opening could not be read, so the messages it never sent were \
                 left where they are"
        ),
    }
    if let Some(claim) = claim {
        store.write_chat_prepared_held(identity, &opening, claim)?;
        store.write_chat_queued_held(identity, &[], claim)?;
    } else {
        store.write_chat_prepared(identity, &opening)?;
        store.write_chat_queued(identity, &[])?;
    }
    store
        .ensure_sidecars_durable()
        .context("fence the opening an explicit stop gave back")?;
    let _ = diagnostic_line(format!(
        "mutator_stop_returned_opening chat={identity} entries={} opening={}\n",
        queued.len(),
        opening.len(),
    ));
    Ok(())
}

/// Called only while ownership and process exclusion are held, before any
/// replacement can publish itself or start a provider. Repeating completes a
/// Stop whose host died after its durable receipt but before queue retirement.
pub fn finish_stopped_host(store: &ChatStore, identity: &str) -> Result<()> {
    let Some(owner) = store.read_owner_record(identity)? else {
        return Ok(());
    };
    if owner.active || !owner.last_stop.as_ref().is_some_and(|stop| stop.explicit) {
        return Ok(());
    }
    cancel_stopped_host_work(store, identity)
}

fn cancel_stopped_host_work(store: &ChatStore, identity: &str) -> Result<()> {
    let loaded =
        open_chat_log(&store.log_path(identity))?.context("the stopped chat has no transcript")?;
    ensure!(
        !loaded.tail.corrupt && loaded.tail.pending.is_empty(),
        "the stopped chat's transcript is incomplete"
    );
    let mut core = ConversationCore::new(loaded.agent);
    core.solo = loaded.solo;
    core.messages = loaded.messages;
    core.usage_limit = loaded.usage_limit;
    core.host_command_index = loaded.host_command_index;
    core.classification_notice_revisions = loaded.classification_notice_revisions;
    core.transcript_base = loaded.transcript_base;
    core.past_transcript_marks = loaded.past_transcript_marks;
    core.truncated_transcript_ordinals = loaded.truncated_transcript_ordinals;
    core.transcript_messages_total = loaded.transcript_messages_total;
    core.has_spoken_ever = loaded.has_spoken_ever;
    core.has_agent_input_ever = loaded.has_agent_input_ever;
    core.has_answered_ever = loaded.has_answered_ever;
    core.has_replied_ever = loaded.has_replied_ever;
    core.recorder = Some(store.open_recorder(identity)?);
    // A parked request may hold the most recent durable provider identity.
    // Retire its continuation without losing the conversation it came from.
    if let Some(request) = store.read_diagnostic_request(identity)? {
        store.restore_diagnostic_source_session(&request)?;
    }
    if let Some(request) = store.read_prepared_chat_request(identity)? {
        store.restore_prepared_chat_source_session(&request)?;
    }
    if core.has_agent_input() {
        empty_durable_outbox(store, identity, &mut core, "disconnected-stop")?;
    } else {
        give_unsent_opening_back(store, identity)?;
    }
    if core.usage_limit.is_some() {
        ensure!(
            core.end_usage_limit(STOPPED_PROVIDER_WAIT_MESSAGE.to_owned()),
            "the stopped chat could not record cancellation of its provider wait"
        );
    }
    let common = store
        .shared_state_directory
        .parent()
        .context("the chat store has no Git directory")?;
    crate::soak::withdraw_stopped_chat_soak(common, identity)?;
    store.clear_gate_wait(identity)?;
    store.clear_landing_wait(identity)?;
    store.clear_restart_wait(identity)?;
    store.clear_release_check_wait(identity)?;
    store.clear_restart_notice(identity)?;
    store.clear_chat_scripted_turn(identity)?;
    store.clear_subagent_handoff(identity)?;
    store.clear_diagnostic_request(identity)?;
    store.clear_prepared_chat_request(identity)?;
    store.ensure_sidecars_durable()
}

/// No provider or host is launched here. A refusal to obtain either lock is
/// deliberately retryable, and never asserts that any process was stopped.
/// A changed descriptor is terminal for this request; it cannot be retargeted.
pub fn stop_absent_host(
    store: &ChatStore,
    predecessor: &GuardianHostedChatDescriptor,
    request_id: &str,
) -> Result<bool> {
    ensure!(
        uuid::Uuid::try_parse(request_id)
            .is_ok_and(|uuid| uuid.hyphenated().to_string() == request_id),
        "the Stop request does not have a valid identity"
    );
    let identity = &predecessor.identity;
    let _claim = store.claim_chat_quiescence(identity)?.context(
        "The chat or one of its processes still holds ownership. Stop has not been confirmed; try again after it exits."
    )?;
    let owner = store
        .read_owner_record(identity)?
        .context("The chat's saved owner could not be read")?;
    if owner.host != *predecessor {
        return Ok(false);
    }
    if !owner.active
        && owner
            .last_stop
            .as_ref()
            .is_some_and(|stop| stop.explicit && stop.request_id != request_id)
    {
        return Ok(false);
    }
    let command = HostCommandRequest {
        personal_takeover: None,
        request_id: request_id.to_owned(),
        deadline_unix_ms: u64::MAX,
        durable_item: None,
        command: HostCommand::Stop { explicit: true },
    };
    // Do not publish a completed receipt until the cancellation is durable.
    // Both locks remain held throughout; cleanup failures stay retryable.
    cancel_stopped_host_work(store, identity)?;
    store.record_host_stop(
        identity,
        predecessor,
        request_id,
        command.fingerprint(),
        true,
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use crate::*;
    use std::process::{Command, Stdio};

    const CHAT: &str = "0123456789abcdef0123456789abcdef";
    const STOP: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

    fn queued(text: &str) -> QueuedMessageRecord {
        QueuedMessageRecord::User {
            item: "user:aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee:0".to_owned(),
            text: text.to_owned(),
            recorded: false,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        }
    }

    #[test]
    fn disconnected_host_rejection_before_write_is_not_an_unknown_delivery() {
        use std::io::Read;
        use std::os::unix::net::UnixListener;
        let (_temporary, store) = test_chat_store();
        let listener = UnixListener::bind(store.directory.join("i-other.sock")).unwrap();
        let owner = test_host_descriptor(CHAT, "i-other.sock", std::process::id() + 1);
        let (unsent, result) = chat_host_round_trip_observed(
            &store,
            &owner,
            STOP.to_owned(),
            ChatHostWireCommand::Stop,
        );
        assert!(unsent);
        assert!(result.is_err());
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(test_budget(std::time::Duration::from_secs(2))))
            .unwrap();
        let mut bytes = Vec::new();
        assert_eq!(
            peer.read_to_end(&mut bytes).unwrap(),
            0,
            "no nonce or request went to the wrong peer"
        );
    }

    #[test]
    fn disconnected_host_stop_preserves_words_session_and_exact_receipt() {
        let (_temporary, store) = test_chat_store();
        let mut recorder = store
            .create_recorder(&test_created_record(CHAT, 1))
            .unwrap();
        recorder
            .record(&TranscriptRecord::User {
                text: "old input".to_owned(),
                item: None,
                at_unix_ms: None,
            })
            .unwrap();
        drop(recorder);
        let session = AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Codex,
            id: "retained-session".to_owned(),
        };
        store.write_agent_session(CHAT, &session).unwrap();
        let owner = test_host_descriptor(CHAT, "i-old.sock", 42);
        store.write_owner_host(CHAT, &owner, true).unwrap();
        store
            .write_chat_queued(CHAT, &[queued("pending input")])
            .unwrap();
        assert!(stop_absent_host(&store, &owner, STOP).unwrap());
        assert!(store.read_chat_queued(CHAT).unwrap().is_empty());
        assert_eq!(store.read_agent_session(CHAT).unwrap(), Some(session));
        let log = open_chat_log(&store.log_path(CHAT)).unwrap().unwrap();
        assert_eq!(
            log.messages
                .iter()
                .filter(|message| message.text == "pending input")
                .count(),
            1
        );
        assert!(stop_absent_host(&store, &owner, STOP).unwrap());
        assert_eq!(
            open_chat_log(&store.log_path(CHAT))
                .unwrap()
                .unwrap()
                .transcript_messages_total,
            log.transcript_messages_total
        );
        let replacement = test_host_descriptor(CHAT, "i-new.sock", 43);
        store.write_owner_host(CHAT, &replacement, true).unwrap();
        store
            .write_chat_queued(CHAT, &[queued("new work")])
            .unwrap();
        assert!(!stop_absent_host(&store, &owner, STOP).unwrap());
        assert!(store.read_owner_record(CHAT).unwrap().unwrap().active);
        assert_eq!(store.read_chat_queued(CHAT).unwrap().len(), 1);
    }

    #[test]
    fn disconnected_instruction_only_chat_keeps_pending_input_in_its_conversation() {
        let (_temporary, store) = test_chat_store();
        let mut recorder = store
            .create_recorder(&test_created_record(CHAT, 1))
            .unwrap();
        recorder
            .record(&TranscriptRecord::Instruction {
                text: "Repair the failed check.".to_owned(),
                item: None,
                at_unix_ms: None,
                solo_catch_up: false,
            })
            .unwrap();
        drop(recorder);
        let owner = test_host_descriptor(CHAT, "i-old.sock", 42);
        store.write_owner_host(CHAT, &owner, true).unwrap();
        store
            .write_chat_queued(CHAT, &[queued("pending input")])
            .unwrap();
        assert!(stop_absent_host(&store, &owner, STOP).unwrap());
        assert!(store.read_chat_queued(CHAT).unwrap().is_empty());
        assert!(store.read_chat_prepared(CHAT).is_empty());
        let log = open_chat_log(&store.log_path(CHAT)).unwrap().unwrap();
        assert!(log
            .messages
            .iter()
            .any(|message| message.speaker == Speaker::User && message.text == "pending input"));
    }

    #[test]
    fn disconnected_host_stop_finishes_cancellation_after_receipt_before_exit_crash() {
        let (_temporary, store) = test_chat_store();
        drop(
            store
                .create_recorder(&test_created_record(CHAT, 1))
                .unwrap(),
        );
        let owner = test_host_descriptor(CHAT, "i-old.sock", 42);
        store.write_owner_host(CHAT, &owner, true).unwrap();
        store
            .write_chat_queued(CHAT, &[queued("unsent opening")])
            .unwrap();
        let request = HostCommandRequest {
            personal_takeover: None,
            request_id: STOP.to_owned(),
            deadline_unix_ms: u64::MAX,
            durable_item: None,
            command: HostCommand::Stop { explicit: true },
        };
        store
            .record_host_stop(CHAT, &owner, STOP, request.fingerprint(), true)
            .unwrap();
        let _claim = store.claim_chat_quiescence(CHAT).unwrap().unwrap();
        finish_stopped_host(&store, CHAT).unwrap();
        finish_stopped_host(&store, CHAT).unwrap();
        assert!(store.read_chat_queued(CHAT).unwrap().is_empty());
        assert!(
            matches!(store.read_chat_prepared_state(CHAT), PreparedMessagesRead::Loaded(messages) if messages == ["unsent opening"])
        );
        assert!(
            !open_chat_log(&store.log_path(CHAT))
                .unwrap()
                .unwrap()
                .has_spoken_ever
        );
    }

    #[test]
    fn disconnected_stop_retires_settings_continuations_but_keeps_the_setting() {
        for recovering in [false, true] {
            let (_temporary, store) = test_chat_store();
            drop(
                store
                    .create_recorder(&test_created_record(CHAT, 1))
                    .unwrap(),
            );
            let owner = test_host_descriptor(CHAT, "i-old.sock", 42);
            store.write_owner_host(CHAT, &owner, true).unwrap();
            let setting = SubagentLimitSetting { limit: Some(20) };
            store.write_subagent_limit(CHAT, &setting).unwrap();
            store
                .write_subagent_handoff(
                    CHAT,
                    &SubagentLimitHandoff {
                        id: "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff".to_owned(),
                        model: AgentModel::CodexSol,
                        instruction: "continue after changing the limit".to_owned(),
                        continue_task: true,
                        phase: SubagentLimitPhase::Waiting,
                        reason: ProviderRestartReason::SubagentLimit,
                    },
                )
                .unwrap();
            if recovering {
                let request = HostCommandRequest {
                    personal_takeover: None,
                    request_id: STOP.to_owned(),
                    deadline_unix_ms: u64::MAX,
                    durable_item: None,
                    command: HostCommand::Stop { explicit: true },
                };
                store
                    .record_host_stop(CHAT, &owner, STOP, request.fingerprint(), true)
                    .unwrap();
                let _claim = store.claim_chat_quiescence(CHAT).unwrap().unwrap();
                finish_stopped_host(&store, CHAT).unwrap();
                finish_stopped_host(&store, CHAT).unwrap();
            } else {
                assert!(stop_absent_host(&store, &owner, STOP).unwrap());
            }
            assert!(store.read_subagent_handoff(CHAT).unwrap().is_none());
            assert_eq!(store.read_subagent_limit(CHAT).unwrap(), setting);
        }
    }

    #[test]
    fn disconnected_host_stop_cannot_pass_an_inherited_process_lease() {
        struct Reaped(std::process::Child);
        impl Drop for Reaped {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let (_temporary, store) = test_chat_store();
        drop(
            store
                .create_recorder(&test_created_record(CHAT, 1))
                .unwrap(),
        );
        let owner = test_host_descriptor(CHAT, "i-old.sock", 42);
        store.write_owner_host(CHAT, &owner, true).unwrap();
        let presence = store.claim_chat_process_presence(CHAT).unwrap().unwrap();
        let mut child = Reaped(
            Command::new("sleep")
                .arg("infinity")
                .stdin(Stdio::from(presence.file.file().try_clone().unwrap()))
                .spawn()
                .unwrap(),
        );
        // The lease is inherited, so every process holding a copy of it is a
        // holder, however briefly: a child forked from the chat's own tree
        // keeps it until it execs or exits. That straggler stands in for one.
        let mut straggler = Reaped(
            Command::new("sleep")
                .arg("infinity")
                .stdin(Stdio::from(presence.file.file().try_clone().unwrap()))
                .spawn()
                .unwrap(),
        );
        drop(presence);
        assert!(stop_absent_host(&store, &owner, STOP).is_err());
        assert!(store.read_owner_record(CHAT).unwrap().unwrap().active);
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        assert!(
            !matches!(stop_absent_host(&store, &owner, STOP), Ok(true)),
            "the stop passed a lease the straggler still holds"
        );
        straggler.0.kill().unwrap();
        straggler.0.wait().unwrap();
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        assert!(
            seeddesk_wait::lock_free(&store.process_lock_path(CHAT), &|| {
                seeddesk_test_seal::hang_guard::remaining(deadline)
            })
            .unwrap()
        );
        assert!(
            matches!(stop_absent_host(&store, &owner, STOP), Ok(true)),
            "the stop never passed the released lease"
        );
    }

    /// The Stop's own claim unlocks when it is let go, so a second Stop right
    /// after the first passes at once even while a child forked meanwhile
    /// still holds a copy of every descriptor the claim had open.
    #[test]
    fn disconnected_host_stop_passes_at_once_after_a_released_claim_a_fork_still_holds() {
        let (_temporary, store) = test_chat_store();
        drop(
            store
                .create_recorder(&test_created_record(CHAT, 1))
                .unwrap(),
        );
        let owner = test_host_descriptor(CHAT, "i-old.sock", 42);
        store.write_owner_host(CHAT, &owner, true).unwrap();
        let claim = store.claim_chat_quiescence(CHAT).unwrap().unwrap();
        let _holder = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
        drop(claim);
        assert!(stop_absent_host(&store, &owner, STOP).unwrap());
        assert!(!store.read_owner_record(CHAT).unwrap().unwrap().active);
    }
}

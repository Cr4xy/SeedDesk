//! Host half of restart notification: the confirming window writes notices for working chats, and
//! this host delivers them as Mutator messages (or as a line inside a gate-parked chat's
//! resumption).

use super::ChatHostRuntime;
use crate::{diagnostic_line, ChatStore, DurableRestartNotice};

pub const RESTART_NOTICE_TEXT: &str =
    "SeedDesk was restarted while you were working. That ended your turn and any background tasks or builds you had running. Check where you left off and continue the task.";

/// What a chat parked on a gate is told instead. Its continuation already
/// says what became of the gate, so the restart is one line above that rather
/// than a second message saying the same thing less exactly.
pub const GATE_RESTART_NOTE: &str = "SeedDesk was restarted while you were waiting on this gate.";

/// The name the delivered message is recorded under, which is what makes a
/// host that died between queuing it and retiring the notice queue it once.
pub fn restart_notice_item(id: &str) -> String {
    format!("restart-notice:{id}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartNoticeDisposition {
    /// Put it in front of the chat's agent: the session the person pressed in
    /// is not the session running now, so the restart really happened.
    Deliver,
    /// Leave it where it is. The restart it was written for has not happened,
    /// so this host is a replacement for some other reason and the notice is
    /// still owed to whatever session comes next.
    Keep,
    /// Retire it undelivered: this chat is waiting on the person, and the
    /// answer they give resumes it with an outcome of its own.
    Discard,
}

pub fn restart_notice_disposition(
    notice_session: &str,
    current_session: Option<&str>,
    waits_for_the_person: bool,
) -> RestartNoticeDisposition {
    match current_session {
        // Outside a SeedDesk session nothing can say whether the restart has
        // happened, and a guess either loses the message or invents a restart.
        None => RestartNoticeDisposition::Keep,
        Some(current) if current == notice_session => RestartNoticeDisposition::Keep,
        Some(_) if waits_for_the_person => RestartNoticeDisposition::Discard,
        Some(_) => RestartNoticeDisposition::Deliver,
    }
}

/// Recover a pending restart notice on host startup; an unreadable notice is retired rather than
/// kept so it never blocks chat startup.
pub fn recover_restart_notice(
    store: &ChatStore,
    identity: &str,
    current_session: Option<&str>,
    waits_for_the_person: bool,
) -> Option<DurableRestartNotice> {
    let notice = match store.read_restart_notice(identity) {
        Ok(Some(notice)) => notice,
        Ok(None) => return None,
        Err(error) => {
            let _ = diagnostic_line(format!(
                "mutator_restart_notice_unreadable chat={identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            retire_restart_notice_in(store, identity);
            return None;
        }
    };
    match restart_notice_disposition(&notice.session, current_session, waits_for_the_person) {
        RestartNoticeDisposition::Deliver => Some(notice),
        RestartNoticeDisposition::Keep => None,
        RestartNoticeDisposition::Discard => {
            let _ = diagnostic_line(format!(
                "mutator_restart_notice_discarded chat={identity}\n"
            ));
            retire_restart_notice_in(store, identity);
            None
        }
    }
}

/// Forget a notice that has been acted on. A failure to remove the file is
/// reported and nothing more: the record the removal chases is already spent,
/// and the session it names keeps a later host from delivering it again.
pub fn retire_restart_notice_in(store: &ChatStore, identity: &str) {
    if let Err(error) = store.clear_restart_notice(identity) {
        let _ = diagnostic_line(format!(
            "mutator_restart_notice_retire_failed chat={identity} reason={}\n",
            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
        ));
    }
}

/// Put the restart above whatever a parked wait's continuation already says,
/// exactly once however often the finish is retried. A wait parked on a
/// diagnostic names that diagnostic where a gate's names the gate.
pub fn note_the_restart_above(
    outcome: &mut Option<String>,
    diagnostic: Option<&crate::DiagnosticOperation>,
) {
    let note = match diagnostic {
        None => GATE_RESTART_NOTE.to_owned(),
        Some(diagnostic) => format!(
            "SeedDesk was restarted while you were waiting on this {}.",
            diagnostic.noun()
        ),
    };
    match outcome {
        Some(text) if text.starts_with(&note) => {}
        Some(text) => *text = format!("{note}\n{text}"),
        None => *outcome = Some(note),
    }
}

impl ChatHostRuntime {
    /// Deliver a pending restart notice to the agent; parked chats (gate or other chats) are
    /// skipped because their own resumption carries the restart.
    pub fn poll_restart_notice(&mut self) {
        if self.provider_parked() {
            return;
        }
        let Some(notice) = self.restart_notice.clone() else {
            return;
        };
        // Delivering the notice starts the model, so hold it whenever automatic continuation is
        // disallowed (active manager work, preview under review, or unreported merge stage) until
        // cleared or the user writes.
        if !crate::usage_limit_automatic_retry_allowed(
            self.merge_indicator_observed,
            self.merge_indicator,
            self.previewing_own_commit(),
        ) {
            return;
        }
        let now = seeddesk_core::clock::behaviour();
        if !self.restart_notice_retry.ready(now) {
            return;
        }
        let identity = self.host.session.workspace.identity.clone();
        match self.queue_trusted_portal_continuation(
            notice.model,
            &restart_notice_item(&notice.id),
            RESTART_NOTICE_TEXT,
            "restart",
        ) {
            Ok(()) => {
                self.provider_queue_recovery_needed = true;
                self.restart_notice_retry.reset();
                let _ = diagnostic_line(format!("mutator_restart_notice_queued chat={identity}\n"));
            }
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_restart_notice_failed chat={identity} reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                let detail = format!("{error:#}");
                if !detail.contains("continuation identity conflicts with durable history")
                    && !detail.contains("another mixed-chat handover is already durable")
                {
                    self.restart_notice_retry.failed(now);
                    return;
                }
            }
        }
        self.retire_restart_notice();
        self.revision = self.revision.wrapping_add(1).max(1);
    }

    pub fn retire_restart_notice(&mut self) {
        if self.restart_notice.take().is_none() {
            return;
        }
        self.restart_notice_retry.reset();
        retire_restart_notice_in(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::runtime::test_support::*;
    use crate::tests_prelude::*;

    #[test]
    fn a_restart_notice_survives_failed_queuing_and_retries_only_when_due() {
        let (mut rig, clock) = HostTestRig::single_clocked_socket(1905, "i-49-09abcdef.sock");
        let notice = DurableRestartNotice::new("previous-session", AgentModel::ClaudeOpus);
        rig.store
            .write_restart_notice(&rig.identity, &notice)
            .unwrap();
        rig.runtime.restart_notice = Some(notice.clone());
        rig.runtime.merge_indicator_observed = true;
        fs::create_dir(rig.store.queued_path(&rig.identity)).unwrap();
        let revision = rig.runtime.revision;
        let messages = rig.runtime.core.messages.len();
        rig.runtime.poll_restart_notice();
        assert_eq!(rig.runtime.restart_notice, Some(notice.clone()));
        assert_eq!(
            rig.store.read_restart_notice(&rig.identity).unwrap(),
            Some(notice.clone())
        );
        assert_eq!(rig.runtime.revision, revision);
        assert_eq!(rig.runtime.core.messages.len(), messages);
        assert!(!rig.runtime.provider_queue_recovery_needed);
        assert_eq!(rig.runtime.restart_notice_retry.failures, 1);
        // A host replacement while the write still fails must recover the
        // retained notice from disk, rather than rely on the old retry state.
        let session = rig.runtime.host.session;
        let workspace = session.workspace.clone();
        let ownership = session.ownership;
        drop(session.runner);
        drop(rig.runtime.ipc);
        let core = rig.runtime.core;
        let session = crate::host::runtime::ChatSession::open(
            1905,
            ChatAgent::chosen(AgentModel::ClaudeOpus),
            workspace,
            ownership,
        )
        .unwrap();
        rig.runtime = test_runtime_socket(HostedChat::new(session), core, "i-1905-reopened.sock");
        rig.runtime.restart_notice =
            recover_restart_notice(&rig.store, &rig.identity, Some("later-session"), false);
        rig.runtime.merge_indicator_observed = true;
        rig.runtime.poll_restart_notice();
        assert_eq!(rig.runtime.restart_notice, Some(notice.clone()));
        assert_eq!(rig.runtime.restart_notice_retry.failures, 1);
        fs::remove_dir(rig.store.queued_path(&rig.identity)).unwrap();
        rig.runtime.poll_restart_notice();
        assert_eq!(rig.runtime.restart_notice_retry.failures, 1);
        assert!(rig.queued().is_empty());
        rig.runtime.merge_indicator = Some(ChatMergeIndicator::Merged);
        clock.advance(Duration::from_millis(250));
        rig.runtime.poll_restart_notice();
        assert_eq!(rig.runtime.restart_notice, Some(notice.clone()));
        assert_eq!(rig.runtime.restart_notice_retry.failures, 1);
        assert!(rig.queued().is_empty());
        let person = QueuedMessageRecord::User {
            item: "user:later-input".into(),
            text: "the person's queued input".into(),
            recorded: false,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        };
        rig.store
            .write_chat_queued(&rig.identity, std::slice::from_ref(&person))
            .unwrap();
        rig.runtime.merge_indicator = None;
        rig.runtime.poll_restart_notice();
        assert_eq!(rig.runtime.restart_notice, None);
        assert_eq!(rig.runtime.restart_notice_retry.failures, 0);
        let queued = rig.queued();
        assert_eq!(queued.len(), 2);
        assert!(
            matches!(&queued[0], QueuedMessageRecord::Instruction { text, .. } if text == RESTART_NOTICE_TEXT)
        );
        assert_eq!(queued[1], person);
        assert_eq!(
            rig.runtime
                .core
                .messages
                .iter()
                .filter(|m| m.item_id.as_deref() == Some(restart_notice_item(&notice.id).as_str()))
                .count(),
            1
        );
        rig.runtime.restart_notice = Some(notice);
        rig.runtime.poll_restart_notice();
        let queued = rig.queued();
        assert_eq!(queued.len(), 2);
        assert!(
            matches!(&queued[0], QueuedMessageRecord::Instruction { text, .. } if text == RESTART_NOTICE_TEXT)
        );
        assert_eq!(queued[1], person);
    }

    #[test]
    fn only_a_later_session_delivers_the_notice() {
        assert_eq!(
            restart_notice_disposition("run-1", Some("run-2"), false),
            RestartNoticeDisposition::Deliver
        );
        assert_eq!(
            restart_notice_disposition("run-1", Some("run-1"), false),
            RestartNoticeDisposition::Keep,
            "a host replaced inside the session that asked for the restart must not claim one"
        );
        assert_eq!(
            restart_notice_disposition("run-1", None, false),
            RestartNoticeDisposition::Keep,
            "a host that cannot name its session must not guess that a restart happened"
        );
        assert_eq!(
            restart_notice_disposition("run-1", Some("run-2"), true),
            RestartNoticeDisposition::Discard,
            "a chat waiting on the person is resumed by their answer, not by this"
        );
    }

    #[test]
    fn a_notice_a_later_session_takes_up_is_read_once_and_retired_when_it_is_not_owed() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000011";
        let notice = DurableRestartNotice::new("the-session-that-asked", AgentModel::ClaudeOpus);
        store.write_restart_notice(identity, &notice).unwrap();
        assert_eq!(
            recover_restart_notice(&store, identity, Some("the-session-that-asked"), false),
            None
        );
        assert_eq!(
            store.read_restart_notice(identity).unwrap(),
            Some(notice.clone())
        );
        let elsewhere = DurableRestartNotice::new("a-session-that-is-not-this-one", notice.model);
        store.write_restart_notice(identity, &elsewhere).unwrap();
        assert_eq!(
            recover_restart_notice(&store, identity, Some("the-session-running-now"), true),
            None
        );
        assert_eq!(store.read_restart_notice(identity).unwrap(), None);
        store.write_restart_notice(identity, &elsewhere).unwrap();
        assert_eq!(
            recover_restart_notice(&store, identity, Some("the-session-running-now"), false),
            Some(elsewhere)
        );
    }

    #[test]
    fn an_unreadable_notice_never_stops_a_host_from_starting() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000012";
        seeddesk_atomic_file::write(store.restart_notice_path(identity), b"{\"id\":").unwrap();
        assert_eq!(
            recover_restart_notice(&store, identity, Some("the-session-running-now"), false),
            None
        );
        assert!(!store.restart_notice_path(identity).exists());
    }

    #[test]
    fn the_restart_reaches_the_agent_as_one_mutator_message_and_starts_its_model() {
        let mut rig = HostTestRig::single_socket(1902, "i-46-09abcdef.sock");
        let notice =
            DurableRestartNotice::new("the-session-that-was-restarted", AgentModel::ClaudeOpus);
        rig.store
            .write_restart_notice(&rig.identity, &notice)
            .unwrap();
        rig.runtime.restart_notice = Some(notice.clone());

        rig.runtime.poll_restart_notice();
        assert!(
            rig.queued().is_empty(),
            "an unreported merge stage must hold the message rather than deliver it"
        );
        assert_eq!(rig.runtime.restart_notice, Some(notice.clone()));

        rig.runtime.merge_indicator_observed = true;
        rig.runtime.poll_restart_notice();

        let item = restart_notice_item(&notice.id);
        let queued = rig.queued();
        assert!(
            matches!(
                &queued[..],
                [QueuedMessageRecord::Instruction { item: queued_item, text, .. }]
                    if queued_item == &item && text == RESTART_NOTICE_TEXT
            ),
            "{queued:?}"
        );
        assert!(
            rig.runtime.provider_queue_recovery_needed,
            "the model has to be started for the message it is being given"
        );
        assert!(
            rig.runtime
                .core
                .messages
                .iter()
                .any(|message| message.item_id.as_deref() == Some(item.as_str())),
            "the reader must see what their window told the agent"
        );
        assert_eq!(rig.runtime.restart_notice, None);
        assert_eq!(rig.store.read_restart_notice(&rig.identity).unwrap(), None);

        // Simulate a crash between queuing the message and retiring the notice: the replacement
        // host re-reads the notice, and the recorded item name ensures single delivery.
        rig.store
            .write_restart_notice(&rig.identity, &notice)
            .unwrap();
        rig.runtime.restart_notice = Some(notice);
        rig.runtime.poll_restart_notice();
        assert_eq!(rig.queued().len(), 1);
        assert_eq!(rig.store.read_restart_notice(&rig.identity).unwrap(), None);
    }

    #[test]
    fn a_chat_parked_on_a_gate_is_told_about_the_restart_inside_that_one_message() {
        let mut rig = HostTestRig::single_socket(1903, "i-47-09abcdef.sock");
        let durable = test_durable_gate_wait("c".repeat(32));
        rig.store.write_gate_wait(&rig.identity, &durable).unwrap();
        let notice = DurableRestartNotice::new("the-session-that-was-restarted", durable.model);
        rig.store
            .write_restart_notice(&rig.identity, &notice)
            .unwrap();
        rig.runtime.restart_notice = Some(notice);
        rig.runtime
            .suspension
            .set_gate(Some(crate::host::runtime::gate_wait::GateWait::recovered(
                rig.store.read_gate_wait(&rig.identity).unwrap().unwrap(),
            )))
            .unwrap();
        rig.runtime.merge_indicator_observed = true;

        rig.runtime.poll_gate_wait();
        rig.runtime.poll_restart_notice();

        let queued = rig.queued();
        assert_eq!(queued.len(), 1, "the restart must not be a second message");
        let text = serde_json::to_string(&queued).unwrap();
        assert!(text.contains(GATE_RESTART_NOTE), "{text}");
        assert!(
            text.contains("Rerun required: yes"),
            "the gate's own verdict still has to be there: {text}"
        );
        assert!(!text.contains(RESTART_NOTICE_TEXT), "{text}");
        assert_eq!(rig.store.read_restart_notice(&rig.identity).unwrap(), None);
    }

    #[test]
    fn a_chat_whose_work_is_already_merged_keeps_its_agent_stopped() {
        let mut rig = HostTestRig::single_socket(1904, "i-48-09abcdef.sock");
        let notice =
            DurableRestartNotice::new("the-session-that-was-restarted", AgentModel::ClaudeOpus);
        rig.store
            .write_restart_notice(&rig.identity, &notice)
            .unwrap();
        rig.runtime.restart_notice = Some(notice);
        rig.runtime.merge_indicator_observed = true;
        rig.runtime.merge_indicator = Some(ChatMergeIndicator::Merged);

        rig.runtime.poll_restart_notice();

        assert!(
            rig.queued().is_empty(),
            "a merged chat's model is the person's to start again, not a restart's"
        );
        assert!(!rig.runtime.provider_queue_recovery_needed);
        assert!(
            rig.store
                .read_restart_notice(&rig.identity)
                .unwrap()
                .is_some(),
            "the message is kept for whenever the person takes the chat up"
        );
    }

    #[test]
    fn the_gate_note_is_written_above_its_continuation_exactly_once() {
        let mut outcome = Some("The gate passed.".to_owned());
        note_the_restart_above(&mut outcome, None);
        let once = outcome.clone().unwrap();
        assert!(once.starts_with(GATE_RESTART_NOTE) && once.ends_with("The gate passed."));
        note_the_restart_above(&mut outcome, None);
        assert_eq!(outcome.as_deref(), Some(once.as_str()));
        let mut nothing = None;
        note_the_restart_above(&mut nothing, None);
        assert_eq!(nothing.as_deref(), Some(GATE_RESTART_NOTE));
        let focused = crate::DiagnosticOperation {
            inputs: None,
            operation: "focused_command".to_owned(),
            vm_case: None,
            vm_selection: None,
            command: Some("true".to_owned()),
            fresh_install: None,
        };
        let mut outcome = Some("exit status 0".to_owned());
        note_the_restart_above(&mut outcome, Some(&focused));
        note_the_restart_above(&mut outcome, Some(&focused));
        assert_eq!(
            outcome.as_deref(),
            Some("SeedDesk was restarted while you were waiting on this focused command.\nexit status 0")
        );
    }
}

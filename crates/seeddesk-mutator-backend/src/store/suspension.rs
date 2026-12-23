//! Recovery facts for the host's single suspension owner. The three existing
//! formats remain independent evidence; an unreadable record is never absence.
use super::ChatStore;
use crate::{
    gate::parking::DurableGateWait, landing_wait::DurableLandingWait,
    release_check_wait::DurableReleaseCheckWait, restart_wait::DurableRestartWait,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitRecord {
    Gate(DurableGateWait),
    Landing(DurableLandingWait),
    Restart(DurableRestartWait),
    ReleaseCheck(DurableReleaseCheckWait),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitKind {
    Gate,
    Landing,
    Restart,
    ReleaseCheck,
}

impl WaitRecord {
    pub fn key(&self) -> (WaitKind, &str) {
        match self {
            Self::Gate(wait) => (WaitKind::Gate, &wait.id),
            Self::Landing(wait) => (WaitKind::Landing, &wait.id),
            Self::Restart(wait) => (WaitKind::Restart, &wait.id),
            Self::ReleaseCheck(wait) => (WaitKind::ReleaseCheck, &wait.id),
        }
    }
}

pub enum WaitRecovery {
    None,
    Recovered(Box<WaitRecord>),
    Retryable(String),
    Blocked(String),
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FAIL_WAIT_FENCE: std::cell::RefCell<Option<(std::path::PathBuf, WaitKind, bool)>> = const { std::cell::RefCell::new(None) };
}

impl ChatStore {
    #[cfg(any(test, feature = "test-support"))]
    pub fn fail_next_wait_fence_for_test(&self, identity: &str, kind: WaitKind, retiring: bool) {
        FAIL_WAIT_FENCE.with(|failure| {
            assert!(
                failure.borrow().is_none(),
                "a wait fence failure is already armed"
            );
            *failure.borrow_mut() = Some((self.log_path(identity), kind, retiring));
        });
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn inject_wait_fence_for_test(
        &self,
        identity: &str,
        kind: WaitKind,
        retiring: bool,
    ) -> anyhow::Result<()> {
        let fail = FAIL_WAIT_FENCE.with(|failure| {
            let mut failure = failure.borrow_mut();
            if failure.as_ref() == Some(&(self.log_path(identity), kind, retiring)) {
                failure.take();
                true
            } else {
                false
            }
        });
        if fail {
            self.ensure_sidecars_durable_observed(|_| {
                anyhow::bail!("injected saved-wait durability failure")
            })?;
        }
        Ok(())
    }

    pub(super) fn publish_wait_sidecar<T: super::ValidatedSidecar>(
        &self,
        identity: &str,
        record: &T,
        #[cfg_attr(not(any(test, feature = "test-support")), allow(unused_variables))]
        kind: WaitKind,
    ) -> super::PublicationOutcome {
        self.replace_validated_sidecar_outcome(identity, record)
            .fence_with(|| {
                #[cfg(any(test, feature = "test-support"))]
                self.inject_wait_fence_for_test(identity, kind, false)?;
                self.ensure_sidecars_durable()
            })
    }

    pub fn publish_wait(&self, identity: &str, record: &WaitRecord) -> super::PublicationOutcome {
        match record {
            WaitRecord::Gate(wait) => self.publish_gate_wait(identity, wait),
            WaitRecord::Landing(wait) => self.publish_landing_wait(identity, wait),
            WaitRecord::Restart(wait) => self.publish_restart_wait(identity, wait),
            WaitRecord::ReleaseCheck(wait) => self.publish_release_check_wait(identity, wait),
        }
    }

    pub fn retire_wait(&self, identity: &str, kind: WaitKind) -> super::PublicationOutcome {
        match kind {
            WaitKind::Gate => self.retire_gate_wait(identity),
            WaitKind::Landing => self.retire_landing_wait(identity),
            WaitKind::Restart => self.retire_restart_wait(identity),
            WaitKind::ReleaseCheck => self.retire_release_check_wait(identity),
        }
    }

    pub fn recover_wait(&self, identity: &str) -> WaitRecovery {
        let mut records = Vec::new();
        let mut failures = Vec::new();
        for (kind, read) in [
            (
                "gate",
                self.read_gate_wait(identity)
                    .map(|record| record.map(WaitRecord::Gate)),
            ),
            (
                "landing",
                self.read_landing_wait(identity)
                    .map(|record| record.map(WaitRecord::Landing)),
            ),
            (
                "restart",
                self.read_restart_wait(identity)
                    .map(|record| record.map(WaitRecord::Restart)),
            ),
            (
                "release_check",
                self.read_release_check_wait(identity)
                    .map(|record| record.map(WaitRecord::ReleaseCheck)),
            ),
        ] {
            match read {
                Ok(Some(record)) => records.push((kind, record)),
                Ok(None) => {}
                Err(error) => failures.push((kind, error)),
            }
        }
        if !failures.is_empty() {
            let retryable = failures.iter().all(|(_, error)| {
                error
                    .chain()
                    .any(|cause| cause.downcast_ref::<std::io::Error>().is_some())
            });
            let problem = failures
                .iter()
                .map(|(kind, error)| format!("{kind} wait: {error:#}"))
                .collect::<Vec<_>>()
                .join("; ");
            return if retryable {
                WaitRecovery::Retryable(problem)
            } else {
                WaitRecovery::Blocked(problem)
            };
        }
        if records.len() > 1 {
            return WaitRecovery::Blocked(format!(
                "More than one saved wait belongs to this chat ({}). Their records are retained; automatic continuation is paused.",
                records.iter().map(|(kind, _)| *kind).collect::<Vec<_>>().join(", ")
            ));
        }
        records.pop().map_or(WaitRecovery::None, |(_, record)| {
            WaitRecovery::Recovered(Box::new(record))
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        tests_prelude::test_chat_store, AgentModel, PublicationDurability, PublicationOutcome,
    };

    pub const CHAT: &str = "11111111111111111111111111111111";

    pub fn gate() -> DurableGateWait {
        DurableGateWait {
            flake_gate: false,
            id: "22222222222222222222222222222222".to_owned(),
            attempt_id: "33333333333333333333333333333333".to_owned(),
            revision_oid: "4".repeat(40),
            model: AgentModel::CodexSol,
            phase: Some("running".to_owned()),
            outcome: None,
            interrupted_attempt: None,
            implicit: false,
            diagnostic: None,
            earlier_outcome: None,
        }
    }

    pub fn landing() -> DurableLandingWait {
        DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            id: "55555555555555555555555555555555".to_owned(),
            model: AgentModel::CodexSol,
            wake_on: crate::landing_wait::WakeOn::All,
            until: crate::landing_wait::Until::Landed,
            chats: vec![crate::landing_wait::WaitedChat::waiting(
                "66666666666666666666666666666666",
            )],
            woke: None,
            restarted: false,
        }
    }

    #[test]
    fn committed_instruction_recovery_preserves_exact_text_and_rejects_duplicate_items() {
        let (_temporary, store) = test_chat_store();
        let mut recorder = store
            .create_recorder(&crate::tests_prelude::test_created_record(CHAT, 1))
            .unwrap();
        let path = store.log_path(CHAT);
        let item = "children-wait-resume:stable";
        assert_eq!(
            crate::durable_host_instruction_text(&path, CHAT, item).unwrap(),
            None
        );
        let record = crate::TranscriptRecord::Instruction {
            item: Some(item.to_owned()),
            text: "One child report; original counts.".to_owned(),
            at_unix_ms: None,
            solo_catch_up: false,
        };
        recorder.record(&record).unwrap();
        assert_eq!(
            crate::durable_host_instruction_text(&path, CHAT, item)
                .unwrap()
                .as_deref(),
            Some("One child report; original counts.")
        );
        assert_eq!(
            crate::durable_host_command_operation(
                &path,
                CHAT,
                crate::HostCommandItemScope::Exact,
                item,
                item,
                crate::StableCommandSpeaker::Instruction,
                "changed counts"
            )
            .unwrap(),
            crate::StableUserOperation::Conflict
        );
        assert!(
            crate::durable_host_instruction_text(&path, "2".repeat(32).as_str(), item).is_err()
        );
        recorder.record(&record).unwrap();
        assert!(crate::durable_host_instruction_text(&path, CHAT, item).is_err());
    }

    #[test]
    fn publication_reports_whether_the_visible_commit_happened() {
        let (_temporary, store) = test_chat_store();
        let path = store.directory.join("publication-outcome");
        let outcome = store.replace_sidecar_outcome_observed(&path, b"retained", |_| {
            anyhow::bail!("injected directory fence failure")
        });
        assert!(matches!(
            outcome,
            PublicationOutcome::Committed(PublicationDurability::Pending(_))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), b"retained");
        store.ensure_sidecars_durable().unwrap();
        let refused = store.directory.join("refused-publication");
        std::fs::create_dir(&refused).unwrap();
        assert!(matches!(
            store.replace_sidecar_outcome(&refused, b"new"),
            PublicationOutcome::NotCommitted(_)
        ));
        assert!(refused.is_dir());
        assert_eq!(std::fs::read(&path).unwrap(), b"retained");
    }

    #[test]
    fn recovery_preserves_conflicting_or_unreadable_waits_instead_of_selecting_one() {
        let (_temporary, store) = test_chat_store();
        assert!(matches!(store.recover_wait(CHAT), WaitRecovery::None));
        store.write_gate_wait(CHAT, &gate()).unwrap();
        assert!(
            matches!(store.recover_wait(CHAT), WaitRecovery::Recovered(record) if *record == WaitRecord::Gate(gate()))
        );
        store.write_landing_wait(CHAT, &landing()).unwrap();
        let gate_path = store.directory.join(format!("{CHAT}.gate-wait-v1"));
        let landing_path = store.directory.join(format!("{CHAT}.landing-wait-v1"));
        let before = (
            std::fs::read(&gate_path).unwrap(),
            std::fs::read(&landing_path).unwrap(),
        );
        assert!(
            matches!(store.recover_wait(CHAT), WaitRecovery::Blocked(problem) if problem.contains("More than one saved wait"))
        );
        assert_eq!(
            (
                std::fs::read(&gate_path).unwrap(),
                std::fs::read(&landing_path).unwrap()
            ),
            before
        );
        store.clear_landing_wait(CHAT).unwrap();
        let damaged = store.directory.join(format!("{CHAT}.restart-wait-v1"));
        seeddesk_atomic_file::write(&damaged, b"{unreadable saved wait\n").unwrap();
        assert!(
            matches!(store.recover_wait(CHAT), WaitRecovery::Blocked(problem) if problem.contains("restart wait"))
        );
        assert_eq!(
            std::fs::read(&damaged).unwrap(),
            b"{unreadable saved wait\n"
        );
        assert_eq!(std::fs::read(&gate_path).unwrap(), before.0);
    }
}

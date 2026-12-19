use super::*;
use crate::gate::parking::DurableGateWait;
use anyhow::Result;

const GATE_WAIT_SUFFIX: &str = ".gate-wait-v1";

/// 6x worst-case JSON escaping (\uXXXX) ensures any parked diagnostic can still record its outcome.
const MAX_GATE_WAIT_BYTES: u64 = (6
    * (crate::gate::FOCUSED_COMMAND_MAX_BYTES
        + crate::gate::fresh_install::FRESH_INSTALL_ARGUMENTS_MAX_BYTES
        + 2 * crate::gate::parking::MAX_PARKED_OUTCOME_BYTES)
    + crate::gate::diagnostic_inputs::MANIFEST_MAX_BYTES
    + 4096) as u64;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    // Thread-local and scoped to one sidecar: parallel host tests cannot
    // consume each other's one-shot failure.
    static FAIL_GATE_WAIT_CLEAR: std::cell::RefCell<Option<std::path::PathBuf>> = const {
        std::cell::RefCell::new(None)
    };
}

impl ValidatedSidecar for DurableGateWait {
    const SUFFIX: &'static str = GATE_WAIT_SUFFIX;
    const MAX_BYTES: u64 = MAX_GATE_WAIT_BYTES;
    const REMOVE_LABEL: &'static str = "parked gate";

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }

    fn oversize_error() -> String {
        format!("parked gate record exceeds its {MAX_GATE_WAIT_BYTES} byte limit")
    }
}

impl ChatStore {
    #[cfg(any(test, feature = "test-support"))]
    pub fn fail_next_gate_wait_clear_for_test(&self, identity: &str) {
        FAIL_GATE_WAIT_CLEAR.with(|failure| {
            assert!(
                failure.borrow().is_none(),
                "a cleanup failure is already armed"
            );
            *failure.borrow_mut() = Some(self.validated_sidecar_path::<DurableGateWait>(identity));
        });
    }

    pub fn read_gate_wait(&self, identity: &str) -> Result<Option<DurableGateWait>> {
        self.read_validated_sidecar(identity)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn write_gate_wait(&self, identity: &str, record: &DurableGateWait) -> Result<()> {
        self.publish_gate_wait(identity, record).require_durable()
    }

    pub(super) fn publish_gate_wait(
        &self,
        identity: &str,
        record: &DurableGateWait,
    ) -> PublicationOutcome {
        self.publish_wait_sidecar(identity, record, WaitKind::Gate)
    }

    /// Chats parked on a gate or diagnostic. Only a running host follows the
    /// wait, so a window starting over the store takes each of them up
    /// again, whether or not a restart notice was written for it.
    pub fn list_gate_waits(&self) -> Result<Vec<String>> {
        self.list_sidecar_chats(GATE_WAIT_SUFFIX)
    }

    pub fn clear_gate_wait(&self, identity: &str) -> Result<()> {
        self.retire_gate_wait(identity).require_durable()
    }

    pub(super) fn retire_gate_wait(&self, identity: &str) -> PublicationOutcome {
        #[cfg(any(test, feature = "test-support"))]
        let path = self.validated_sidecar_path::<DurableGateWait>(identity);
        self.remove_validated_sidecar_outcome::<DurableGateWait>(identity)
            .fence_with(|| {
                #[cfg(any(test, feature = "test-support"))]
                if FAIL_GATE_WAIT_CLEAR.with(|failure| {
                    let mut failure = failure.borrow_mut();
                    if failure.as_ref() == Some(&path) {
                        failure.take();
                        true
                    } else {
                        false
                    }
                }) {
                    return self.ensure_sidecars_durable_observed(|_| {
                        anyhow::bail!("injected parked-gate cleanup durability failure")
                    });
                }
                self.ensure_sidecars_durable()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::fresh_install::{
        FreshInstallArguments, FRESH_INSTALL_ARGUMENTS_MAX_BYTES, FRESH_INSTALL_ARGUMENTS_MAX_WORDS,
    };
    use crate::gate::parking::{recordable_phase, MAX_PARKED_OUTCOME_BYTES};
    use crate::tests_prelude::*;
    use crate::DiagnosticOperation;

    /// The largest record a wait parked on `diagnostic` can come to: every
    /// field at its own bound, in the characters JSON writes longest.
    fn largest_wait(diagnostic: DiagnosticOperation) -> DurableGateWait {
        let model = AgentModel::DURABLE
            .into_iter()
            .max_by_key(|model| serde_json::to_vec(model).unwrap().len())
            .unwrap();
        DurableGateWait {
            flake_gate: false,
            id: "a".repeat(32),
            attempt_id: "b".repeat(32),
            revision_oid: "c".repeat(40),
            model,
            phase: recordable_phase(&"\"".repeat(1024)),
            outcome: Some("\u{1}".repeat(MAX_PARKED_OUTCOME_BYTES)),
            interrupted_attempt: Some("d".repeat(32)),
            implicit: true,
            diagnostic: Some(diagnostic),
            earlier_outcome: Some(Box::new(crate::gate::parking::EarlierParkedOutcome {
                flake_gate: false,
                attempt_id: "e".repeat(32),
                revision_oid: "f".repeat(40),
                outcome: "\u{1}".repeat(MAX_PARKED_OUTCOME_BYTES),
                diagnostic_noun: recordable_phase(&"\"".repeat(1024)),
            })),
        }
    }

    fn diagnostic(operation: &str) -> DiagnosticOperation {
        DiagnosticOperation {
            inputs: None,
            operation: operation.to_owned(),
            vm_case: None,
            vm_selection: None,
            command: None,
            fresh_install: None,
        }
    }

    /// A wait admitted with its diagnostic's whole command line or
    /// fresh-install arguments must still be saved once its outcome is
    /// written into it, or the agent is never told how its attempt ended.
    #[test]
    fn a_parked_diagnostic_at_every_bound_still_records_its_outcome() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000004";
        let longest_words = (0..FRESH_INSTALL_ARGUMENTS_MAX_WORDS)
            .map(|_| {
                "\u{1}".repeat(
                    FRESH_INSTALL_ARGUMENTS_MAX_BYTES / FRESH_INSTALL_ARGUMENTS_MAX_WORDS - 1,
                )
            })
            .collect();
        let longest_word = vec!["\u{1}".repeat(FRESH_INSTALL_ARGUMENTS_MAX_BYTES - 1)];
        let mut cases = vec![DiagnosticOperation {
            command: Some("\u{1}".repeat(crate::gate::FOCUSED_COMMAND_MAX_BYTES)),
            ..diagnostic("focused_command")
        }];
        for words in [longest_words, longest_word] {
            cases.push(DiagnosticOperation {
                fresh_install: Some(FreshInstallArguments::parse(words).unwrap()),
                ..diagnostic("fresh_install")
            });
        }
        for case in cases {
            let wait = largest_wait(case);
            let bytes = serde_json::to_vec(&wait).unwrap().len() as u64;
            assert!(bytes > MAX_CHAT_SIDECAR_BYTES, "{bytes}");
            store.write_gate_wait(identity, &wait).unwrap();
            let read = store.read_gate_wait(identity).unwrap().unwrap();
            assert_eq!(
                serde_json::to_value(&read).unwrap(),
                serde_json::to_value(&wait).unwrap()
            );
        }
    }
}
